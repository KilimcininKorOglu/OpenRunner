//! JSON formatting (`toJson`) and parsing (`fromJson`).

use std::borrow::Cow;
use std::rc::Rc;

use crate::casing::eq_ignore_case;
use crate::error::EvalError;
use crate::eval::{Counter, Evaluated, Evaluator, from_owned_evaluated, string_size};
use crate::node::Node;
use crate::number::format_number;
use crate::value::{Data, DataKind, Item, Owned, Value};

const MAX_JSON_DEPTH: usize = 100;

impl<'v, 'd: 'v, D: Data<'d>> Evaluator<'v, '_, D> {
    /// Evaluates `toJson(value)` as indented JSON with memory accounting.
    pub(crate) fn eval_to_json(
        &mut self,
        node: &'v Node,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let value = self.evaluate(&arguments[0], level)?.value;
        let mut writer = ToJsonWriter {
            out: String::new(),
            counter: self.counter(node),
            stack: Vec::new(),
        };
        writer.write_root(&value)?;
        Ok(Value::String(Cow::Owned(writer.out)))
    }

    /// Evaluates `fromJson(text)` into an owned context value.
    pub(crate) fn eval_from_json(
        &mut self,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Evaluated<'v, D>, EvalError> {
        let evaluated = self.evaluate(&arguments[0], level)?;
        let text = evaluated.value.to_text();
        let owned = parse_json(&text)?;
        Ok(from_owned_evaluated(&owned))
    }
}

enum Frame<D> {
    Array {
        items: Vec<Item<D>>,
        next: usize,
    },
    Object {
        pairs: Vec<(String, Item<D>)>,
        next: usize,
    },
}

struct ToJsonWriter<'v, D> {
    out: String,
    counter: Counter<'v>,
    stack: Vec<Frame<D>>,
}

impl<'v, 'd: 'v, D: Data<'d>> ToJsonWriter<'v, D> {
    fn write_root(&mut self, value: &Value<'_, D>) -> Result<(), EvalError> {
        let mut current = match value {
            Value::Null | Value::Boolean(_) | Value::Number(_) | Value::String(_) => {
                return self.write_scalar_value(value);
            }
            Value::Array(data) => {
                self.enter_array(data.values().into_iter().map(Item::Borrowed).collect())?
            }
            Value::OwnedArray(items) => {
                self.enter_array(items.iter().cloned().map(Item::Owned).collect())?
            }
            Value::Filtered(items) => self.enter_array(items.clone())?,
            Value::Object(data) => self.enter_object(
                data.pairs()
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), Item::Borrowed(v)))
                    .collect(),
            )?,
            Value::OwnedObject(pairs) => self.enter_object(
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), Item::Owned(v.clone())))
                    .collect(),
            )?,
        };
        self.drain_loop(&mut current)
    }

    fn drain_loop(&mut self, current: &mut Option<Item<D>>) -> Result<(), EvalError> {
        loop {
            while let Some(item) = current.take() {
                *current = self.descend_item(item)?;
            }
            *current = self.advance_parent()?;
            if current.is_none() && self.stack.is_empty() {
                return Ok(());
            }
        }
    }

    fn descend_item(&mut self, item: Item<D>) -> Result<Option<Item<D>>, EvalError> {
        match item {
            Item::Borrowed(data) => self.descend_data(data),
            Item::Owned(owned) => self.descend_owned(owned),
        }
    }

    fn descend_data(&mut self, data: D) -> Result<Option<Item<D>>, EvalError> {
        match data.kind() {
            DataKind::Null => self.write_piece_prefixed("null").map(|()| None),
            DataKind::Boolean(b) => self
                .write_piece_prefixed(if b { "true" } else { "false" })
                .map(|()| None),
            DataKind::Number(n) => self.write_piece_prefixed(&format_number(n)).map(|()| None),
            DataKind::String(s) => self.write_piece_prefixed(&quote_json(s)).map(|()| None),
            DataKind::Array => {
                self.enter_array(data.values().into_iter().map(Item::Borrowed).collect())
            }
            DataKind::Object => self.enter_object(
                data.pairs()
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), Item::Borrowed(v)))
                    .collect(),
            ),
        }
    }

    fn descend_owned(&mut self, owned: Owned) -> Result<Option<Item<D>>, EvalError> {
        match owned {
            Owned::Null => self.write_piece_prefixed("null").map(|()| None),
            Owned::Boolean(b) => self
                .write_piece_prefixed(if b { "true" } else { "false" })
                .map(|()| None),
            Owned::Number(n) => self.write_piece_prefixed(&format_number(n)).map(|()| None),
            Owned::String(s) => self.write_piece_prefixed(&quote_json(&s)).map(|()| None),
            Owned::Array(items) => {
                self.enter_array(items.iter().cloned().map(Item::Owned).collect())
            }
            Owned::Object(pairs) => self.enter_object(
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), Item::Owned(v.clone())))
                    .collect(),
            ),
        }
    }

    fn write_scalar_value(&mut self, value: &Value<'_, D>) -> Result<(), EvalError> {
        match value {
            Value::Null => self.write_piece_prefixed("null"),
            Value::Boolean(b) => self.write_piece_prefixed(if *b { "true" } else { "false" }),
            Value::Number(n) => self.write_piece_prefixed(&format_number(*n)),
            Value::String(s) => self.write_piece_prefixed(&quote_json(s)),
            _ => Ok(()),
        }
    }

    fn enter_array(&mut self, items: Vec<Item<D>>) -> Result<Option<Item<D>>, EvalError> {
        if items.is_empty() {
            self.write_piece_prefixed("[]")?;
            return Ok(None);
        }
        self.write_piece_prefixed("[")?;
        let first = items[0].clone();
        self.stack.push(Frame::Array { items, next: 1 });
        Ok(Some(first))
    }

    fn enter_object(
        &mut self,
        pairs: Vec<(String, Item<D>)>,
    ) -> Result<Option<Item<D>>, EvalError> {
        if pairs.is_empty() {
            self.write_piece_prefixed("{}")?;
            return Ok(None);
        }
        self.write_piece_prefixed("{")?;
        let key = pairs[0].0.clone();
        let first = pairs[0].1.clone();
        self.stack.push(Frame::Object { pairs, next: 1 });
        self.write_mapping_key(&key, true)?;
        Ok(Some(first))
    }

    fn advance_parent(&mut self) -> Result<Option<Item<D>>, EvalError> {
        while let Some(frame) = self.stack.last_mut() {
            match frame {
                Frame::Array { items, next } => {
                    if let Some(item) = items.get(*next).cloned() {
                        *next += 1;
                        return Ok(Some(item));
                    }
                    self.stack.pop();
                    self.write_closing(']')?;
                }
                Frame::Object { pairs, next } => {
                    if let Some((key, item)) = pairs.get(*next).cloned() {
                        *next += 1;
                        self.write_mapping_key(&key, false)?;
                        return Ok(Some(item));
                    }
                    self.stack.pop();
                    self.write_closing('}')?;
                }
            }
        }
        Ok(None)
    }

    fn write_closing(&mut self, bracket: char) -> Result<(), EvalError> {
        let piece = format!("\n{}{bracket}", "  ".repeat(self.stack.len()));
        self.push_piece(&piece)
    }

    fn write_mapping_key(&mut self, key: &str, is_first: bool) -> Result<(), EvalError> {
        let comma = if is_first { "" } else { "," };
        let piece = format!(
            "{comma}\n{}{}",
            "  ".repeat(self.stack.len()),
            quote_json(key)
        );
        self.push_piece(&piece)
    }

    fn write_piece_prefixed(&mut self, value: &str) -> Result<(), EvalError> {
        let piece = match self.stack.last() {
            None => value.to_owned(),
            Some(Frame::Object { .. }) => format!(": {value}"),
            Some(Frame::Array { next, .. }) => {
                let comma = if *next <= 1 { "" } else { "," };
                format!("{comma}\n{}{value}", "  ".repeat(self.stack.len()))
            }
        };
        self.push_piece(&piece)
    }

    fn push_piece(&mut self, piece: &str) -> Result<(), EvalError> {
        self.counter.add(string_size(piece))?;
        self.out.push_str(piece);
        Ok(())
    }
}

fn quote_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        push_escaped_char(&mut out, ch);
    }
    out.push('"');
    out
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn push_escaped_char(out: &mut String, ch: char) {
    match ch {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\u{08}' => out.push_str("\\b"),
        '\u{0C}' => out.push_str("\\f"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        c if c < ' ' || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}') => {
            let code = u32::from(c);
            out.push_str("\\u");
            for shift in [12_u32, 8, 4, 0] {
                let nibble = ((code >> shift) & 0xF) as usize;
                out.push(char::from(HEX_DIGITS[nibble]));
            }
        }
        c => out.push(c),
    }
}

#[derive(Clone)]
enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Undefined,
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

fn parse_json(src: &str) -> Result<Owned, EvalError> {
    let mut reader = JsonReader {
        src,
        bytes: src.as_bytes(),
        pos: 0,
    };
    reader.skip_ws_and_comments()?;
    if reader.pos >= reader.bytes.len() {
        return Err(EvalError::InvalidJson(
            "Error reading JToken from JsonReader. Path '', line 1, position 0.".to_owned(),
        ));
    }
    let val = reader.parse_value()?;
    Ok(to_owned_data(val, 1))
}

struct JsonReader<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

fn json_error(message: impl Into<String>) -> EvalError {
    EvalError::InvalidJson(message.into())
}

impl JsonReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_char(&self) -> Option<char> {
        self.src.get(self.pos..)?.chars().next()
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), EvalError> {
        loop {
            while let Some(ch) = self.next_char() {
                if ch.is_whitespace() || ch == '\u{FEFF}' {
                    self.pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            if !self.try_skip_comment()? {
                return Ok(());
            }
        }
    }

    fn try_skip_comment(&mut self) -> Result<bool, EvalError> {
        let rest = &self.bytes[self.pos..];
        if rest.starts_with(b"//") {
            self.pos += 2;
            while let Some(b) = self.peek() {
                self.pos += 1;
                if matches!(b, b'\n' | b'\r') {
                    break;
                }
            }
            return Ok(true);
        }
        if rest.starts_with(b"/*") {
            self.pos += 2;
            while self.pos + 1 < self.bytes.len() {
                if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                    self.pos += 2;
                    return Ok(true);
                }
                self.pos += 1;
            }
            return Err(json_error("Unexpected end while parsing comment."));
        }
        Ok(false)
    }

    fn parse_value(&mut self) -> Result<JVal, EvalError> {
        self.skip_ws_and_comments()?;
        match self.peek() {
            None => Err(json_error("Unexpected end of JSON input.")),
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(quote @ (b'"' | b'\'')) => self.parse_string(quote).map(JVal::Str),
            Some(b'0'..=b'9') => self.parse_number(),
            Some(first) => self.parse_literal(first),
        }
    }

    fn parse_literal(&mut self, first: u8) -> Result<JVal, EvalError> {
        match first {
            b't' => self.parse_keyword("true", JVal::Bool(true)),
            b'f' => self.parse_keyword("false", JVal::Bool(false)),
            b'n' => self.parse_keyword("null", JVal::Null),
            b'u' => self.parse_keyword("undefined", JVal::Undefined),
            b'N' => self.parse_keyword("NaN", JVal::Num(f64::NAN)),
            b'I' => self.parse_keyword("Infinity", JVal::Num(f64::INFINITY)),
            b'-' if self.bytes[self.pos..].starts_with(b"-Infinity") => {
                self.pos += "-Infinity".len();
                Ok(JVal::Num(f64::NEG_INFINITY))
            }
            b'-' => self.parse_number(),
            other => Err(json_error(format!(
                "Unexpected character encountered while parsing value: {}.",
                char::from(other)
            ))),
        }
    }

    fn parse_keyword(&mut self, word: &str, value: JVal) -> Result<JVal, EvalError> {
        if self.src[self.pos..].starts_with(word) {
            self.pos += word.len();
            return Ok(value);
        }
        Err(json_error(format!(
            "Unexpected token while parsing '{word}'."
        )))
    }

    fn parse_array(&mut self) -> Result<JVal, EvalError> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JVal::Arr(items));
            }
            if self.peek() == Some(b',') {
                items.push(JVal::Undefined);
                self.pos += 1;
                continue;
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JVal::Arr(items));
                }
                _ => return Err(json_error("Expected ',' or ']' in array.")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JVal, EvalError> {
        self.pos += 1;
        let mut pairs = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JVal::Obj(pairs));
            }
            let key = self.parse_property_name()?;
            self.skip_ws_and_comments()?;
            if self.peek() != Some(b':') {
                return Err(json_error("Expected ':' after property name."));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            pairs.push((key, value));
            self.skip_ws_and_comments()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JVal::Obj(pairs));
                }
                _ => return Err(json_error("Expected ',' or '}' in object.")),
            }
        }
    }

    fn parse_property_name(&mut self) -> Result<String, EvalError> {
        match self.peek() {
            Some(quote @ (b'"' | b'\'')) => self.parse_string(quote),
            Some(_) => self.parse_unquoted_key(),
            None => Err(json_error("Unexpected end in object property name.")),
        }
    }

    fn parse_unquoted_key(&mut self) -> Result<String, EvalError> {
        let start = self.pos;
        while let Some(ch) = self.next_char() {
            if is_unquoted_key_terminator(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
        if self.pos == start {
            return Err(json_error("Invalid property identifier character."));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_string(&mut self, quote: u8) -> Result<String, EvalError> {
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == quote {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.parse_escape(&mut out)?;
            } else if let Some(ch) = self.next_char() {
                out.push(ch);
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        Err(json_error("Unterminated string."))
    }

    fn parse_escape(&mut self, out: &mut String) -> Result<(), EvalError> {
        self.pos += 1;
        let Some(esc) = self.peek() else {
            return Err(json_error("Unterminated string escape."));
        };
        self.pos += 1;
        match esc {
            b'"' | b'\\' | b'/' | b'\'' => out.push(char::from(esc)),
            b'b' => out.push('\u{08}'),
            b'f' => out.push('\u{0C}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => self.parse_unicode_escape(out)?,
            other => {
                return Err(json_error(format!(
                    "Bad JSON escape sequence: \\{}.",
                    char::from(other)
                )));
            }
        }
        Ok(())
    }

    fn parse_unicode_escape(&mut self, out: &mut String) -> Result<(), EvalError> {
        let first = self.read_hex4()?;
        if (0xD800..=0xDBFF).contains(&first) {
            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                return Err(json_error("Lone high surrogate in JSON string."));
            }
            self.pos += 2;
            let second = self.read_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return Err(json_error("Invalid low surrogate in JSON string."));
            }
            let code = 0x10000 + (((first - 0xD800) << 10) | (second - 0xDC00));
            let ch = char::from_u32(code)
                .ok_or_else(|| json_error("Invalid surrogate pair in JSON string."))?;
            out.push(ch);
            return Ok(());
        }
        let ch =
            char::from_u32(first).ok_or_else(|| json_error("Lone surrogate in JSON string."))?;
        out.push(ch);
        Ok(())
    }

    fn read_hex4(&mut self) -> Result<u32, EvalError> {
        let slice = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| json_error("Incomplete unicode escape."))?;
        self.pos += 4;
        u32::from_str_radix(slice, 16)
            .map_err(|_| json_error("Invalid hex digit in unicode escape."))
    }

    fn parse_number(&mut self) -> Result<JVal, EvalError> {
        if self.bytes[self.pos..].starts_with(b"0x") || self.bytes[self.pos..].starts_with(b"0X") {
            return self.parse_hex_number();
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let int_len = self.take_digits();
        if int_len == 0 {
            return Err(json_error("Invalid number literal."));
        }
        self.take_fraction()?;
        self.take_exponent()?;
        let num_str = &self.src[start..self.pos];
        let val: f64 = num_str
            .parse()
            .map_err(|_| json_error("Invalid floating point number."))?;
        if val.is_infinite() {
            return Err(json_error("JSON integer or float overflowed double."));
        }
        Ok(JVal::Num(val))
    }

    fn parse_hex_number(&mut self) -> Result<JVal, EvalError> {
        self.pos += 2;
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_hexdigit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(json_error("Invalid hex integer."));
        }
        let parsed = i64::from_str_radix(&self.src[start..self.pos], 16)
            .map_err(|_| json_error("Hex integer overflow."))?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "JSON integers convert via double"
        )]
        Ok(JVal::Num(parsed as f64))
    }

    fn take_digits(&mut self) -> usize {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.pos - start
    }

    fn take_fraction(&mut self) -> Result<(), EvalError> {
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if self.take_digits() == 0 {
                return Err(json_error("Expected digit after decimal point."));
            }
        }
        Ok(())
    }

    fn take_exponent(&mut self) -> Result<(), EvalError> {
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.take_digits() == 0 {
                return Err(json_error("Expected digit in exponent."));
            }
        }
        Ok(())
    }
}

fn is_unquoted_key_terminator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ':' | ',' | '}' | ']' | '{' | '[' | '"' | '\'' | '/' | '\\'
        )
}

fn to_owned_data(val: JVal, depth: usize) -> Owned {
    if depth >= MAX_JSON_DEPTH {
        return Owned::String(jval_summary(&val));
    }
    match val {
        JVal::Null => Owned::Null,
        JVal::Bool(b) => Owned::Boolean(b),
        JVal::Num(n) => Owned::Number(n),
        JVal::Str(s) => Owned::String(s),
        JVal::Undefined => Owned::String(String::new()),
        JVal::Arr(items) => Owned::Array(Rc::new(
            items
                .into_iter()
                .map(|item| to_owned_data(item, depth + 1))
                .collect(),
        )),
        JVal::Obj(pairs) => {
            let mut entries = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                set_owned_pair(&mut entries, k, to_owned_data(v, depth + 1));
            }
            Owned::Object(Rc::new(entries))
        }
    }
}

fn set_owned_pair(pairs: &mut Vec<(String, Owned)>, key: String, value: Owned) {
    match pairs
        .iter_mut()
        .find(|(seen, _)| eq_ignore_case(seen, &key))
    {
        Some((_, slot)) => *slot = value,
        None => pairs.push((key, value)),
    }
}

fn jval_summary(val: &JVal) -> String {
    match val {
        JVal::Null | JVal::Undefined => String::new(),
        JVal::Bool(true) => "True".to_owned(),
        JVal::Bool(false) => "False".to_owned(),
        JVal::Num(n) => format_number(*n),
        JVal::Str(s) => s.clone(),
        JVal::Arr(_) => "[]".to_owned(),
        JVal::Obj(_) => "{}".to_owned(),
    }
}
