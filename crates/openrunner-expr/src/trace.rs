//! The lines that tell how an expression came to its result.

use std::collections::HashMap;
use std::fmt::Arguments;
use std::ptr;

use crate::eval::string_size;
use crate::lexer::Op;
use crate::node::{Call, Literal, Node, operator_text};
use crate::value::Value;

/// Where the lines of an evaluation go.
pub trait Trace {
    /// `text` with its secrets masked. A value is masked before its quotes
    /// are doubled, because a doubled quote changes the text of a secret.
    fn mask(&self, text: &str) -> String;

    /// Writes `text`, which can hold line breaks.
    fn line(&self, text: &str);
}

/// Writes `text` when there is a trace.
pub(crate) fn note(trace: Option<&dyn Trace>, text: Arguments<'_>) {
    if let Some(trace) = trace {
        trace.line(&text.to_string());
    }
}

/// The trace of one evaluation of a tree.
pub(crate) struct Tracer<'t> {
    pub(crate) out: &'t dyn Trace,
    /// The results the expanded form shows, by the address of their node.
    results: HashMap<usize, String>,
    /// The size of `results`, which `max` limits.
    bytes: usize,
    max: usize,
}

impl<'t> Tracer<'t> {
    pub(crate) fn new(out: &'t dyn Trace, max: usize) -> Self {
        Self {
            out,
            results: HashMap::new(),
            bytes: 0,
            max,
        }
    }

    /// Before the evaluation of the tree under `root`.
    pub(crate) fn start(&self, root: &Node) {
        self.out.line(&format!("Evaluating: {root}"));
    }

    /// Before the evaluation of `node`.
    pub(crate) fn enter(&self, node: &Node, level: usize) {
        self.out
            .line(&format!("{}Evaluating {}:", indent(level), name(node)));
    }

    /// After the evaluation of `node`. A result that no longer fits the
    /// limit is not kept, and the expanded form shows its node instead.
    pub(crate) fn leave<D>(&mut self, node: &Node, level: usize, value: &Value<'_, D>) {
        let text = self.text(value);
        self.out.line(&format!("{}=> {text}", indent(level)));
        let bytes = self.bytes + string_size(&text);
        if is_expanded(node) && bytes <= self.max {
            self.bytes = bytes;
            self.results.insert(address(node), text);
        }
    }

    /// After the evaluation of the tree: its expanded form, when that says
    /// more than the result, and the result.
    pub(crate) fn finish<D>(&self, root: &Node, value: &Value<'_, D>) {
        let expanded = self.expanded(root);
        let result = self.text(value);
        let same_number = matches!(value, Value::Number(_)) && expanded == format!("'{result}'");
        if expanded != result && !same_number {
            self.out.line(&format!("Expanded: {expanded}"));
        }
        self.out.line(&format!("Result: {result}"));
    }

    /// A value as an expression writes it; a collection gives its kind.
    fn text<D>(&self, value: &Value<'_, D>) -> String {
        match value {
            Value::Null => Literal::Null.to_string(),
            Value::Boolean(value) => Literal::Boolean(*value).to_string(),
            Value::Number(value) => Literal::Number(*value).to_string(),
            Value::String(text) => self.quoted(text),
            collection => collection.kind_name().to_owned(),
        }
    }

    fn quoted(&self, text: &str) -> String {
        Literal::String(self.out.mask(text)).to_string()
    }

    /// `node` with each kept result in the place of the part that gave it.
    fn expanded(&self, node: &Node) -> String {
        if let Some(result) = self.results.get(&address(node)) {
            return result.clone();
        }
        match node {
            Node::Literal(Literal::String(text)) => self.quoted(text),
            Node::Literal(_) | Node::NamedValue(_) | Node::Wildcard | Node::TooDeep => {
                node.to_string()
            }
            Node::Index(pair) => {
                format!("{}[{}]", self.expanded(&pair.0), self.expanded(&pair.1))
            }
            Node::Not(operand) => format!("!{}", self.expanded(operand)),
            Node::Compare(op, pair) => format!(
                "({} {} {})",
                self.expanded(&pair.0),
                operator_text(*op),
                self.expanded(&pair.1)
            ),
            Node::And(operands) => format!("({})", self.joined(operands, " && ")),
            Node::Or(operands) => format!("({})", self.joined(operands, " || ")),
            Node::Function {
                name, arguments, ..
            } => format!("{name}({})", self.joined(arguments, ", ")),
        }
    }

    fn joined(&self, nodes: &[Node], separator: &str) -> String {
        let parts: Vec<String> = nodes.iter().map(|node| self.expanded(node)).collect();
        parts.join(separator)
    }
}

/// The name a line calls `node`: a function and a context by their text in
/// the expression, another node by its type.
fn name(node: &Node) -> &str {
    match node {
        Node::Literal(literal) => literal_name(literal),
        Node::NamedValue(name) | Node::Function { name, .. } => name,
        Node::Wildcard => "Wildcard",
        Node::Index(_) => "Index",
        Node::Not(_) => "Not",
        Node::Compare(op, _) => comparison_name(*op),
        Node::And(_) => "And",
        Node::Or(_) => "Or",
        Node::TooDeep => "",
    }
}

fn literal_name(literal: &Literal) -> &'static str {
    match literal {
        Literal::Null => "Null",
        Literal::Boolean(_) => "Boolean",
        Literal::Number(_) => "Number",
        Literal::String(_) => "String",
    }
}

fn comparison_name(op: Op) -> &'static str {
    match op {
        Op::Equal => "Equal",
        Op::NotEqual => "NotEqual",
        Op::Greater => "GreaterThan",
        Op::GreaterOrEqual => "GreaterThanOrEqual",
        Op::Less => "LessThan",
        Op::LessOrEqual => "LessThanOrEqual",
        Op::Not | Op::And | Op::Or => "",
    }
}

/// Whether the expanded form shows the result of `node` in its place. The
/// parts of the other nodes tell more than their result does.
fn is_expanded(node: &Node) -> bool {
    match node {
        Node::NamedValue(_) | Node::Index(_) => true,
        Node::Function { call, .. } => {
            !matches!(call, Call::Contains | Call::StartsWith | Call::EndsWith)
        }
        _ => false,
    }
}

fn address(node: &Node) -> usize {
    ptr::from_ref(node).addr()
}

/// Two dots for each level.
fn indent(level: usize) -> String {
    ".".repeat(level * 2)
}
