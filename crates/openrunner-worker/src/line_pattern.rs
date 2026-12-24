//! The patterns of the problem matchers.
//!
//! A job writes both the pattern and the line, and a search holds the thread
//! that serves every other job. A pattern that looks around or refers back to
//! a group needs an engine that backtracks, whose time has no bound of its
//! own, so its steps and its line have a limit. Every other pattern runs in
//! linear time.

use fancy_regex::{Error, RegexBuilder};

/// How often a search may backtrack.
const BACKTRACK_LIMIT: usize = 100_000;
/// The longest line in bytes that a backtracking pattern searches. One step
/// can read the rest of the line, so the steps alone do not bound the time.
const BACKTRACK_LINE: usize = 16 * 1024;

/// A compiled pattern.
pub(crate) enum LinePattern {
    Linear(regex::Regex),
    Backtracking(fancy_regex::Regex),
}

impl LinePattern {
    pub(crate) fn new(pattern: &str) -> Result<Self, Box<Error>> {
        if let Ok(linear) = regex::Regex::new(pattern) {
            return Ok(Self::Linear(linear));
        }
        let mut builder = RegexBuilder::new(pattern);
        let built = builder.backtrack_limit(BACKTRACK_LIMIT).build();
        Ok(Self::Backtracking(built.map_err(Box::new)?))
    }

    /// The number of groups with the whole match.
    pub(crate) fn groups(&self) -> usize {
        match self {
            Self::Linear(regex) => regex.captures_len(),
            Self::Backtracking(regex) => regex.captures_len(),
        }
    }

    /// The text of each group in the first match, empty for a group that took
    /// no part. A line that is too long for the pattern has no match.
    ///
    /// # Errors
    ///
    /// Fails when the search backtracks over the limit.
    pub(crate) fn captures<'a>(&self, line: &'a str) -> Result<Option<Vec<&'a str>>, Box<Error>> {
        match self {
            Self::Linear(regex) => Ok(regex.captures(line).map(|found| {
                let groups = found.iter();
                groups.map(|g| g.map_or("", |g| g.as_str())).collect()
            })),
            Self::Backtracking(_) if line.len() > BACKTRACK_LINE => Ok(None),
            Self::Backtracking(regex) => Ok(regex.captures(line)?.map(|found| {
                let groups = found.iter();
                groups.map(|g| g.map_or("", |g| g.as_str())).collect()
            })),
        }
    }
}
