//! .NET-compatible composite string formatting for string arguments.

/// Maximum value accepted for an argument index or alignment width.
const MAX_DIGITS_VALUE: usize = 1_000_000;

/// Why a composite format string could not be formatted.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    #[error(
        "Input string was not in a correct format. Failure to parse near offset {offset}. {reason}"
    )]
    Invalid { offset: usize, reason: &'static str },
    #[error(
        "Index (zero based) must be greater than or equal to zero and less than the size of the argument list."
    )]
    IndexOutOfRange,
}

/// Formats `format` with string `args` using composite formatting rules:
/// `{{` and `}}` escape braces, `{index[,alignment][:specifier]}` selects
/// an argument and pads it to `alignment` UTF-16 code units.
///
/// # Errors
///
/// [`FormatError::Invalid`] when `format` has malformed braces or items, and
/// [`FormatError::IndexOutOfRange`] when an item names a missing argument.
pub fn composite(format: &str, args: &[&str]) -> Result<String, FormatError> {
    let mut out = String::with_capacity(format.len());
    let mut scanner = Scanner::new(format);
    while let Some(offset) = scanner.rest.find(['{', '}']) {
        let plain = &scanner.rest[..offset];
        out.push_str(plain);
        scanner.skip_plain(plain);
        scan_brace(&mut scanner, args, &mut out)?;
    }
    out.push_str(scanner.rest);
    Ok(out)
}

struct Scanner<'a> {
    rest: &'a str,
    utf16_offset: usize,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            rest: text,
            utf16_offset: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.rest.chars().next()?;
        self.rest = &self.rest[ch.len_utf8()..];
        self.utf16_offset += ch.len_utf16();
        Some(ch)
    }

    fn skip_plain(&mut self, plain: &str) {
        self.rest = &self.rest[plain.len()..];
        self.utf16_offset += plain.encode_utf16().count();
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(' ') {
            self.advance();
        }
    }

    fn invalid(&self, reason: &'static str) -> FormatError {
        FormatError::Invalid {
            offset: self.utf16_offset,
            reason,
        }
    }
}

fn scan_brace(
    scanner: &mut Scanner<'_>,
    args: &[&str],
    out: &mut String,
) -> Result<(), FormatError> {
    let brace = scanner.advance();
    if brace == Some('}') {
        return match scanner.peek() {
            Some('}') => {
                scanner.advance();
                out.push('}');
                Ok(())
            }
            None => Err(scanner.invalid("Format item ends prematurely.")),
            Some(_) => {
                Err(scanner
                    .invalid("Unexpected closing brace without a corresponding opening brace."))
            }
        };
    }
    if scanner.peek() == Some('{') {
        scanner.advance();
        out.push('{');
        return Ok(());
    }
    parse_item(scanner, args, out)
}

fn parse_item(
    scanner: &mut Scanner<'_>,
    args: &[&str],
    out: &mut String,
) -> Result<(), FormatError> {
    let index = read_digits(scanner)?;
    scanner.skip_spaces();
    let (width, negative) = if scanner.peek() == Some(',') {
        parse_alignment(scanner)?
    } else {
        (0, false)
    };
    if scanner.peek() == Some(':') {
        skip_specifier(scanner)?;
    }
    if scanner.peek() != Some('}') {
        return Err(scanner.invalid("Format item ends prematurely."));
    }
    scanner.advance();
    let Some(&value) = args.get(index) else {
        return Err(FormatError::IndexOutOfRange);
    };
    append_aligned(out, value, width, negative);
    Ok(())
}

fn read_digits(scanner: &mut Scanner<'_>) -> Result<usize, FormatError> {
    match scanner.peek() {
        None => return Err(scanner.invalid("Format item ends prematurely.")),
        Some(ch) if !ch.is_ascii_digit() => return Err(scanner.invalid("Expected an ASCII digit.")),
        _ => {}
    }
    let mut value = 0usize;
    while let Some(ch) = scanner.peek() {
        if !ch.is_ascii_digit() || value >= MAX_DIGITS_VALUE {
            break;
        }
        value = value * 10 + (ch as usize - '0' as usize);
        scanner.advance();
    }
    Ok(value)
}

fn parse_alignment(scanner: &mut Scanner<'_>) -> Result<(usize, bool), FormatError> {
    scanner.advance();
    scanner.skip_spaces();
    let negative = if scanner.peek() == Some('-') {
        scanner.advance();
        true
    } else {
        false
    };
    let width = read_digits(scanner)?;
    scanner.skip_spaces();
    Ok((width, negative))
}

fn skip_specifier(scanner: &mut Scanner<'_>) -> Result<(), FormatError> {
    scanner.advance();
    while let Some(ch) = scanner.peek() {
        match ch {
            '}' => return Ok(()),
            '{' => return Err(scanner.invalid("Format item ends prematurely.")),
            _ => {
                scanner.advance();
            }
        }
    }
    Err(scanner.invalid("Format item ends prematurely."))
}

fn append_aligned(out: &mut String, value: &str, width: usize, negative: bool) {
    let len = value.encode_utf16().count();
    let pad = width.saturating_sub(len);
    if negative {
        out.push_str(value);
        push_spaces(out, pad);
    } else {
        push_spaces(out, pad);
        out.push_str(value);
    }
}

fn push_spaces(out: &mut String, count: usize) {
    out.reserve(count);
    for _ in 0..count {
        out.push(' ');
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::Value;

    use super::*;

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/format")
            .join(name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            panic!("read format fixture {}", path.display());
        };
        text
    }

    #[test]
    fn every_recorded_case_matches_the_net_formatter() {
        let cases = fixture("cases.jsonl");
        let results = fixture("results.jsonl");
        let cases: Vec<&str> = cases.lines().filter(|line| !line.is_empty()).collect();
        let results: Vec<&str> = results.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(cases.len(), results.len());
        for (case_line, result_line) in cases.iter().zip(&results) {
            let Ok(spec) = serde_json::from_str::<Value>(case_line) else {
                panic!("parse case {case_line}");
            };
            let Ok(recorded) = serde_json::from_str::<Value>(result_line) else {
                panic!("parse result {result_line}");
            };
            let name = spec["name"].as_str().unwrap_or_default();
            assert_eq!(recorded["name"].as_str(), Some(name));
            let Some(format) = spec["format"].as_str() else {
                panic!("missing format in {name}");
            };
            let Some(arg_values) = spec["args"].as_array() else {
                panic!("missing args in {name}");
            };
            let args: Vec<&str> = arg_values.iter().filter_map(Value::as_str).collect();
            assert_eq!(args.len(), arg_values.len(), "{name}");
            let actual = composite(format, &args);
            if let Some(expected) = recorded["output"].as_str() {
                assert_eq!(actual.as_deref(), Ok(expected), "case {name}");
            } else if let Some(error) = recorded["error"].as_str() {
                let Some((_, message)) = error.split_once(": ") else {
                    panic!("expected exception message in {error}");
                };
                assert_eq!(
                    actual.as_ref().err().map(ToString::to_string).as_deref(),
                    Some(message),
                    "case {name}"
                );
            } else {
                panic!("unknown result shape for {name}");
            }
        }
    }
}
