//! Reads YAML documents into raw template tokens with depth, event and byte limits.

use std::fmt::{self, Display, Formatter};

use openrunner_protocol::job_message::{Position, Token, TokenValue};
use saphyr_parser::{Event, Parser, ScalarStyle, Span, StrInput, Tag};

const MAX_DEPTH: usize = 100;
const MAX_EVENTS: usize = 1_000_000;
const MAX_BYTES: usize = 10 * 1024 * 1024;
const MIN_OBJECT_SIZE: usize = 24;

/// Errors produced while reading or validating an `action.yml` / `action.yaml` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Invalid(String),
}

impl Display for ManifestError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ManifestError {}

struct YamlStream<'a> {
    parser: Parser<'a, StrInput<'a>>,
    file_id: Option<i32>,
    events: usize,
    bytes: usize,
    depth: usize,
}

impl<'a> YamlStream<'a> {
    fn new(input: &'a str, file_id: Option<i32>) -> Self {
        Self {
            parser: Parser::new(StrInput::new(input)),
            file_id,
            events: 0,
            bytes: 0,
            depth: 0,
        }
    }

    fn next_event(&mut self) -> Result<(Event<'a>, Span), ManifestError> {
        let Some(item) = self.parser.next() else {
            return Err(ManifestError::Invalid(
                "unexpected end of YAML stream".to_owned(),
            ));
        };
        let (event, span) =
            item.map_err(|err| ManifestError::Invalid(format!("invalid YAML: {err}")))?;
        self.events += 1;
        if self.events > MAX_EVENTS {
            return Err(ManifestError::Invalid(
                "YAML exceeds maximum event limit".to_owned(),
            ));
        }
        Ok((event, span))
    }

    fn add_bytes(&mut self, bytes: usize) -> Result<(), ManifestError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_BYTES {
            return Err(ManifestError::Invalid(
                "YAML exceeds maximum size limit".to_owned(),
            ));
        }
        Ok(())
    }

    fn push_depth(&mut self) -> Result<(), ManifestError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ManifestError::Invalid(
                "YAML exceeds maximum nesting depth".to_owned(),
            ));
        }
        Ok(())
    }

    fn pop_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn pos(&self, span: Span) -> Position {
        Position {
            file: self.file_id,
            line: i32::try_from(span.start.line()).ok(),
            col: i32::try_from(span.start.col().saturating_add(1)).ok(),
        }
    }
}

fn check_no_anchor(anchor_id: usize) -> Result<(), ManifestError> {
    if anchor_id != 0 {
        return Err(ManifestError::Invalid(
            "YAML anchors and aliases are not supported".to_owned(),
        ));
    }
    Ok(())
}

fn read_value(stream: &mut YamlStream<'_>) -> Result<Option<Token>, ManifestError> {
    let (event, span) = stream.next_event()?;
    match event {
        Event::SequenceEnd | Event::MappingEnd | Event::DocumentEnd | Event::StreamEnd => Ok(None),
        Event::Alias(_) => Err(ManifestError::Invalid(
            "YAML anchors and aliases are not supported".to_owned(),
        )),
        Event::Scalar(text, style, anchor_id, tag) => {
            check_no_anchor(anchor_id)?;
            stream.add_bytes(MIN_OBJECT_SIZE.saturating_add(text.len() * 2))?;
            let value = parse_scalar_value(&text, style, tag.as_deref());
            Ok(Some(Token {
                value,
                position: stream.pos(span),
            }))
        }
        Event::SequenceStart(anchor_id, _) => {
            check_no_anchor(anchor_id)?;
            read_sequence(stream, span).map(Some)
        }
        Event::MappingStart(anchor_id, _) => {
            check_no_anchor(anchor_id)?;
            read_mapping(stream, span).map(Some)
        }
        _ => Err(ManifestError::Invalid(
            "unexpected YAML event in document".to_owned(),
        )),
    }
}

fn read_sequence(stream: &mut YamlStream<'_>, span: Span) -> Result<Token, ManifestError> {
    stream.push_depth()?;
    stream.add_bytes(MIN_OBJECT_SIZE)?;
    let mut items = Vec::new();
    while let Some(item) = read_value(stream)? {
        items.push(item);
    }
    stream.pop_depth();
    Ok(Token {
        value: TokenValue::Sequence(items),
        position: stream.pos(span),
    })
}

fn read_mapping(stream: &mut YamlStream<'_>, span: Span) -> Result<Token, ManifestError> {
    stream.push_depth()?;
    stream.add_bytes(MIN_OBJECT_SIZE)?;
    let mut pairs = Vec::new();
    while let Some(key) = read_value(stream)? {
        if matches!(key.value, TokenValue::Sequence(_) | TokenValue::Mapping(_)) {
            return Err(ManifestError::Invalid(
                "YAML mapping keys must be scalar values".to_owned(),
            ));
        }
        let Some(value) = read_value(stream)? else {
            return Err(ManifestError::Invalid(
                "YAML mapping key is missing its value".to_owned(),
            ));
        };
        pairs.push((key, value));
    }
    stream.pop_depth();
    Ok(Token {
        value: TokenValue::Mapping(pairs),
        position: stream.pos(span),
    })
}

fn parse_scalar_value(text: &str, style: ScalarStyle, tag: Option<&Tag>) -> TokenValue {
    let forced_str = tag.is_some_and(|t| t.suffix == "str");
    if forced_str || style != ScalarStyle::Plain {
        return TokenValue::String(text.to_owned());
    }
    if text.is_empty() || matches!(text, "null" | "Null" | "NULL" | "~") {
        return TokenValue::Null;
    }
    if matches!(text, "true" | "True" | "TRUE") {
        return TokenValue::Boolean(true);
    }
    if matches!(text, "false" | "False" | "FALSE") {
        return TokenValue::Boolean(false);
    }
    if let Some(number) = parse_yaml_number(text) {
        return TokenValue::Number(number);
    }
    TokenValue::String(text.to_owned())
}

fn parse_radix_f64(digits: &str, radix: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let mut acc = 0.0_f64;
    for ch in digits.chars() {
        let d = ch.to_digit(radix)?;
        acc = acc * f64::from(radix) + f64::from(d);
    }
    acc.is_finite().then_some(acc)
}

fn parse_yaml_number(text: &str) -> Option<f64> {
    if let Some(hex) = text.strip_prefix("0x") {
        return parse_radix_f64(hex, 16);
    }
    if let Some(oct) = text.strip_prefix("0o") {
        return parse_radix_f64(oct, 8);
    }
    let first = text.as_bytes().first().copied()?;
    if !matches!(first, b'0'..=b'9' | b'+' | b'-' | b'.') {
        return None;
    }
    let num: f64 = text.parse().ok()?;
    num.is_finite().then_some(num)
}

/// Parses raw YAML text into a template [`Token`] without expanding expressions.
///
/// # Errors
///
/// Fails on invalid YAML, multiple documents, anchors/aliases, complex keys, or size limits.
pub(crate) fn parse_yaml(input: &str, file_id: Option<i32>) -> Result<Token, ManifestError> {
    if input.len() > MAX_BYTES {
        return Err(ManifestError::Invalid(
            "YAML exceeds maximum size limit".to_owned(),
        ));
    }
    let mut stream = YamlStream::new(input, file_id);
    expect_stream_start(&mut stream)?;
    let (ev, _) = stream.next_event()?;
    if matches!(ev, Event::StreamEnd) {
        return Ok(Token::new(TokenValue::Null));
    }
    if !matches!(ev, Event::DocumentStart(_)) {
        return Err(ManifestError::Invalid(
            "expected YAML document start".to_owned(),
        ));
    }
    let root = read_document_body(&mut stream)?;
    if !matches!(stream.next_event()?, (Event::StreamEnd, _)) {
        return Err(ManifestError::Invalid(
            "multiple YAML documents are not supported".to_owned(),
        ));
    }
    Ok(root)
}

fn expect_stream_start(stream: &mut YamlStream<'_>) -> Result<(), ManifestError> {
    if !matches!(stream.next_event()?, (Event::StreamStart, _)) {
        return Err(ManifestError::Invalid(
            "missing YAML stream start".to_owned(),
        ));
    }
    Ok(())
}

fn read_document_body(stream: &mut YamlStream<'_>) -> Result<Token, ManifestError> {
    let Some(tok) = read_value(stream)? else {
        return Ok(Token::new(TokenValue::Null));
    };
    if !matches!(stream.next_event()?, (Event::DocumentEnd, _)) {
        return Err(ManifestError::Invalid(
            "expected YAML document end".to_owned(),
        ));
    }
    Ok(tok)
}
