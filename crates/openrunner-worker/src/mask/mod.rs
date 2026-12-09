//! The secret masker of the runner (`Sdk/DTLogging/Logging/SecretMasker.cs`,
//! `ValueSecret.cs`, `RegexSecret.cs`): every match of a secret value, of an
//! encoding of one, or of a regex mask hint becomes `***`.
//!
//! Positions are byte offsets in UTF-8 text. For well-formed text they mark
//! the same characters as the UTF-16 positions of the runner.

pub(crate) mod encode;
mod pattern;
mod sources;
mod words;

#[cfg(test)]
mod json16;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashSet;

pub use pattern::Refusal;

/// A secret that could not be added. No variant carries the secret.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("a regex mask hint was refused: {0}")]
    Regex(#[from] Refusal),
    #[error("the culture-sensitive search of a PowerShell encoder failed: {0}")]
    Search(#[from] openrunner_icu::Error),
}

/// The secrets of one job. It does not implement `Debug`, because its
/// fields hold the secrets.
#[derive(Default)]
pub struct SecretMasker {
    /// Values added with `add_value`, before encoding
    /// (`m_originalValueSecrets`).
    originals: HashSet<String>,
    /// The values and their encodings (`m_valueSecrets`).
    values: HashSet<String>,
    /// The regex mask hints (`m_regexSecrets`), by pattern text.
    patterns: HashSet<String>,
    regexes: Vec<regex::Regex>,
}

impl SecretMasker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a value and its eleven encodings (`SecretMasker.AddValue` with
    /// the encoders of `HostContext.cs:103-113`). An empty value, an empty
    /// encoding and a value added before are skipped.
    ///
    /// # Errors
    ///
    /// Fails when the search of a PowerShell encoder fails; nothing is added
    /// then.
    pub fn add_value(&mut self, value: &str) -> Result<(), Error> {
        if value.is_empty() || self.originals.contains(value) {
            return Ok(());
        }
        let encodings = encode::all(value)?;
        self.originals.insert(value.to_owned());
        self.values.insert(value.to_owned());
        self.values.extend(
            encodings
                .into_iter()
                .filter(|encoding| !encoding.is_empty()),
        );
        Ok(())
    }

    /// Adds a regex mask hint (`SecretMasker.AddRegex`). An empty pattern
    /// and a pattern added before are skipped.
    ///
    /// # Errors
    ///
    /// Refuses a pattern that does not compile, that compiles larger than
    /// the size limit, or that uses a construct whose .NET meaning the
    /// masker does not reproduce; nothing is added then.
    pub fn add_regex(&mut self, pattern: &str) -> Result<(), Error> {
        if pattern.is_empty() || self.patterns.contains(pattern) {
            return Ok(());
        }
        let regex = pattern::compile(pattern)?;
        self.patterns.insert(pattern.to_owned());
        self.regexes.push(regex);
        Ok(())
    }

    /// The input with every secret replaced by `***`
    /// (`SecretMasker.MaskSecrets`). Overlapping and touching matches
    /// become one `***`; a zero-length regex match inserts one.
    #[must_use]
    pub fn mask<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let found = self.positions(input);
        if found.is_empty() {
            return Cow::Borrowed(input);
        }
        Cow::Owned(replace(input, &merge(found)))
    }

    /// The start and end of every match, unmerged.
    fn positions(&self, input: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        if !self.regexes.is_empty() {
            let haystack = pattern::stand_in(input);
            for regex in &self.regexes {
                regex_positions(regex, &haystack, input, &mut found);
            }
        }
        for value in &self.values {
            value_positions(value, input, &mut found);
        }
        found
    }
}

/// The offset of the character after the one at `at`, or `at + 1` at the
/// end: the runner restarts each search one unit after the last match.
fn next_start(text: &str, at: usize) -> usize {
    at + text
        .get(at..)
        .and_then(|rest| rest.chars().next())
        .map_or(1, char::len_utf8)
}

/// `RegexSecret.GetPositions`: a search of the stand-in copy from every match
/// start plus one, as long as the start is inside the input. A match edge
/// inside a character of the input, which the runner would cut in half,
/// moves out to the edge of the character.
fn regex_positions(
    regex: &regex::Regex,
    haystack: &str,
    input: &str,
    found: &mut Vec<(usize, usize)>,
) {
    let mut start = 0;
    while start < haystack.len() {
        let Some(matched) = regex.find_at(haystack, start) else {
            return;
        };
        found.push((
            input.floor_char_boundary(matched.start()),
            input.ceil_char_boundary(matched.end()),
        ));
        start = next_start(haystack, matched.start());
    }
}

/// `ValueSecret.GetPositions`: an ordinal search from every match start plus
/// one, so matches may overlap.
fn value_positions(value: &str, input: &str, found: &mut Vec<(usize, usize)>) {
    let mut start = 0;
    while let Some(offset) = input.get(start..).and_then(|rest| rest.find(value)) {
        let at = start + offset;
        found.push((at, at + value.len()));
        start = next_start(input, at);
    }
}

/// Orders the matches by start (a stable sort, as `OrderBy`) and joins a
/// match that starts at or before the end of the previous one to it.
fn merge(mut found: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    found.sort_by_key(|&(start, _)| start);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(found.len());
    for (start, end) in found {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn replace(input: &str, merged: &[(usize, usize)]) -> String {
    let mut output = String::with_capacity(input.len());
    let mut at = 0;
    for &(start, end) in merged {
        output.push_str(&input[at..start]);
        output.push_str("***");
        at = end;
    }
    output.push_str(&input[at..]);
    output
}
