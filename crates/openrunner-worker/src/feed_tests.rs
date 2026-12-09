//! Expected bytes come from the runner's own serializer
//! (`tests/fixtures/feed/`, `tools/expr-probe/FeedProbe.cs`).

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use super::*;

fn fixture(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/feed")
        .join(name);
    std::fs::read_to_string(path)
        .expect("read a feed fixture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

/// A case line: a string, `{"text", "times"}`, or an array of these joined.
fn line_of(part: &Value) -> String {
    match part {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().map(line_of).collect(),
        Value::Object(repeat) => {
            let text = repeat["text"].as_str().expect("a text");
            let times = repeat["times"].as_u64().expect("a count");
            text.repeat(usize::try_from(times).expect("a small count"))
        }
        other => panic!("not a case line: {other}"),
    }
}

/// The bytes of all fragments of the case `name`.
fn sent_bytes(frames: &[Value], name: &str) -> Vec<u8> {
    let frame = frames
        .iter()
        .find(|frame| frame["name"] == name)
        .expect("the frames of the case");
    frame["fragments"]
        .as_array()
        .expect("fragments")
        .iter()
        .flat_map(|fragment| {
            STANDARD
                .decode(fragment.as_str().expect("base64"))
                .expect("valid base64")
        })
        .collect()
}

/// The message of one case, through `kept` as the queue keeps each line.
fn message_of(case: &Value) -> String {
    let lines: Vec<String> = case["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .filter_map(|line| kept(&line_of(line)))
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    // Step ids reach the worker in the lower-case D form of
    // `job_message::guid`, as `Guid` reaches the runner's serializer.
    let step_id = case["stepId"]
        .as_str()
        .expect("a step id")
        .to_ascii_lowercase();
    let start_line = case["startLine"].as_i64().expect("an integer start line");
    message(&step_id, &lines, start_line)
}

#[test]
fn every_case_gives_the_bytes_the_runner_sends() {
    let frames = fixture("frames.jsonl");
    let cases = fixture("cases.jsonl");
    assert_eq!(cases.len(), frames.len());
    for case in &cases {
        let name = case["name"].as_str().expect("a name");
        let expected = sent_bytes(&frames, name);
        assert_eq!(
            message_of(case).as_bytes(),
            expected,
            "{name}: {}",
            String::from_utf8_lossy(&expected)
        );
    }
}

// A step id reaches the text through the same Json.NET string rules as a
// line (`JsonTextWriter.WriteValue(string)`), so a quote cannot end it.
#[test]
fn a_step_id_is_escaped_like_any_string() {
    let text = message("a\"b", &["x"], 1);
    assert!(text.contains("\n  \"stepId\": \"a\\\"b\",\n"), "{text}");
}

#[test]
fn an_empty_line_is_not_kept() {
    assert_eq!(kept(""), None);
    assert_eq!(kept(" ").as_deref(), Some(" "));
}

// `line.Length > 1024` counts UTF-16 units: 512 astral characters fill the
// limit exactly and stay whole; one more unit cuts the line.
#[test]
fn the_limit_counts_utf16_units() {
    let full = "😀".repeat(512);
    assert_eq!(kept(&full).as_deref(), Some(full.as_str()));
    let over = format!("{full}a");
    assert_eq!(kept(&over), Some(format!("{full}...")));
}
