//! The expression parser: shunting-yard over the lexer's tokens, with nested
//! `&&` and `||` flattened.

use std::fmt::{self, Display, Formatter};

use crate::casing::eq_ignore_case;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::{Kind, Lexer, Op, Token};
use crate::node::{Call, Literal, Node};

/// The node depth limit.
pub const MAX_DEPTH: usize = 50;
/// The expression length limit, in UTF-16 code units.
pub const MAX_LENGTH: usize = 21000;

/// A function the caller allows besides the built-in ones: the status
/// functions of a step condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    Always,
    Cancelled,
    Failure,
    Success,
    HashFiles,
    /// A function of this name that takes any number of arguments,
    /// evaluates none of them and gives null.
    Ignored(&'static str),
}

struct Info {
    name: &'static str,
    min: usize,
    max: usize,
    call: Call,
}

/// The built-in functions, always known.
const WELL_KNOWN: &[Info] = &[
    info("case", 3, 255, Call::Unsupported),
    info("contains", 2, 2, Call::Unsupported),
    info("endsWith", 2, 2, Call::Unsupported),
    info("format", 1, 255, Call::Format),
    info("join", 1, 2, Call::Unsupported),
    info("startsWith", 2, 2, Call::Unsupported),
    info("toJson", 1, 1, Call::Unsupported),
    info("fromJson", 1, 1, Call::Unsupported),
];

const fn info(name: &'static str, min: usize, max: usize, call: Call) -> Info {
    Info {
        name,
        min,
        max,
        call,
    }
}

const fn extension(function: Function) -> Info {
    match function {
        Function::Always => info("always", 0, 0, Call::Always),
        Function::Cancelled => info("cancelled", 0, 0, Call::Cancelled),
        Function::Failure => info("failure", 0, 0, Call::Failure),
        Function::Success => info("success", 0, 0, Call::Success),
        Function::HashFiles => info("hashFiles", 1, 255, Call::Unsupported),
        Function::Ignored(name) => info(name, 0, usize::MAX, Call::Ignored),
    }
}

/// A parsed expression.
#[derive(Debug)]
pub struct Expression {
    pub(crate) root: Node,
}

impl Expression {
    /// The names of the context roots referenced anywhere in the expression.
    #[must_use]
    pub fn named_values(&self) -> Vec<&str> {
        let mut names = Vec::new();
        self.root.walk(&mut |node| {
            if let Node::NamedValue(name) = node {
                names.push(name.as_str());
            }
        });
        names
    }

    /// The names of the functions called anywhere in the expression.
    #[must_use]
    pub fn functions(&self) -> Vec<&str> {
        let mut names = Vec::new();
        self.root.walk(&mut |node| {
            if let Node::Function { name, .. } = node {
                names.push(name.as_str());
            }
        });
        names
    }

    /// When the root is a `format` call with a string literal format and
    /// at least one argument, returns that format and each argument as a
    /// `${{ ... }}` display parameter.
    #[must_use]
    pub fn format_display(&self) -> Option<(&str, Vec<String>)> {
        let Node::Function {
            name, arguments, ..
        } = &self.root
        else {
            return None;
        };
        if !eq_ignore_case(name, "format") || arguments.len() <= 1 {
            return None;
        }
        let Node::Literal(Literal::String(format)) = &arguments[0] else {
            return None;
        };
        let args = arguments[1..].iter().map(format_parameter).collect();
        Some((format, args))
    }
}

fn format_parameter(node: &Node) -> String {
    let mut text = node.to_string();
    if node.is_container()
        && text.len() > 2
        && text.starts_with('(')
        && text.ends_with(')')
        && text.chars().filter(|&c| c == '(').count() == 1
        && text.chars().filter(|&c| c == ')').count() == 1
    {
        text = text[1..text.len() - 1].to_owned();
    }
    format!("${{{{ {text} }}}}")
}

/// Whether `name` is one of the built-in expression functions.
#[must_use]
pub fn is_well_known_function(name: &str) -> bool {
    WELL_KNOWN
        .iter()
        .any(|known| eq_ignore_case(known.name, name))
}

impl Display for Expression {
    /// The expression text printed for the tree.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.root)
    }
}

/// Parses an expression. `named_values`
/// are the context names (compared without case); `functions` the extra
/// functions. An empty expression gives `None`.
///
/// # Errors
///
/// A `ParseError` with its kind and text.
pub fn parse(
    expression: &str,
    named_values: &[&str],
    functions: &[Function],
) -> Result<Option<Expression>, ParseError> {
    parse_with(expression, named_values, functions, false)
}

/// Parses an expression without rejecting unknown context names or unknown
/// functions. Built-in functions still keep their argument-count checks.
///
/// # Errors
///
/// A `ParseError` when the expression is longer than [`MAX_LENGTH`],
/// deeper than [`MAX_DEPTH`], or syntactically invalid.
pub fn parse_syntax(expression: &str) -> Result<Option<Expression>, ParseError> {
    parse_with(expression, &[], &[], true)
}

fn parse_with(
    expression: &str,
    named_values: &[&str],
    functions: &[Function],
    allow_unknown: bool,
) -> Result<Option<Expression>, ParseError> {
    if expression.encode_utf16().count() > MAX_LENGTH {
        return Err(ParseError {
            kind: ParseErrorKind::ExceededMaxLength,
            token: None,
            expression: expression.to_owned(),
        });
    }
    let mut parser = Parser {
        expression,
        lexer: Lexer::new(expression),
        operators: Vec::new(),
        operands: Vec::new(),
        last: None,
        named_values,
        functions,
        allow_unknown,
    };
    parser.run()
}

struct Operand {
    node: Node,
    /// Nodes on the longest path down from this one.
    height: usize,
}

struct Parser<'e, 'c> {
    expression: &'e str,
    lexer: Lexer<'e>,
    operators: Vec<Token<'e>>,
    operands: Vec<Operand>,
    last: Option<Token<'e>>,
    named_values: &'c [&'c str],
    functions: &'c [Function],
    allow_unknown: bool,
}

impl<'e> Parser<'e, '_> {
    fn read_tokens(&mut self) -> Result<(), ParseError> {
        while let Some(token) = self.lexer.next_token() {
            if token.kind == Kind::Unexpected {
                return Err(self.error(ParseErrorKind::UnexpectedSymbol, &token));
            }
            if token.is_operator() {
                self.push_operator(&token)?;
            } else {
                self.push_operand(&token)?;
            }
            self.last = Some(token);
        }
        Ok(())
    }

    fn run(&mut self) -> Result<Option<Expression>, ParseError> {
        self.read_tokens()?;
        let Some(last) = self.last.clone() else {
            return Ok(None);
        };
        self.check_end(&last)?;
        while !self.operators.is_empty() {
            self.flush_top(&last)?;
        }
        let root = self.pop_operands(1, &last)?.pop();
        match root {
            Some(root) if root.height > MAX_DEPTH => Err(ParseError {
                kind: ParseErrorKind::ExceededMaxDepth,
                token: None,
                expression: self.expression.to_owned(),
            }),
            Some(root) if self.operands.is_empty() => Ok(Some(Expression { root: root.node })),
            _ => Err(self.error(ParseErrorKind::UnexpectedSymbol, &last)),
        }
    }

    /// An expression may not end with an operator, a function name or an
    /// open `(`, `[` or function `(`.
    fn check_end(&self, last: &Token<'e>) -> Result<(), ParseError> {
        if self.operators.is_empty() {
            return Ok(());
        }
        let unexpected = match last.kind {
            Kind::EndGroup | Kind::EndIndex | Kind::EndParameters => false,
            Kind::Function => true,
            _ => last.is_operator(),
        };
        if unexpected || self.lexer.has_unclosed() {
            return Err(self.error(ParseErrorKind::UnexpectedEndOfExpression, last));
        }
        Ok(())
    }

    fn error(&self, kind: ParseErrorKind, token: &Token<'e>) -> ParseError {
        ParseError {
            kind,
            token: Some((token.raw.to_owned(), token.index)),
            expression: self.expression.to_owned(),
        }
    }

    fn function_info(&self, name: &str) -> Option<Info> {
        WELL_KNOWN
            .iter()
            .map(|known| info(known.name, known.min, known.max, known.call))
            .chain(self.functions.iter().map(|&function| extension(function)))
            .find(|candidate| eq_ignore_case(candidate.name, name))
    }

    fn push_operand(&mut self, token: &Token<'e>) -> Result<(), ParseError> {
        let node = match token.kind {
            Kind::Function => self.function_node(token)?,
            Kind::NamedValue => self.named_value_node(token)?,
            Kind::PropertyName => Node::Literal(Literal::String(token.raw.to_owned())),
            Kind::Wildcard => Node::Wildcard,
            _ => Node::Literal(token.literal.clone().unwrap_or(Literal::Null)),
        };
        self.operands.push(Operand { node, height: 1 });
        Ok(())
    }

    fn function_node(&self, token: &Token<'e>) -> Result<Node, ParseError> {
        let call = match self.function_info(token.raw) {
            Some(found) => found.call,
            None if self.allow_unknown => Call::Unsupported,
            None => return Err(self.error(ParseErrorKind::UnrecognizedFunction, token)),
        };
        Ok(Node::Function {
            name: token.raw.to_owned(),
            call,
            arguments: Vec::new(),
        })
    }

    fn named_value_node(&self, token: &Token<'e>) -> Result<Node, ParseError> {
        let known = self
            .named_values
            .iter()
            .any(|name| eq_ignore_case(name, token.raw));
        if !known && !self.allow_unknown {
            return Err(self.error(ParseErrorKind::UnrecognizedNamedValue, token));
        }
        Ok(Node::NamedValue(token.raw.to_owned()))
    }

    fn push_operator(&mut self, token: &Token<'e>) -> Result<(), ParseError> {
        if token.is_left_to_right() {
            while let Some(top) = self.operators.last() {
                let held = matches!(
                    top.kind,
                    Kind::StartGroup | Kind::StartIndex | Kind::StartParameters | Kind::Separator
                );
                if held || token.precedence() > top.precedence() {
                    break;
                }
                self.flush_top(token)?;
            }
        }
        let closing = matches!(
            token.kind,
            Kind::EndGroup | Kind::EndIndex | Kind::EndParameters
        );
        self.operators.push(token.clone());
        if closing {
            self.flush_top(token)?;
        }
        Ok(())
    }

    /// Applies the top operator to its operands; `at` names the token for an
    /// internal error.
    fn flush_top(&mut self, at: &Token<'e>) -> Result<(), ParseError> {
        let Some(top) = self.operators.pop() else {
            return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
        };
        match top.kind {
            Kind::EndIndex => {
                self.pop_operator(Kind::StartIndex, at)?;
                self.binary(Node::Index, at)
            }
            Kind::EndGroup => self.pop_operator(Kind::StartGroup, at).map(drop),
            Kind::EndParameters => self.flush_parameters(at),
            Kind::Dereference => self.binary(Node::Index, at),
            Kind::Operator => self.logical(top.op, at),
            _ => Err(self.error(ParseErrorKind::UnexpectedSymbol, at)),
        }
    }

    fn pop_operator(&mut self, expected: Kind, at: &Token<'e>) -> Result<Token<'e>, ParseError> {
        match self.operators.pop() {
            Some(token) if token.kind == expected => Ok(token),
            _ => Err(self.error(ParseErrorKind::UnexpectedSymbol, at)),
        }
    }

    /// Pops `count` operands in their written order.
    fn pop_operands(&mut self, count: usize, at: &Token<'e>) -> Result<Vec<Operand>, ParseError> {
        let Some(start) = self.operands.len().checked_sub(count) else {
            return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
        };
        Ok(self.operands.split_off(start))
    }

    /// Pushes `node` over operands of the given height; a node deeper than
    /// `MAX_DEPTH` is dropped at once, so no deep tree is ever built.
    fn push_node(&mut self, node: Node, height: usize) {
        let node = if height > MAX_DEPTH {
            Node::TooDeep
        } else {
            node
        };
        self.operands.push(Operand { node, height });
    }

    fn binary(
        &mut self,
        build: impl FnOnce(Box<(Node, Node)>) -> Node,
        at: &Token<'e>,
    ) -> Result<(), ParseError> {
        let mut pair = self.pop_operands(2, at)?;
        let (Some(right), Some(left)) = (pair.pop(), pair.pop()) else {
            return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
        };
        let height = 1 + left.height.max(right.height);
        self.push_node(build(Box::new((left.node, right.node))), height);
        Ok(())
    }

    fn logical(&mut self, op: Option<Op>, at: &Token<'e>) -> Result<(), ParseError> {
        match op {
            Some(Op::Not) => {
                let mut single = self.pop_operands(1, at)?;
                let Some(operand) = single.pop() else {
                    return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
                };
                self.push_node(Node::Not(Box::new(operand.node)), operand.height + 1);
                Ok(())
            }
            Some(Op::And) => self.flattened(true, at),
            Some(Op::Or) => self.flattened(false, at),
            Some(compare) => self.binary(|pair| Node::Compare(compare, pair), at),
            None => Err(self.error(ParseErrorKind::UnexpectedSymbol, at)),
        }
    }

    /// `&&` or `||` whose operands of the same operator are merged into it.
    fn flattened(&mut self, and: bool, at: &Token<'e>) -> Result<(), ParseError> {
        let mut children = Vec::new();
        let mut height = 0;
        for operand in self.pop_operands(2, at)? {
            match operand.node {
                Node::And(inner) if and => {
                    height = height.max(operand.height);
                    children.extend(inner);
                }
                Node::Or(inner) if !and => {
                    height = height.max(operand.height);
                    children.extend(inner);
                }
                node => {
                    height = height.max(operand.height + 1);
                    children.push(node);
                }
            }
        }
        let node = if and {
            Node::And(children)
        } else {
            Node::Or(children)
        };
        self.push_node(node, height);
        Ok(())
    }

    /// Closes a function call: the arguments go to the function operand below
    /// them, then the count is checked.
    fn flush_parameters(&mut self, at: &Token<'e>) -> Result<(), ParseError> {
        let arguments = if self.last.as_ref().map(|t| t.kind) == Some(Kind::StartParameters) {
            Vec::new()
        } else {
            let mut count = 1;
            while self.operators.last().map(|t| t.kind) == Some(Kind::Separator) {
                self.operators.pop();
                count += 1;
            }
            self.pop_operands(count, at)?
        };
        let start = self.pop_operator(Kind::StartParameters, at)?;
        let height = 1 + arguments.iter().map(|a| a.height).max().unwrap_or(0);
        let count = arguments.len();
        let Some(top) = self.operands.last_mut() else {
            return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
        };
        let Node::Function {
            name,
            arguments: slot,
            ..
        } = &mut top.node
        else {
            return Err(self.error(ParseErrorKind::UnexpectedSymbol, at));
        };
        slot.extend(arguments.into_iter().map(|a| a.node));
        let name = name.clone();
        top.height = height;
        if height > MAX_DEPTH {
            top.node = Node::TooDeep;
        }
        self.check_count(&name, count, &start)
    }

    fn check_count(&self, name: &str, count: usize, start: &Token<'e>) -> Result<(), ParseError> {
        let Some(found) = self.function_info(name) else {
            return if self.allow_unknown {
                Ok(())
            } else {
                Err(self.error(ParseErrorKind::UnrecognizedFunction, start))
            };
        };
        let kind = if count < found.min {
            ParseErrorKind::TooFewParameters
        } else if count > found.max {
            ParseErrorKind::TooManyParameters
        } else if found.name.eq_ignore_ascii_case("case") && count.is_multiple_of(2) {
            ParseErrorKind::EvenParameters
        } else {
            return Ok(());
        };
        Err(self.error(kind, start))
    }
}
