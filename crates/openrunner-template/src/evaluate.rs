//! Builds the value of a template by its definition. The reader charges all
//! work; this module only walks the definitions.

use std::collections::HashSet;

use openrunner_protocol::job_message::{Position, Token, TokenValue};

use crate::context::{Context, fold};
use crate::error::Failure;
use crate::node::literal_text;
use crate::reader::{Expand, Reader};
use crate::schema::{Body, Def, MappingBody, bodies, scalar_matches};

/// Every definition these templates are read against lists only contexts
/// and functions that are always available, so expressions always expand.
const EXPAND: bool = true;

/// The value of `token` read against `def`, with the recorded errors.
pub(crate) fn run<'a, H: Expand<'a>>(
    token: &'a Token,
    def: Def,
    ctx: Context<'_>,
    hook: H,
) -> (Option<Token>, Vec<String>) {
    let mut reader = Reader::new(ctx, hook);
    let placed = reader.start(token);
    let started = placed.is_ok();
    let result = placed
        .and_then(|()| evaluate(&mut reader, def))
        .and_then(|value| reader.read_end().map(|()| value));
    let mut ctx = reader.into_context();
    let value = match result {
        Ok(value) => Some(value),
        Err(failure) => {
            // A template that never started leaves no line in the trace;
            // a later failure has no place, so its line is empty.
            if started {
                ctx.note("");
            }
            ctx.add(failure.to_string());
            None
        }
    };
    (value, ctx.into_errors())
}

fn evaluate<'a, H: Expand<'a>>(reader: &mut Reader<'a, '_, H>, def: Def) -> Result<Token, Failure> {
    if let Some(mut scalar) = reader.allow_scalar(EXPAND)? {
        if is_literal(&scalar.value) {
            validate(&mut reader.ctx, &mut scalar, def)?;
        }
        return Ok(scalar);
    }
    if let Some(position) = reader.allow_sequence_start(EXPAND)? {
        return sequence(reader, def, position);
    }
    if let Some(position) = reader.allow_mapping_start(EXPAND)? {
        return mapping(reader, def, position);
    }
    Err(Failure::Shape)
}

fn sequence<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    def: Def,
    position: Position,
) -> Result<Token, Failure> {
    let item = bodies(def).into_iter().find_map(|body| match body {
        Body::Sequence { item } => Some(item),
        _ => None,
    });
    let mut items = Vec::new();
    if let Some(item) = item {
        while !reader.allow_sequence_end(EXPAND)? {
            items.push(evaluate(reader, item)?);
        }
    } else {
        reader.ctx.error(&position, "A sequence was not expected")?;
        while !reader.allow_sequence_end(false)? {
            reader.skip_sequence_item()?;
        }
    }
    Ok(Token {
        value: TokenValue::Sequence(items),
        position,
    })
}

fn mapping<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    def: Def,
    position: Position,
) -> Result<Token, Failure> {
    let mappings: Vec<MappingBody> = bodies(def)
        .into_iter()
        .filter_map(|body| match body {
            Body::Mapping(mapping) => Some(mapping),
            _ => None,
        })
        .collect();
    let mut pairs = Vec::new();
    match (mappings.first(), mappings.len()) {
        (None, _) => {
            reader.ctx.error(&position, "A mapping was not expected")?;
            while !reader.allow_mapping_end(false)? {
                reader.skip_mapping_key()?;
                reader.skip_mapping_value()?;
            }
        }
        (
            Some(&MappingBody {
                properties: &[],
                loose: Some((key, value)),
            }),
            1,
        ) => {
            loose_pairs(reader, key, value, &mut pairs)?;
        }
        (Some(body), _) => known_pairs(reader, body, &mut pairs)?,
    }
    Ok(Token {
        value: TokenValue::Mapping(pairs),
        position,
    })
}

/// The pairs of a mapping whose keys are all read against `key_def`.
fn loose_pairs<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    key_def: Def,
    value_def: Def,
    pairs: &mut Vec<(Token, Token)>,
) -> Result<(), Failure> {
    let mut keys = HashSet::new();
    while let Some(key) = reader.allow_scalar(EXPAND)? {
        match key.value {
            TokenValue::Expression(_) => {
                let value = evaluate(reader, value_def)?;
                pairs.push((key, value));
                continue;
            }
            TokenValue::Insert => {
                let value = evaluate(reader, Def::Any)?;
                pairs.push((key, value));
                continue;
            }
            _ => {}
        }
        let mut key = as_string(key);
        if !first_key(reader, &mut keys, &key)? {
            continue;
        }
        validate(&mut reader.ctx, &mut key, key_def)?;
        let value = evaluate(reader, value_def)?;
        pairs.push((key, value));
    }
    reader.read_mapping_end()
}

/// The pairs of a mapping with known keys and no other key.
fn known_pairs<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    body: &MappingBody,
    pairs: &mut Vec<(Token, Token)>,
) -> Result<(), Failure> {
    let mut keys = HashSet::new();
    while let Some(key) = reader.allow_scalar(EXPAND)? {
        if matches!(key.value, TokenValue::Expression(_) | TokenValue::Insert) {
            let value = evaluate(reader, Def::Any)?;
            pairs.push((key, value));
            continue;
        }
        let key = as_string(key);
        if first_key(reader, &mut keys, &key)? {
            known_value(reader, body, key, pairs)?;
        }
    }
    reader.read_mapping_end()
}

/// The value of a known key; another key is recorded and its value skipped.
fn known_value<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    body: &MappingBody,
    key: Token,
    pairs: &mut Vec<(Token, Token)>,
) -> Result<(), Failure> {
    let text = literal_text(&key.value);
    if let Some(value_def) = body.property(&text) {
        let value = evaluate(reader, value_def)?;
        pairs.push((key, value));
        return Ok(());
    }
    reader
        .ctx
        .error(&key.position, &format!("Unexpected value '{text}'"))?;
    reader.skip_mapping_value()
}

/// Whether `key` is new in the mapping, compared without case; a repeated
/// key is recorded and its value skipped.
fn first_key<'a, H: Expand<'a>>(
    reader: &mut Reader<'a, '_, H>,
    keys: &mut HashSet<String>,
    key: &Token,
) -> Result<bool, Failure> {
    let text = literal_text(&key.value);
    if keys.insert(fold(&text)) {
        return Ok(true);
    }
    reader
        .ctx
        .error(&key.position, &format!("'{text}' is already defined"))?;
    reader.skip_mapping_value()?;
    Ok(false)
}

fn is_literal(value: &TokenValue) -> bool {
    matches!(
        value,
        TokenValue::Null | TokenValue::Boolean(_) | TokenValue::Number(_) | TokenValue::String(_)
    )
}

/// A literal as a string token at the same position.
fn as_string(token: Token) -> Token {
    match token.value {
        TokenValue::String(_) => token,
        ref value => Token {
            value: TokenValue::String(literal_text(value)),
            position: token.position,
        },
    }
}

/// Checks a literal against `def`; a literal only a string definition
/// accepts becomes a string. An unaccepted literal is recorded.
fn validate(ctx: &mut Context<'_>, literal: &mut Token, def: Def) -> Result<(), Failure> {
    let allowed = bodies(def);
    if allowed
        .iter()
        .any(|&body| scalar_matches(body, &literal.value))
    {
        return Ok(());
    }
    if !matches!(literal.value, TokenValue::String(_)) {
        let text = TokenValue::String(literal_text(&literal.value));
        let as_text = allowed
            .iter()
            .any(|&body| matches!(body, Body::String { .. }) && scalar_matches(body, &text));
        if as_text {
            literal.value = text;
            return Ok(());
        }
    }
    let text = literal_text(&literal.value);
    ctx.error(&literal.position, &format!("Unexpected value '{text}'"))
}
