use std::os::unix::ffi::OsStrExt as _;

use openrunner_testkit::UnixScript;
use serde_json::Value;

use super::*;
use crate::api::tests::{decode, probe_status, text};
use crate::api::{request_target, request_url};
use crate::daemon::tests::header;

/// `docker pull busybox:1` against a stand-in engine that answered with a
/// crafted status and body for each case (`tools/capture/docker_pullprobe.py`).
const STREAMS: &str = include_str!("../../../tests/fixtures/docker/pull-streams.jsonl");
/// `docker pull` for each reference against a stand-in engine that answered
/// the pull with an empty stream (`tools/capture/docker_refprobe.py`).
const REFERENCES: &str = include_str!("../../../tests/fixtures/docker/references.jsonl");
/// The runner's commands and the engine exchanges behind them, with real
/// pulls from Docker Hub (`tools/capture/docker_sequence.sh`).
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");
const EXCHANGES: &str = include_str!("../../../tests/fixtures/docker/exchanges.jsonl");

/// The pull request of `busybox:1`.
const PROBE_PULL: &str = "POST /v1.57/images/create?fromImage=docker.io%2Flibrary%2Fbusybox&tag=1";

fn json_lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn ping() -> Vec<u8> {
    b"HTTP/1.1 200 OK\r\nApi-Version: 1.57\r\nContent-Length: 0\r\n\r\n".to_vec()
}

/// A JSON answer as the probes' Python server wrote it.
fn json_answer(code: u16, body: &[u8]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 ".to_vec();
    out.extend_from_slice(&probe_status(code));
    out.extend_from_slice(
        format!(
            "\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(body);
    out
}

/// What `pull` printed for `image`, the request lines after the ping, the
/// raw pull requests and the socket's name in a request URL.
struct Pulled {
    output: Output,
    lines: Vec<String>,
    raw: Vec<Vec<u8>>,
    host: Vec<u8>,
}

async fn run(image: &str, answer: Vec<u8>) -> Pulled {
    let script = UnixScript::start(vec![ping(), answer]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let mut printed = Vec::new();
    let mut output = pull(&daemon, image, &mut |part| printed.extend_from_slice(part)).await;
    assert!(output.stdout.is_empty(), "{image:?} kept stdout");
    output.stdout = printed;
    let mut lines = script.request_lines();
    assert_eq!(lines.remove(0), "HEAD /_ping");
    let mut raw = script.requests();
    raw.remove(0);
    let host = request_url(script.path().as_os_str().as_bytes(), b"");
    Pulled {
        output,
        lines,
        raw,
        host,
    }
}

/// `expected` with the socket of the probe in a request URL replaced by
/// `host` (`http://` and the escaped socket path).
fn on_socket(expected: &str, host: &[u8]) -> Vec<u8> {
    let bytes = expected.as_bytes();
    let Some(start) = expected.find("http://") else {
        return bytes.to_vec();
    };
    let end = start + expected[start..].find("/v1.57/").expect("a request path");
    [&bytes[..start], host, &bytes[end..]].concat()
}

fn printed(case: &Value) -> Output {
    Output {
        stdout: text(&case["stdout"]).as_bytes().to_vec(),
        stderr: text(&case["stderr"]).as_bytes().to_vec(),
        code: i32::try_from(case["code"].as_i64().expect("a code")).expect("a code"),
    }
}

/// Every crafted answer, the 200s and the refusals: the CLI's stdout,
/// stderr and exit code, and the one pull request it sent.
#[tokio::test]
async fn every_crafted_answer_pulls_as_the_cli_printed_it() {
    let cases = json_lines(STREAMS);
    for case in &cases[1..] {
        let code = u16::try_from(case["status"].as_u64().expect("a status")).expect("a code");
        let pulled = run("busybox:1", json_answer(code, &decode(&case["body"]))).await;
        let mut expected = printed(case);
        expected.stderr = on_socket(text(&case["stderr"]), &pulled.host);
        assert_eq!(pulled.output, expected, "{}", case["case"]);
        assert_eq!(pulled.lines, [PROBE_PULL], "{}", case["case"]);
    }
    assert_eq!(cases.len() - 1, 216);
}

/// The request line of a recorded request.
fn recorded_line(request: &Value) -> String {
    let query: Vec<(&str, &str)> = request["query"]
        .as_array()
        .expect("a query")
        .iter()
        .map(|pair| (text(&pair[0]), text(&pair[1])))
        .collect();
    let target = request_target(text(&request["path"]), &query);
    format!(
        "{} {}",
        text(&request["method"]),
        String::from_utf8_lossy(&target)
    )
}

/// Every reference the CLI read: the lines it printed and the pull it sent,
/// or the error it printed without a pull. A reference that starts with
/// `-` is a flag to the CLI (exit 125) and is not read.
#[tokio::test]
async fn every_reference_pulls_as_the_cli_printed_it() {
    let cases = json_lines(REFERENCES);
    let mut pulled_count = 0;
    for case in &cases[1..] {
        if case["code"] == 125 {
            continue;
        }
        let image = text(&case["ref"]);
        let pulled = run(image, json_answer(200, b"")).await;
        assert_eq!(pulled.output, printed(case), "{image:?}");
        let sent: Vec<String> = case["requests"]
            .as_array()
            .expect("requests")
            .iter()
            .filter(|request| request["path"] != "/_ping")
            .map(recorded_line)
            .collect();
        assert_eq!(pulled.lines, sent, "{image:?}");
        pulled_count += 1;
    }
    assert_eq!(pulled_count, 203);
}

/// The engine answer as it went over the socket: the messages one per line,
/// or the refusal.
fn recorded_answer(response: &Value) -> Vec<u8> {
    let code = u16::try_from(response["status"].as_u64().expect("a status")).expect("a code");
    let body = &response["body"];
    let mut bytes = Vec::new();
    if let Some(messages) = body["stream"].as_array() {
        for message in messages {
            bytes.extend_from_slice(message.to_string().as_bytes());
            bytes.push(b'\n');
        }
    } else {
        bytes.extend_from_slice(body.to_string().as_bytes());
        bytes.push(b'\n');
    }
    json_answer(code, &bytes)
}

/// The runner's pulls of the recorded sequence, two refused by Docker Hub:
/// the output of the CLI and the request it sent.
#[tokio::test]
async fn the_recorded_pulls_print_what_the_cli_printed() {
    let commands = json_lines(COMMANDS);
    let exchanges = json_lines(EXCHANGES);
    let pulls = commands
        .iter()
        .filter(|command| command["args"][1] == "pull");
    let answers = exchanges
        .iter()
        .filter(|exchange| text(&exchange["request"]["path"]).ends_with("/images/create"));
    let mut count = 0;
    for (command, exchange) in pulls.zip(answers) {
        let image = text(&command["args"][2]);
        let pulled = run(image, recorded_answer(&exchange["response"])).await;
        assert_eq!(pulled.output, printed(command), "{image:?}");
        assert_eq!(
            pulled.lines,
            [recorded_line(&exchange["request"])],
            "{image:?}"
        );
        count += 1;
    }
    assert_eq!(count, 7);
}

/// The CLI with no stored credentials sends `X-Registry-Auth: e30=` and,
/// for the empty body, `Content-Length: 0` (measured against a stand-in
/// engine).
#[tokio::test]
async fn the_pull_carries_the_headers_the_cli_sends() {
    let pulled = run("busybox:1", json_answer(200, b"")).await;
    let request = &pulled.raw[0];
    assert_eq!(header(request, "x-registry-auth").as_deref(), Some("e30="));
    assert_eq!(header(request, "content-length").as_deref(), Some("0"));
    assert_eq!(header(request, "content-type"), None);
}

fn chunk(part: &str) -> String {
    format!("{:x}\r\n{part}\r\n", part.len())
}

/// A message split across two chunks of the answer still prints once.
#[tokio::test]
async fn a_message_split_across_chunks_prints_once() {
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{}{}0\r\n\r\n",
        chunk(r#"{"status":"o"#),
        chunk("ne\"}\n"),
    );
    let pulled = run("busybox:1", answer.into_bytes()).await;
    assert_eq!(
        pulled.output,
        Output {
            stdout: b"one\ndocker.io/library/busybox:1\n".to_vec(),
            ..Output::default()
        }
    );
}

/// A message that never ends is refused past the answer limit (deviation,
/// not runner behaviour), and nothing of it is printed.
#[tokio::test]
async fn a_message_past_the_limit_is_refused() {
    let mut body = br#"{"status":"done"}
{"status":""#
        .to_vec();
    body.resize(body.len() + ANSWER_LIMIT, b'a');
    let pulled = run("busybox:1", json_answer(200, &body)).await;
    let mut stderr = DaemonError::TooLarge.to_string().into_bytes();
    stderr.push(b'\n');
    assert_eq!(
        pulled.output,
        Output {
            stdout: b"done\n".to_vec(),
            stderr,
            code: 1,
        }
    );
}

/// An unfinished message of exactly the answer limit is still read: the
/// first chunk ends with the limit held, the second closes the message.
#[tokio::test]
async fn a_message_at_the_limit_is_read() {
    let mut start = br#"{"status":""#.to_vec();
    let value_length = ANSWER_LIMIT - start.len();
    start.resize(ANSWER_LIMIT, b'a');
    let mut answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        start.len()
    )
    .into_bytes();
    answer.extend_from_slice(&start);
    answer.extend_from_slice(b"\r\n");
    answer.extend_from_slice(chunk("\"}\n").as_bytes());
    answer.extend_from_slice(b"0\r\n\r\n");
    let pulled = run("busybox:1", answer).await;
    let mut stdout = vec![b'a'; value_length];
    stdout.extend_from_slice(b"\ndocker.io/library/busybox:1\n");
    assert_eq!(
        pulled.output,
        Output {
            stdout,
            ..Output::default()
        }
    );
}

/// An answer the connection cuts keeps the lines printed before the cut and
/// ends with the transport failure.
#[tokio::test]
async fn a_cut_answer_keeps_the_lines_printed_before_it() {
    let answer = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"status\":\"one\"}\n";
    let pulled = run("busybox:1", answer.to_vec()).await;
    assert_eq!(pulled.output.stdout, b"one\n");
    assert_eq!(pulled.output.code, 1);
    let stderr = String::from_utf8_lossy(&pulled.output.stderr);
    assert!(
        stderr.starts_with("docker engine request failed: ") && stderr.ends_with('\n'),
        "{stderr:?}"
    );
}
