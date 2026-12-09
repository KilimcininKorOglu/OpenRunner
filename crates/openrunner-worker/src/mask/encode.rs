//! The eleven value encoders the runner adds to its masker
//! (`HostContext.cs:103-113`, `Sdk/DTLogging/Logging/ValueEncoders.cs`).
//! Lengths and indexes of the runner are UTF-16 units.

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
        // ExpressionUtility.StringEscape.
        value.replace('\'', "''"),
        json(value),
        uri(value),
        xml(value),
        trim_double_quotes(value, units.len()),
        powershell_pre(value, &units)?,
        powershell_post(value, &units)?,
    ])
}

/// `Base64StringEscapeShift`: the UTF-8 bytes without the first `shift`
/// bytes, or all of them when there are no more than `shift`.
fn shifted(value: &str, shift: usize) -> String {
    let bytes = value.as_bytes();
    STANDARD.encode(
        bytes
            .get(shift..)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(bytes),
    )
}

/// `JsonConvert.ToString` without the quotes (`JavaScriptUtils` of
/// Newtonsoft.Json 13.0.3 with `StringEscapeHandling.Default`).
pub(crate) fn json(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for c in value.chars() {
        if let Some(escaped) = json_short(c) {
            output.push_str(escaped);
        } else if c < ' ' || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}') {
            // StringUtils.ToCharAsUnicode writes lowercase hex digits.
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

/// `Uri.EscapeDataString`: every UTF-8 byte except the RFC 3986 unreserved
/// characters as `%XX`. The runner's split into 65519-unit segments only
/// works around a length limit and gives the same text.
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

/// `SecurityElement.Escape`.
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

/// `TrimDoubleQuotes`: the value without its quotes when it is longer than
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

/// `PowerShellPreAmpersandEscape`. `Contains` is ordinal; `IndexOf` and
/// `LastIndexOf` are culture-sensitive and return -1 on a miss, which the
/// runner adds to without a check.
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

/// `PowerShellPostAmpersandEscape`; the unit after `&+` is skipped.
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
/// whole character, where the runner keeps half of it.
fn prefix(value: &str, units: usize) -> &str {
    &value[..byte_offset(value, units, true)]
}

/// The text after the first `units` UTF-16 units. A cut inside a surrogate
/// pair keeps the whole character, where the runner keeps half of it.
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
