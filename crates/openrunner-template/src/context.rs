//! What one evaluation keeps: its memory, its errors and its file table.

use std::collections::HashSet;

use openrunner_expr::ordinal_upper;
use openrunner_protocol::job_message::Position;

use crate::error::Failure;
use crate::memory::{Limits, Memory, text_bytes};

/// The most errors an evaluation keeps; later ones are dropped.
pub(crate) const MAX_ERRORS: usize = 10;

pub(crate) struct Context<'f> {
    pub memory: Memory,
    errors: Vec<String>,
    files: Vec<&'f str>,
}

impl<'f> Context<'f> {
    /// A context whose file table holds each name once, compared without
    /// case, with the size of each kept name charged.
    pub(crate) fn new(files: &'f [String], limits: Limits) -> Result<Self, Failure> {
        let mut memory = Memory::new(limits);
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        for file in files {
            if seen.insert(fold(file)) {
                memory.add_bytes(text_bytes(file))?;
                kept.push(file.as_str());
            }
        }
        Ok(Self {
            memory,
            errors: Vec::new(),
            files: kept,
        })
    }

    /// Records `message` after the prefix of `position`.
    pub(crate) fn error(&mut self, position: &Position, message: &str) -> Result<(), Failure> {
        let prefix = self.prefix(position)?;
        if prefix.is_empty() {
            self.add(message.to_owned());
        } else {
            self.add(format!("{prefix} {message}"));
        }
        Ok(())
    }

    /// Records `message` as it is.
    pub(crate) fn add(&mut self, message: String) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(message);
        }
    }

    pub(crate) fn into_errors(self) -> Vec<String> {
        self.errors
    }

    /// `file (Line: L, Col: C):`, `file:`, `(Line: L, Col: C):` or nothing.
    fn prefix(&self, position: &Position) -> Result<String, Failure> {
        let file = match position.file {
            Some(id) => self.file_name(id)?,
            None => None,
        };
        let place = match (position.line, position.col) {
            (Some(line), Some(col)) => Some(format!("(Line: {line}, Col: {col})")),
            _ => None,
        };
        Ok(match (file.filter(|name| !name.is_empty()), place) {
            (Some(name), Some(place)) => format!("{name} {place}:"),
            (Some(name), None) => format!("{name}:"),
            (None, Some(place)) => format!("{place}:"),
            (None, None) => String::new(),
        })
    }

    /// The name of file `id`, counted from 1; none past the table.
    fn file_name(&self, id: i32) -> Result<Option<&'f str>, Failure> {
        let index = usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .ok_or(Failure::FileId(id))?;
        Ok(self.files.get(index).copied())
    }
}

/// The text with each character in upper case, for comparing without case.
pub(crate) fn fold(text: &str) -> String {
    text.chars().map(ordinal_upper).collect()
}
