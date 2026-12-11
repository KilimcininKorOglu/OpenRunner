//! The values the reader walks: tokens of the template and values built
//! while it is read.

use std::rc::Rc;

use openrunner_expr::Value;
use openrunner_protocol::job_message::{Position, Token, TokenValue};

use crate::memory::{MIN_OBJECT_SIZE, text_bytes};

/// A value built while the template is read; it holds no expression.
pub(crate) struct Made {
    pub value: MadeValue,
    pub position: Position,
}

pub(crate) enum MadeValue {
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    Sequence(Vec<Rc<Made>>),
    Mapping(Vec<(Rc<Made>, Rc<Made>)>),
}

/// A token of the template or a built value.
#[derive(Clone)]
pub(crate) enum Node<'a> {
    Given(&'a Token),
    Made(Rc<Made>),
}

/// What a node is.
#[derive(Clone, Copy)]
pub(crate) enum Kind<'n> {
    Null,
    Boolean(bool),
    Number(f64),
    String(&'n str),
    Expression(&'n str),
    Insert,
    /// A sequence with its item count.
    Sequence(usize),
    /// A mapping with its pair count.
    Mapping(usize),
}

impl<'a> Node<'a> {
    /// A built text at `position`.
    pub(crate) fn text(text: String, position: Position) -> Self {
        Node::Made(Rc::new(Made {
            value: MadeValue::String(text),
            position,
        }))
    }

    pub(crate) fn kind(&self) -> Kind<'_> {
        match self {
            Node::Given(token) => given_kind(&token.value),
            Node::Made(made) => made_kind(&made.value),
        }
    }

    pub(crate) fn position(&self) -> Position {
        match self {
            Node::Given(token) => token.position,
            Node::Made(made) => made.position,
        }
    }

    /// Item `index` of a sequence.
    pub(crate) fn item(&self, index: usize) -> Option<Node<'a>> {
        match self {
            Node::Given(token) => match &token.value {
                TokenValue::Sequence(items) => items.get(index).map(Node::Given),
                _ => None,
            },
            Node::Made(made) => match &made.value {
                MadeValue::Sequence(items) => items.get(index).cloned().map(Node::Made),
                _ => None,
            },
        }
    }

    /// The key (`value` false) or the value (`value` true) of pair `index`.
    pub(crate) fn pair_part(&self, index: usize, value: bool) -> Option<Node<'a>> {
        match self {
            Node::Given(token) => match &token.value {
                TokenValue::Mapping(pairs) => pairs
                    .get(index)
                    .map(|(k, v)| Node::Given(if value { v } else { k })),
                _ => None,
            },
            Node::Made(made) => match &made.value {
                MadeValue::Mapping(pairs) => pairs
                    .get(index)
                    .map(|(k, v)| Node::Made(Rc::clone(if value { v } else { k }))),
                _ => None,
            },
        }
    }

    /// The size charged for the node alone, without its items.
    pub(crate) fn bytes(&self) -> i64 {
        match self.kind() {
            Kind::String(text) | Kind::Expression(text) => {
                MIN_OBJECT_SIZE.saturating_add(text_bytes(text))
            }
            _ => MIN_OBJECT_SIZE,
        }
    }

    /// Null, a boolean, a number, a string, an expression or a directive.
    pub(crate) fn is_scalar(&self) -> bool {
        !matches!(self.kind(), Kind::Sequence(_) | Kind::Mapping(_))
    }

    /// A scalar node as a token; a sequence or mapping gives an empty one.
    pub(crate) fn to_token(&self) -> Token {
        let value = match self.kind() {
            Kind::Null => TokenValue::Null,
            Kind::Boolean(value) => TokenValue::Boolean(value),
            Kind::Number(value) => TokenValue::Number(value),
            Kind::String(text) => TokenValue::String(text.to_owned()),
            Kind::Expression(text) => TokenValue::Expression(text.to_owned()),
            Kind::Insert => TokenValue::Insert,
            Kind::Sequence(_) => TokenValue::Sequence(Vec::new()),
            Kind::Mapping(_) => TokenValue::Mapping(Vec::new()),
        };
        Token {
            value,
            position: self.position(),
        }
    }
}

fn given_kind(value: &TokenValue) -> Kind<'_> {
    match value {
        TokenValue::Null => Kind::Null,
        TokenValue::Boolean(value) => Kind::Boolean(*value),
        TokenValue::Number(value) => Kind::Number(*value),
        TokenValue::String(text) => Kind::String(text),
        TokenValue::Expression(text) => Kind::Expression(text),
        TokenValue::Insert => Kind::Insert,
        TokenValue::Sequence(items) => Kind::Sequence(items.len()),
        TokenValue::Mapping(pairs) => Kind::Mapping(pairs.len()),
    }
}

fn made_kind(value: &MadeValue) -> Kind<'_> {
    match value {
        MadeValue::Null => Kind::Null,
        MadeValue::Boolean(value) => Kind::Boolean(*value),
        MadeValue::Number(value) => Kind::Number(*value),
        MadeValue::String(text) => Kind::String(text),
        MadeValue::Sequence(items) => Kind::Sequence(items.len()),
        MadeValue::Mapping(pairs) => Kind::Mapping(pairs.len()),
    }
}

/// The text of a literal token: empty for null, `true` or `false`, a number
/// with 15 significant digits, or the string itself. Other tokens give their
/// directive text.
pub(crate) fn literal_text(value: &TokenValue) -> String {
    match value {
        TokenValue::Boolean(true) => "true".to_owned(),
        TokenValue::Boolean(false) => "false".to_owned(),
        TokenValue::Number(number) => Value::<()>::Number(*number).to_text().into_owned(),
        TokenValue::String(text) => text.clone(),
        TokenValue::Expression(text) => format!("${{{{ {text} }}}}"),
        TokenValue::Insert => "${{ insert }}".to_owned(),
        TokenValue::Null | TokenValue::Sequence(_) | TokenValue::Mapping(_) => String::new(),
    }
}
