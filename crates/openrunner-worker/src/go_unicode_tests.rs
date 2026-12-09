use super::*;

/// Lower cases from the `_CaseRanges` lines of go1.27.4
/// `src/unicode/tables.go`: a delta range, an `UpperLower` range at both
/// offsets, a lower case with delta 0, and the characters whose deltas take
/// them out of their script.
#[test]
fn lower_case_follows_go_case_ranges() {
    let cases = [
        ('A', 'a'),
        ('\u{100}', '\u{101}'),
        ('\u{101}', '\u{101}'),
        ('\u{12e}', '\u{12f}'),
        ('\u{130}', 'i'),
        ('\u{17f}', '\u{17f}'),
        ('\u{e7}', '\u{e7}'),
        ('\u{3a3}', '\u{3c3}'),
        ('\u{212a}', 'k'),
        ('\u{a7dc}', '\u{19b}'),
        ('\u{1e900}', '\u{1e922}'),
    ];
    for (upper, lower) in cases {
        assert_eq!(to_lower(upper), lower, "{upper:?}");
    }
}

/// Unicode 18 gives these characters lower cases; the Unicode 17 tables of
/// go1.27.4 hold no range for them, so Go leaves them as they are.
#[test]
fn characters_newer_than_go_tables_stay() {
    for character in [
        '\u{a7dd}',
        '\u{a7e2}',
        '\u{ab6c}',
        '\u{ab6d}',
        '\u{1df40}',
        '\u{1df7e}',
    ] {
        assert_eq!(to_lower(character), character, "{character:?}");
    }
}
