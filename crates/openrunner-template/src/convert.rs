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
