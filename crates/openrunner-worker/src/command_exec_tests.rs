use openrunner_testkit::{Switched, UnixAnswer, UnixScript};
use serde_json::Value;

use super::super::tests::{
    ANSWERS, args, cases, content, joined, ping, raw_answer, recorded, recorded_content,
    request_line,
};
use super::*;
use crate::api::tests::{decode, text};
use crate::daemon::tests::header;

/// The case where the probe's engine wrote the stream in the same write as
/// the switch head.
const WITH_HEAD: &str = "exec stream with head";

/// The cases where the engine named an exec id outside the characters of
/// a [`ContainerId`]; the CLI sent it in the start path, `OpenRunner`
/// refuses it before the request (deviation, not runner behaviour).
const REFUSED_IDS: [&str; 3] = ["exec id blank", "exec id padded", "exec id slash"];

/// The exec id the create answer of `case` named.
fn named_id(case: &Value) -> String {
    let body = decode(&case["requests"][2]["answer"]["body"]);
    let named: Value = serde_json::from_slice(&body).expect("a JSON body");
    text(&named["Id"]).to_owned()
}

/// The recorded requests `OpenRunner` sends for the case.
fn sent(case: &Value) -> &[Value] {
    let requests = case["requests"].as_array().expect("requests");
    if REFUSED_IDS.contains(&text(&case["case"])) {
        &requests[..3]
    } else {
        requests
    }
}

/// The CLI's environment during the recording, for a bare `-e NAME`.
fn cli_env(name: &str) -> Option<String> {
    let first = ANSWERS.lines().next().expect("a header line");
    let header: Value = serde_json::from_str(first).expect("a JSON header");
    header["cli_env"][name].as_str().map(str::to_owned)
}

/// The [`Exec`] the runner passes for the arguments of a case.
fn spec(args: &[&str]) -> Exec {
    let mut exec = Exec {
        interactive: false,
        workdir: String::new(),
        env: Vec::new(),
        container: ContainerId::new("x").expect("an id"),
        program: String::new(),
        args: Vec::new(),
    };
    let mut rest = args[1..].iter();
    while let Some(&arg) = rest.next() {
        match arg {
            "-i" => exec.interactive = true,
            "--workdir" => exec.workdir = (*rest.next().expect("a workdir")).to_owned(),
            "-e" => exec.env.push((*rest.next().expect("a value")).to_owned()),
            id => {
                exec.container = ContainerId::new(id).expect("an id");
                break;
            }
        }
    }
    exec.program = (*rest.next().expect("a program")).to_owned();
    exec.args = rest.map(|&arg| arg.to_owned()).collect();
    exec
}

/// The switch head the probe's engine wrote.
fn switch_head(answer: &Value, api_version: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 101 UPGRADED\r\nContent-Type: {}\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nApi-Version: {api_version}\r\n\r\n",
        text(&answer["content_type"])
    )
    .into_bytes()
}

/// The probe's answer to `request`, as the test socket writes it.
fn scripted(case: &Value, index: usize, request: &Value) -> UnixAnswer {
    let api_version = text(&case["api_version"]);
    let answer = &request["answer"];
    if answer["status"] == 101 {
        return UnixAnswer::Switch {
            head: switch_head(answer, api_version),
            stream: decode(&answer["body"]),
            together: case["case"] == WITH_HEAD,
        };
    }
    UnixAnswer::Raw(raw_answer(answer, (index == 0).then_some(api_version)))
}

/// What the CLI did on each switched connection of the case.
fn recorded_switches(case: &Value) -> Vec<Switched> {
    sent(case)
        .iter()
        .filter(|request| request.get("client_closed").is_some())
        .map(|request| Switched {
            sent: decode(&request["client_sent"]),
            closed: request["client_closed"] == true,
        })
        .collect()
}

/// `docker exec` for the arguments of a case against an engine that
/// answers `answers`.
async fn run(args: &[&str], answers: Vec<UnixAnswer>) -> (Output, UnixScript) {
    let script = UnixScript::start_with(answers);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let mut parts = Vec::new();
    let output = exec(&daemon, &spec(args), &cli_env, &mut |stream, part| {
        parts.push((stream, part.to_vec()));
    })
    .await;
    (joined(output, &parts), script)
}

async fn replay(case: &Value) -> (Output, UnixScript) {
    let answers = sent(case)
        .iter()
        .enumerate()
        .map(|(index, request)| scripted(case, index, request))
        .collect();
    run(&args(case), answers).await
}

/// What `OpenRunner` must print for the case: the CLI's output, or the
/// deviation's.
fn expected(case: &Value) -> Output {
    if REFUSED_IDS.contains(&text(&case["case"])) {
        let refusal = ContainerId::new(&named_id(case)).expect_err("a refused id");
        return Output::failed(Vec::new(), refusal.to_string().as_bytes());
    }
    recorded(case)
}

#[tokio::test]
async fn exec_prints_and_sends_what_the_cli_did() {
    let cases = cases("exec");
    assert_eq!(cases.len(), 55);
    let mut deviations = Vec::new();
    for case in &cases {
        let (output, script) = replay(case).await;
        let lines: Vec<String> = sent(case).iter().map(request_line).collect();
        assert_eq!(script.request_lines(), lines, "{}", case["case"]);
        let contents: Vec<_> = script.requests().iter().map(|raw| content(raw)).collect();
        let recorded_contents: Vec<_> = sent(case).iter().map(recorded_content).collect();
        assert_eq!(contents, recorded_contents, "{}", case["case"]);
        assert_eq!(
            script.switched(),
            recorded_switches(case),
            "{}",
            case["case"]
        );
        assert_eq!(output, expected(case), "{}", case["case"]);
        if output != recorded(case) {
            deviations.push(text(&case["case"]));
        }
    }
    assert_eq!(deviations, REFUSED_IDS);
}

#[tokio::test]
async fn an_exec_inspect_that_cannot_reach_the_engine_exits_255_silently() {
    // `exec.go:207-211`: a failed `ContainerExecInspect` leaves the status
    // at -1, which the process leaves as 255, and prints nothing.
    let script = UnixScript::start(vec![ping()]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    drop(script);
    let id = ContainerId::new("abc").expect("an id");
    let output = exit_status(&daemon, &id).await;
    assert_eq!(
        output,
        Output {
            stdout: Vec::new(),
            stderr: Vec::new(),
            code: 255
        }
    );
}

#[test]
fn the_debug_text_of_an_exec_names_no_value() {
    let exec = Exec {
        env: vec!["TOKEN=hidden-value".to_owned(), "BARE".to_owned()],
        ..spec(&["exec", "abc", "sh"])
    };
    let shown = format!("{exec:?}");
    assert!(!shown.contains("hidden-value"), "{shown}");
    assert!(shown.contains(r#"["TOKEN", "BARE"]"#), "{shown}");
}

#[test]
fn a_body_value_that_could_leave_its_string_is_escaped() {
    // A value from the job must not add fields to the create body.
    let exec = Exec {
        workdir: r#"/w","Privileged":true,"x":""#.to_owned(),
        env: vec!["A=\"}\u{0}".to_owned()],
        ..spec(&["exec", "abc", "sh", "-c", "\"\\"])
    };
    let body: Value = serde_json::from_slice(&exec.body(&|_| None)).expect("a JSON body");
    assert_eq!(body["Privileged"], false);
    assert_eq!(body["WorkingDir"], r#"/w","Privileged":true,"x":""#);
    assert_eq!(body["Env"][0], "A=\"}\u{0}");
    assert_eq!(body["Cmd"], serde_json::json!(["sh", "-c", "\"\\"]));
}

#[tokio::test]
async fn the_start_request_asks_for_the_switch() {
    // moby `hijack.go:47-48` (`setupHijackConn`): `Connection: Upgrade`
    // and `Upgrade: tcp`; without them the engine answers without a switch.
    let case = cases("exec")
        .into_iter()
        .find(|case| case["case"] == "exec");
    let case = case.expect("a case");
    let (_, script) = replay(&case).await;
    let start = &script.requests()[3];
    assert!(request_line(&case["requests"][3]).ends_with("/start"));
    assert_eq!(header(start, "connection").as_deref(), Some("Upgrade"));
    assert_eq!(header(start, "upgrade").as_deref(), Some("tcp"));
}

#[tokio::test]
async fn a_start_on_an_unreachable_socket_is_the_unreachable_error() {
    // The CLI prints its own hijack dial text here (`hijack.go:51-54`);
    // `OpenRunner` reports the same unreachable error as every other request
    // (deviation, not runner behaviour).
    let script = UnixScript::start(vec![ping()]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    drop(script);
    let refused = daemon.switch("/exec/abc/start", START_BODY.to_vec()).await;
    assert!(
        matches!(refused, Err(DaemonError::Unreachable(_))),
        "{refused:?}"
    );
}
