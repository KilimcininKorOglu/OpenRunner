//! The expression lexer.

use crate::node::Literal;
use crate::number::parse_number;

/// The kind of a token; `Operator` is a logical or comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    StartGroup,
    StartIndex,
    StartParameters,
    EndGroup,
    EndIndex,
    EndParameters,
    Separator,
    Dereference,
    Wildcard,
    Operator,
    Null,
    Boolean,
    Number,
    String,
    PropertyName,
    Function,
    NamedValue,
    Unexpected,
}

/// The logical operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Not,
    Equal,
    NotEqual,
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
    And,
    Or,
}

impl Op {
    fn from_text(text: &str) -> Option<Op> {
        Some(match text {
            "!" => Op::Not,
            "==" => Op::Equal,
            "!=" => Op::NotEqual,
            ">" => Op::Greater,
            ">=" => Op::GreaterOrEqual,
            "<" => Op::Less,
            "<=" => Op::LessOrEqual,
            "&&" => Op::And,
            "||" => Op::Or,
            _ => return None,
        })
    }
}

/// A token; `index` counts UTF-16 code units, as the runner's strings do.
#[derive(Clone, Debug)]
pub(crate) struct Token<'e> {
    pub(crate) kind: Kind,
    pub(crate) op: Option<Op>,
    pub(crate) raw: &'e str,
    pub(crate) index: usize,
    pub(crate) literal: Option<Literal>,
}

impl Token<'_> {
    /// Whether the token is a bracket, separator, dot or operator.
    pub(crate) fn is_operator(&self) -> bool {
        matches!(
            self.kind,
            Kind::StartGroup
                | Kind::StartIndex
                | Kind::StartParameters
                | Kind::EndGroup
                | Kind::EndIndex
                | Kind::EndParameters
                | Kind::Separator
                | Kind::Dereference
                | Kind::Operator
        )
    }

    /// The binding strength of the token; higher binds first.
    pub(crate) fn precedence(&self) -> u8 {
        match (self.kind, self.op) {
            (Kind::StartGroup, _) => 20,
            (Kind::StartIndex | Kind::StartParameters | Kind::Dereference, _) => 19,
            (Kind::Operator, Some(Op::Not)) => 16,
            (
                Kind::Operator,
                Some(Op::Greater | Op::GreaterOrEqual | Op::Less | Op::LessOrEqual),
            ) => 11,
            (Kind::Operator, Some(Op::Equal | Op::NotEqual)) => 10,
            (Kind::Operator, Some(Op::And)) => 6,
            (Kind::Operator, Some(Op::Or)) => 5,
            (Kind::EndGroup | Kind::EndIndex | Kind::EndParameters | Kind::Separator, _) => 1,
            _ => 0,
        }
    }

    /// Whether the operator groups from left to right.
    pub(crate) fn is_left_to_right(&self) -> bool {
        self.kind != Kind::StartGroup && self.op != Some(Op::Not) && self.is_operator()
    }
}

/// Is first or follows `,`, `(`, `[` or a logical operator.
const FIRST: &[Option<Kind>] = &[
    None,
    Some(Kind::Separator),
    Some(Kind::StartGroup),
    Some(Kind::StartParameters),
    Some(Kind::StartIndex),
    Some(Kind::Operator),
];

/// Follows `)`, `]`, `*`, a property name or a named value.
const AFTER_REFERENCE: &[Option<Kind>] = &[
    Some(Kind::EndGroup),
    Some(Kind::EndParameters),
    Some(Kind::EndIndex),
    Some(Kind::Wildcard),
    Some(Kind::PropertyName),
    Some(Kind::NamedValue),
];

/// Follows `)`, `]`, `*`, a literal, a property name or a named value.
const AFTER_VALUE: &[Option<Kind>] = &[
    Some(Kind::EndGroup),
    Some(Kind::EndParameters),
    Some(Kind::EndIndex),
    Some(Kind::Wildcard),
    Some(Kind::Null),
    Some(Kind::Boolean),
    Some(Kind::Number),
    Some(Kind::String),
    Some(Kind::PropertyName),
    Some(Kind::NamedValue),
];

/// Follows a function call `(` or a value.
const END_PARAMETERS: &[Option<Kind>] = &[
    Some(Kind::StartParameters),
    Some(Kind::EndGroup),
    Some(Kind::EndParameters),
    Some(Kind::EndIndex),
    Some(Kind::Wildcard),
    Some(Kind::Null),
    Some(Kind::Boolean),
    Some(Kind::Number),
    Some(Kind::String),
    Some(Kind::PropertyName),
    Some(Kind::NamedValue),
];

/// The tokens a token of `kind` may follow.
fn allowed_after(kind: Kind, op: Option<Op>) -> &'static [Option<Kind>] {
    match kind {
        Kind::StartGroup
        | Kind::Null
        | Kind::Boolean
        | Kind::Number
        | Kind::String
        | Kind::Function
        | Kind::NamedValue => FIRST,
        Kind::Operator if op == Some(Op::Not) => FIRST,
        Kind::Operator | Kind::EndGroup | Kind::EndIndex | Kind::Separator => AFTER_VALUE,
        Kind::StartIndex | Kind::Dereference => AFTER_REFERENCE,
        Kind::EndParameters => END_PARAMETERS,
        Kind::StartParameters => &[Some(Kind::Function)],
        Kind::Wildcard => &[Some(Kind::StartIndex), Some(Kind::Dereference)],
        Kind::PropertyName => &[Some(Kind::Dereference)],
        Kind::Unexpected => &[],
    }
}

/// Whether `c` ends a keyword or number.
fn is_boundary(c: char) -> bool {
    matches!(
        c,
        '(' | '[' | ')' | ']' | ',' | '.' | '!' | '>' | '<' | '=' | '&' | '|'
    ) || c.is_whitespace()
}

/// A legal keyword: `[A-Za-z_][A-Za-z0-9_-]*`.
pub(crate) fn is_legal_keyword(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(crate) struct Lexer<'e> {
    text: &'e str,
    /// Byte offset of the next character.
    position: usize,
    /// UTF-16 offset of the next character.
    index: usize,
    last: Option<Kind>,
    unclosed: Vec<Kind>,
}

impl<'e> Lexer<'e> {
    pub(crate) fn new(text: &'e str) -> Self {
        Lexer {
            text,
            position: 0,
            index: 0,
            last: None,
            unclosed: Vec::new(),
        }
    }

    /// Whether a `(`, `[` or function `(` is still open.
    pub(crate) fn has_unclosed(&self) -> bool {
        !self.unclosed.is_empty()
    }

    fn peek(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.position += c.len_utf8();
            self.index += c.len_utf16();
        }
    }

    fn bump_while(&mut self, keep: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&keep) {
            self.bump();
        }
    }

    /// Reads the next token, or `None` at the end of the text.
    pub(crate) fn next_token(&mut self) -> Option<Token<'e>> {
        self.bump_while(char::is_whitespace);
        let c = self.peek()?;
        let start = (self.position, self.index);
        let token = match c {
            '\'' => self.read_string(start),
            '!' | '>' | '<' | '=' | '&' | '|' => self.read_operator(start),
            '.' if self.number_may_start() => self.read_number(start),
            '-' | '+' | '0'..='9' => self.read_number(start),
            '(' | '[' | ')' | ']' | ',' | '*' | '.' => self.read_single(c, start),
            _ => self.read_keyword(start),
        };
        self.last = Some(token.kind);
        Some(token)
    }

    fn number_may_start(&self) -> bool {
        matches!(
            self.last,
            None | Some(
                Kind::Separator
                    | Kind::StartGroup
                    | Kind::StartIndex
                    | Kind::StartParameters
                    | Kind::Operator
            )
        )
    }

    fn read_single(&mut self, c: char, start: (usize, usize)) -> Token<'e> {
        self.bump();
        let kind = match c {
            '(' if self.last == Some(Kind::Function) => Kind::StartParameters,
            '(' => Kind::StartGroup,
            '[' => Kind::StartIndex,
            ')' if self.unclosed.last() == Some(&Kind::StartParameters) => Kind::EndParameters,
            ')' => Kind::EndGroup,
            ']' => Kind::EndIndex,
            ',' => Kind::Separator,
            '*' => Kind::Wildcard,
            _ => Kind::Dereference,
        };
        self.create(kind, None, start, None)
    }

    fn read_number(&mut self, start: (usize, usize)) -> Token<'e> {
        self.bump();
        self.bump_while(|c| !is_boundary(c) || c == '.');
        let value = parse_number(&self.text[start.0..self.position]);
        if value.is_nan() {
            return self.unexpected(start);
        }
        self.create(Kind::Number, None, start, Some(Literal::Number(value)))
    }

    fn read_keyword(&mut self, start: (usize, usize)) -> Token<'e> {
        self.bump();
        self.bump_while(|c| !is_boundary(c));
        let text = &self.text[start.0..self.position];
        if !is_legal_keyword(text) {
            return self.unexpected(start);
        }
        if self.last == Some(Kind::Dereference) {
            return self.create(Kind::PropertyName, None, start, None);
        }
        let (kind, literal) = match text {
            "null" => (Kind::Null, Literal::Null),
            "true" => (Kind::Boolean, Literal::Boolean(true)),
            "false" => (Kind::Boolean, Literal::Boolean(false)),
            "NaN" => (Kind::Number, Literal::Number(f64::NAN)),
            "Infinity" => (Kind::Number, Literal::Number(f64::INFINITY)),
            _ => return self.create(self.name_kind(), None, start, None),
        };
        self.create(kind, None, start, Some(literal))
    }

    /// A keyword followed by `(` (after white space) is a function.
    fn name_kind(&self) -> Kind {
        let rest = self.text[self.position..].trim_start();
        if rest.starts_with('(') {
            Kind::Function
        } else {
            Kind::NamedValue
        }
    }

    fn read_string(&mut self, start: (usize, usize)) -> Token<'e> {
        self.bump();
        let mut value = String::new();
        while let Some(c) = self.peek() {
            self.bump();
            if c == '\'' {
                if self.peek() != Some('\'') {
                    return self.create(Kind::String, None, start, Some(Literal::String(value)));
                }
                self.bump();
            }
            value.push(c);
        }
        self.unexpected(start)
    }

    fn read_operator(&mut self, start: (usize, usize)) -> Token<'e> {
        self.bump();
        let mut pair = self.text[start.0..self.position].to_owned();
        if let Some(second) = self.peek() {
            pair.push(second);
            if let Some(op) = Op::from_text(&pair).filter(|_| pair.len() == 2) {
                self.bump();
                return self.create(Kind::Operator, Some(op), start, None);
            }
        }
        if let Some(op) = Op::from_text(&self.text[start.0..self.position]) {
            return self.create(Kind::Operator, Some(op), start, None);
        }
        self.bump_while(|c| !is_boundary(c));
        self.unexpected(start)
    }

    fn unexpected(&self, start: (usize, usize)) -> Token<'e> {
        Token {
            kind: Kind::Unexpected,
            op: None,
            raw: &self.text[start.0..self.position],
            index: start.1,
            literal: None,
        }
    }

    /// Builds a token: checks it against the one before it and the
    /// open `(`, `[` and function `(`; an illegal token is `Unexpected`.
    fn create(
        &mut self,
        kind: Kind,
        op: Option<Op>,
        start: (usize, usize),
        literal: Option<Literal>,
    ) -> Token<'e> {
        if !allowed_after(kind, op).contains(&self.last) || !self.track(kind) {
            return self.unexpected(start);
        }
        Token {
            kind,
            op,
            raw: &self.text[start.0..self.position],
            index: start.1,
            literal,
        }
    }

    /// Pushes a start token or pops the matching one; false when a closing
    /// token or `,` has no matching start.
    fn track(&mut self, kind: Kind) -> bool {
        let open = match kind {
            Kind::StartGroup | Kind::StartIndex | Kind::StartParameters => {
                self.unclosed.push(kind);
                return true;
            }
            Kind::EndGroup => Kind::StartGroup,
            Kind::EndIndex => Kind::StartIndex,
            Kind::EndParameters | Kind::Separator => Kind::StartParameters,
            _ => return true,
        };
        if self.unclosed.last() != Some(&open) {
            return false;
        }
        if kind != Kind::Separator {
            self.unclosed.pop();
        }
        true
    }
}
