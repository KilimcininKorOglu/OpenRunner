//! A JSON tree that keeps every object member in order, duplicates included.
//!
//! Json.NET matches member names without regard to case
//! (`JObject.TryGetValue(..., OrdinalIgnoreCase)` in the converters of the
//! job message). A plain map would merge two spellings of one name, so the
//! job message reader works on this tree: it can find a member in any case
//! and refuse a name that appears twice.

use std::collections::HashSet;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Number;

/// A JSON value. Readers turn a number into `f64` with `Number::as_f64`, as
/// Json.NET reads integer and float tokens into the `Double` of a number
/// token (`TemplateTokenJsonConverter`).
#[derive(Debug, PartialEq)]
pub(crate) enum Node {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

impl Node {
    /// The JSON kind, for error messages that must not quote a value.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "a boolean",
            Self::Number(_) => "a number",
            Self::String(_) => "a string",
            Self::Array(_) => "an array",
            Self::Object(_) => "an object",
        }
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Node, E> {
        Ok(Node::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Node, E> {
        Ok(Node::Number(Number::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Node, E> {
        Ok(Node::Number(Number::from(value)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Node, E> {
        Number::from_f64(value)
            .map(Node::Number)
            .ok_or_else(|| E::custom("a number that is not finite"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Node, E> {
        Ok(Node::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Node, E> {
        Ok(Node::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Node::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut members = Vec::new();
        while let Some(member) = map.next_entry()? {
            members.push(member);
        }
        Ok(Node::Object(members))
    }
}

/// The members of one JSON object, taken out by name without regard to case.
pub(crate) struct Fields(Vec<(String, Node)>);

impl Fields {
    /// Refuses an object with a name that appears twice in any case; the
    /// error names the member.
    pub(crate) fn new(members: Vec<(String, Node)>) -> Result<Self, String> {
        unique(members, str::to_ascii_lowercase).map(Self)
    }

    /// Takes the member called `name` in any case.
    pub(crate) fn take(&mut self, name: &str) -> Option<Node> {
        let index = self
            .0
            .iter()
            .position(|(key, _)| key.eq_ignore_ascii_case(name))?;
        Some(self.0.swap_remove(index).1)
    }
}

/// Returns `members` when no two names have the same `key`; the error is the
/// first name that repeats one. Pass `str::to_ascii_lowercase` to compare
/// without case, `str::to_owned` to compare exactly.
pub(crate) fn unique<T>(
    members: Vec<(String, T)>,
    key: fn(&str) -> String,
) -> Result<Vec<(String, T)>, String> {
    let mut seen = HashSet::with_capacity(members.len());
    if let Some((name, _)) = members.iter().find(|(name, _)| !seen.insert(key(name))) {
        return Err(name.clone());
    }
    Ok(members)
}

#[cfg(test)]
#[path = "json_tree_tests.rs"]
mod tests;
