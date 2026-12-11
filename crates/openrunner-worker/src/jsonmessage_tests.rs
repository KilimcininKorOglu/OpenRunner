use base64::Engine as _;

use super::*;
use crate::reference::{DEFAULT_TAG_LINE, pull};

/// `docker pull busybox:1` against a stand-in engine that answered with a
/// crafted status and body for each case
/// (`tools/capture/docker_pullprobe.py`); the first line names the client.
const STREAMS: &str = include_str!("../../../tests/fixtures/docker/pull-streams.jsonl");
/// The recorded docker commands of a job and the engine API exchanges
/// behind them, with real pulls from Docker Hub (`tools/capture/docker_sequence.sh`).
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");
const EXCHANGES: &str = include_str!("../../../tests/fixtures/docker/exchanges.jsonl");

/// The line `docker pull` prints after a whole answer to the pull of `busybox:1`.
const PROBE_REFERENCE: &str = "docker.io/library/busybox:1\n";

fn json_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn text(value: &serde_json::Value) -> &str {
    value.as_str().expect("a string")
}

/// The stdout, stderr and exit code of `docker pull` for `body` when the answer
/// arrives in parts of `size` bytes; `reference` is the last stdout line
/// of a whole answer.
fn print(body: &[u8], size: usize, reference: &str) -> (String, String, i64) {
    let mut display = PullDisplay::new();
    let mut stdout = String::new();
    let mut result = Ok(());
    for part in body.chunks(size) {
        result = display.push(part, &mut stdout);
        if result.is_err() {
            break;
        }
    }
    match result.and_then(|()| display.finish(&mut stdout)) {
        Ok(()) => (stdout + reference, String::new(), 0),
        Err(PullError::Cli(error)) if error.is_empty() => (stdout, String::new(), 1),
        Err(PullError::Cli(error)) => (stdout, format!("{error}\n"), 1),
        Err(error) => panic!("{error}"),
    }
}

fn check_case(case: &serde_json::Value, size: usize) {
    let name = text(&case["case"]);
    let body = base64::engine::general_purpose::STANDARD
        .decode(text(&case["body"]))
        .expect("base64");
    let size = size.min(body.len()).max(1);
    let (stdout, stderr, code) = print(&body, size, PROBE_REFERENCE);
    assert_eq!(
        stdout,
        text(&case["stdout"]),
        "stdout of {name:?} in {size}"
    );
    assert_eq!(
        stderr,
        text(&case["stderr"]),
        "stderr of {name:?} in {size}"
    );
    assert_eq!(
        Some(code),
        case["code"].as_i64(),
        "code of {name:?} in {size}"
    );
}

/// Every answer with status 200: the recorded stdout and
/// stderr, and its exit code, for the whole body at once and for the body
/// one byte at a time. The answers with an error status are read by the
/// engine client before any display.
#[test]
fn every_crafted_answer_prints_as_the_docker_cli_printed_it() {
    let cases = json_lines(STREAMS);
    assert_eq!(cases[0]["client"]["GoVersion"], "go1.27.4");
    let (shown, errors): (Vec<_>, Vec<_>) =
        cases[1..].iter().partition(|case| case["status"] == 200);
    for case in &shown {
        check_case(case, usize::MAX);
        check_case(case, 1);
    }
    assert_eq!(shown.len(), 208);
    assert_eq!(errors.len(), 8);
}

/// The successful pulls of the recorded sequence went to Docker Hub. The
/// recorder kept each answer as its parsed messages, so they are written
/// back one per line, as the engine sends them.
#[test]
fn the_recorded_hub_pulls_print_the_recorded_stdout() {
    let commands = json_lines(COMMANDS);
    let pulls = commands
        .iter()
        .filter(|command| command["args"][1] == "pull");
    let exchanges = json_lines(EXCHANGES);
    let answers = exchanges
        .iter()
        .filter(|exchange| text(&exchange["request"]["path"]).ends_with("/images/create"));
    let mut printed = 0;
    for (command, exchange) in pulls.zip(answers) {
        if exchange["response"]["status"] != 200 {
            continue;
        }
        let image = text(&command["args"][2]);
        let reference = pull(image).expect("an accepted reference");
        let mut body = Vec::new();
        for message in exchange["response"]["body"]["stream"]
            .as_array()
            .expect("messages")
        {
            body.extend_from_slice(message.to_string().as_bytes());
            body.push(b'\n');
        }
        let (stdout, stderr, code) =
            print(&body, body.len(), &format!("{}\n", reference.reference));
        let first = if reference.default_tag {
            format!("{DEFAULT_TAG_LINE}\n")
        } else {
            String::new()
        };
        assert_eq!(first + &stdout, text(&command["stdout"]), "{image:?}");
        assert_eq!((stderr.as_str(), code), ("", 0), "{image:?}");
        printed += 1;
    }
    assert_eq!(printed, 5);
}

/// The answer can stop at any byte: every crafted answer of up to 256
/// bytes, split in two at each byte, prints the recorded output.
#[test]
fn a_split_anywhere_prints_the_same() {
    let cases = json_lines(STREAMS);
    let mut checked = 0;
    for case in cases[1..].iter().filter(|case| case["status"] == 200) {
        let name = text(&case["case"]);
        let body = base64::engine::general_purpose::STANDARD
            .decode(text(&case["body"]))
            .expect("base64");
        if body.len() > 256 {
            continue;
        }
        for split in 1..body.len() {
            let (first, second) = body.split_at(split);
            let mut display = PullDisplay::new();
            let mut stdout = String::new();
            let result = display
                .push(first, &mut stdout)
                .and_then(|()| display.push(second, &mut stdout))
                .and_then(|()| display.finish(&mut stdout));
            let stderr = match result {
                Ok(()) => {
                    stdout.push_str(PROBE_REFERENCE);
                    String::new()
                }
                Err(PullError::Cli(error)) if error.is_empty() => error,
                Err(error) => format!("{error}\n"),
            };
            assert_eq!(stdout, text(&case["stdout"]), "{name:?} split at {split}");
            assert_eq!(stderr, text(&case["stderr"]), "{name:?} split at {split}");
        }
        checked += 1;
    }
    assert_eq!(checked, 205);
}
