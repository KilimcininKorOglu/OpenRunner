//! Reading and evaluating the GitHub Actions expression language: the lexer,
//! the parser, comparison and conversion rules, built-in functions,
//! step status functions and `hashFiles`.

mod casing;
mod error;
mod eval;
mod functions;
mod glob;
mod glob_path;
mod hash_files;
mod json;
mod lexer;
mod node;
mod number;
mod parser;
mod trace;
mod value;

pub use casing::{
    compare_ignore_case, ends_with_ignore_case, eq_ignore_case, starts_with_ignore_case,
    upper as ordinal_upper,
};
pub use error::{EvalError, ParseError, ParseErrorKind};
pub use eval::{JobStatus, StepStatus};
pub use number::format_number;
pub use parser::{
    Expression, Function, MAX_DEPTH, MAX_LENGTH, is_well_known_function, parse, parse_syntax,
};
pub use trace::Trace;
pub use value::{Data, DataKind, Item, Owned, Value};

#[cfg(test)]
mod tests;
