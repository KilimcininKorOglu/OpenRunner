//! Why an evaluation step fails, with the texts it records.

use std::fmt::{self, Display, Formatter};

/// A failure that stops the evaluation, or the error of one expression,
/// which the reader records and then goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Depth,
    Events,
    Size,
    /// An error position names a file id below 1.
    FileId(i32),
    /// The template is a `${{ insert }}` directive on its own.
    RootInsert,
    /// The reader holds no scalar, sequence or mapping where one is read.
    Shape,
    /// The reader holds a state its operation does not expect.
    State(&'static str),
    /// An expression could not be read or evaluated.
    Expression(String),
}

impl Display for Failure {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Depth => f.write_str("Maximum object depth exceeded"),
            Failure::Events => f.write_str(
                "Maximum events exceeded while evaluating the template. \
                 This may indicate an infinite loop or too many nested loops.",
            ),
            Failure::Size => f.write_str("Maximum object size exceeded"),
            Failure::FileId(id) => write!(f, "The file id {id} is not in the file table"),
            Failure::RootInsert => f.write_str(DIRECTIVE_NOT_ALLOWED),
            Failure::Shape => f.write_str("Expected a scalar value, a sequence, or a mapping"),
            Failure::State(text) => write!(f, "Unexpected reader state: {text}"),
            Failure::Expression(text) => f.write_str(text),
        }
    }
}

/// The error of an `insert` directive outside a mapping key.
pub(crate) const DIRECTIVE_NOT_ALLOWED: &str =
    "The expression directive 'insert' is not supported in this context";
