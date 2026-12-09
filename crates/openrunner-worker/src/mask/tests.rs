//! Expected values come from the probe's recordings of the runner's own
//! masker (`tests/fixtures/masking/`) and from the runner source.

use std::path::PathBuf;

use openrunner_protocol::github::Secret;
use openrunner_protocol::job_message::{Endpoint, JobBody, MaskHint, VariableValue};

use super::json16::Json;
use super::{Error, Refusal, SecretMasker, encode, pattern, words};

/// Rows of `results.jsonl` (1-based) the runner accepts and the masker
/// refuses, because the regex crate reads the construct differently or not
/// at all: `$` (41), `\<` (42), `a{` (43), `{,2}` (44), class subtraction
/// (45), lookahead (46), backreference (47), `\Z` (48), a surrogate escape
/// (54), `\p{}` (56, 90), `(?x)` (59), non-ASCII literals (73, 74), class
/// operators (81, 83), a POSIX class (84), `(?m)` (96), `(?s)` (97), an
/// octal escape (100) and `\w` in a negated class (114).
const REFUSED_HERE: [usize; 21] = [
    41, 42, 43, 44, 45, 46, 47, 48, 54, 56, 59, 73, 74, 81, 83, 84, 90, 96, 97, 100, 114,
];

/// Rows where the masker hides more than the runner: `\w` holds U+200C in
/// the regex crate (49), `(?i)` folds U+017F to `s` with Unicode simple case
/// folding (68, 75), and a match that starts or ends between the two halves
/// of a surrogate pair covers the whole character (52, 112, 113).
const HIDES_MORE: [usize; 6] = [49, 52, 68, 75, 112, 113];

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/masking")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn text(units: &[u16]) -> String {
    String::from_utf16(units).expect("well-formed UTF-16")
}

/// The runner's result with a half character completed from the value, as
/// the masker keeps the whole character where the runner cuts a pair.
fn whole_characters(theirs: &[u16], value: &[u16]) -> Vec<u16> {
    let mut expected = theirs.to_vec();
    let low = |unit: u16| (0xDC00..=0xDFFF).contains(&unit);
    let high = |unit: u16| (0xD800..=0xDBFF).contains(&unit);
    if theirs.first().is_some_and(|&unit| low(unit)) && value.ends_with(theirs) {
        expected.insert(0, value[value.len() - theirs.len() - 1]);
    }
    if theirs.last().is_some_and(|&unit| high(unit)) && value.starts_with(theirs) {
        expected.push(value[theirs.len()]);
    }
    expected
}

#[test]
fn every_encoding_is_the_runners() {
    let mut whole = 0;
    for line in fixture("encode-results.jsonl").lines() {
        let row = Json::parse(line);
        let value = row.get("value").expect("value").text();
        let encodings = encode::all(&text(value)).expect("encodes");
        for (name, ours) in encode::NAMES.iter().zip(encodings) {
            let theirs = row.get(name).expect(name).text();
            let expected = whole_characters(theirs, value);
            whole += usize::from(expected != theirs);
            assert_eq!(utf16(&ours), expected, "{name} of {:?}", text(value));
        }
    }
    assert!(whole > 0, "the fixture cuts no surrogate pair");
}

/// `ampersand-search.txt` records U+102E0 as invisible between `&` and `+`.
/// The value holds an ordinal `&+` at its end, so the encoders take the `&+`
/// branch, and the culture-sensitive search finds `&+` first at unit 5. The
/// pre encoder keeps units 0..7, which end in the high surrogate of U+102E0;
/// the masker keeps all of it. The post encoder starts at unit 5 + 3.
#[test]
fn a_prefix_cut_inside_a_pair_keeps_the_whole_character() {
    let recorded = fixture("ampersand-search.txt");
    assert!(recorded.lines().any(|line| line == "between 102E0..102E0"));
    let encodings = encode::all("abcde&\u{102E0}+vwxyz&+").expect("encodes");
    assert_eq!(encodings[9], "abcde&\u{102E0}");
    assert_eq!(encodings[10], "+vwxyz&+");
}

/// A job body with the secrets of a probe case, as the job message carries
/// them.
fn body_for(case: &Json) -> JobBody {
    let secret = |units: Vec<u16>| Secret::new(text(&units));
    let variables = case.strings("variables").into_iter().enumerate();
    let values = case.strings("values").into_iter();
    JobBody {
        variables: variables
            .map(|(index, value)| (format!("V{index}"), VariableValue::Secret(secret(value))))
            .collect(),
        mask: case
            .strings("regexes")
            .into_iter()
            .map(|p| MaskHint::Regex(secret(p)))
            .collect(),
        endpoints: vec![Endpoint {
            name: None,
            url: None,
            scheme: None,
            parameters: values
                .map(|value| (String::from("P"), secret(value)))
                .collect(),
            data: Vec::new(),
        }],
        ..JobBody::default()
    }
}

fn masker_for(case: &Json) -> Result<SecretMasker, Error> {
    let mut masker = SecretMasker::for_job(&body_for(case), &[])?;
    for data in case.strings("commands") {
        masker.add_mask_command(&text(&data))?;
    }
    Ok(masker)
}

/// Which units of the input a masked text hides. The masked text is the
/// input with spans replaced by `***`, and these inputs hold no `*`.
fn hidden(input: &[u16], masked: &[u16]) -> Vec<bool> {
    let star = u16::from(b'*');
    assert!(!input.contains(&star), "the input holds a star");
    let mut hidden = vec![true; input.len()];
    let mut at = 0;
    for segment in masked.split(|&unit| unit == star).filter(|s| !s.is_empty()) {
        let offset = input[at..]
            .windows(segment.len())
            .position(|window| window == segment)
            .expect("each visible span is in the input");
        hidden[at + offset..at + offset + segment.len()].fill(false);
        at += offset + segment.len();
    }
    hidden
}

fn assert_hides_more(row: usize, input: &[u16], theirs: &[u16], ours: &[u16]) {
    let (theirs, ours) = (hidden(input, theirs), hidden(input, ours));
    for (index, (&they, &we)) in theirs.iter().zip(&ours).enumerate() {
        assert!(
            !they || we,
            "row {row}: unit {index} is hidden by the runner only"
        );
    }
}

/// Masks every input of an accepted row; returns whether a result differs.
fn check_inputs(number: usize, row: &Json, masker: &SecretMasker) -> bool {
    let inputs = row.get("inputs").expect("inputs").list();
    let results = row.get("masked").expect("masked").list();
    let mut differs = false;
    for (input, theirs) in inputs.iter().zip(results) {
        let ours = utf16(&masker.mask(&text(input.text())));
        differs |= ours != theirs.text();
        if HIDES_MORE.contains(&number) {
            assert_hides_more(number, input.text(), theirs.text(), &ours);
        } else {
            assert_eq!(
                ours,
                theirs.text(),
                "row {number}: {:?}",
                text(input.text())
            );
        }
    }
    differs
}

#[test]
fn every_masking_case_is_the_runners_or_a_listed_difference() {
    let results = fixture("results.jsonl");
    let rows = results.lines().count();
    let listed = REFUSED_HERE.iter().chain(&HIDES_MORE);
    assert!(
        listed.into_iter().all(|&row| row <= rows),
        "a listed row is missing"
    );
    for (index, line) in results.lines().enumerate() {
        let number = index + 1;
        let row = Json::parse(line);
        let case = row.get("case").expect("case");
        match (row.get("error"), masker_for(case)) {
            (Some(_), Err(Error::Regex(_))) => {
                assert!(
                    !REFUSED_HERE.contains(&number),
                    "row {number} is refused by both"
                );
            }
            (Some(_), outcome) => panic!("row {number}: the runner refuses: {:?}", outcome.err()),
            (None, Err(error)) => {
                assert!(REFUSED_HERE.contains(&number), "row {number}: {error}");
            }
            (None, Ok(masker)) => {
                assert!(!REFUSED_HERE.contains(&number), "row {number} is accepted");
                let differs = check_inputs(number, &row, &masker);
                assert_eq!(differs, HIDES_MORE.contains(&number), "row {number}");
            }
        }
    }
}

/// The inclusive UTF-16 unit ranges of a probe class recording.
fn unit_ranges(name: &str) -> Vec<(u16, u16)> {
    fixture(name)
        .lines()
        .map(|line| {
            let (start, end) = line.split_once("..").expect("a range");
            let unit = |hex| u16::from_str_radix(hex, 16).expect("hex");
            (unit(start), unit(end))
        })
        .collect()
}

#[test]
fn the_word_table_is_the_probe_recording() {
    assert_eq!(unit_ranges("word-characters.txt"), words::NET_WORD);
}

/// `\d`, `\D`, `\s` and `\S` are accepted on their own and in classes, so
/// on the stand-in copy each must match exactly the units .NET's matches:
/// a smaller set masks less through the class, a larger one through its
/// complement.
#[test]
fn digit_and_space_classes_match_the_units_dotnet_matches() {
    for (escape, name) in [
        (r"\d", "digit-characters.txt"),
        (r"\s", "space-characters.txt"),
    ] {
        let recorded = unit_ranges(name);
        let class = regex::Regex::new(&format!(r"\A{escape}\z")).expect("compiles");
        for unit in 0..=u16::MAX {
            let dotnet = recorded
                .iter()
                .any(|&(start, end)| (start..=end).contains(&unit));
            let ours = char::from_u32(u32::from(unit))
                .is_some_and(|c| class.is_match(&pattern::stand_in(&c.to_string())));
            assert_eq!(ours, dotnet, "{escape} U+{unit:04X}");
        }
    }
}

#[test]
fn every_dotnet_word_character_is_a_word_character_of_the_regex_crate() {
    for &(start, end) in words::NET_WORD {
        for unit in start..=end {
            let c = char::from_u32(u32::from(unit)).expect("no surrogate in the table");
            assert!(regex_syntax::is_word_character(c), "U+{unit:04X}");
            assert!(!pattern::needs_stand_in(c), "U+{unit:04X}");
        }
    }
}

/// A stand-in is, like a surrogate in .NET, no word, digit or space
/// character, and a character outside the BMP becomes two, one per UTF-16
/// unit.
#[test]
fn a_stand_in_keeps_the_length_and_is_no_word_digit_or_space() {
    let classes = regex::Regex::new(r"[\w\d\s]").expect("compiles");
    for original in ["\u{0488}", "\u{2167}", "\u{1F600}"] {
        let copy = pattern::stand_in(original);
        assert_ne!(copy, original);
        assert_eq!(copy.len(), original.len());
        assert_eq!(copy.chars().count(), original.encode_utf16().count());
        assert!(!classes.is_match(&copy), "{copy:?}");
        assert!(!copy.chars().any(words::net_word), "{copy:?}");
    }
}

#[test]
fn an_ascii_line_is_searched_as_it_is() {
    assert!(matches!(
        pattern::stand_in("tok tok"),
        std::borrow::Cow::Borrowed(_)
    ));
}

fn refusal(pattern: &str) -> Refusal {
    let mut masker = SecretMasker::new();
    let Err(Error::Regex(refusal)) = masker.add_regex(pattern) else {
        panic!("{pattern:?} is accepted");
    };
    assert!(masker.patterns.is_empty() && masker.regexes.is_empty());
    let messages = format!("{refusal} {refusal:?} {}", Error::Regex(refusal));
    assert!(!messages.contains("hiddenword"), "{messages}");
    refusal
}

/// The runner hides one half of the pair (rows 112 and 113); the owner's
/// decision is to hide the whole character, and nothing past it.
#[test]
fn a_match_edge_inside_a_pair_hides_the_whole_character() {
    for (pattern, input, expected) in [
        ("x.{2}", "xa\u{1F600}b", "***b"),
        ("[^a]y", "\u{1F600}y", "***"),
    ] {
        let mut masker = SecretMasker::default();
        masker.add_regex(pattern).expect("an allowed pattern");
        assert_eq!(masker.mask(input), expected, "{pattern:?}");
    }
}

#[test]
fn a_construct_outside_the_list_is_refused_without_the_pattern() {
    for pattern in [
        "hiddenword$",
        "(?m)^hiddenword",
        "(?s)hiddenword.",
        "(?-i)hiddenword",
        "(?U)hiddenword+",
        "\\p{L}hiddenword",
        "[[:alpha:]]hiddenword",
        "[a&&b]hiddenword",
        "[a-z--b]hiddenword",
        "[[a]]hiddenword",
        "[\\D]hiddenword",
        "\\Whiddenword",
        "[^\\w]hiddenword",
        "[^a\\w]hiddenword",
        "(?P<n>hiddenword)",
        "\\<hiddenword",
        "\\b{start}hiddenword",
        "hiddenword\\_",
        "\\x{41}hiddenword",
        "\\U00000041hiddenword",
        "h\u{e9}hiddenword",
        "[a-\u{e9}]hiddenword",
        "\\u00e9hiddenword",
    ] {
        assert!(
            matches!(refusal(pattern), Refusal::Construct(_)),
            "{pattern:?}"
        );
    }
}

#[test]
fn a_pattern_that_does_not_parse_is_refused() {
    for pattern in [
        "(hiddenword",
        "hiddenword{",
        "(?=hiddenword)",
        "(hiddenword)\\1",
        "\\141hiddenword",
    ] {
        assert_eq!(refusal(pattern), Refusal::Syntax, "{pattern:?}");
    }
}

#[test]
fn a_pattern_over_the_size_limit_is_refused() {
    assert_eq!(refusal("hiddenword(?:[a-z]{1000}){1000}"), Refusal::TooBig);
}

#[test]
fn a_large_value_masks_itself() {
    let value = "s3cret".repeat(200_000);
    let mut masker = SecretMasker::new();
    masker.add_value(&value).expect("adds");
    assert_eq!(masker.mask(&format!("<{value}>")), "<***>");
}

#[test]
fn a_line_without_secrets_is_not_copied() {
    let mut masker = SecretMasker::new();
    masker.add_value("s3cret").expect("adds");
    masker.add_regex("tok").expect("adds");
    assert!(matches!(
        masker.mask("no match"),
        std::borrow::Cow::Borrowed(_)
    ));
}

fn job() -> JobBody {
    let secret = |value: &str| VariableValue::Secret(Secret::new(value.to_owned()));
    JobBody {
        variables: vec![
            (
                "MY_SECRET".to_owned(),
                secret("  top secret value \n second line "),
            ),
            (
                "visible".to_owned(),
                VariableValue::Plain("plain-value".to_owned()),
            ),
            ("actions_step_debug".to_owned(), secret("stepdebugvalue")),
            (
                "Actions_Runner_Debug".to_owned(),
                secret("runnerdebugvalue"),
            ),
            (
                "SYSTEM.GITHUB.TOKEN".to_owned(),
                VariableValue::Plain("token-value".to_owned()),
            ),
        ],
        mask: vec![
            MaskHint::Regex(Secret::new("tok-[0-9]+".to_owned())),
            MaskHint::Variable("visible".to_owned()),
        ],
        endpoints: vec![Endpoint {
            name: Some("SystemVssConnection".to_owned()),
            url: None,
            scheme: Some("OAuth".to_owned()),
            parameters: vec![
                (
                    "AccessToken".to_owned(),
                    Secret::new("endpoint-value".to_owned()),
                ),
                ("Empty".to_owned(), Secret::new(String::new())),
            ],
            data: Vec::new(),
        }],
        ..JobBody::default()
    }
}

#[test]
fn a_job_masks_the_secrets_the_runner_adds() {
    let masker = SecretMasker::for_job(&job(), &["proxy-password"]).expect("builds");
    let cases = [
        // Worker.cs:160-171: the trimmed value and each trimmed line.
        ("[top secret value \n second line]", "[***]"),
        ("[second line]", "[***]"),
        // Worker.cs:27-31 leaves the debug variables unmasked.
        (
            "stepdebugvalue runnerdebugvalue",
            "stepdebugvalue runnerdebugvalue",
        ),
        // A plain variable is no secret, and a Variable hint is skipped.
        ("plain-value", "plain-value"),
        // Worker.cs:180-184: the regex and its text.
        ("tok-42 tok-[0-9]+", "*** ***"),
        // Worker.cs:195-204: each endpoint parameter.
        ("endpoint-value", "***"),
        // ExecutionContext.cs:1025-1027: base64("x-access-token:token-value").
        ("eC1hY2Nlc3MtdG9rZW46dG9rZW4tdmFsdWU=", "***"),
        // HostContext.cs:192-210: the proxy password.
        ("proxy-password", "***"),
    ];
    for (input, expected) in cases {
        assert_eq!(masker.mask(input), expected, "{input:?}");
    }
}

#[test]
fn a_job_with_a_refused_hint_fails() {
    let mut body = job();
    body.mask
        .push(MaskHint::Regex(Secret::new("hiddenword$".to_owned())));
    let Err(error) = SecretMasker::for_job(&body, &[]) else {
        panic!("the hint is accepted");
    };
    assert!(matches!(error, Error::Regex(Refusal::Construct(_))));
    assert!(!format!("{error} {error:?}").contains("hiddenword"));
}

#[test]
fn a_blank_add_mask_command_adds_nothing() {
    let mut masker = SecretMasker::new();
    for data in ["", "   ", "\u{85}\u{2028}"] {
        assert!(!masker.add_mask_command(data).expect("runs"), "{data:?}");
    }
    assert!(masker.originals.is_empty() && masker.values.is_empty());
}
