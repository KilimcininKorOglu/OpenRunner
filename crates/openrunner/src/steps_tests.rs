use std::fmt::Write as _;
use std::time::Duration;

use openrunner_protocol::vss;
use openrunner_testkit::{TlsMock, UnixAnswer, UnixScript};
use openrunner_worker::containers::ContainerError;
use openrunner_worker::daemon::HostError;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::watch;

use super::*;
use crate::dispatch::Dispatcher;
use crate::job::tests::job_request;
use crate::job::{NOT_STARTED, STEPS_CANNOT_RUN, handle, run, tell};
use crate::listener::Host;
use crate::listener::tests::{
    Lines, hosting, json_answer, mount, no_files, registration, requests, with_host,
};
use crate::retries::AcquireThrottle;
use crate::setup::tests::{
    JOB_BLOB, JOB_METADATA, blobs, job_body, records, run_job, serving, with_docker,
};
use crate::setup::{JobSettings, Ran, run_steps};

const EXCHANGES: &str = include_str!("../../../tests/fixtures/docker/exchanges.jsonl");

/// The exchanges of `exchanges.jsonl` the CLI made for "Initialize
/// containers", without the pings after the first: `OpenRunner` pings once.
const START: [usize; 11] = [0, 1, 3, 5, 7, 9, 11, 14, 16, 18, 20];
/// How many exchanges of `START` come before the pull; the last of them is
/// `docker network create`.
const NETWORK_MADE: usize = 6;
/// The exchanges of "Stop containers": `rm --force`, then `network rm`.
const REMOVE: [usize; 3] = [27, 29, 30];
/// `network rm` alone, for a start that made no container.
const NETWORK_RM: [usize; 2] = [29, 30];
/// A pull the engine refused (`pull access denied`).
const PULL_REFUSED: usize = 37;

/// `StepConclusion` of the results API.
const SUCCESS: u8 = 2;
const FAILURE: u8 = 3;
const CANCELLED: u8 = 4;
const SKIPPED: u8 = 7;

fn exchange(at: usize) -> Value {
    serde_json::from_str(EXCHANGES.lines().nth(at).unwrap()).unwrap()
}

/// The answer of exchange `at` as the engine wrote it: its status, its
/// headers and its body, a pull stream as one JSON message per line.
fn recorded(at: usize) -> Vec<u8> {
    let response = &exchange(at)["response"];
    let body = match &response["body"] {
        Value::Null => String::new(),
        Value::Object(body) if body.contains_key("stream") => body["stream"]
            .as_array()
            .unwrap()
            .iter()
            .fold(String::new(), |mut lines, message| {
                write!(lines, "{message}\r\n").unwrap();
                lines
            }),
        body => body.to_string(),
    };
    let status = response["status"].as_u64().unwrap();
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (name, value) in response["headers"].as_object().unwrap() {
        write!(head, "{name}: {}\r\n", value.as_str().unwrap()).unwrap();
    }
    write!(head, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    head.into_bytes()
}

fn reason(status: u64) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        _ => "Not Found",
    }
}

/// The request line of exchange `at` without its query; a network name is
/// new for each job, so it is written as `github_network_*`.
fn recorded_line(at: usize) -> String {
    let request = &exchange(at)["request"];
    let line = format!(
        "{} {}",
        request["method"].as_str().unwrap(),
        request["path"].as_str().unwrap()
    );
    same_network(&line)
}

fn same_network(line: &str) -> String {
    match line.split_once("/networks/github_network_") {
        Some((start, _)) => format!("{start}/networks/github_network_*"),
        None => line.to_owned(),
    }
}

/// The request lines the engine got, as [`recorded_line`] writes them.
fn engine_lines(script: &UnixScript) -> Vec<String> {
    let lines = script.request_lines();
    let without_query = lines
        .iter()
        .map(|line| line.split('?').next().unwrap_or(line));
    without_query.map(same_network).collect()
}

fn answers(exchanges: &[usize]) -> Vec<UnixAnswer> {
    let answers = exchanges.iter().map(|&at| UnixAnswer::Raw(recorded(at)));
    answers.collect()
}

/// The answer to the pull: its head, then nothing, so it never ends.
fn held_pull() -> UnixAnswer {
    let head = "HTTP/1.1 200 OK\r\nApi-Version: 1.57\r\n\
        Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
    UnixAnswer::Hold(head.as_bytes().to_vec())
}

fn step(name: &str, conclusion: u8) -> (String, Value) {
    (name.to_owned(), json!(conclusion))
}

/// The job settings of `root` with a docker on `PATH` and the engine
/// `script`.
fn on_engine(root: &TempDir, script: &UnixScript) -> JobSettings {
    JobSettings {
        docker_socket: Ok(script.path().to_path_buf()),
        ..with_docker(root.path())
    }
}

/// A results service and run service for one job on `tls`.
async fn serve(tls: &TlsMock) {
    serving(tls, &job_body(tls)).await;
    blobs(tls, 201).await;
}

/// The body of the one completejob call: its conclusion and annotations.
async fn completion(tls: &TlsMock) -> (Value, Value) {
    let completes = requests(tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    (sent["conclusion"].clone(), sent["annotations"].clone())
}

fn failure(message: &str) -> Value {
    json!([{ "level": "failure", "message": message }])
}

/// The lines of the job log, which holds every step line too.
async fn job_log(tls: &TlsMock) -> Vec<String> {
    crate::setup::tests::uploaded(tls, JOB_BLOB).await
}

/// Handles the job request and runs its job; `stop` is told once `ready`
/// says so. The lines the listener wrote.
async fn run_stopped(
    tls: &TlsMock,
    host: Host,
    stop: Stop,
    ready: impl AsyncFn() -> bool,
) -> Lines {
    let message = job_request(tls);
    let registration = registration(tls, false);
    let (ran, run_lines) = with_host(
        tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            let mut dispatcher = Dispatcher::new(listener.busy());
            let mut throttle = AcquireThrottle::default();
            handle(listener, &message, &mut throttle, &mut dispatcher)
                .await
                .unwrap();
            let job = dispatcher.take_acquired().unwrap();
            let (sender, receiver) = watch::channel(Stop::Run);
            let stopping = async {
                while !ready().await {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tell(&sender, stop);
            };
            let (ran, ()) = tokio::join!(run(listener.job_inputs(), job, receiver), stopping);
            ran
        },
    )
    .await;
    assert!(ran.is_ok(), "{ran:?}");
    run_lines.lines
}

/// Sends the steps of the job request with `stop` told before they start;
/// what they left for the job's completion.
async fn steps_after(tls: &TlsMock, host: Host, stop: Stop) -> Ran {
    let message = job_request(tls);
    let registration = registration(tls, false);
    let (ran, _) = with_host(
        tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            let mut dispatcher = Dispatcher::new(listener.busy());
            let mut throttle = AcquireThrottle::default();
            handle(listener, &message, &mut throttle, &mut dispatcher)
                .await
                .unwrap();
            let job = dispatcher.take_acquired().unwrap();
            let (_sender, receiver) = watch::channel(stop);
            let body = job.body.as_ref().unwrap();
            run_steps(&mut listener.job_inputs(), &job, body, &receiver).await
        },
    )
    .await;
    ran.unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_container_starts_runs_both_container_steps_and_fails() {
    // JobExtension.cs:316-331 adds "Initialize containers";
    // ContainerOperationProvider.cs:56-63 registers "Stop containers". The
    // engine gets the requests the CLI sent for them, in the same order.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let script = UnixScript::start_with(answers(&[&START[..], &REMOVE[..]].concat()));
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(on_engine(&root, &script))).await;
    let expected: Vec<String> = START
        .iter()
        .chain(&REMOVE)
        .map(|&at| recorded_line(at))
        .collect();
    assert_eq!(engine_lines(&script), expected);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, SUCCESS),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "failed");
    assert_eq!(annotations, failure(STEPS_CANNOT_RUN));
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn an_engine_that_cannot_be_reached_fails_both_container_steps() {
    // The step's docker command fails (`:552` onward); "Stop containers" is
    // registered before it and fails without a network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(with_docker(root.path()))).await;
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, FAILURE),
        step(STOP, FAILURE),
    ];
    assert_eq!(records(&tls).await, steps);
    let log = job_log(&tls).await;
    let no_network = format!("##[error]{}", ContainerError::NoNetwork);
    assert!(log.contains(&no_network), "{log:?}");
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "failed");
    assert_eq!(annotations, failure(NOT_STARTED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_docker_host_that_cannot_be_used_fails_the_step_without_an_engine_call() {
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let script = UnixScript::start(Vec::new());
    let root = TempDir::new().unwrap();
    let jobs = JobSettings {
        docker_socket: Err(HostError),
        ..on_engine(&root, &script)
    };
    run_job(&tls, hosting(jobs)).await;
    assert_eq!(script.requests(), Vec::<Vec<u8>>::new());
    let log = job_log(&tls).await;
    assert!(log.contains(&format!("##[error]{HostError}")), "{log:?}");
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, FAILURE),
        step(STOP, FAILURE),
    ];
    assert_eq!(records(&tls).await, steps);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_pull_still_removes_the_network_the_step_made() {
    // ContainerOperationProvider.cs:213: the pull is tried three times; the
    // post step removes what the failed step made.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut exchanges = START[..NETWORK_MADE].to_vec();
    exchanges.extend([PULL_REFUSED; 3]);
    exchanges.extend(NETWORK_RM);
    let script = UnixScript::start_with(answers(&exchanges));
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(on_engine(&root, &script))).await;
    let expected: Vec<String> = exchanges.iter().map(|&at| recorded_line(at)).collect();
    assert_eq!(engine_lines(&script), expected);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, FAILURE),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await.1, failure(NOT_STARTED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_while_the_engine_is_reached_cancels_the_step_and_fails_the_post_step() {
    // StepsRunner.cs:322-337: the cut step writes the exception's message
    // and is canceled; nothing was made, so "Stop containers" has no network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let script = UnixScript::start_with(vec![UnixAnswer::Hold(Vec::new())]);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let lines = run_stopped(&tls, host, Stop::Cancel, async || {
        !script.requests().is_empty()
    })
    .await;
    assert_eq!(engine_lines(&script), [recorded_line(0)]);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, FAILURE),
    ];
    assert_eq!(records(&tls).await, steps);
    assert!(
        job_log(&tls)
            .await
            .contains(&format!("##[error]{CANCELED}"))
    );
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_the_pull_lets_the_post_step_remove_the_network() {
    // "Stop containers" has the condition always(): a cancel lets it run.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut script_answers = answers(&START[..NETWORK_MADE]);
    script_answers.push(held_pull());
    script_answers.extend(answers(&NETWORK_RM));
    let script = UnixScript::start_with(script_answers);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let pulled = async || script.requests().len() > NETWORK_MADE;
    run_stopped(&tls, host, Stop::Cancel, pulled).await;
    let made = START[..=NETWORK_MADE].iter().chain(&NETWORK_RM);
    let expected: Vec<String> = made.map(|&at| recorded_line(at)).collect();
    assert_eq!(engine_lines(&script), expected);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_the_create_removes_the_network_and_no_container() {
    // ContainerOperationProvider.cs StopContainerAsync: a container without
    // an id is not removed; the network is (StopContainersAsync). The next
    // job's label cleanup removes a container the engine made anyway.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let created = NETWORK_MADE + 1;
    let mut script_answers = answers(&START[..created]);
    script_answers.push(UnixAnswer::Hold(Vec::new()));
    script_answers.extend(answers(&NETWORK_RM));
    let script = UnixScript::start_with(script_answers);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let creating = async || script.requests().len() > created;
    run_stopped(&tls, host, Stop::Cancel, creating).await;
    let made = START[..=created].iter().chain(&NETWORK_RM);
    let expected: Vec<String> = made.map(|&at| recorded_line(at)).collect();
    assert_eq!(engine_lines(&script), expected);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_during_the_pull_skips_the_post_step_and_logs_its_line_once() {
    // StepsRunner.cs:190-208: a shutdown is not checked against always(),
    // so the post step is skipped. The job context's line comes before the
    // step's error (measured with the probe's .NET), and only once.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut script_answers = answers(&START[..NETWORK_MADE]);
    script_answers.push(held_pull());
    let script = UnixScript::start_with(script_answers);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let pulled = async || script.requests().len() > NETWORK_MADE;
    let lines = run_stopped(&tls, host, Stop::Shutdown, pulled).await;
    assert_eq!(script.requests().len(), NETWORK_MADE + 1);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, SKIPPED),
    ];
    assert_eq!(records(&tls).await, steps);
    let log = job_log(&tls).await;
    let shutdown = format!("##[error]{}", crate::job::SHUTDOWN_SIGNAL);
    let at = |line: &str| log.iter().position(|seen| *seen == line);
    assert_eq!(
        log.iter().filter(|line| **line == shutdown).count(),
        1,
        "{log:?}"
    );
    assert!(
        at(&shutdown) < at(&format!("##[error]{CANCELED}")),
        "{log:?}"
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_the_post_step_lets_it_end_and_cancels_the_job() {
    // StepsRunner.cs:149-185: a cancel while a step runs marks the job
    // canceled; the step of always() goes on.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut script_answers = answers(&START);
    script_answers.push(UnixAnswer::Late(
        recorded(REMOVE[0]),
        Duration::from_millis(300),
    ));
    script_answers.extend(answers(&REMOVE[1..]));
    let script = UnixScript::start_with(script_answers);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let removing = async || script.requests().len() > START.len();
    run_stopped(&tls, host, Stop::Cancel, removing).await;
    assert_eq!(script.requests().len(), START.len() + REMOVE.len());
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, SUCCESS),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_during_the_post_step_cuts_it() {
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut script_answers = answers(&START);
    script_answers.push(UnixAnswer::Hold(Vec::new()));
    let script = UnixScript::start_with(script_answers);
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let removing = async || script.requests().len() > START.len();
    run_stopped(&tls, host, Stop::Shutdown, removing).await;
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, SUCCESS),
        step(STOP, CANCELLED),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_after_the_last_step_leaves_the_job_failed() {
    // JobRunner.cs:257-260: Complete(null) keeps the result the steps gave.
    // The job log metadata answers late, so the cancel comes while the
    // queues drain.
    let tls = TlsMock::start().await;
    let late = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(300));
    mount(&tls, "POST", JOB_METADATA, late, 1).await;
    serve(&tls).await;
    let script = UnixScript::start_with(answers(&[&START[..], &REMOVE[..]].concat()));
    let root = TempDir::new().unwrap();
    let host = hosting(on_engine(&root, &script));
    let draining = async || !requests(&tls, "POST", JOB_METADATA).await.is_empty();
    run_stopped(&tls, host, Stop::Cancel, draining).await;
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "failed");
    assert_eq!(annotations, failure(STEPS_CANNOT_RUN));
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_before_the_container_step_skips_it_and_registers_no_post_step() {
    // StepsRunner.cs:87-90 starts the step, then :190-195 reads the stop;
    // the post step is registered only by the step's own work.
    for stop in [Stop::Cancel, Stop::Shutdown] {
        let tls = TlsMock::start().await;
        serve(&tls).await;
        let script = UnixScript::start(Vec::new());
        let root = TempDir::new().unwrap();
        let ran = steps_after(&tls, hosting(on_engine(&root, &script)), stop).await;
        let shutdown = stop == Stop::Shutdown;
        let expected = Ran {
            reached: Reached::NotStarted,
            stop: Some(stop),
            shutdown_logged: shutdown,
        };
        assert_eq!(ran, expected);
        assert_eq!(script.requests(), Vec::<Vec<u8>>::new());
        let steps = [step("Set up job", SUCCESS), step(INITIALIZE, SKIPPED)];
        assert_eq!(records(&tls).await, steps, "{stop:?}");
        let line = format!("##[error]{}", crate::job::SHUTDOWN_SIGNAL);
        let logged = job_log(&tls)
            .await
            .iter()
            .filter(|seen| **seen == line)
            .count();
        assert_eq!(logged, usize::from(shutdown), "{stop:?}");
    }
}
