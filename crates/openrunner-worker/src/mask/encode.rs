//! The eleven value encoders of the masker. Lengths and indexes are UTF-16
//! units.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// The encoder names, in the order of `all`.
#[cfg(test)]
pub(crate) const NAMES: [&str; 11] = [
    "Base64StringEscape",
    "Base64StringEscapeShift1",
    "Base64StringEscapeShift2",
    "CommandLineArgumentEscape",
    "ExpressionStringEscape",
    "JsonStringEscape",
    "UriDataEscape",
    "XmlDataEscape",
    "TrimDoubleQuotes",
    "PowerShellPreAmpersandEscape",
    "PowerShellPostAmpersandEscape",
];

const AMPERSAND: [u16; 1] = [0x26];
const AMPERSAND_PLUS: [u16; 2] = [0x26, 0x2B];

/// Every encoding of a value; an empty one is skipped by the caller.
pub(crate) fn all(value: &str) -> Result<[String; 11], openrunner_icu::Error> {
    let units: Vec<u16> = value.encode_utf16().collect();
    Ok([
        STANDARD.encode(value),
        shifted(value, 1),
        shifted(value, 2),
        value.replace('"', "\\\""),
        // The expression string form: single quotes doubled.
        value.replace('\'', "''"),
        json(value),
        uri(value),
        xml(value),
        trim_double_quotes(value, units.len()),
        powershell_pre(value, &units)?,
        powershell_post(value, &units)?,
    ])
}

/// The base64 of the UTF-8 bytes without the first `shift` bytes, or of all
/// of them when there are no more than `shift`.
fn shifted(value: &str, shift: usize) -> String {
    let bytes = value.as_bytes();
    STANDARD.encode(
        bytes
            .get(shift..)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(bytes),
    )
}

/// The JSON string form without the quotes: the short escapes, `\u` with
/// four lowercase hex digits for control characters, U+0085, U+2028 and
/// U+2029, and every other character as it is.
pub(crate) fn json(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for c in value.chars() {
        if let Some(escaped) = json_short(c) {
            output.push_str(escaped);
        } else if c < ' ' || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}') {
            output.push_str("\\u");
            push_hex(&mut output, u32::from(c), 4, LOWER_HEX);
        } else {
            output.push(c);
        }
    }
    output
}

fn json_short(c: char) -> Option<&'static str> {
    Some(match c {
        '"' => "\\\"",
        '\\' => "\\\\",
        '\n' => "\\n",
        '\r' => "\\r",
        '\t' => "\\t",
        '\u{c}' => "\\f",
        '\u{8}' => "\\b",
        _ => return None,
    })
}

/// Every UTF-8 byte except the RFC 3986 unreserved characters as `%XX`.
fn uri(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            output.push('%');
            push_hex(&mut output, u32::from(byte), 2, UPPER_HEX);
        }
    }
    output
}

const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";
const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";

/// The last `digits` hex digits of `value`, most significant first.
fn push_hex(output: &mut String, value: u32, digits: u32, table: &[u8; 16]) {
    for shift in (0..digits).rev() {
        output.push(char::from(table[(value >> (shift * 4)) as usize & 0xF]));
    }
}

/// The five XML special characters as entities.
fn xml(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            '&' => output.push_str("&amp;"),
            _ => output.push(c),
        }
    }
    output
}

/// The value without its quotes when it is longer than
/// eight units and starts and ends with a double quote.
fn trim_double_quotes(value: &str, units: usize) -> String {
    match value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        Some(inner) if units > 8 => inner.to_owned(),
        _ => String::new(),
    }
}

/// The text before the `&+` or the last `&`, when it holds six units or
/// more. The presence checks are ordinal; the position searches are
/// culture-sensitive, and a miss counts as position -1.
fn powershell_pre(value: &str, units: &[u16]) -> Result<String, openrunner_icu::Error> {
    if !value.contains('&') {
        return Ok(String::new());
    }
    let end = if value.contains("&+") {
        openrunner_icu::index_of(units, &AMPERSAND_PLUS)?.map_or(1, |index| index + 2)
    } else {
        openrunner_icu::last_index_of(units, &AMPERSAND)?.map_or(0, |index| index + 1)
    };
    // Don't mask short secrets.
    Ok(if end >= 6 {
        prefix(value, end).to_owned()
    } else {
        String::new()
    })
}

/// The text after the `&+` or the last `&`, when it holds six units or
/// more; the unit after `&+` is skipped.
fn powershell_post(value: &str, units: &[u16]) -> Result<String, openrunner_icu::Error> {
    if !value.contains('&') {
        return Ok(String::new());
    }
    let start = if value.contains("&+") {
        let skip = openrunner_icu::index_of(units, &AMPERSAND_PLUS)?.map_or(2, |index| index + 3);
        skip.min(units.len())
    } else {
        openrunner_icu::last_index_of(units, &AMPERSAND)?.map_or(0, |index| index + 1)
    };
    Ok(if units.len() - start >= 6 {
        suffix(value, start).to_owned()
    } else {
        String::new()
    })
}

/// The first `units` UTF-16 units. A cut inside a surrogate pair keeps the
/// whole character.
fn prefix(value: &str, units: usize) -> &str {
    &value[..byte_offset(value, units, true)]
}

/// The text after the first `units` UTF-16 units. A cut inside a surrogate
/// pair keeps the whole character.
fn suffix(value: &str, units: usize) -> &str {
    &value[byte_offset(value, units, false)..]
}

/// The byte offset of the character boundary at `units` UTF-16 units; a
/// position inside a character goes past it when `after` is set.
fn byte_offset(value: &str, units: usize, after: bool) -> usize {
    let mut seen = 0;
    for (at, c) in value.char_indices() {
        if seen >= units {
            return at;
        }
        seen += c.len_utf16();
        if seen > units {
            return if after { at + c.len_utf8() } else { at };
        }
    }
    value.len()
}
