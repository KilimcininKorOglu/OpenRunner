use super::{same_text, value};

/// The block of `texts`: a zero after each one and one more at the end.
fn block(texts: &[&str]) -> Vec<u16> {
    let mut units = Vec::new();
    for text in texts {
        units.extend(text.encode_utf16());
        units.push(0);
    }
    units.push(0);
    units
}

#[test]
fn value_of_a_variable_is_the_text_after_the_first_equals_sign() {
    let block = block(&[
        "PATH=C:\\bin",
        "RUNNER_TRACKING_ID=github_1=2",
        "TEMP=C:\\t",
    ]);
    assert_eq!(
        value(&block, "RUNNER_TRACKING_ID").as_deref(),
        Some("github_1=2")
    );
    assert_eq!(value(&block, "MISSING"), None);
}

#[test]
fn name_of_a_variable_is_found_in_any_case() {
    let block = block(&["Runner_Tracking_Id=one"]);
    assert_eq!(value(&block, "RUNNER_TRACKING_ID").as_deref(), Some("one"));
}

#[test]
fn last_variable_of_a_name_counts() {
    let block = block(&["NAME=first", "name=second"]);
    assert_eq!(value(&block, "NAME").as_deref(), Some("second"));
}

#[test]
fn text_without_a_name_is_no_variable() {
    // The current directory of a drive is kept as a text that starts with
    // the equals sign.
    let block = block(&["=C:=C:\\work", "NAME=value"]);
    assert_eq!(value(&block, ""), None);
    assert_eq!(value(&block, "C:"), None);
    assert_eq!(value(&block, "NAME").as_deref(), Some("value"));
}

#[test]
fn text_after_the_end_of_the_block_is_not_read() {
    let mut units = block(&["FIRST=1"]);
    units.extend("RUNNER_TRACKING_ID=left over".encode_utf16());
    units.push(0);
    assert_eq!(value(&units, "FIRST").as_deref(), Some("1"));
    assert_eq!(value(&units, "RUNNER_TRACKING_ID"), None);
    assert_eq!(value(&[], "FIRST"), None);
    assert_eq!(value(&[0, 0], "FIRST"), None);
}

/// Pairs of texts and whether each pair is equal.
const PAIRS: &[(&str, &str, bool)] = &[
    ("runner_tracking_id", "RUNNER_TRACKING_ID", true),
    ("RUNNER_TRACK\u{131}NG_ID", "RUNNER_TRACKING_ID", false),
    ("\u{17f}", "S", false),
    ("\u{212a}", "k", false),
    ("\u{df}", "SS", false),
    ("\u{1c5}", "\u{1c4}", true),
    ("\u{1c5}", "\u{1c6}", true),
    ("\u{130}", "i", false),
    ("\u{b5}", "\u{39c}", true),
    ("\u{390}", "\u{390}", true),
    ("\u{10428}", "\u{10400}", true),
    ("a", "b", false),
];

#[test]
fn texts_are_equal_without_regard_to_the_case_of_their_letters() {
    for (left, right, equal) in PAIRS {
        assert_eq!(same_text(left, right), *equal, "{left:?} and {right:?}");
        assert_eq!(same_text(right, left), *equal, "{right:?} and {left:?}");
    }
}
