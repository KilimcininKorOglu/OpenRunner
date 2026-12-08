//! The culture-sensitive `String.IndexOf(string)` and
//! `String.LastIndexOf(string)` of .NET on Linux with the root culture, as
//! the runner's PowerShell value encoders call them. The ASCII shortcut of
//! .NET is ported; every other search goes to a statically linked ICU4C with
//! the collator, break rules and search object .NET uses.
//!
//! Texts and results are in UTF-16 units, as .NET counts them.

mod native;
mod ordinal;

use std::fmt;

/// A search that could not run. No variant carries the searched text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The target holds a unit outside printable ASCII, tab, vertical tab and
    /// form feed. .NET sends such a target to ICU even for an empty source,
    /// a path this crate does not port.
    UnsupportedTarget,
    /// A text is longer than the 32-bit lengths of ICU.
    TooLong,
    /// ICU failed with this `UErrorCode`.
    Icu(i32),
    /// ICU returned an index below -1.
    UnexpectedIndex(i32),
    /// A search panicked while it held the shared ICU search object.
    Poisoned,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnsupportedTarget => {
                f.write_str("the search target holds a character outside printable ASCII, tab, vertical tab and form feed")
            }
            Error::TooLong => f.write_str("the text is longer than ICU can search"),
            Error::Icu(code) => write!(f, "ICU failed with error code {code}"),
            Error::UnexpectedIndex(index) => write!(f, "ICU returned the index {index}"),
            Error::Poisoned => f.write_str("an earlier search panicked while it held the ICU search object"),
        }
    }
}

impl std::error::Error for Error {}

/// `source.IndexOf(target)`: the UTF-16 index of the first match, or `None`.
///
/// # Errors
///
/// The target holds a unit outside the ASCII shortcut, a text is too long for
/// ICU, or ICU fails.
pub fn index_of(source: &[u16], target: &[u16]) -> Result<Option<usize>, Error> {
    search(source, target, true)
}

/// `source.LastIndexOf(target)`: the UTF-16 index of the last match, or
/// `None`. A match of zero length at the end reports `source.len()`.
///
/// # Errors
///
/// The target holds a unit outside the ASCII shortcut, a text is too long for
/// ICU, or ICU fails.
pub fn last_index_of(source: &[u16], target: &[u16]) -> Result<Option<usize>, Error> {
    search(source, target, false)
}

/// The major and minor version of the linked ICU.
#[must_use]
pub fn icu_version() -> (u8, u8) {
    native::version()
}

fn search(source: &[u16], target: &[u16], first: bool) -> Result<Option<usize>, Error> {
    // An empty target matches at the start, or at the end for the last match
    // (`CompareInfo.cs:963-966`, `1341-1344`).
    if target.is_empty() {
        return Ok(Some(if first { 0 } else { source.len() }));
    }
    if !target.iter().copied().all(ordinal::plain) {
        return Err(Error::UnsupportedTarget);
    }
    match ordinal::search(source, target, first) {
        ordinal::Outcome::Found(found) => Ok(found),
        ordinal::Outcome::Native => position(native::find(source, target, first)?),
    }
}

fn position(index: i32) -> Result<Option<usize>, Error> {
    if index == native::DONE {
        return Ok(None);
    }
    usize::try_from(index)
        .map(Some)
        .map_err(|_| Error::UnexpectedIndex(index))
}

#[cfg(test)]
mod tests;
