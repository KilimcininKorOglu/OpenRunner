//! The GitHub Actions expression language as the actions/runner
//! `Expressions2` library reads and evaluates it: the lexer, the parser, the
//! comparison and conversion rules, `format` and the step status functions.
//! Other functions are read and refused when evaluated.

mod casing;
mod error;
mod eval;
mod lexer;
mod node;
mod number;
mod parser;
mod value;

pub use casing::{compare_ignore_case, eq_ignore_case, upper as ordinal_upper};
pub use error::{EvalError, ParseError, ParseErrorKind};
pub use eval::JobStatus;
pub use parser::{Expression, Function, MAX_DEPTH, MAX_LENGTH, parse};
pub use value::{Data, DataKind, Value};

#[cfg(test)]
mod tests;
