use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_protocol::vss;
use openrunner_testkit::TlsMock;
use openrunner_worker::containers::ContainerError;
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

/// The docker commands of the recorded run, one JSON object per line: the
/// arguments, the exit code and both streams.
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");

/// The recorded commands of "Initialize containers": version twice, the
/// cleanup, the network, the pull, create, start, the running check and the
/// read of the container's environment.
pub(crate) const START: [usize; 10] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
/// How many commands of `START` come before the pull; the last of them is
/// `network create`.
const NETWORK_MADE: usize = 5;
/// Where the create is in `START`.
const CREATE: usize = 6;
/// The recorded commands of "Stop containers": `rm --force`, then
/// `network rm`.
pub(crate) const REMOVE: [usize; 2] = [11, 12];
/// `network rm` alone, for a start that made no container.
const NETWORK_RM: usize = 12;
/// A pull the registry refused (`pull access denied`).
const PULL_REFUSED: usize = 15;

/// `StepConclusion` of the results API.
const SUCCESS: u8 = 2;
const FAILURE: u8 = 3;
pub(crate) const CANCELLED: u8 = 4;
const SKIPPED: u8 = 7;

/// How the fake docker answers one call.
#[derive(Clone, Copy)]
pub(crate) enum Answer {
    /// The recorded command at this line: its streams and its exit code.
    Recorded(usize),
    /// The recorded command, after a wait of 300 ms.
    Late(usize),
    /// No answer: the call waits until it is stopped.
    Hold,
    /// The exit code and the standard error line of a docker that cannot
    /// reach its engine.
    Unreachable,
}

const UNREACHABLE: &str = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";

/// The fake docker: it counts its calls, writes each call's arguments,
/// working directory and `PATH` as one line each to `calls`, `directories`
/// and `paths`, then gives the answer files of that call. Its `PATH` holds
/// no other program, so it names each one by its path.
const FAKE: &str = r#"#!/bin/sh
dir='DIR'
read n < "$dir/count"
n=$((n + 1))
printf '%s\n' "$n" > "$dir/count"
printf '%s\n' "$*" >> "$dir/calls"
printf '%s\n' "$(pwd -P)" >> "$dir/directories"
printf '%s\n' "$PATH" >> "$dir/paths"
if [ -f "$dir/$n.hold" ]; then exec /bin/sleep 30; fi
if [ -f "$dir/$n.late" ]; then /bin/sleep 0.3; fi
if [ -f "$dir/$n.out" ]; then /bin/cat "$dir/$n.out"; fi
if [ -f "$dir/$n.err" ]; then /bin/cat "$dir/$n.err" >&2; fi
if [ ! -f "$dir/$n.code" ]; then printf 'no answer %s\n' "$n" >&2; exit 99; fi
read code < "$dir/$n.code"
exit "$code"
"#;

/// The recorded command at `line` of `commands.jsonl`.
fn command(line: usize) -> Value {
    serde_json::from_str(COMMANDS.lines().nth(line).unwrap()).unwrap()
}

/// The files of call `n` for `answer` in `dir`.
fn write_answer(dir: &Path, n: usize, answer: Answer) {
    let file = |kind: &str| dir.join(format!("{n}.{kind}"));
    let recorded = match answer {
        Answer::Hold => return fs::write(file("hold"), "").unwrap(),
        Answer::Unreachable => {
            fs::write(file("err"), format!("{UNREACHABLE}\n")).unwrap();
            return fs::write(file("code"), "1\n").unwrap();
        }
        Answer::Late(line) => {
            fs::write(file("late"), "").unwrap();
            command(line)
        }
        Answer::Recorded(line) => command(line),
    };
    fs::write(file("out"), recorded["stdout"].as_str().unwrap()).unwrap();
    fs::write(file("err"), recorded["stderr"].as_str().unwrap()).unwrap();
    fs::write(file("code"), format!("{}\n", recorded["code"])).unwrap();
}

/// The answers of the recorded commands `lines`, in order.
pub(crate) fn recorded(lines: &[usize]) -> Vec<Answer> {
    lines.iter().map(|&line| Answer::Recorded(line)).collect()
}

/// The job settings of `root` with the fake docker on `PATH`, which gives
/// `answers` in order. The directory of its files.
pub(crate) fn on_fake(root: &TempDir, answers: &[Answer]) -> (JobSettings, PathBuf) {
    let settings = with_docker(root.path());
    let dir = root.path().join("fake");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("count"), "0\n").unwrap();
    fs::write(dir.join("calls"), "").unwrap();
    for (at, answer) in answers.iter().enumerate() {
        write_answer(&dir, at + 1, *answer);
    }
    let script = FAKE.replace("DIR", &dir.display().to_string());
    fs::write(root.path().join("bin/docker"), script).unwrap();
    (settings, dir)
}

/// The lines the fake docker wrote to `file` of `dir`, one per call.
fn logged(dir: &Path, file: &str) -> Vec<String> {
    let text = fs::read_to_string(dir.join(file)).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

/// The argument lines of the calls the fake docker got.
pub(crate) fn calls(dir: &Path) -> Vec<String> {
    logged(dir, "calls")
}

/// The first `count` items of `items`, however many there are.
fn first(items: &[String], count: usize) -> Vec<String> {
    items.iter().take(count).cloned().collect()
}

/// What a call does: its first argument, and the second one for a network
/// command.
fn verb(arguments: &str) -> String {
    let mut words = arguments.split(' ');
    let first = words.next().unwrap_or_default();
    match (first, words.next()) {
        ("network", Some(second)) => format!("network {second}"),
        _ => first.to_owned(),
    }
}

/// The verbs of the recorded commands `lines`.
fn recorded_verbs(lines: &[usize]) -> Vec<String> {
    let verbs = lines.iter().map(|&line| {
        let arguments = command(line)["args"].as_array().unwrap()[1..]
            .iter()
            .map(|argument| argument.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        verb(&arguments.join(" "))
    });
    verbs.collect()
}

fn verbs(dir: &Path) -> Vec<String> {
    calls(dir).iter().map(|call| verb(call)).collect()
}

fn step(name: &str, conclusion: u8) -> (String, Value) {
    (name.to_owned(), json!(conclusion))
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

/// Runs the job with the fake docker giving `answers`; `stop` is told once
/// the fake docker got more than `after` calls. The listener's lines and
/// the directory of the fake's files.
async fn run_stopped_after(
    tls: &TlsMock,
    answers: &[Answer],
    stop: Stop,
    after: usize,
) -> (Lines, PathBuf, TempDir) {
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, answers);
    let called = async || calls(&dir).len() > after;
    let lines = run_stopped(tls, hosting(settings), stop, called).await;
    (lines, dir, root)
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
    // "Set up job" adds "Initialize containers", which registers "Stop
    // containers". Docker gets the recorded commands for them, in the same
    // order, and runs in the job's workspace.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, &recorded(&[&START[..], &REMOVE[..]].concat()));
    let lines = run_job(&tls, hosting(settings)).await;
    let expected = recorded_verbs(&[&START[..], &REMOVE[..]].concat());
    assert_eq!(verbs(&dir), expected);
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
async fn the_docker_commands_get_the_arguments_and_the_lines_of_the_step() {
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, &recorded(&[&START[..], &REMOVE[..]].concat()));
    let docker = root.path().join("bin/docker").display().to_string();
    run_job(&tls, hosting(settings)).await;
    let calls = calls(&dir);
    assert_eq!(calls[0], "version --format '{{.Server.APIVersion}}'");
    assert_eq!(
        calls[9],
        format!(
            "inspect --format {{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}} {}",
            command(9)["args"][4].as_str().unwrap()
        )
    );
    // Each command runs in the job's workspace,
    // `{work}/{registration}/{repository}/{repository}`, with the process
    // environment.
    let directories = logged(&dir, "directories");
    assert_eq!(directories, vec![directories[0].clone(); calls.len()]);
    let work = fs::canonicalize(root.path().join("work")).unwrap();
    let workspace = Path::new(&directories[0]).strip_prefix(&work).unwrap();
    let parts: Vec<_> = workspace.iter().collect();
    assert_eq!(parts.len(), 3, "{workspace:?}");
    assert_eq!(parts[1], parts[2], "{workspace:?}");
    let path = root.path().join("bin").display().to_string();
    assert_eq!(logged(&dir, "paths"), vec![path; calls.len()]);
    let log = job_log(&tls).await;
    let version = format!("##[command]{docker} version --format '{{{{.Server.APIVersion}}}}'");
    assert!(log.contains(&version), "{log:?}");
    assert!(log.contains(&"Docker daemon API version: '1.57'".to_owned()));
    assert!(log.contains(&"Status: Image is up to date for ubuntu:24.04".to_owned()));
}

#[tokio::test(flavor = "current_thread")]
async fn a_docker_that_cannot_reach_its_engine_fails_both_container_steps() {
    // "Stop containers" is registered before the failure and fails without
    // a network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, &[Answer::Unreachable]);
    let docker = root.path().join("bin/docker").display().to_string();
    run_job(&tls, hosting(settings)).await;
    assert_eq!(calls(&dir).len(), 1);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, FAILURE),
        step(STOP, FAILURE),
    ];
    assert_eq!(records(&tls).await, steps);
    let log = job_log(&tls).await;
    let exit = format!(
        "##[error]Exit code 1 returned from process: file name '{docker}', arguments 'version --format '{{{{.Server.APIVersion}}}}''."
    );
    assert!(log.contains(&UNREACHABLE.to_owned()), "{log:?}");
    assert!(log.contains(&exit), "{log:?}");
    let no_network = format!("##[error]{}", ContainerError::NoNetwork);
    assert!(log.contains(&no_network), "{log:?}");
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "failed");
    assert_eq!(annotations, failure(NOT_STARTED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_pull_still_removes_the_network_the_step_made() {
    // The pull is tried three times; the post step removes what the failed
    // step made.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut lines = START[..NETWORK_MADE].to_vec();
    lines.extend([PULL_REFUSED; 3]);
    lines.push(NETWORK_RM);
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, &recorded(&lines));
    run_job(&tls, hosting(settings)).await;
    assert_eq!(verbs(&dir), recorded_verbs(&lines));
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, FAILURE),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await.1, failure(NOT_STARTED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_a_listing_lets_it_end_and_cuts_the_next_command() {
    // A command that returns lines runs to its end; the first command that
    // returns an exit code is cut. Nothing was made, so "Stop containers"
    // has no network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = vec![Answer::Late(0)];
    answers.extend(recorded(&START[1..]));
    let (lines, dir, _root) = run_stopped_after(&tls, &answers, Stop::Cancel, 0).await;
    let seen = verbs(&dir);
    assert_eq!(first(&seen, 3), recorded_verbs(&START[..3]));
    assert!(!seen.contains(&"network create".to_owned()), "{seen:?}");
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, FAILURE),
    ];
    assert_eq!(records(&tls).await, steps);
    let log = job_log(&tls).await;
    assert!(log.contains(&"Docker daemon API version: '1.57'".to_owned()));
    assert!(log.contains(&format!("##[error]{CANCELED}")));
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_the_pull_lets_the_post_step_remove_the_network() {
    // "Stop containers" has the condition always(): a cancel lets it run.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START[..NETWORK_MADE]);
    answers.push(Answer::Hold);
    answers.push(Answer::Recorded(NETWORK_RM));
    let (_, dir, _root) = run_stopped_after(&tls, &answers, Stop::Cancel, NETWORK_MADE).await;
    let mut expected = recorded_verbs(&START[..=NETWORK_MADE]);
    expected.extend(recorded_verbs(&[NETWORK_RM]));
    assert_eq!(verbs(&dir), expected);
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_during_the_create_keeps_the_container_for_the_post_step() {
    // The create runs to its end, so its container is known and "Stop
    // containers" removes it with the network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START[..CREATE]);
    answers.push(Answer::Late(START[CREATE]));
    answers.extend(recorded(&REMOVE));
    let (_, dir, _root) = run_stopped_after(&tls, &answers, Stop::Cancel, CREATE).await;
    let seen = verbs(&dir);
    assert_eq!(first(&seen, CREATE + 1), recorded_verbs(&START[..=CREATE]));
    let last: Vec<String> = seen.iter().rev().take(2).rev().cloned().collect();
    assert_eq!(last, recorded_verbs(&REMOVE));
    assert!(!seen.contains(&"inspect".to_owned()), "{seen:?}");
    let steps = [
        step("Set up job", SUCCESS),
        step(INITIALIZE, CANCELLED),
        step(STOP, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    let removed = format!(
        "rm --force {}",
        command(REMOVE[0])["args"][3].as_str().unwrap()
    );
    assert!(calls(&dir).contains(&removed));
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_during_the_pull_skips_the_post_step_and_logs_its_line_once() {
    // A shutdown is not checked against always(), so the post step is
    // skipped. The job context's line comes before the step's error, and
    // only once.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START[..NETWORK_MADE]);
    answers.push(Answer::Hold);
    let (lines, dir, _root) = run_stopped_after(&tls, &answers, Stop::Shutdown, NETWORK_MADE).await;
    assert_eq!(calls(&dir).len(), NETWORK_MADE + 1);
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
    // A cancel while a step runs marks the job canceled; the step of
    // always() goes on.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START);
    answers.push(Answer::Late(REMOVE[0]));
    answers.push(Answer::Recorded(REMOVE[1]));
    let (_, dir, _root) = run_stopped_after(&tls, &answers, Stop::Cancel, START.len()).await;
    assert_eq!(calls(&dir).len(), START.len() + REMOVE.len());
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
    // The cut removal ends the step before the network.
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START);
    answers.push(Answer::Hold);
    let (_, dir, _root) = run_stopped_after(&tls, &answers, Stop::Shutdown, START.len()).await;
    assert_eq!(calls(&dir).len(), START.len() + 1);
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
    // Completing the job keeps the result the steps gave. The job log
    // metadata answers late, so the cancel comes while the queues drain.
    let tls = TlsMock::start().await;
    let late = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(300));
    mount(&tls, "POST", JOB_METADATA, late, 1).await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    let (settings, _) = on_fake(&root, &recorded(&[&START[..], &REMOVE[..]].concat()));
    let draining = async || !requests(&tls, "POST", JOB_METADATA).await.is_empty();
    run_stopped(&tls, hosting(settings), Stop::Cancel, draining).await;
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "failed");
    assert_eq!(annotations, failure(STEPS_CANNOT_RUN));
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_before_the_container_step_skips_it_and_registers_no_post_step() {
    // The step starts first, then the stop is read; the post step is
    // registered only by the step's own work.
    for stop in [Stop::Cancel, Stop::Shutdown] {
        let tls = TlsMock::start().await;
        serve(&tls).await;
        let root = TempDir::new().unwrap();
        let (settings, dir) = on_fake(&root, &[]);
        let ran = steps_after(&tls, hosting(settings), stop).await;
        let shutdown = stop == Stop::Shutdown;
        let expected = Ran {
            reached: Reached::NotStarted,
            stop: Some(stop),
        };
        assert_eq!(ran, expected);
        assert_eq!(calls(&dir), Vec::<String>::new());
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
