//! Expected lines come from the probe recordings of a real process in
//! `tests/fixtures/output/`.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use super::*;

fn fixture(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/output")
        .join(name);
    std::fs::read_to_string(path)
        .expect("read an output fixture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn bytes_of_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("a hex byte"))
        .collect()
}

/// A write part: a hex string, or `{"hex", "times"}`.
fn part_bytes(part: &Value) -> Vec<u8> {
    match part {
        Value::String(hex) => bytes_of_hex(hex),
        Value::Object(repeat) => {
            let once = bytes_of_hex(repeat["hex"].as_str().expect("a hex string"));
            let times = repeat["times"].as_u64().expect("a count");
            once.repeat(usize::try_from(times).expect("a small count"))
        }
        other => panic!("not a write part: {other}"),
    }
}

/// The reads of a case: each write is one read.
fn writes(case: &Value) -> Vec<Vec<u8>> {
    case["writes"]
        .as_array()
        .expect("writes")
        .iter()
        .map(|write| {
            write
                .as_array()
                .expect("parts")
                .iter()
                .flat_map(part_bytes)
                .collect()
        })
        .collect()
}

fn lines_of<'a>(reads: impl IntoIterator<Item = &'a [u8]>) -> Vec<String> {
    let mut reader = LineReader::default();
    let mut lines = Vec::new();
    for read in reads {
        reader.read(read, &mut lines);
    }
    reader.finish(&mut lines);
    lines
}

/// The recorded lines of each case and stream.
fn recorded_lines() -> HashMap<(String, String), Vec<String>> {
    fixture("lines.jsonl")
        .iter()
        .map(|row| {
            let key = (
                row["name"].as_str().expect("a name").to_owned(),
                row["stream"].as_str().expect("a stream").to_owned(),
            );
            let lines = row["lines"]
                .as_array()
                .expect("lines")
                .iter()
                .map(|line| line.as_str().expect("a line").to_owned())
                .collect();
            (key, lines)
        })
        .collect()
}

/// The cases with the lines both streams gave; stdout and stderr are read
/// the same way, so a difference would break this test's premise.
fn cases() -> Vec<(String, Vec<Vec<u8>>, Vec<String>)> {
    let recorded = recorded_lines();
    fixture("cases.jsonl")
        .iter()
        .map(|case| {
            let name = case["name"].as_str().expect("a name").to_owned();
            let stdout = &recorded[&(name.clone(), "stdout".to_owned())];
            assert_eq!(
                stdout,
                &recorded[&(name.clone(), "stderr".to_owned())],
                "{name}"
            );
            (name, writes(case), stdout.clone())
        })
        .collect()
}

#[test]
fn every_case_reads_as_recorded() {
    let cases = cases();
    assert_eq!(cases.len() * 2, recorded_lines().len());
    let wrong: Vec<_> = cases
        .iter()
        .filter(|(_, reads, expected)| &lines_of(reads.iter().map(Vec::as_slice)) != expected)
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The cases written at once whose first read settles the encoding: four
/// bytes or more.
fn single_writes() -> Vec<(String, Vec<u8>, Vec<String>)> {
    cases()
        .into_iter()
        .filter(|(_, reads, _)| reads.len() == 1 && reads[0].len() >= 4)
        .map(|(name, mut reads, expected)| (name, reads.remove(0), expected))
        .collect()
}

#[test]
fn a_read_may_end_anywhere_after_the_encoding_is_settled() {
    let mut wrong = Vec::new();
    for (name, bytes, expected) in single_writes()
        .iter()
        .filter(|(_, bytes, _)| bytes.len() <= 64)
    {
        for at in 4..bytes.len() {
            if lines_of([&bytes[..at], &bytes[at..]]) != *expected {
                wrong.push(format!("{name} at {at}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn byte_by_byte_reads_after_the_first_four_bytes_read_alike() {
    let wrong: Vec<_> = single_writes()
        .into_iter()
        .filter(|(_, bytes, expected)| {
            let reads = std::iter::once(&bytes[..4]).chain(bytes[4..].chunks(1));
            lines_of(reads) != *expected
        })
        .map(|(name, _, _)| name)
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A pipe read never returns zero bytes before the end, so a read with no
/// bytes is no read: byte-by-byte reads with an empty read after each give
/// the recorded lines too.
#[test]
fn a_read_with_no_bytes_changes_nothing() {
    let wrong: Vec<_> = single_writes()
        .into_iter()
        .filter(|(_, bytes, expected)| {
            let rest = bytes[4..]
                .iter()
                .flat_map(|byte| -> [&[u8]; 2] { [std::slice::from_ref(byte), &[]] });
            lines_of(std::iter::once(&bytes[..4]).chain(rest)) != *expected
        })
        .map(|(name, _, _)| name)
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A line has no length limit: a line longer than a log block stays one
/// line.
#[test]
fn a_line_has_no_length_limit() {
    let bytes = vec![b'x'; 5 * 1024 * 1024];
    let lines = lines_of(bytes.chunks(4096));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].len(), bytes.len());
}

/// Hostile output of invalid UTF-8 in one-byte reads: each byte is one
/// U+FFFD (as `stray-continuation` records) and nothing waits for more.
#[test]
fn invalid_bytes_read_one_by_one_are_each_a_replacement() {
    let bytes = vec![0xFF; 100_000];
    let lines = lines_of(bytes.chunks(1));
    assert_eq!(lines, ["\u{FFFD}".repeat(bytes.len())]);
}

/// Each recording of one write is a file with the same text.
#[test]
fn the_text_of_a_file_has_the_recorded_lines() {
    let recorded: HashMap<String, Vec<String>> = fixture("lines.jsonl")
        .iter()
        .filter(|entry| entry["stream"] == "stdout")
        .map(|entry| {
            let lines = serde_json::from_value(entry["lines"].clone()).expect("lines");
            (entry["name"].as_str().expect("a name").to_owned(), lines)
        })
        .collect();
    let mut compared = 0;
    for case in fixture("cases.jsonl") {
        let writes = case["writes"].as_array().expect("writes");
        let [write] = writes.as_slice() else {
            continue;
        };
        let parts = write.as_array().expect("parts");
        let bytes: Vec<u8> = parts.iter().flat_map(part_bytes).collect();
        let text = file_text(&bytes).replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        let name = case["name"].as_str().expect("a name");
        assert_eq!(lines, recorded[name], "{name}");
        compared += 1;
    }
    assert!(compared > 30, "{compared}");
}

/// The bytes are what PowerShell writes with `>>`, with
/// `Out-File -Encoding utf8` and with `Add-Content`.
#[test]
fn the_text_of_a_file_follows_its_byte_order_mark() {
    let cases = [
        (
            "fffe41003d00e7000d000a0042003d0032000d000a00",
            "A=\u{e7}\r\nB=2\r\n",
        ),
        ("efbbbf413dc3a70d0a423d320d0a", "A=\u{e7}\r\nB=2\r\n"),
        ("413de70d0a423d320d0a", "A=\u{FFFD}\r\nB=2\r\n"),
        ("feff0041003d", "A="),
        ("fffe000041000000", "A"),
        ("0000feff00000041", "A"),
        ("fffe41003dd8", "A\u{FFFD}"),
        ("fffe410042", "A\u{FFFD}"),
        ("41c3", "A\u{FFFD}"),
        ("", ""),
        ("41", "A"),
    ];
    for (hex, expected) in cases {
        assert_eq!(file_text(&bytes_of_hex(hex)), expected, "{hex}");
    }
}

/// Hostile UTF-16 output of high surrogates only: each is one U+FFFD (as
/// `utf16le-lone-high` and `utf16le-high-at-end` record).
#[test]
fn high_surrogates_alone_are_each_a_replacement() {
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend([0x3D, 0xD8].repeat(50_000));
    let reads = std::iter::once(&bytes[..4]).chain(bytes[4..].chunks(3));
    assert_eq!(lines_of(reads), ["\u{FFFD}".repeat(50_000)]);
}
