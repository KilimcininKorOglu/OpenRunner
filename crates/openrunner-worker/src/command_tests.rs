use openrunner_testkit::UnixScript;
use serde_json::Value;

use super::*;
use crate::api::request_target;
use crate::api::tests::{decode, lines, probe_status, text};
use crate::daemon::ANSWER_LIMIT;

pub(super) const ANSWERS: &str =
    include_str!("../../../tests/fixtures/docker/command-answers.jsonl");

/// The container id the probe used.
const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The cases where the CLI looked for the name among six kinds of objects;
/// `OpenRunner` sends the container request alone.
const WALK: [&str; 2] = ["inspect missing", "inspect missing as the engine answers"];

/// The recorded cases `OpenRunner` answers otherwise (deviation, not runner
/// behaviour) and what it prints for them. The CLI checked the type of a
/// field it does not print in all but the first; in the first it also
/// printed the failed object lookup of its walk.
const DEVIATIONS: [(&str, &[u8], &[u8], i32); 6] = [
    ("version shape 2", b"'1.57'\n", b"", 0),
    ("ps label shape 5", b"x\n", b"", 0),
    ("ps running shape 2", b"x Up\n", b"", 0),
    (
        "inspect missing",
        b"\n",
        b"error: no such object: 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
        1,
    ),
    ("inspect shape 7", b"A=1\n\n", b"", 0),
    ("inspect shape 8", b"A=1\n\n", b"", 0),
];

pub(super) fn cases(command: &str) -> Vec<Value> {
    ANSWERS
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON line"))
        .filter(|case| case["args"][0] == command)
        .collect()
}

pub(super) fn args(case: &Value) -> Vec<&str> {
    case["args"]
        .as_array()
        .expect("args")
        .iter()
        .map(text)
        .collect()
}

/// An answer as the probe's server wrote it; the ping also carries the
/// engine's API version.
pub(super) fn raw_answer(recorded: &Value, api_version: Option<&str>) -> Vec<u8> {
    let code = u16::try_from(recorded["status"].as_u64().expect("a status")).expect("a code");
    let body = decode(&recorded["body"]);
    let mut out = b"HTTP/1.1 ".to_vec();
    out.extend_from_slice(&probe_status(code));
    out.extend_from_slice(
        format!("\r\nContent-Type: {}\r\n", text(&recorded["content_type"])).as_bytes(),
    );
    if let Some(version) = api_version {
        out.extend_from_slice(format!("Api-Version: {version}\r\n").as_bytes());
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(&body);
    out
}

/// The recorded requests `OpenRunner` sends for the case.
fn sent(case: &Value) -> &[Value] {
    let requests = case["requests"].as_array().expect("requests");
    if WALK.contains(&text(&case["case"])) {
        &requests[..2]
    } else {
        requests
    }
}

pub(super) fn request_line(request: &Value) -> String {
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

fn ps_query(args: &[&str]) -> Ps {
    let value = |prefix: &str| args.iter().find_map(|arg| arg.strip_prefix(prefix));
    if let Some(label) = value("label=") {
        return Ps::label(label).expect("a label");
    }
    let id = ContainerId::new(value("id=").expect("an id")).expect("an id");
    if args.contains(&"status=running") {
        Ps::Running(id)
    } else {
        Ps::Any(id)
    }
}

fn name(text: &str) -> Name {
    Name::new(text).expect("a name")
}

async fn network(daemon: &Daemon, args: &[&str]) -> Output {
    let last = args[args.len() - 1];
    match args[1] {
        "prune" => {
            network_prune(daemon, &name(last.strip_prefix("label=").expect("a label"))).await
        }
        "create" => network_create(daemon, &name(args[3]), &name(last)).await,
        "rm" => network_rm(daemon, &name(last)).await,
        other => panic!("no network command {other}"),
    }
}

async fn command(daemon: &Daemon, args: &[&str]) -> Output {
    let id = || ContainerId::new(args[args.len() - 1]).expect("an id");
    match args[0] {
        "version" if args[2].contains(".Server.") => version(daemon, VersionPart::Server).await,
        "version" => version(daemon, VersionPart::Client).await,
        "ps" => ps(daemon, &ps_query(args)).await,
        "inspect" => inspect_env(daemon, &id()).await,
        "start" => start(daemon, &id()).await,
        "rm" => rm(daemon, &id()).await,
        "network" => network(daemon, args).await,
        other => panic!("no command {other}"),
    }
}

/// The Content-Type and the body of a raw request.
pub(super) fn content(raw: &[u8]) -> (Option<String>, Vec<u8>) {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a request head");
    let head = String::from_utf8_lossy(&raw[..end]);
    let content_type = head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case("content-type")
            .then(|| value.trim().to_owned())
    });
    (content_type, raw[end + 4..].to_vec())
}

/// The Content-Type and the body the CLI sent.
pub(super) fn recorded_content(request: &Value) -> (Option<String>, Vec<u8>) {
    (
        request["content_type"].as_str().map(str::to_owned),
        decode(&request["body"]),
    )
}

/// What `OpenRunner` printed and sent for a recorded case.
async fn replay(case: &Value) -> (Output, Vec<String>, Vec<Vec<u8>>) {
    let api_version = text(&case["api_version"]);
    let answers = sent(case)
        .iter()
        .enumerate()
        .map(|(index, request)| raw_answer(&request["answer"], (index == 0).then_some(api_version)))
        .collect();
    let script = UnixScript::start(answers);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let output = command(&daemon, &args(case)).await;
    (output, script.request_lines(), script.requests())
}

/// The output with the parts of the container's output put before the
/// CLI's own text, as the CLI printed them.
pub(super) fn joined(mut output: Output, parts: &[(Stream, Vec<u8>)]) -> Output {
    assert_eq!(output.stdout, b"", "only the callback gets the output");
    let mut stderr = Vec::new();
    for (stream, part) in parts {
        match stream {
            Stream::Stdout => output.stdout.extend_from_slice(part),
            Stream::Stderr => stderr.extend_from_slice(part),
        }
    }
    stderr.extend_from_slice(&output.stderr);
    output.stderr = stderr;
    output
}

pub(super) fn recorded(case: &Value) -> Output {
    Output {
        stdout: decode(&case["stdout"]),
        stderr: decode(&case["stderr"]),
        code: i32::try_from(case["code"].as_i64().expect("a code")).expect("a code"),
    }
}

/// What `OpenRunner` must print for the case: the CLI's output, or the
/// deviation's.
fn expected(case: &Value) -> Output {
    let name = text(&case["case"]);
    DEVIATIONS
        .iter()
        .find(|deviation| deviation.0 == name)
        .map_or_else(
            || recorded(case),
            |&(_, stdout, stderr, code)| Output {
                stdout: stdout.to_vec(),
                stderr: stderr.to_vec(),
                code,
            },
        )
}

/// Replays every case of `command` against what it must print and send,
/// and returns the names of the cases that kept a deviation.
async fn replay_all(command: &str, count: usize) -> Vec<String> {
    let cases = cases(command);
    assert_eq!(cases.len(), count, "{command}");
    let mut names = Vec::new();
    for case in &cases {
        let (output, lines, raw) = replay(case).await;
        let requests: Vec<String> = sent(case).iter().map(request_line).collect();
        assert_eq!(lines, requests, "{}", case["case"]);
        let contents: Vec<_> = raw.iter().map(|request| content(request)).collect();
        let recorded_contents: Vec<_> = sent(case).iter().map(recorded_content).collect();
        assert_eq!(contents, recorded_contents, "{}", case["case"]);
        assert_eq!(output, expected(case), "{}", case["case"]);
        if output != recorded(case) {
            names.push(text(&case["case"]).to_owned());
        }
    }
    names
}

#[tokio::test]
async fn read_commands_print_and_send_what_the_cli_did() {
    let mut names = replay_all("version", 22).await;
    names.extend(replay_all("ps", 37).await);
    names.extend(replay_all("inspect", 26).await);
    let deviations: Vec<&str> = DEVIATIONS.iter().map(|deviation| deviation.0).collect();
    assert_eq!(names, deviations);
}

#[tokio::test]
async fn lifecycle_commands_print_and_send_what_the_cli_did() {
    let mut names = replay_all("start", 4).await;
    names.extend(replay_all("rm", 2).await);
    names.extend(replay_all("network", 37).await);
    assert_eq!(names, Vec::<String>::new());
}

/// An answer with `status` and a JSON `body`.
pub(super) fn answer(status: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

#[tokio::test]
async fn rm_prints_the_id_and_nothing_for_a_missing_container() {
    // `commands.jsonl` steps 12 and 14 and their answers in
    // `exchanges.jsonl`: `rm --force` printed the id after a 204 and
    // nothing, with exit 0, after a 404.
    let missing = br#"{"message":"No such container: 5a6c982e612d23928fdec455f3337bb4be1818a6ad1249e384f297738e720925"}"#;
    let script = UnixScript::start(vec![
        ping(),
        answer("204 No Content", b""),
        answer("404 Not Found", missing),
    ]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let id = ContainerId::new("5a6c982e612d23928fdec455f3337bb4be1818a6ad1249e384f297738e720925")
        .expect("an id");
    let removed = rm(&daemon, &id).await;
    assert_eq!(removed, Output::printed(format!("{id}\n").into_bytes()));
    assert_eq!(rm(&daemon, &id).await, Output::default());
}

/// `network rm` on an engine whose lookup answers `lookup`.
async fn network_rm_with(lookup: &[u8]) -> (Output, Vec<String>) {
    let script = UnixScript::start(vec![
        ping(),
        answer("200 OK", lookup),
        answer("204 No Content", b""),
    ]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let output = network_rm(&daemon, &name("net")).await;
    (output, script.request_lines())
}

#[tokio::test]
async fn a_lookup_that_fails_to_decode_does_not_stop_the_removal() {
    // `remove.go`: the CLI asks only when the lookup returned no error
    // and the network is ingress; a type error in `Ingress` is an error.
    for lookup in [&br#"{"Ingress":"yes"}"#[..], br#"{"Ingress":1}"#, b"[true]"] {
        let (output, lines) = network_rm_with(lookup).await;
        assert_eq!(output, Output::printed(b"net\n".to_vec()), "{lookup:?}");
        assert_eq!(lines[2], "DELETE /v1.57/networks/net", "{lookup:?}");
    }
}

#[tokio::test]
async fn an_ingress_key_in_any_case_asks_and_the_last_one_counts() {
    // Go matches keys without regard to case and keeps the last value.
    let (asked, lines) = network_rm_with(br#"{"Ingress":false,"INGRESS":true}"#).await;
    assert_eq!(asked.stdout, INGRESS_WARNING.as_bytes());
    assert_eq!(lines.len(), 2);
    let (removed, _) = network_rm_with(br#"{"ingress":true,"Ingress":false}"#).await;
    assert_eq!(removed, Output::printed(b"net\n".to_vec()));
}

#[tokio::test]
async fn a_later_null_ingress_keeps_the_earlier_value() {
    // Go's encoding/json leaves a bool field as it was for `null`.
    let (asked, lines) = network_rm_with(br#"{"Ingress":true,"ingress":null}"#).await;
    assert_eq!(asked.stdout, INGRESS_WARNING.as_bytes());
    assert_eq!(lines.len(), 2);
}

#[tokio::test]
async fn a_network_body_holds_only_the_checked_names() {
    // A name that could leave its JSON string is refused before a request.
    for hostile in [r#"a","Driver":"host"#, "a\\b", "a\u{0}b", "{a}"] {
        assert!(Name::new(hostile).is_err(), "{hostile:?}");
    }
}

fn ok_answer(body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

pub(super) fn ping() -> Vec<u8> {
    b"HTTP/1.1 200 OK\r\nApi-Version: 1.57\r\nContent-Length: 0\r\n\r\n".to_vec()
}

/// `inspect` on an engine that answers `body`.
async fn inspect_with(body: &[u8]) -> Output {
    let script = UnixScript::start(vec![ping(), ok_answer(body)]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    inspect_env(&daemon, &ContainerId::new(ID).expect("an id")).await
}

#[tokio::test]
async fn a_typed_config_a_later_null_dropped_is_not_read_from_the_raw_answer() {
    // Go drops the pointer at the later null; the raw map still holds an
    // object under the exact key, which the CLI would run the template on.
    let output = inspect_with(br#"{"Config":{"Env":["A=1"]},"config":null}"#).await;
    assert_eq!(output.stdout, b"\n");
    assert_eq!(output.code, 1);
    let stderr = String::from_utf8(output.stderr).expect("text");
    assert!(
        stderr.ends_with("OpenRunner does not run the template on this answer\n"),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_second_config_object_fills_the_first() {
    // Go decodes a repeated object into the struct already there: the Env
    // of the first stays when the second has none.
    let output = inspect_with(br#"{"Config":{"Env":["A=1"]},"config":{"Image":"x"}}"#).await;
    assert_eq!(output, Output::printed(b"A=1\n\n".to_vec()));
}

#[tokio::test]
async fn a_refusal_is_printed_with_its_bytes_as_the_cli_printed_them() {
    // `engine-answers.jsonl`: the CLI prints an invalid UTF-8 byte of a
    // plain text refusal unchanged.
    let case = lines()
        .into_iter()
        .find(|line| line["case"] == "plain invalid utf8")
        .expect("the recorded case");
    let refusal = format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
        text(&case["content_type"]),
        decode(&case["body"]).len()
    );
    let mut refusal = refusal.into_bytes();
    refusal.extend_from_slice(&decode(&case["body"]));
    let script = UnixScript::start(vec![ping(), refusal]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let output = ps(&daemon, &Ps::Any(ContainerId::new(ID).expect("an id"))).await;
    assert_eq!(output.stderr, decode(&case["stderr"]));
    assert_eq!((output.stdout.as_slice(), output.code), (&b""[..], 1));
}

#[tokio::test]
async fn the_client_version_is_the_one_settled_at_the_ping() {
    // The CLI fills `Client.APIVersion` from the version it settled at the
    // ping, not from the engine's answer: it prints it when the answer
    // fails ("client version failure") and follows an older engine's
    // ping ("client version older engine").
    let ping = b"HTTP/1.1 200 OK\r\nApi-Version: 1.41\r\nContent-Length: 0\r\n\r\n".to_vec();
    let script = UnixScript::start(vec![ping, ok_answer(br#"{"ApiVersion":"1.57"}"#)]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let output = version(&daemon, VersionPart::Client).await;
    assert_eq!(output, Output::printed(b"'1.41'\n".to_vec()));
}

#[tokio::test]
async fn a_later_env_replaces_the_earlier_one() {
    // Go's encoding/json: null sets a slice to nil; an array resets the
    // slice to length zero before it appends.
    let dropped = inspect_with(br#"{"Config":{"Env":["A=1"],"env":null}}"#).await;
    assert_eq!(dropped, Output::printed(b"\n".to_vec()));
    let replaced = inspect_with(br#"{"Config":{"Env":["A=1","B=2"],"ENV":["C=3"]}}"#).await;
    assert_eq!(replaced, Output::printed(b"C=3\n\n".to_vec()));
}

#[tokio::test]
async fn a_deep_answer_fails_without_a_stack_overflow() {
    let mut body = b"[".repeat(200_000);
    body.extend_from_slice(&b"]".repeat(200_000));
    let script = UnixScript::start(vec![ping(), ok_answer(&body)]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let output = ps(&daemon, &Ps::Any(ContainerId::new(ID).expect("an id"))).await;
    // Go's JSON scanner stops past 10000 levels with this text; the CLI
    // printed it for the same depth in `engine-answers.jsonl`
    // (`past depth limit`, there after its `error reading JSON: ` prefix).
    assert_eq!(output, Output::failed(Vec::new(), b"exceeded max depth"));
}

#[tokio::test]
async fn an_answer_past_the_limit_is_refused_and_one_at_it_is_read() {
    let at_limit = vec![b' '; ANSWER_LIMIT];
    let mut past = at_limit.clone();
    past.push(b' ');
    let script = UnixScript::start(vec![ping(), ok_answer(&at_limit), ok_answer(&past)]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let read = daemon
        .get("/version", &[])
        .await
        .expect("a body at the limit");
    assert_eq!(read.len(), ANSWER_LIMIT);
    let refused = daemon.get("/version", &[]).await;
    assert!(matches!(refused, Err(DaemonError::TooLarge)), "{refused:?}");
}

#[test]
fn names_outside_the_plain_characters_are_refused() {
    let hostile = [
        "", "-a", ".a", "_a", "a/b", "../a", "a b", "a\"b", "a?b", "a#b", "a%2f", "a\nb", "a:b",
        "é", "a}b",
    ];
    for name in hostile {
        assert_eq!(
            ContainerId::new(name),
            Err(BadName(name.to_owned())),
            "{name:?}"
        );
        assert!(Ps::label(name).is_err(), "{name:?}");
    }
    for name in [ID, "a", "job_container-1.x", "0f1e2d"] {
        assert_eq!(ContainerId::new(name).expect("a name").to_string(), name);
        assert!(Ps::label(name).is_ok(), "{name:?}");
    }
}

#[test]
fn a_refused_name_is_not_echoed_unquoted() {
    let error = ContainerId::new("a\nb").expect_err("refused");
    assert_eq!(
        error.to_string(),
        r#"the docker object name "a\nb" holds a character OpenRunner does not send to the engine"#
    );
}
