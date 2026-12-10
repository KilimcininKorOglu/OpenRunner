use openrunner_testkit::UnixScript;
use serde_json::Value;

use super::super::tests::{
    answer, args, cases, content, joined, ping, raw_answer, recorded, recorded_content,
    request_line,
};
use super::*;
use crate::api::tests::text;

/// The cases where the CLI panicked on the nil `Config` after the logs
/// request; `OpenRunner` prints the panic's first line (deviation, not
/// runner behaviour).
const PANICKED: [&str; 2] = ["logs inspect config null", "logs inspect no config"];

/// The case where the inspect answer names the id `a/b`; the CLI sent it in
/// the logs path, `OpenRunner` refuses it before the request (deviation,
/// not runner behaviour).
const SLASH_ID: &str = "logs inspect slash id";

/// The id the probe's inspect answer named in [`SLASH_ID`].
const SLASHED: &str = "a/b";

/// The recorded requests `OpenRunner` sends for the case.
fn sent(case: &Value) -> &[Value] {
    let requests = case["requests"].as_array().expect("requests");
    if case["case"] == SLASH_ID {
        &requests[..2]
    } else {
        requests
    }
}

/// `docker logs --details {id}` against an engine that answers `answers`.
async fn run(id: &str, answers: Vec<Vec<u8>>) -> (Output, UnixScript) {
    let script = UnixScript::start(answers);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let id = ContainerId::new(id).expect("an id");
    let mut parts = Vec::new();
    let output = logs(&daemon, &id, &mut |stream, part| {
        parts.push((stream, part.to_vec()));
    })
    .await;
    (joined(output, &parts), script)
}

async fn replay(case: &Value) -> (Output, UnixScript) {
    let api_version = text(&case["api_version"]);
    let answers = sent(case)
        .iter()
        .enumerate()
        .map(|(index, request)| raw_answer(&request["answer"], (index == 0).then_some(api_version)))
        .collect();
    let args = args(case);
    run(args[args.len() - 1], answers).await
}

/// What `OpenRunner` must print for the case: the CLI's output, or the
/// deviation's.
fn expected(case: &Value) -> Output {
    let recorded = recorded(case);
    let name = text(&case["case"]);
    if PANICKED.contains(&name) {
        assert_eq!(recorded.code, PANIC_CODE, "{name}");
        let first = recorded.stderr.split(|&byte| byte == b'\n').next();
        let mut stderr = first.expect("a line").to_vec();
        stderr.push(b'\n');
        return Output {
            stdout: Vec::new(),
            stderr,
            code: PANIC_CODE,
        };
    }
    if name == SLASH_ID {
        let refusal = ContainerId::new(SLASHED).expect_err("a refused id");
        return Output::failed(Vec::new(), refusal.to_string().as_bytes());
    }
    recorded
}

#[tokio::test]
async fn logs_prints_and_sends_what_the_cli_did() {
    let cases = cases("logs");
    assert_eq!(cases.len(), 29);
    let mut deviations = Vec::new();
    for case in &cases {
        let (output, script) = replay(case).await;
        let lines: Vec<String> = sent(case).iter().map(request_line).collect();
        assert_eq!(script.request_lines(), lines, "{}", case["case"]);
        let contents: Vec<_> = script.requests().iter().map(|raw| content(raw)).collect();
        let recorded_contents: Vec<_> = sent(case).iter().map(recorded_content).collect();
        assert_eq!(contents, recorded_contents, "{}", case["case"]);
        assert_eq!(output, expected(case), "{}", case["case"]);
        if output != recorded(case) {
            deviations.push(text(&case["case"]));
        }
    }
    assert_eq!(deviations, [PANICKED[0], PANICKED[1], SLASH_ID]);
}

/// The case of the probe named `name`.
fn case(name: &str) -> Value {
    let found = cases("logs").into_iter().find(|case| case["case"] == name);
    found.expect("a case")
}

#[tokio::test]
async fn a_failed_logs_request_comes_before_the_missing_config() {
    // `logs.go`: the logs request error returns before the `Config.Tty`
    // read that panics on a nil `Config`. The engine's text and exit are
    // those of the recorded failure.
    let failure = case("logs failure");
    let logs_answer = &failure["requests"][2]["answer"];
    let id = args(&failure)[2].to_owned();
    let inspect = answer("200 OK", format!(r#"{{"Id":"{id}"}}"#).as_bytes());
    let answers = vec![ping(), inspect, raw_answer(logs_answer, None)];
    let (output, script) = run(&id, answers).await;
    assert_eq!(output, recorded(&failure));
    assert_eq!(script.request_lines().len(), 3);
}
