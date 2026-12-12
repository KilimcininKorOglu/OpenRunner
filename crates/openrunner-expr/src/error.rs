//! Errors, with their texts, for an expression that cannot be read or
//! evaluated.

use std::fmt::{self, Debug, Display, Formatter};

/// What made an expression unreadable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseErrorKind {
    ExceededMaxDepth,
    ExceededMaxLength,
    TooFewParameters,
    TooManyParameters,
    EvenParameters,
    UnexpectedEndOfExpression,
    UnexpectedSymbol,
    UnrecognizedFunction,
    UnrecognizedNamedValue,
}

impl ParseErrorKind {
    fn description(self) -> &'static str {
        match self {
            ParseErrorKind::ExceededMaxDepth => "Exceeded max expression depth 50",
            ParseErrorKind::ExceededMaxLength => "Exceeded max expression length 21000",
            ParseErrorKind::TooFewParameters => "Too few parameters supplied",
            ParseErrorKind::TooManyParameters => "Too many parameters supplied",
            ParseErrorKind::EvenParameters => {
                "Even number of parameters supplied, requires an odd number of parameters"
            }
            ParseErrorKind::UnexpectedEndOfExpression => "Unexpected end of expression",
            ParseErrorKind::UnexpectedSymbol => "Unexpected symbol",
            ParseErrorKind::UnrecognizedFunction => "Unrecognized function",
            ParseErrorKind::UnrecognizedNamedValue => "Unrecognized named-value",
        }
    }
}

/// An expression that cannot be read. `Display` gives the error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    /// The token and its UTF-16 offset; none for the depth and length limits.
    pub token: Option<(String, usize)>,
    pub expression: String,
}

impl Display for ParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let description = self.kind.description();
        match &self.token {
            None => f.write_str(description),
            Some((raw, index)) => write!(
                f,
                "{description}: '{raw}'. Located at position {} within expression: {}",
                index + 1,
                self.expression
            ),
        }
    }
}

impl std::error::Error for ParseError {}

/// An expression that cannot be evaluated. `Display` gives the error
/// text, which can hold a value (a format string, a dictionary key); the
/// caller masks it before writing it out. `Debug` names only the kind.
#[derive(Clone, PartialEq, Eq)]
pub enum EvalError {
    /// The memory limit was passed; the text holds the expression.
    Memory(String),
    /// A `format` string that cannot be read.
    FormatString(String),
    /// A `format` string that names a missing argument.
    FormatArgIndex(String),
    /// Format specifiers, which no argument kind accepts: specifiers and the
    /// kind name of the argument.
    FormatSpecifiers(String, &'static str),
    /// The first lookup in a dictionary that holds a key twice; the text
    /// holds the second spelling.
    DuplicateKey(String),
    /// A `case` call whose predicate did not evaluate to a boolean.
    CasePredicateNotBoolean,
    /// A `case` call given an even number of arguments at runtime.
    CaseEvenParameters,
    /// A `fromJson` call whose input could not be read as JSON.
    InvalidJson(String),
    /// A `hashFiles` call that received an invalid option, pattern, or path error.
    HashFiles(String),
    /// A function this crate reads but does not evaluate yet.
    Unsupported(String),
    /// A status function evaluated where no job status is given.
    NoStatus,
}

impl Display for EvalError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            EvalError::Memory(expression) => write!(
                f,
                "The maximum allowed memory size was exceeded while evaluating the following expression: {expression}"
            ),
            EvalError::FormatString(format) => {
                write!(f, "The following format string is invalid: {format}")
            }
            EvalError::FormatArgIndex(format) => write!(
                f,
                "The following format string references more arguments than were supplied: {format}"
            ),
            EvalError::FormatSpecifiers(specifiers, kind) => write!(
                f,
                "The format specifiers '{specifiers}' are not valid for objects of type '{kind}'"
            ),
            EvalError::DuplicateKey(key) => write!(
                f,
                "An item with the same key has already been added. Key: {key}"
            ),
            EvalError::CasePredicateNotBoolean => {
                f.write_str("case predicate must evaluate to a boolean value")
            }
            EvalError::CaseEvenParameters => {
                f.write_str("case requires an odd number of arguments")
            }
            EvalError::InvalidJson(message) | EvalError::HashFiles(message) => f.write_str(message),
            EvalError::Unsupported(name) => write!(
                f,
                "The function '{name}' is not supported by OpenRunner yet"
            ),
            EvalError::NoStatus => {
                f.write_str("The given key 'IExecutionContext' was not present in the dictionary.")
            }
        }
    }
}

impl Debug for EvalError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let kind = match self {
            EvalError::Memory(_) => "Memory",
            EvalError::FormatString(_) => "FormatString",
            EvalError::FormatArgIndex(_) => "FormatArgIndex",
            EvalError::FormatSpecifiers(..) => "FormatSpecifiers",
            EvalError::DuplicateKey(_) => "DuplicateKey",
            EvalError::CasePredicateNotBoolean => "CasePredicateNotBoolean",
            EvalError::CaseEvenParameters => "CaseEvenParameters",
            EvalError::InvalidJson(_) => "InvalidJson",
            EvalError::HashFiles(_) => "HashFiles",
            EvalError::Unsupported(_) => "Unsupported",
            EvalError::NoStatus => "NoStatus",
        };
        write!(f, "EvalError::{kind}")
    }
}

impl std::error::Error for EvalError {}
