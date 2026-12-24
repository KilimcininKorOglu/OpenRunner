//! The patterns of the problem matchers.
//!
//! A job writes both the pattern and the line, and a search holds the thread
//! that serves every other job. A pattern that looks around or refers back to
//! a group needs an engine that backtracks, whose time has no bound of its
//! own, so its steps have a limit. One step can read the rest of the line, so
//! a search in a very long line can still take seconds. Every other pattern
//! runs in linear time.

use std::iter::Peekable;
use std::str::Chars;

use fancy_regex::{Error, RegexBuilder};

/// How often a search may backtrack.
const BACKTRACK_LIMIT: usize = 100_000;

/// `\b` and `\B` for the engine that runs in linear time.
const LINEAR_BOUNDARIES: [&str; 2] = [r"(?-u:\b)", r"(?-u:\B)"];
/// `\b` and `\B` for the engine that backtracks, which has no ASCII form.
const BACKTRACKING_BOUNDARIES: [&str; 2] = [
    "(?:(?<=[0-9A-Z_a-z\u{130}])(?![0-9A-Z_a-z\u{130}])|(?<![0-9A-Z_a-z\u{130}])(?=[0-9A-Z_a-z\u{130}]))",
    "(?:(?<=[0-9A-Z_a-z\u{130}])(?=[0-9A-Z_a-z\u{130}])|(?<![0-9A-Z_a-z\u{130}])(?![0-9A-Z_a-z\u{130}]))",
];

/// A compiled pattern.
pub(crate) enum LinePattern {
    Linear(regex::Regex),
    Backtracking(fancy_regex::Regex),
}

impl LinePattern {
    pub(crate) fn new(pattern: &str) -> Result<Self, Box<Error>> {
        if let Ok(linear) = regex::Regex::new(&with_ascii_classes(pattern, LINEAR_BOUNDARIES)) {
            return Ok(Self::Linear(linear));
        }
        let mut builder = RegexBuilder::new(&with_ascii_classes(pattern, BACKTRACKING_BOUNDARIES));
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
    /// no part.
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
            Self::Backtracking(regex) => Ok(regex.captures(line)?.map(|found| {
                let groups = found.iter();
                groups.map(|g| g.map_or("", |g| g.as_str())).collect()
            })),
        }
    }
}

/// `pattern` with character classes that hold only ASCII, except for the word
/// character U+0130. A `[` inside a set is a plain character, and `-[` takes
/// the next set away from the one around it.
fn with_ascii_classes(pattern: &str, boundaries: [&str; 2]) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut depth = 0_usize;
    while let Some(c) = chars.next() {
        match c {
            '\\' => push_escape(&mut out, chars.next(), depth > 0, boundaries),
            '[' if depth == 0 => {
                depth = 1;
                open_set(&mut out, &mut chars);
            }
            '[' => out.push_str(r"\["),
            '-' if depth > 0 && chars.next_if_eq(&'[').is_some() => {
                depth += 1;
                out.push_str("--");
                open_set(&mut out, &mut chars);
            }
            ']' => {
                depth = depth.saturating_sub(1);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Writes the start of a set, where a `]` is a plain character.
fn open_set(out: &mut String, chars: &mut Peekable<Chars<'_>>) {
    out.push('[');
    if chars.next_if_eq(&'^').is_some() {
        out.push('^');
    }
    if chars.next_if_eq(&']').is_some() {
        out.push_str(r"\]");
    }
}

fn push_escape(out: &mut String, escaped: Option<char>, in_set: bool, boundaries: [&str; 2]) {
    let text = match escaped {
        Some('d') => "[0-9]",
        Some('D') => "[^0-9]",
        Some('w') => "[0-9A-Z_a-z\u{130}]",
        Some('W') => "[^0-9A-Z_a-z\u{130}]",
        Some('s') => r"[\t-\r\x20]",
        Some('S') => r"[^\t-\r\x20]",
        Some('b' | 'B') if !in_set => boundaries[usize::from(escaped == Some('B'))],
        other => {
            out.push('\\');
            out.extend(other);
            return;
        }
    };
    out.push_str(text);
}
