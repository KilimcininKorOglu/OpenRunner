//! Reads an evaluated template as the value a caller uses.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use openrunner_protocol::job_message::{Token, TokenValue};

use crate::context::fold;

/// The names a mapping of string pairs is described by in errors.
pub(crate) struct Names {
    pub mapping: &'static str,
    pub key: &'static str,
    pub value: &'static str,
}

pub(crate) const ENVIRONMENT: Names = Names {
    mapping: "environment",
    key: "environment key",
    value: "environment value",
};

pub(crate) const INPUTS: Names = Names {
    mapping: "inputs",
    key: "inputs key",
    value: "inputs value",
};

pub(crate) const DEFAULTS_RUN: Names = Names {
    mapping: "defaults run",
    key: "defaults run key",
    value: "defaults run value",
};

pub(crate) const JOB_OUTPUTS: Names = Names {
    mapping: "outputs",
    key: "output key",
    value: "output value",
};

/// The type name a token is described by in errors.
fn type_name(value: &TokenValue) -> &'static str {
    match value {
        TokenValue::Null => "NullToken",
        TokenValue::Boolean(_) => "BooleanToken",
        TokenValue::Number(_) => "NumberToken",
        TokenValue::String(_) => "StringToken",
        TokenValue::Expression(_) => "BasicExpressionToken",
        TokenValue::Insert => "InsertExpressionToken",
        TokenValue::Sequence(_) => "SequenceToken",
        TokenValue::Mapping(_) => "MappingToken",
    }
}

fn unexpected(token: &Token, reading: &str, expected: &str) -> String {
    format!(
        "Unexpected type '{}' encountered while reading '{reading}'. The type '{expected}' was expected.",
        type_name(&token.value)
    )
}

pub(crate) fn string(token: &Token, reading: &str) -> Result<String, String> {
    match &token.value {
        TokenValue::String(text) => Ok(text.clone()),
        _ => Err(unexpected(token, reading, "StringToken")),
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "finite value range-checked against i32 bounds"
)]
pub(crate) fn step_timeout(token: &Token) -> Result<i32, String> {
    let TokenValue::Number(value) = token.value else {
        return Err(unexpected(token, "step timeout-minutes", "NumberToken"));
    };
    if !value.is_finite() || value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(format!(
            "Unexpected out-of-range number '{value}' while reading 'step timeout-minutes'."
        ));
    }
    Ok(value.trunc() as i32)
}

pub(crate) fn boolean(token: &Token, reading: &str) -> Result<bool, String> {
    match token.value {
        TokenValue::Boolean(value) => Ok(value),
        _ => Err(unexpected(token, reading, "BooleanToken")),
    }
}

/// The string pairs of a mapping in their order. A key given again replaces
/// the value of the first and keeps its place; keys compare exactly or
/// without case.
pub(crate) fn string_pairs(
    token: &Token,
    names: &Names,
    ignore_case: bool,
) -> Result<Vec<(String, String)>, String> {
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err(unexpected(token, names.mapping, "MappingToken"));
    };
    let mut result: Vec<(String, String)> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for (key, value) in pairs {
        let key = string(key, names.key)?;
        let value = string(value, names.value)?;
        let lookup = if ignore_case { fold(&key) } else { key.clone() };
        match places.entry(lookup) {
            Entry::Occupied(place) => result[*place.get()].1 = value,
            Entry::Vacant(place) => {
                place.insert(result.len());
                result.push((key, value));
            }
        }
    }
    Ok(result)
}

/// Whether a condition holds: null, false, zero, not-a-number and the empty
/// string do not; a sequence or mapping does. An expression left in the
/// value is an error.
pub(crate) fn condition(token: &Token) -> Result<bool, String> {
    let mut pending = vec![token];
    while let Some(next) = pending.pop() {
        match &next.value {
            TokenValue::Expression(_) | TokenValue::Insert => {
                return Err(format!(
                    "Unexpected type '{}' encountered while reading 'if'.",
                    type_name(&next.value)
                ));
            }
            TokenValue::Sequence(items) => pending.extend(items.iter().rev()),
            TokenValue::Mapping(pairs) => {
                pending.extend(pairs.iter().rev().flat_map(|(key, value)| [value, key]));
            }
            _ => {}
        }
    }
    Ok(match &token.value {
        TokenValue::Null => false,
        TokenValue::Boolean(value) => *value,
        TokenValue::Number(value) => !(*value == 0.0 || value.is_nan()),
        TokenValue::String(text) => !text.is_empty(),
        _ => true,
    })
}

pub(crate) fn string_sequence(token: &Token, reading: &str) -> Result<Vec<String>, String> {
    let TokenValue::Sequence(items) = &token.value else {
        return Err(unexpected(token, reading, "SequenceToken"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(string(item, reading)?);
    }
    Ok(out)
}

pub(crate) fn composite_outputs(token: &Token) -> Result<Vec<(String, String)>, String> {
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err(unexpected(token, "composite outputs", "MappingToken"));
    };
    let mut out = Vec::with_capacity(pairs.len());
    for (name_tok, def_tok) in pairs {
        let name = string(name_tok, "output name")?;
        let TokenValue::Mapping(fields) = &def_tok.value else {
            return Err(unexpected(def_tok, "output definition", "MappingToken"));
        };
        if let Some((_, val_tok)) = fields.iter().rev().find(
            |(k, _)| matches!(&k.value, TokenValue::String(s) if s.eq_ignore_ascii_case("value")),
        ) {
            out.push((name, string(val_tok, "output value")?));
        }
    }
    Ok(out)
}
