//! The text of the event payload file of a step, made from the `event` value
//! of the `github` context.

use std::collections::HashSet;

use openrunner_protocol::job_message::ContextData;

use crate::mask::encode::json;

/// The integer that a number equal to 2^63 becomes on the processor this
/// build targets: a float-to-integer conversion out of range gives the least
/// integer on x86-64 and the greatest one on other processors.
pub const TWO_63_INTEGER: i64 = if cfg!(target_arch = "x86_64") {
    i64::MIN
} else {
    i64::MAX
};

/// 2^63, the first number above the 64-bit integer range.
const TWO_63: f64 = 9_223_372_036_854_775_808.0;

/// Why the event payload file cannot be written.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// The `event` value is null.
    #[error("Object reference not set to an instance of an object.")]
    Null,
    /// An object holds the same key twice, compared exactly.
    #[error(
        "Can not add property {0} to Newtonsoft.Json.Linq.JObject. Property with the same name already exists on object."
    )]
    RepeatedKey(String),
}

/// The text of the event payload file for `event`: a text value as it is,
/// any other value as JSON indented by two spaces with `\n` line breaks.
/// `two_63` is the integer written for a number equal to 2^63.
///
/// # Errors
///
/// [`EventError::Null`] when `event` is null, and
/// [`EventError::RepeatedKey`] when an object holds the same key twice.
pub fn payload(event: Option<&ContextData>, two_63: i64) -> Result<String, EventError> {
    match event {
        None => Err(EventError::Null),
        Some(ContextData::String(text)) => Ok(text.clone()),
        Some(value) => {
            let mut text = String::new();
            write(&mut text, Some(value), 0, two_63)?;
            Ok(text)
        }
    }
}

fn write(
    out: &mut String,
    value: Option<&ContextData>,
    depth: usize,
    two_63: i64,
) -> Result<(), EventError> {
    match value {
        None => out.push_str("null"),
        Some(ContextData::String(text)) => quoted(out, text),
        Some(ContextData::Boolean(value)) => out.push_str(if *value { "true" } else { "false" }),
        Some(ContextData::Number(value)) => out.push_str(&number(*value, two_63)),
        Some(ContextData::Array(items)) => array(out, items, depth, two_63)?,
        Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
            object(out, pairs, depth, two_63)?;
        }
    }
    Ok(())
}

fn quoted(out: &mut String, text: &str) {
    out.push('"');
    out.push_str(&json(text));
    out.push('"');
}

/// A line break and the indent of `depth`.
fn newline(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn array(
    out: &mut String,
    items: &[Option<ContextData>],
    depth: usize,
    two_63: i64,
) -> Result<(), EventError> {
    if items.is_empty() {
        out.push_str("[]");
        return Ok(());
    }
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        newline(out, depth + 1);
        write(out, item.as_ref(), depth + 1, two_63)?;
    }
    newline(out, depth);
    out.push(']');
    Ok(())
}

/// The members in their order. A value is written before its key is
/// checked, so a repeated key inside a value is found before a repeated key
/// of the object that holds it.
fn object(
    out: &mut String,
    pairs: &[(String, Option<ContextData>)],
    depth: usize,
    two_63: i64,
) -> Result<(), EventError> {
    if pairs.is_empty() {
        out.push_str("{}");
        return Ok(());
    }
    let mut keys = HashSet::with_capacity(pairs.len());
    out.push('{');
    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        newline(out, depth + 1);
        quoted(out, key);
        out.push_str(": ");
        write(out, value.as_ref(), depth + 1, two_63)?;
        if !keys.insert(key.as_str()) {
            return Err(EventError::RepeatedKey(key.clone()));
        }
    }
    newline(out, depth);
    out.push('}');
    Ok(())
}

/// The text of a finite number: a whole number from -2^63 to 2^63 as
/// integer text, any other number as its shortest round-trip digits.
fn number(value: f64, two_63: i64) -> String {
    if value.trunc().to_bits() == value.to_bits() && (-TWO_63..=TWO_63).contains(&value) {
        integer(value, two_63)
    } else if value.abs() < 1e-4 || value.abs() >= 1e17 {
        exponent_form(value)
    } else {
        format!("{value}")
    }
}

/// The integer text of a whole number from -2^63 to 2^63; negative zero is
/// `0`.
fn integer(value: f64, two_63: i64) -> String {
    if value == TWO_63 {
        two_63.to_string()
    } else if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value:.0}")
    }
}

/// `d.dddE+XX`: the shortest round-trip digits, then `E`, the sign of the
/// exponent and its digits, at least two.
fn exponent_form(value: f64) -> String {
    let text = format!("{value:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text.as_str(), "0"));
    let (sign, digits) = exponent
        .strip_prefix('-')
        .map_or(("+", exponent), |digits| ("-", digits));
    format!("{mantissa}E{sign}{digits:0>2}")
}

#[cfg(test)]
#[path = "event_tests.rs"]
mod tests;
