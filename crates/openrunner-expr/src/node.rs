//! The expression tree and its text form.

use std::fmt::{self, Display, Formatter};

use crate::lexer::{Op, is_legal_keyword};
use crate::number::format_number;

/// A literal value of the expression text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Literal {
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
}

/// The functions an expression can call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Case,
    Contains,
    EndsWith,
    Format,
    FromJson,
    HashFiles,
    Join,
    StartsWith,
    ToJson,
    Always,
    Success,
    Failure,
    Cancelled,
    /// A function this crate reads but does not evaluate yet.
    Unsupported,
    /// A function that evaluates none of its arguments and gives null.
    Ignored,
}

#[derive(Debug)]
pub(crate) enum Node {
    Literal(Literal),
    NamedValue(String),
    Wildcard,
    Index(Box<(Node, Node)>),
    Not(Box<Node>),
    Compare(Op, Box<(Node, Node)>),
    And(Vec<Node>),
    Or(Vec<Node>),
    Function {
        name: String,
        call: Call,
        arguments: Vec<Node>,
    },
    /// A subtree deeper than `MAX_DEPTH`; the parser refuses the expression
    /// once it is read to the end.
    TooDeep,
}

impl Node {
    pub(crate) fn walk<'n>(&'n self, visit: &mut impl FnMut(&'n Self)) {
        visit(self);
        match self {
            Self::Index(pair) | Self::Compare(_, pair) => {
                pair.0.walk(visit);
                pair.1.walk(visit);
            }
            Self::Not(operand) => operand.walk(visit),
            Self::And(items)
            | Self::Or(items)
            | Self::Function {
                arguments: items, ..
            } => {
                for item in items {
                    item.walk(visit);
                }
            }
            Self::Literal(_) | Self::NamedValue(_) | Self::Wildcard | Self::TooDeep => {}
        }
    }

    pub(crate) fn is_container(&self) -> bool {
        !matches!(
            self,
            Self::Literal(_) | Self::NamedValue(_) | Self::Wildcard | Self::TooDeep
        )
    }
}

impl Display for Literal {
    /// The literal as text, without a secret masker.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Literal::Null => f.write_str("null"),
            Literal::Boolean(value) => write!(f, "{value}"),
            Literal::Number(value) => f.write_str(&format_number(*value)),
            Literal::String(text) => write!(f, "'{}'", text.replace('\'', "''")),
        }
    }
}

pub(crate) fn operator_text(op: Op) -> &'static str {
    match op {
        Op::Not => "!",
        Op::Equal => "==",
        Op::NotEqual => "!=",
        Op::Greater => ">",
        Op::GreaterOrEqual => ">=",
        Op::Less => "<",
        Op::LessOrEqual => "<=",
        Op::And => "&&",
        Op::Or => "||",
    }
}

fn write_joined(f: &mut Formatter<'_>, nodes: &[Node], separator: &str) -> fmt::Result {
    for (index, node) in nodes.iter().enumerate() {
        if index > 0 {
            f.write_str(separator)?;
        }
        write!(f, "{node}")?;
    }
    Ok(())
}

impl Display for Node {
    /// The text form of each node type; the "maximum allowed memory size"
    /// error holds this text.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Node::Literal(literal) => write!(f, "{literal}"),
            Node::NamedValue(name) => f.write_str(name),
            Node::Wildcard => f.write_str("*"),
            Node::Index(pair) => match &pair.1 {
                Node::Literal(Literal::String(key)) if is_legal_keyword(key) => {
                    write!(f, "{}.{key}", pair.0)
                }
                index => write!(f, "{}[{index}]", pair.0),
            },
            Node::Not(operand) => write!(f, "!{operand}"),
            Node::Compare(op, pair) => write!(f, "({} {} {})", pair.0, operator_text(*op), pair.1),
            Node::And(operands) => {
                f.write_str("(")?;
                write_joined(f, operands, " && ")?;
                f.write_str(")")
            }
            Node::Or(operands) => {
                f.write_str("(")?;
                write_joined(f, operands, " || ")?;
                f.write_str(")")
            }
            Node::Function {
                name, arguments, ..
            } => {
                write!(f, "{name}(")?;
                write_joined(f, arguments, ", ")?;
                f.write_str(")")
            }
            Node::TooDeep => Ok(()),
        }
    }
}
