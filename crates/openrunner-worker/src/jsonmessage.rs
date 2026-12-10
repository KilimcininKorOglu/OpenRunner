//! The engine's answer to the image pull, read and printed as the docker
//! CLI prints it when its stdout is not a terminal (the runner reads the
//! output of `docker pull` through pipes, `DockerCommandManager.cs`).
//!
//! The CLI (`cli/command/image/pull.go`, `internal/jsonstream/display.go`)
//! hands the answer body to the jsonmessage package
//! (`client/pkg/jsonmessage/jsonmessage.go` `displayJSONMessagesStream`):
//! a Go `json.Decoder` reads one `jsonstream.Message` after another, and
//! each message is printed before the next is read. A message with `aux` is
//! skipped. An `errorDetail` ends the stream with its message as the error.
//! A progress with a count above zero prints nothing. Otherwise the CLI
//! prints the id and `: `, then the stream text as it is, or else the
//! status and a line break.
//!
//! The recorded CLI is built with a Go whose `encoding/json` runs on its v2
//! implementation, so the reading rules and error texts differ from the
//! classic scanner. Every rule here is measured: a stand-in engine
//! answered the pull with crafted bodies
//! (`tests/fixtures/docker/pull-streams.jsonl`).

use crate::go_unicode::is_print;

/// The deepest nesting of objects and arrays the CLI's reader accepts.
const MAX_DEPTH: usize = 10_000;

const MESSAGE_FIELDS: [&str; 6] = [
    "stream",
    "status",
    "progressDetail",
    "id",
    "errorDetail",
    "aux",
];
const PROGRESS_FIELDS: [&str; 5] = ["current", "total", "start", "hidecounts", "units"];
const ERROR_FIELDS: [&str; 2] = ["code", "message"];

/// Why the pull ended before the whole answer was printed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PullError {
    /// The CLI prints the text and a line break on stderr, or nothing for
    /// an empty text, and exits with 1.
    #[error("{0}")]
    Cli(String),
    /// The reader of a whole value met a byte its scanner had not admitted.
    #[error("the pull stream reader lost its place at byte {0} of a value")]
    Lost(usize),
}

/// Reads the answer body of the image pull part by part.
#[derive(Debug, Default)]
pub struct PullDisplay {
    /// The bytes not read yet, from the start of the value being read.
    buffer: Vec<u8>,
    /// The next byte of `buffer` to scan.
    pos: usize,
    /// Where the value being read starts in `buffer`.
    start: Option<usize>,
    scanner: Scanner,
}

impl PullDisplay {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `bytes`, the next part of the answer body, and appends to
    /// `out` what the CLI prints on stdout for each message they complete.
    ///
    /// # Errors
    ///
    /// The error that ends the pull; `out` keeps what the CLI printed
    /// before it.
    pub fn push(&mut self, bytes: &[u8], out: &mut String) -> Result<(), PullError> {
        self.buffer.extend_from_slice(bytes);
        self.read(out, false)
    }

    /// The bytes held after the last [`PullDisplay::push`]: the start of a
    /// message not complete yet.
    #[must_use]
    pub fn held(&self) -> usize {
        self.buffer.len()
    }

    /// Reads the end of the answer body. After a whole answer the CLI
    /// prints the reference in full ([`crate::reference::Pull`]).
    ///
    /// # Errors
    ///
    /// As [`PullDisplay::push`]; an answer that ends inside a value ends
    /// with `unexpected EOF`.
    pub fn finish(mut self, out: &mut String) -> Result<(), PullError> {
        self.read(out, true)?;
        if self.scanner.between_values() {
            return Ok(());
        }
        if self.scanner.ends_at_eof() {
            return self.emit(out);
        }
        Err(eof())
    }

    fn read(&mut self, out: &mut String, last: bool) -> Result<(), PullError> {
        while let Some(rest) = self.buffer.get(self.pos..).filter(|rest| !rest.is_empty()) {
            if self.start.is_none() && self.scanner.between_values() && !is_space(rest[0]) {
                self.start = Some(self.pos);
            }
            match self.scanner.step(rest, last)? {
                Step::Next(count) => self.pos += count,
                Step::End(count) => {
                    self.pos += count;
                    self.emit(out)?;
                }
                Step::Wait => break,
            }
        }
        self.drain();
        Ok(())
    }

    /// Reads the value that ends before `pos` and prints its message.
    fn emit(&mut self, out: &mut String) -> Result<(), PullError> {
        let Some(start) = self.start.take() else {
            return Err(PullError::Lost(self.pos));
        };
        let message = decode(&self.buffer[start..self.pos])?;
        if message.aux {
            return Ok(());
        }
        message.display(out)
    }

    /// Drops the bytes before the value being read.
    fn drain(&mut self) {
        let keep = self.start.unwrap_or(self.pos);
        self.buffer.drain(..keep);
        self.pos -= keep;
        self.start = self.start.map(|_| 0);
    }
}

/// What the scanner did with the bytes at its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The value goes on after this many bytes.
    Next(usize),
    /// A whole top-level value ends after this many bytes.
    End(usize),
    /// The bytes at the position need the ones after them.
    Wait,
}

/// Finds where each top-level value ends and checks its syntax, byte by
/// byte, across the parts of the answer.
#[derive(Debug, Default)]
struct Scanner {
    state: State,
    /// The open containers: `true` for an object, `false` for an array.
    stack: Vec<bool>,
}

#[derive(Debug, Default, Clone, Copy)]
enum State {
    /// Before a value: at the top level or after `:`, `,` in an array.
    #[default]
    Value,
    /// After `[`.
    ArrayFirst,
    /// After `{`.
    KeyFirst,
    /// After `,` in an object.
    Key,
    /// After a key.
    Colon,
    /// After a value in a container.
    AfterValue,
    Text(Text),
}

#[derive(Debug, Clone, Copy)]
enum Text {
    /// Inside a string; `key` when it is an object key.
    Chars {
        key: bool,
    },
    /// After a backslash in a string.
    Escape {
        key: bool,
    },
    Number(Number),
    /// Inside `true`, `false` or `null`, before the byte at `next`.
    Literal {
        word: &'static str,
        next: usize,
    },
}

/// The part of a number read last.
#[derive(Debug, Clone, Copy)]
enum Number {
    Minus,
    Zero,
    Int,
    Dot,
    Frac,
    Exp,
    Sign,
    Exponent,
}

impl Number {
    fn next(self, byte: u8) -> Option<Self> {
        let digit = byte.is_ascii_digit();
        match (self, byte) {
            (Self::Minus, b'0') => Some(Self::Zero),
            (Self::Minus | Self::Int, _) if digit => Some(Self::Int),
            (Self::Dot | Self::Frac, _) if digit => Some(Self::Frac),
            (Self::Exp | Self::Sign | Self::Exponent, _) if digit => Some(Self::Exponent),
            (Self::Zero | Self::Int, b'.') => Some(Self::Dot),
            (Self::Zero | Self::Int | Self::Frac, b'e' | b'E') => Some(Self::Exp),
            (Self::Exp, b'+' | b'-') => Some(Self::Sign),
            _ => None,
        }
    }

    fn can_end(self) -> bool {
        matches!(self, Self::Zero | Self::Int | Self::Frac | Self::Exponent)
    }
}

impl Scanner {
    fn between_values(&self) -> bool {
        matches!(self.state, State::Value) && self.stack.is_empty()
    }

    /// A top-level number ends with the answer.
    fn ends_at_eof(&self) -> bool {
        self.stack.is_empty()
            && matches!(self.state, State::Text(Text::Number(number)) if number.can_end())
    }

    /// Reads the bytes at the start of `rest`; `last` when no bytes come
    /// after `rest`.
    fn step(&mut self, rest: &[u8], last: bool) -> Result<Step, PullError> {
        match self.state {
            State::Text(text) => self.text(text, rest, last),
            state => self.structure(state, rest, last),
        }
    }

    fn structure(&mut self, state: State, rest: &[u8], last: bool) -> Result<Step, PullError> {
        let byte = rest[0];
        if is_space(byte) {
            return Ok(Step::Next(1));
        }
        match state {
            State::ArrayFirst if byte == b']' => Ok(self.close()),
            State::KeyFirst if byte == b'}' => Ok(self.close()),
            State::Value | State::ArrayFirst => self.begin_value(rest, last),
            State::KeyFirst | State::Key => self.begin_key(rest, last),
            State::Colon => self.colon(rest, last),
            _ => self.after_value(rest, last),
        }
    }

    fn begin_value(&mut self, rest: &[u8], last: bool) -> Result<Step, PullError> {
        let text = match rest[0] {
            b'{' => return self.open(true),
            b'[' => return self.open(false),
            b'"' => Text::Chars { key: false },
            byte => match scalar(byte) {
                Some(text) => text,
                None => return invalid(rest, last, "looking for beginning of value"),
            },
        };
        self.state = State::Text(text);
        Ok(Step::Next(1))
    }

    fn begin_key(&mut self, rest: &[u8], last: bool) -> Result<Step, PullError> {
        if rest[0] != b'"' {
            return invalid(rest, last, "looking for beginning of object key string");
        }
        self.state = State::Text(Text::Chars { key: true });
        Ok(Step::Next(1))
    }

    fn colon(&mut self, rest: &[u8], last: bool) -> Result<Step, PullError> {
        if rest[0] != b':' {
            return invalid(rest, last, "after object key");
        }
        self.state = State::Value;
        Ok(Step::Next(1))
    }

    fn after_value(&mut self, rest: &[u8], last: bool) -> Result<Step, PullError> {
        let object = self.stack.last() == Some(&true);
        let (close, context) = if object {
            (b'}', "after object key:value pair")
        } else {
            (b']', "after array element")
        };
        match rest[0] {
            b',' => {
                self.state = if object { State::Key } else { State::Value };
                Ok(Step::Next(1))
            }
            byte if byte == close => Ok(self.close()),
            _ => invalid(rest, last, context),
        }
    }

    fn open(&mut self, object: bool) -> Result<Step, PullError> {
        if self.stack.len() == MAX_DEPTH {
            return Err(PullError::Cli("exceeded max depth".to_owned()));
        }
        self.stack.push(object);
        self.state = if object {
            State::KeyFirst
        } else {
            State::ArrayFirst
        };
        Ok(Step::Next(1))
    }

    fn close(&mut self) -> Step {
        self.stack.pop();
        self.end_value(1)
    }

    /// A value ends after `count` more bytes.
    fn end_value(&mut self, count: usize) -> Step {
        if self.stack.is_empty() {
            self.state = State::Value;
            Step::End(count)
        } else {
            self.state = State::AfterValue;
            Step::Next(count)
        }
    }

    fn text(&mut self, text: Text, rest: &[u8], last: bool) -> Result<Step, PullError> {
        match text {
            Text::Chars { key } => self.chars(key, rest, last),
            Text::Escape { key } => self.escape(key, rest, last),
            Text::Number(number) => self.number(number, rest, last),
            Text::Literal { word, next } => self.literal(word, next, rest, last),
        }
    }

    fn chars(&mut self, key: bool, rest: &[u8], last: bool) -> Result<Step, PullError> {
        let run = rest
            .iter()
            .position(|&byte| byte == b'"' || byte == b'\\' || byte < 0x20)
            .unwrap_or(rest.len());
        if run > 0 {
            return Ok(Step::Next(run));
        }
        match rest[0] {
            b'"' if key => {
                self.state = State::Colon;
                Ok(Step::Next(1))
            }
            b'"' => Ok(self.end_value(1)),
            b'\\' => {
                self.state = State::Text(Text::Escape { key });
                Ok(Step::Next(1))
            }
            _ => invalid(rest, last, "in string"),
        }
    }

    /// The bytes after a backslash: one, or `u` and four hex digits.
    fn escape(&mut self, key: bool, rest: &[u8], last: bool) -> Result<Step, PullError> {
        let length = if rest[0] == b'u' { 5 } else { 1 };
        let Some(sequence) = rest.get(..length) else {
            return if last { Err(eof()) } else { Ok(Step::Wait) };
        };
        let valid = match sequence {
            [b'u', hex @ ..] => hex.iter().all(u8::is_ascii_hexdigit),
            _ => b"\"\\/bfnrt".contains(&sequence[0]),
        };
        if !valid {
            return Err(escape_error(sequence));
        }
        self.state = State::Text(Text::Chars { key });
        Ok(Step::Next(length))
    }

    fn number(&mut self, number: Number, rest: &[u8], last: bool) -> Result<Step, PullError> {
        if let Some(next) = number.next(rest[0]) {
            self.state = State::Text(Text::Number(next));
            return Ok(Step::Next(1));
        }
        if number.can_end() {
            // The byte after the number belongs to what follows it.
            return Ok(self.end_value(0));
        }
        invalid(rest, last, "in numeric literal")
    }

    fn literal(
        &mut self,
        word: &'static str,
        next: usize,
        rest: &[u8],
        last: bool,
    ) -> Result<Step, PullError> {
        let expected = word.as_bytes()[next];
        if rest[0] != expected {
            let context = format!(
                "in literal {word} (expecting {})",
                quote_char(char::from(expected))
            );
            return invalid(rest, last, &context);
        }
        if next + 1 == word.len() {
            return Ok(self.end_value(1));
        }
        self.state = State::Text(Text::Literal {
            word,
            next: next + 1,
        });
        Ok(Step::Next(1))
    }
}

/// The literal or number that starts with `byte`.
fn scalar(byte: u8) -> Option<Text> {
    let text = match byte {
        b't' => Text::Literal {
            word: "true",
            next: 1,
        },
        b'f' => Text::Literal {
            word: "false",
            next: 1,
        },
        b'n' => Text::Literal {
            word: "null",
            next: 1,
        },
        b'-' => Text::Number(Number::Minus),
        b'0' => Text::Number(Number::Zero),
        b'1'..=b'9' => Text::Number(Number::Int),
        _ => return None,
    };
    Some(text)
}

/// JSON whitespace.
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn eof() -> PullError {
    PullError::Cli("unexpected EOF".to_owned())
}

/// The character at the start of the bytes.
enum FirstChar {
    Char(char),
    /// The start of a character whose other bytes have not come yet.
    Partial,
    Invalid,
}

fn first_char(rest: &[u8]) -> FirstChar {
    let head = &rest[..rest.len().min(4)];
    match head
        .utf8_chunks()
        .next()
        .and_then(|chunk| chunk.valid().chars().next())
    {
        Some(c) => FirstChar::Char(c),
        None if std::str::from_utf8(head).is_err_and(|error| error.error_len().is_none()) => {
            FirstChar::Partial
        }
        None => FirstChar::Invalid,
    }
}

/// The syntax error for the character at the start of `rest`, which the
/// CLI quotes whole; a character cut by the end of a part waits for the
/// rest of it.
fn invalid(rest: &[u8], last: bool, context: &str) -> Result<Step, PullError> {
    let quoted = match first_char(rest) {
        FirstChar::Char(c) => quote_char(c),
        FirstChar::Partial if !last => return Ok(Step::Wait),
        FirstChar::Partial | FirstChar::Invalid => format!("'\\x{:x}'", rest[0]),
    };
    Err(PullError::Cli(format!(
        "invalid character {quoted} {context}"
    )))
}

/// The error for a backslash and the bytes of `sequence` after it. The
/// sequence goes between backticks when every character of it is printable
/// and is neither a space, a backtick nor U+FFFD; else Go quotes it.
fn escape_error(sequence: &[u8]) -> PullError {
    let mut what = vec![b'\\'];
    what.extend_from_slice(sequence);
    let text = match std::str::from_utf8(&what) {
        Ok(text) if text.chars().all(plain) => format!("`{text}`"),
        _ => quote_bytes(&what),
    };
    PullError::Cli(format!("invalid escape sequence {text} in string"))
}

fn plain(c: char) -> bool {
    c != '`' && c != char::REPLACEMENT_CHARACTER && !c.is_whitespace() && is_print(c)
}

/// Go `strconv.QuoteRune`.
fn quote_char(c: char) -> String {
    let mut out = String::from('\'');
    push_quoted(&mut out, c, '\'');
    out.push('\'');
    out
}

/// Go `strconv.Quote`, with each invalid byte as `\x` and two hex digits.
pub(crate) fn quote_bytes(bytes: &[u8]) -> String {
    let mut out = String::from('"');
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            push_quoted(&mut out, c, '"');
        }
        for &byte in chunk.invalid() {
            push_hex(&mut out, "\\x", u32::from(byte), 2);
        }
    }
    out.push('"');
    out
}

/// Go `strconv` `appendEscapedRune`.
fn push_quoted(out: &mut String, c: char, quote: char) {
    if c == quote || c == '\\' {
        out.push('\\');
        out.push(c);
    } else if is_print(c) {
        out.push(c);
    } else if let Some(name) = escape_name(c) {
        out.push_str(name);
    } else {
        let code = u32::from(c);
        if c < ' ' || c == '\u{7f}' {
            push_hex(out, "\\x", code, 2);
        } else if code < 0x1_0000 {
            push_hex(out, "\\u", code, 4);
        } else {
            push_hex(out, "\\U", code, 8);
        }
    }
}

/// Appends `prefix` and the last `width` lower-case hex digits of `code`.
pub(crate) fn push_hex(out: &mut String, prefix: &str, code: u32, width: u32) {
    out.push_str(prefix);
    for shift in (0..width).rev() {
        out.extend(char::from_digit((code >> (shift * 4)) & 0xf, 16));
    }
}

fn escape_name(c: char) -> Option<&'static str> {
    let name = match c {
        '\u{7}' => "\\a",
        '\u{8}' => "\\b",
        '\u{c}' => "\\f",
        '\n' => "\\n",
        '\r' => "\\r",
        '\t' => "\\t",
        '\u{b}' => "\\v",
        _ => return None,
    };
    Some(name)
}

/// Appends `bytes` with U+FFFD for each byte that is not part of a valid
/// UTF-8 character, as Go does.
fn push_lossy(out: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for _ in chunk.invalid() {
            out.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

/// What the CLI reads from one message (`jsonstream.Message`). The fields
/// the display does not use are only checked for their type.
#[derive(Debug, Default)]
struct Message {
    stream: String,
    status: String,
    id: String,
    progress: Option<Progress>,
    /// The message of `errorDetail`.
    error: Option<String>,
    aux: bool,
}

#[derive(Debug, Default)]
struct Progress {
    current: i64,
    total: i64,
}

impl Message {
    /// `jsonmessage.Display` for a stdout that is not a terminal.
    fn display(&self, out: &mut String) -> Result<(), PullError> {
        if let Some(message) = &self.error {
            return Err(PullError::Cli(message.clone()));
        }
        let counted = self
            .progress
            .as_ref()
            .is_some_and(|progress| progress.current > 0 || progress.total > 0);
        if counted {
            return Ok(());
        }
        if !self.id.is_empty() {
            out.push_str(&self.id);
            out.push_str(": ");
        }
        if self.stream.is_empty() {
            out.push_str(&self.status);
            out.push('\n');
        } else {
            out.push_str(&self.stream);
        }
        Ok(())
    }
}

/// Reads one message from a whole value the scanner checked. The first
/// type error wins, and the message is not printed.
fn decode(value: &[u8]) -> Result<Message, PullError> {
    let mut reader = Reader {
        bytes: value,
        pos: 0,
    };
    let mut message = Message::default();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            message_field(reader, key, &mut message)
        })?,
        kind => {
            return Err(PullError::Cli(format!(
                "json: cannot unmarshal {} into Go value of type jsonstream.Message",
                kind.name()
            )));
        }
    }
    Ok(message)
}

/// Go `json.Unmarshal` at the end of a whole body: what it says when the
/// body stops inside a value.
const END_OF_INPUT: &str = "unexpected end of JSON input";

/// Checks the syntax of a whole body as Go `json.Unmarshal` does before it
/// reads any field: one value, then only whitespace.
fn check_whole(body: &[u8]) -> Result<(), String> {
    let mut scanner = Scanner::default();
    let mut pos = 0;
    let mut ended = false;
    while let Some(rest) = body.get(pos..).filter(|rest| !rest.is_empty()) {
        if ended {
            if !is_space(rest[0]) {
                return invalid(rest, true, "after top-level value")
                    .map(|_| ())
                    .map_err(|error| error.to_string());
            }
            pos += 1;
            continue;
        }
        match scanner.step(rest, true) {
            Ok(Step::Next(count)) => pos += count,
            Ok(Step::End(count)) => {
                pos += count;
                ended = true;
            }
            Ok(Step::Wait) => return Err(END_OF_INPUT.to_owned()),
            Err(error) if error == eof() => return Err(END_OF_INPUT.to_owned()),
            Err(error) => return Err(error.to_string()),
        }
    }
    if ended || scanner.ends_at_eof() {
        Ok(())
    } else {
        Err(END_OF_INPUT.to_owned())
    }
}

/// The first value of an answer body as a Go `json.Decoder` reads one: the
/// bytes after it are never looked at (measured,
/// `tests/fixtures/docker/command-answers.jsonl`).
///
/// # Errors
///
/// The text the CLI prints: `EOF` for a body without a value,
/// `unexpected EOF` for one cut inside it, else Go's syntax error.
pub(crate) fn first_value(body: &[u8]) -> Result<&[u8], PullError> {
    let mut scanner = Scanner::default();
    let mut pos = 0;
    let mut start = None;
    while let Some(rest) = body.get(pos..).filter(|rest| !rest.is_empty()) {
        if start.is_none() && !is_space(rest[0]) {
            start = Some(pos);
        }
        match scanner.step(rest, true)? {
            Step::Next(count) => pos += count,
            Step::End(count) => {
                let start = start.ok_or(PullError::Lost(pos))?;
                return Ok(&body[start..pos + count]);
            }
            Step::Wait => return Err(eof()),
        }
    }
    match start {
        None => Err(PullError::Cli("EOF".to_owned())),
        Some(start) if scanner.ends_at_eof() => Ok(&body[start..]),
        Some(_) => Err(eof()),
    }
}

/// The `message` of the engine's JSON error answer as the docker CLI reads
/// it into `common.ErrorResponse` (moby client `checkResponseErr`): an
/// empty text for `null` or a missing field.
///
/// # Errors
///
/// The text of Go's syntax or type error, which the CLI prints after
/// `error reading JSON: `.
pub(crate) fn error_message(body: &[u8]) -> Result<String, String> {
    check_whole(body)?;
    let mut reader = Reader {
        bytes: body,
        pos: 0,
    };
    let mut message = String::new();
    let read = match reader.kind().map_err(|error| error.to_string())? {
        Kind::Null => Ok(()),
        Kind::Object => object(&mut reader, |reader, key| {
            error_field(reader, key, &mut message)
        }),
        kind => Err(PullError::Cli(format!(
            "json: cannot unmarshal {} into Go value of type common.ErrorResponse",
            kind.name()
        ))),
    };
    read.map(|()| message).map_err(|error| error.to_string())
}

fn error_field(reader: &mut Reader<'_>, key: &str, message: &mut String) -> Result<(), PullError> {
    if field(key, &["message"]).is_none() {
        return reader.skip();
    }
    match reader.kind()? {
        Kind::String => {
            *message = reader.string()?;
            Ok(())
        }
        Kind::Null => reader.skip(),
        kind => Err(PullError::Cli(format!(
            "json: cannot unmarshal {} into Go struct field ErrorResponse.{key} of type string",
            kind.name()
        ))),
    }
}

/// The field of `names` that `key` names: the same text, or the same text
/// once each character is folded as Go folds it. Go folds a character to
/// the smallest of its simple case folds; besides ASCII letters, only `ſ`
/// and the Kelvin sign fold to an ASCII letter.
pub(crate) fn field<'n>(key: &str, names: &[&'n str]) -> Option<&'n str> {
    names
        .iter()
        .copied()
        .find(|name| *name == key || key.chars().map(fold).eq(name.chars().map(fold)))
}

fn fold(c: char) -> char {
    match c {
        'ſ' => 'S',
        '\u{212a}' => 'K',
        _ => c.to_ascii_uppercase(),
    }
}

/// The struct field a type error names: the keys as the answer spells
/// them.
#[derive(Clone, Copy)]
struct Path<'a> {
    parent: Option<&'a str>,
    key: &'a str,
}

impl std::fmt::Display for Path<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.parent {
            Some(parent) => write!(f, "Message.{parent}.{}", self.key),
            None => write!(f, "Message.{}", self.key),
        }
    }
}

fn type_error(what: &str, path: Path<'_>, type_name: &str) -> PullError {
    PullError::Cli(format!(
        "json: cannot unmarshal {what} into Go struct field {path} of type {type_name}"
    ))
}

fn message_field(
    reader: &mut Reader<'_>,
    key: &str,
    message: &mut Message,
) -> Result<(), PullError> {
    let path = Path { parent: None, key };
    match field(key, &MESSAGE_FIELDS) {
        Some("stream") => text_into(reader, &mut message.stream, path),
        Some("status") => text_into(reader, &mut message.status, path),
        Some("id") => text_into(reader, &mut message.id, path),
        Some("progressDetail") => progress_into(reader, &mut message.progress, key),
        Some("errorDetail") => error_into(reader, &mut message.error, key),
        Some(_) => {
            message.aux = reader.kind()? != Kind::Null;
            reader.skip()
        }
        None => reader.skip(),
    }
}

/// A pointer field: an object fills the one already read, `null` drops it.
fn progress_into(
    reader: &mut Reader<'_>,
    progress: &mut Option<Progress>,
    key: &str,
) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Object => {
            let progress = progress.get_or_insert_default();
            object(reader, |reader, name| {
                progress_field(
                    reader,
                    Path {
                        parent: Some(key),
                        key: name,
                    },
                    progress,
                )
            })
        }
        Kind::Null => {
            *progress = None;
            reader.skip()
        }
        kind => Err(type_error(
            kind.name(),
            Path { parent: None, key },
            "jsonstream.Progress",
        )),
    }
}

fn progress_field(
    reader: &mut Reader<'_>,
    path: Path<'_>,
    progress: &mut Progress,
) -> Result<(), PullError> {
    match field(path.key, &PROGRESS_FIELDS) {
        Some("current") => integer_into(reader, &mut progress.current, path, "int64"),
        Some("total") => integer_into(reader, &mut progress.total, path, "int64"),
        Some("start") => integer_into(reader, &mut 0, path, "int64"),
        Some("hidecounts") => bool_into(reader, path),
        Some(_) => text_into(reader, &mut String::new(), path),
        None => reader.skip(),
    }
}

/// `errorDetail`, a pointer field as [`progress_into`] reads one.
fn error_into(
    reader: &mut Reader<'_>,
    error: &mut Option<String>,
    key: &str,
) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Object => {
            let message = error.get_or_insert_default();
            object(reader, |reader, name| {
                let path = Path {
                    parent: Some(key),
                    key: name,
                };
                match field(name, &ERROR_FIELDS) {
                    Some("code") => integer_into(reader, &mut 0, path, "int"),
                    Some(_) => text_into(reader, message, path),
                    None => reader.skip(),
                }
            })
        }
        Kind::Null => {
            *error = None;
            reader.skip()
        }
        kind => Err(type_error(
            kind.name(),
            Path { parent: None, key },
            "jsonstream.Error",
        )),
    }
}

/// A string field; `null` leaves it as it is.
fn text_into(
    reader: &mut Reader<'_>,
    target: &mut String,
    path: Path<'_>,
) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::String => {
            *target = reader.string()?;
            Ok(())
        }
        Kind::Null => reader.skip(),
        kind => Err(type_error(kind.name(), path, "string")),
    }
}

/// An integer field; a number it cannot hold names its text.
fn integer_into(
    reader: &mut Reader<'_>,
    target: &mut i64,
    path: Path<'_>,
    type_name: &str,
) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Number => {
            let text = reader.number()?;
            *target = text
                .parse()
                .map_err(|_| type_error(&format!("number {text}"), path, type_name))?;
            Ok(())
        }
        Kind::Null => reader.skip(),
        kind => Err(type_error(kind.name(), path, type_name)),
    }
}

fn bool_into(reader: &mut Reader<'_>, path: Path<'_>) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Bool | Kind::Null => reader.skip(),
        kind => Err(type_error(kind.name(), path, "bool")),
    }
}

/// Reads the object at the reader and hands each key to `field`, which
/// reads its value.
pub(crate) fn object(
    reader: &mut Reader<'_>,
    mut field: impl FnMut(&mut Reader<'_>, &str) -> Result<(), PullError>,
) -> Result<(), PullError> {
    reader.expect(b'{')?;
    if reader.peek()? == b'}' {
        reader.pos += 1;
        return Ok(());
    }
    loop {
        let key = reader.string()?;
        reader.expect(b':')?;
        field(reader, &key)?;
        match reader.peek()? {
            b',' => reader.pos += 1,
            b'}' => {
                reader.pos += 1;
                return Ok(());
            }
            _ => return Err(PullError::Lost(reader.pos)),
        }
    }
}

/// The kind of a JSON value, read from its first byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Object,
    Array,
    String,
    Bool,
    Null,
    Number,
}

impl Kind {
    /// The kind as a Go type error names it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Bool => "bool",
            Self::Null => "null",
            Self::Number => "number",
        }
    }
}

/// Walks a whole value the scanner checked.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `value`, which [`first_value`] returned.
    pub(crate) fn new(value: &'a [u8]) -> Self {
        Self {
            bytes: value,
            pos: 0,
        }
    }

    /// The next byte that is not whitespace.
    pub(crate) fn peek(&mut self) -> Result<u8, PullError> {
        while self.bytes.get(self.pos).copied().is_some_and(is_space) {
            self.pos += 1;
        }
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or(PullError::Lost(self.pos))
    }

    pub(crate) fn expect(&mut self, byte: u8) -> Result<(), PullError> {
        if self.peek()? != byte {
            return Err(PullError::Lost(self.pos));
        }
        self.pos += 1;
        Ok(())
    }

    pub(crate) fn kind(&mut self) -> Result<Kind, PullError> {
        Ok(match self.peek()? {
            b'{' => Kind::Object,
            b'[' => Kind::Array,
            b'"' => Kind::String,
            b't' | b'f' => Kind::Bool,
            b'n' => Kind::Null,
            _ => Kind::Number,
        })
    }

    /// A string with its escapes read as Go reads them.
    pub(crate) fn string(&mut self) -> Result<String, PullError> {
        self.expect(b'"')?;
        let mut text = String::new();
        loop {
            let rest = &self.bytes[self.pos..];
            let run = rest
                .iter()
                .position(|&byte| byte == b'"' || byte == b'\\')
                .ok_or(PullError::Lost(self.bytes.len()))?;
            push_lossy(&mut text, &rest[..run]);
            self.pos += run + 1;
            if rest[run] == b'"' {
                return Ok(text);
            }
            let c = self.escape()?;
            text.push(c);
        }
    }

    fn escape(&mut self) -> Result<char, PullError> {
        let byte = *self.bytes.get(self.pos).ok_or(PullError::Lost(self.pos))?;
        self.pos += 1;
        Ok(match byte {
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => self.unicode()?,
            other => char::from(other),
        })
    }

    /// `\u` and four hex digits. A high surrogate followed by a `\u` low
    /// surrogate is one character; any other surrogate is U+FFFD, and the
    /// escape after it is read on its own.
    fn unicode(&mut self) -> Result<char, PullError> {
        let unit = self.hex(self.pos)?;
        self.pos += 4;
        let follows = self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u".as_slice());
        if (0xd800..0xdc00).contains(&unit) && follows {
            let low = self.hex(self.pos + 2)?;
            if (0xdc00..0xe000).contains(&low) {
                self.pos += 6;
                let code = 0x1_0000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                return char::from_u32(code).ok_or(PullError::Lost(self.pos));
            }
        }
        Ok(char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    fn hex(&self, at: usize) -> Result<u32, PullError> {
        self.bytes
            .get(at..at + 4)
            .filter(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .ok_or(PullError::Lost(at))
    }

    /// The text of the number at the reader.
    pub(crate) fn number(&mut self) -> Result<&'a str, PullError> {
        let start = self.pos;
        self.skip_scalar();
        std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| PullError::Lost(start))
    }

    /// Steps over the value at the reader, however deep, without recursion.
    pub(crate) fn skip(&mut self) -> Result<(), PullError> {
        let mut depth = 0_usize;
        loop {
            match self.peek()? {
                b'"' => self.skip_string()?,
                b'{' | b'[' => {
                    depth += 1;
                    self.pos += 1;
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1).ok_or(PullError::Lost(self.pos))?;
                    self.pos += 1;
                }
                b',' | b':' => self.pos += 1,
                _ => self.skip_scalar(),
            }
            if depth == 0 {
                return Ok(());
            }
        }
    }

    fn skip_string(&mut self) -> Result<(), PullError> {
        self.pos += 1;
        loop {
            match self.bytes.get(self.pos) {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(b'\\') => self.pos += 2,
                Some(_) => self.pos += 1,
                None => return Err(PullError::Lost(self.pos)),
            }
        }
    }

    /// Steps over a literal or a number.
    fn skip_scalar(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(byte))
        {
            self.pos += 1;
        }
    }
}

#[cfg(test)]
#[path = "jsonmessage_tests.rs"]
mod tests;
