//! The ASCII shortcut of .NET's culture-sensitive search:
//! `CompareInfo.IndexOfOrdinalHelper` (`CompareInfo.Icu.cs`, release/8.0,
//! lines 227-326). It compares UTF-16 units ordinally and hands the search to
//! ICU as soon as a character that collation can treat differently is near.

/// The result of the shortcut.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The ordinal comparison decided: the start of the match, or none.
    Found(Option<usize>),
    /// The search goes to ICU.
    Native,
}

/// One start position compared.
enum Step {
    Match,
    Mismatch,
    Native,
}

/// `s_nonSpecialAsciiChars` (`CompareInfo.Icu.cs:16-17`): tab, vertical tab,
/// form feed and printable ASCII. For a unit below 0x80 this is also the
/// complement of `HighCharTable` (`CompareInfo.Icu.cs:923-1052`).
pub(crate) fn plain(unit: u16) -> bool {
    matches!(unit, 0x09 | 0x0B | 0x0C | 0x20..=0x7E)
}

/// Runs the shortcut. `target` is not empty and holds only plain units.
pub(crate) fn search(source: &[u16], target: &[u16], first: bool) -> Outcome {
    if target.len() > source.len() {
        return if source.iter().copied().all(plain) {
            Outcome::Found(None)
        } else {
            Outcome::Native
        };
    }
    let last = source.len() - target.len();
    if first {
        scan(source, target, 0..=last)
    } else {
        scan(source, target, (0..=last).rev())
    }
}

fn scan(source: &[u16], target: &[u16], starts: impl Iterator<Item = usize>) -> Outcome {
    for start in starts {
        match compare(source, target, start) {
            Step::Match => return Outcome::Found(Some(start)),
            Step::Native => return Outcome::Native,
            Step::Mismatch => {}
        }
    }
    Outcome::Found(None)
}

/// Compares the target at one start position (`CompareInfo.Icu.cs:273-305`).
fn compare(source: &[u16], target: &[u16], start: usize) -> Step {
    for (offset, &wanted) in target.iter().enumerate() {
        let at = start + offset;
        let unit = source[at];
        if !plain(unit) {
            return Step::Native;
        }
        if unit != wanted {
            // A non-ASCII unit after the mismatch can combine with it.
            return if non_ascii_at(source, at + 1) {
                Step::Native
            } else {
                Step::Mismatch
            };
        }
    }
    // A non-ASCII unit after the match can combine with its last unit.
    if non_ascii_at(source, start + target.len()) {
        Step::Native
    } else {
        Step::Match
    }
}

fn non_ascii_at(source: &[u16], at: usize) -> bool {
    source.get(at).is_some_and(|&unit| unit >= 0x80)
}
