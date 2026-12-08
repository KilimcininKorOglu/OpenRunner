//! Expected values come from the .NET runtime: `search-corpus.tsv` and
//! `icu-version.txt` in `tests/fixtures/masking/` (written by
//! `tools/expr-probe`), and the .NET source lines each test cites.

use std::fs;

use super::ordinal::{self, Outcome};
use super::{Error, icu_version, index_of, last_index_of, native};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/masking");

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn dotnet(result: Result<Option<usize>, Error>) -> i64 {
    match result.unwrap() {
        None => -1,
        Some(index) => i64::try_from(index).unwrap(),
    }
}

/// Every line: the source in hex UTF-16 units, `IndexOf("&+")` and
/// `LastIndexOf("&")` as .NET returned them.
#[test]
fn every_corpus_line_gives_the_dotnet_results() {
    let corpus = fs::read_to_string(format!("{FIXTURES}/search-corpus.tsv")).unwrap();
    let (first, last) = (utf16("&+"), utf16("&"));
    let mut checked = 0;
    for (number, line) in corpus.lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        let source: Vec<u16> = fields[0]
            .split(' ')
            .map(|unit| u16::from_str_radix(unit, 16).unwrap())
            .collect();
        let index: i64 = fields[1].parse().unwrap();
        let last_index: i64 = fields[2].parse().unwrap();
        assert_eq!(
            dotnet(index_of(&source, &first)),
            index,
            "IndexOf, line {}: {}",
            number + 1,
            fields[0]
        );
        assert_eq!(
            dotnet(last_index_of(&source, &last)),
            last_index,
            "LastIndexOf, line {}: {}",
            number + 1,
            fields[0]
        );
        checked += 1;
    }
    assert!(checked > 0, "the corpus is empty");
}

/// `s_nonSpecialAsciiChars` (`CompareInfo.Icu.cs:16-17`), copied from the
/// source string.
#[test]
fn the_plain_units_are_the_dotnet_set() {
    let dotnet: Vec<u16> = utf16(
        "\t\u{b}\u{c} !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~",
    );
    for unit in 0..=u16::MAX {
        assert_eq!(ordinal::plain(unit), dotnet.contains(&unit), "{unit:#06x}");
    }
}

/// One case per branch of `IndexOfOrdinalHelper` (`CompareInfo.Icu.cs`).
/// With the targets "&" and "&+" the corpus cannot tell some branches from
/// ICU's own answer, so the shortcut is checked on its own here.
#[test]
fn the_shortcut_follows_the_dotnet_branches() {
    let cases = [
        // Lines 245-253: a target longer than the source.
        ("a", "&+", true, Outcome::Found(None)),
        ("\u{e9}", "&+", true, Outcome::Native),
        // Lines 283-284: a compared unit that is not plain.
        ("\u{e9}&", "&", true, Outcome::Native),
        ("a\u{7f}", "&", true, Outcome::Native),
        // Lines 292-294: a non-ASCII unit after a mismatch, and a mismatch
        // on the last unit, which has no unit after it.
        ("ab\u{e9}", "&+", true, Outcome::Native),
        ("ab", "&+", true, Outcome::Found(None)),
        // Lines 298-302: a non-ASCII unit after a match, and a match at the end.
        ("&\u{301}", "&", true, Outcome::Native),
        ("x&", "&", true, Outcome::Found(Some(1))),
        // Lines 256-271: the scan direction.
        ("&a&", "&", true, Outcome::Found(Some(0))),
        ("&a&", "&", false, Outcome::Found(Some(2))),
    ];
    for (source, target, first, outcome) in cases {
        assert_eq!(
            ordinal::search(&utf16(source), &utf16(target), first),
            outcome,
            "{source:?} {target:?} first={first}"
        );
    }
}

/// The corpus is only proof for the ICU release that produced it.
#[test]
fn the_linked_icu_is_the_release_the_probe_used() {
    let line = fs::read_to_string(format!("{FIXTURES}/icu-version.txt")).unwrap();
    // "libicu72 72.1-3+deb12u1": the Debian revision follows the dash.
    let package = line.split_whitespace().nth(1).unwrap();
    let upstream = package.split('-').next().unwrap();
    let (major, minor) = icu_version();
    assert_eq!(format!("{major}.{minor}"), upstream);
}

/// `CompareInfo.cs:963-966` and `1341-1344`.
#[test]
fn an_empty_target_matches_at_the_start_and_at_the_end() {
    let source = utf16("a\u{e9}b");
    assert_eq!(index_of(&source, &[]), Ok(Some(0)));
    assert_eq!(last_index_of(&source, &[]), Ok(Some(3)));
    assert_eq!(last_index_of(&[], &[]), Ok(Some(0)));
}

/// `CompareInfo.Icu.cs:245-253`: a target longer than a source without
/// special characters has no match, without ICU.
#[test]
fn an_empty_source_has_no_match() {
    assert_eq!(index_of(&[], &utf16("&+")), Ok(None));
    assert_eq!(last_index_of(&[], &utf16("&")), Ok(None));
}

/// The masker only searches for "&+" and "&"; any other unit would reach the
/// unported empty-source path of `pal_collation.c:957-966`.
#[test]
fn a_target_outside_the_ascii_shortcut_is_refused() {
    let source = utf16("x&+y");
    for target in ["\u{e9}", "a\nb", "\r", "\u{7f}", "\0", "&\u{ad}"] {
        assert_eq!(
            index_of(&source, &utf16(target)),
            Err(Error::UnsupportedTarget),
            "{target:?}"
        );
        assert_eq!(
            last_index_of(&source, &utf16(target)),
            Err(Error::UnsupportedTarget),
            "{target:?}"
        );
    }
}

#[test]
fn a_length_beyond_the_icu_range_is_refused() {
    let largest = usize::try_from(i32::MAX).unwrap();
    assert_eq!(native::icu_length(largest), Ok(i32::MAX));
    assert_eq!(native::icu_length(largest + 1), Err(Error::TooLong));
}
