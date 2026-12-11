//! Expected texts come from the probe recordings in `tests/fixtures/event/`:
//! `cases.tsv` holds the github context of each case in job message form,
//! and each `results-<machine>.jsonl` holds what the recorded program wrote
//! on that machine.

use std::path::PathBuf;

use openrunner_protocol::job_message::{ContextData, parse};
use serde_json::Value;

use super::*;

/// Cases whose job message the reader here takes differently from the
/// recording, so the writer never sees the recorded value: an integer
/// literal outside the signed 64-bit range reads as a float here, a decimal
/// text can round differently in the last bit, a number beyond the float
/// range refuses the message here, and so does a lone surrogate escape.
const READER_DIFFERENCES: [&str; 7] = [
    "big-integer",
    "float-digits",
    "integer-two-63",
    "integer-u64-max",
    "integer-below-int64",
    "float-overflow",
    "lone-surrogates",
];

/// The step id of the job message each case is put into.
const STEP_ID: &str = "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70";

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/event")
        .join(name);
    std::fs::read_to_string(path).expect("read an event fixture")
}

/// What a case gives: the file text (`None` when no file is written), or
/// the stage that failed with its message.
#[derive(Debug, PartialEq)]
enum Outcome {
    File(Option<String>),
    Failed {
        stage: &'static str,
        message: String,
    },
}

fn recorded(result: &Value) -> Outcome {
    if let Some(error) = result["error"].as_str() {
        let stage = match result["stage"].as_str() {
            Some("read") => "read",
            Some("write") => "write",
            other => panic!("unknown stage {other:?}"),
        };
        let (_, message) = error.split_once(": ").expect("a type and a message");
        return Outcome::Failed {
            stage,
            message: message.to_owned(),
        };
    }
    match &result["file"] {
        Value::Null => Outcome::File(None),
        Value::String(hex) => Outcome::File(Some(
            String::from_utf8(bytes_of(hex)).expect("a UTF-8 file"),
        )),
        other => panic!("unknown file value {other}"),
    }
}

fn bytes_of(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("a hex byte"))
        .collect()
}

/// A job message whose context data holds `github` as its text is written.
fn message(github: &str) -> String {
    format!(
        "{{\"steps\":[{{\"type\":\"action\",\"id\":\"{STEP_ID}\",\"condition\":\"success()\",\"reference\":{{\"type\":\"script\"}}}}],\"contextData\":{{\"github\":{github}}}}}"
    )
}

/// The `event` pair of a github dictionary, its key compared without ASCII
/// case.
fn event_pair(github: Option<&ContextData>) -> Option<&Option<ContextData>> {
    match github {
        Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => pairs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("event"))
            .map(|(_, value)| value),
        _ => None,
    }
}

fn outcome(github: &str, two_63: i64) -> Outcome {
    let body = match parse(&message(github)) {
        Ok(body) => body,
        Err(error) => {
            return Outcome::Failed {
                stage: "read",
                message: error.to_string(),
            };
        }
    };
    let github = body
        .context_data
        .first()
        .and_then(|(_, value)| value.as_ref());
    let Some(event) = event_pair(github) else {
        return Outcome::File(None);
    };
    match payload(event.as_ref(), two_63) {
        Ok(text) => Outcome::File(Some(text)),
        Err(error) => Outcome::Failed {
            stage: "write",
            message: error.to_string(),
        },
    }
}

/// Compares every case with the results file `results`. A refusal of the
/// reader here matches a recorded read failure by its stage only, since the
/// two messages come from different readers.
fn check(results: &str, two_63: i64) {
    let cases = fixture("cases.tsv");
    let results = fixture(results);
    let cases: Vec<&str> = cases.lines().filter(|line| !line.is_empty()).collect();
    let results: Vec<Value> = results
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect();
    assert_eq!(cases.len(), results.len());
    for (line, result) in cases.iter().zip(&results) {
        let (name, github) = line.split_once('\t').expect("a name and a context");
        assert_eq!(result["name"], name);
        if READER_DIFFERENCES.contains(&name) {
            continue;
        }
        match (outcome(github, two_63), recorded(result)) {
            (Outcome::Failed { stage: "read", .. }, Outcome::Failed { stage: "read", .. }) => {}
            (actual, expected) => assert_eq!(actual, expected, "case {name}"),
        }
    }
}

#[test]
fn every_case_matches_the_recording_of_an_arm64_machine() {
    check("results-aarch64.jsonl", i64::MAX);
}

#[test]
fn every_case_matches_the_recording_of_an_x86_64_machine() {
    check("results-x86_64.jsonl", i64::MIN);
}

#[test]
fn the_integer_for_two_63_matches_the_recording_of_the_build_machine() {
    check(
        &format!("results-{}.jsonl", std::env::consts::ARCH),
        TWO_63_INTEGER,
    );
}

#[test]
fn each_reader_difference_is_still_a_case() {
    let cases = fixture("cases.tsv");
    for name in READER_DIFFERENCES {
        assert!(
            cases
                .lines()
                .any(|line| line.starts_with(&format!("{name}\t"))),
            "{name}"
        );
    }
}

#[test]
fn the_writer_formats_float_digits_from_direct_numbers_like_the_recording() {
    let results = fixture("results-aarch64.jsonl");
    let Some(expected) = results
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| value["name"] == "float-digits")
    else {
        panic!("missing float-digits recording");
    };
    let literals = [
        "9007199254740993.0",
        "2.2250738585072011e-308",
        "0.1000000000000000055511151231257827021181583404541015625",
        "1.00000000000000011102230246251565404236316680908203125",
        "1.0000000000000002220446049250313080847263336181640625",
        "123.456e-2",
        "7.0e-10",
        "4.9406564584124654e-324",
        "2.4703282292062328e-324",
        "9.3e18",
        "-9.5e18",
    ];
    let mut numbers = Vec::with_capacity(literals.len());
    for text in literals {
        let Ok(number) = text.parse::<f64>() else {
            panic!("invalid float literal {text}");
        };
        numbers.push(Some(ContextData::Number(number)));
    }
    let data = ContextData::Array(numbers);
    assert_eq!(
        payload(Some(&data), TWO_63_INTEGER)
            .map(Some)
            .map(Outcome::File),
        Ok(recorded(&expected))
    );
}
