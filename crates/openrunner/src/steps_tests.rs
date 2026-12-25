// The tests of container jobs are left out on Windows, so their helpers have
// no user there.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_protocol::vss;
use openrunner_testkit::TlsMock;
use openrunner_worker::containers::ContainerError;
use openrunner_worker::timeline::COMPLETE_JOB;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::watch;

use super::*;
use crate::config::ExecutionPolicy;
use crate::dispatch::Dispatcher;
use crate::job::tests::job_request;
use crate::job::{handle, run, tell};
use crate::listener::Host;
use crate::listener::tests::{
    Lines, hosting, json_answer, mount, no_files, registration, requests, with_host,
};
use crate::retries::AcquireThrottle;
use crate::setup::tests::{
    JOB_BLOB, JOB_METADATA, blobs, job_body, records, run_job, serving, with_docker,
};
use crate::setup::{JobSettings, Ran, run_steps};
use crate::test_files::{docker_in, shell_path};

/// The docker commands of the recorded run, one JSON object per line: the
/// arguments, the exit code and both streams.
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");

/// The recorded commands of "Initialize containers": version twice, the
/// cleanup, the network, the pull, create, start, the running check and the
/// read of the container's environment.
pub(crate) const START: [usize; 10] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
/// How many commands of `START` come before the pull; the last of them is
/// `network create`.
pub(crate) const NETWORK_MADE: usize = 5;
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

// A test whose steps run in a container is only for Unix: Windows refuses
// containers, and the fake docker is a shell script.

/// The fake docker: it counts its calls, writes each call's arguments,
/// working directory and `PATH` as one line each to `calls`, `directories`
/// and `paths`, then gives the answer files of that call. Its `PATH` holds
/// no other program, so it names each one by its path. The calls about images
/// after the job go to `image_calls`; a file with their first two arguments
/// as its name answers them.
const FAKE: &str = r#"#!/bin/sh
dir='DIR'
if [ "$1" = "image" ] || [ "$1" = "images" ]; then
  printf '%s\n' "$*" >> "$dir/image_calls"
  if [ -f "$dir/$1 $2" ]; then exec /bin/cat "$dir/$1 $2"; fi
  exit 1
fi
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
    fs::write(docker_in(&root.path().join("bin")), script).unwrap();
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

fn skipped_job_body(tls: &TlsMock) -> Value {
    let mut body = job_body(tls);
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000010",
        "type": "action",
        "condition": "false",
        "name": "skipped-step",
        "displayNameToken": { "type": 0, "lit": "Skipped step" },
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [{ "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "true" } }]
        }
    }]);
    body
}

/// A results service and run service for one job on `tls`.
pub(crate) async fn serve(tls: &TlsMock) {
    serving(tls, &skipped_job_body(tls)).await;
    blobs(tls, 201).await;
}

/// The body of the one completejob call: its conclusion and annotations.
async fn completion(tls: &TlsMock) -> (Value, Value) {
    let completes = requests(tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    (sent["conclusion"].clone(), sent["annotations"].clone())
}

/// The lines of the job log, which holds every step line too.
async fn job_log(tls: &TlsMock) -> Vec<String> {
    crate::setup::tests::uploaded(tls, JOB_BLOB).await
}

/// Handles the job request and runs its job; `stop` is told once `ready`
/// says so. The lines the listener wrote.
pub(crate) async fn run_stopped(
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
            run_steps(&mut listener.job_inputs(), &job, body, &receiver, None).await
        },
    )
    .await;
    ran.unwrap()
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SUCCESS),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "succeeded");
    assert_eq!(annotations, json!([]));
    assert!(lines.has("Job basic completed with result: Succeeded"));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn the_end_of_a_job_removes_the_old_version_of_its_image_alone() {
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let root = TempDir::new().unwrap();
    let (settings, dir) = on_fake(&root, &recorded(&[&START[..], &REMOVE[..]].concat()));
    let [old, new, other] = ["a", "b", "c"].map(|digit| format!("sha256:{}", digit.repeat(64)));
    let record = json!({ "current": { "ubuntu:24.04": old }, "old": [] });
    let file = root.path().join("job-images.json");
    crate::files::write_private(&file, record.to_string().as_bytes()).unwrap();
    fs::write(dir.join("image inspect"), format!("{new}\n")).unwrap();
    let images = format!("{new} 24.04\n{old} <none>\n{other} <none>\n");
    fs::write(dir.join("images --all"), images).unwrap();
    fs::write(dir.join("image rm"), "").unwrap();
    let lines = run_job(&tls, hosting(settings)).await;
    let removals = logged(&dir, "image_calls").into_iter();
    let removals: Vec<_> = removals
        .filter(|call| call.starts_with("image rm"))
        .collect();
    assert_eq!(removals, [format!("image rm {old}")]);
    assert!(lines.has(&format!("Removed the old version of a job image: {old}")));
    // Nothing of it is in the log of the job.
    assert!(!job_log(&tls).await.iter().any(|line| line.contains(&old)));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, FAILURE),
        step(COMPLETE_JOB, SUCCESS),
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
    assert_eq!(annotations, json!([]));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SUCCESS),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await.1, json!([]));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, FAILURE),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    let log = job_log(&tls).await;
    assert!(log.contains(&"Docker daemon API version: '1.57'".to_owned()));
    assert!(log.contains(&format!("##[error]{CANCELED}")));
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SUCCESS),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SUCCESS),
        step(COMPLETE_JOB, SUCCESS),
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
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SKIPPED),
        step(COMPLETE_JOB, SUCCESS),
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
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, SUCCESS),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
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
        step("Skipped step", SKIPPED),
        step(STOP, CANCELLED),
        step(COMPLETE_JOB, SUCCESS),
    ];
    assert_eq!(records(&tls).await, steps);
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn a_stop_after_the_last_step_leaves_the_job_succeeded() {
    // Completing the job keeps the result the steps gave. The job log
    // metadata answers late, so the cancel comes while the queues drain.
    let tls = TlsMock::start().await;
    let late = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(300));
    mount(&tls, "POST", JOB_METADATA, late, 1).await;
    serve(&tls).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, _) = on_fake(&root, &recorded(&[&START[..], &REMOVE[..]].concat()));
    let draining = async || !requests(&tls, "POST", JOB_METADATA).await.is_empty();
    run_stopped(&tls, hosting(settings), Stop::Cancel, draining).await;
    let (conclusion, annotations) = completion(&tls).await;
    assert_eq!(conclusion, "succeeded");
    assert_eq!(annotations, json!([]));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn a_stop_before_the_container_step_skips_it_and_registers_no_post_step() {
    // The step starts first, then the stop is read; the post step is
    // registered only by the step's own work.
    for stop in [Stop::Cancel, Stop::Shutdown] {
        let tls = TlsMock::start().await;
        serve(&tls).await;
        let Ok(root) = TempDir::new() else {
            panic!("create temp dir");
        };
        let (settings, dir) = on_fake(&root, &[]);
        let ran = Box::pin(steps_after(&tls, hosting(settings), stop)).await;
        let shutdown = stop == Stop::Shutdown;
        assert_eq!(ran.reached, Reached::NotStarted);
        assert_eq!(ran.stop, Some(stop));
        assert_eq!(ran.step_results.as_ref().map(Vec::len), Some(4));
        assert_eq!(calls(&dir), Vec::<String>::new());
        let steps = [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SKIPPED),
            step("Skipped step", SKIPPED),
            step(COMPLETE_JOB, SUCCESS),
        ];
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

const WF_FAKE: &str = r#"#!/bin/sh
dir='DIR'
if [ "$1" = "exec" ] && [ "$2" = "--user" ]; then
  printf '%s\n' "$*" >> "$dir/cleanup_calls"
  if [ -f "$dir/clean_exec.code" ]; then
    read code < "$dir/clean_exec.code"
    exit "$code"
  fi
  /usr/bin/find . -mindepth 1 -maxdepth 1 -exec /bin/rm -rf -- {} +
  exit 0
fi
if [ "$1" = "run" ] && [ "$2" = "--rm" ]; then
  printf '%s\n' "$*" >> "$dir/cleanup_calls"
  if [ -f "$dir/clean_run.code" ]; then
    read code < "$dir/clean_run.code"
    exit "$code"
  fi
  /usr/bin/find . -mindepth 1 -maxdepth 1 -exec /bin/rm -rf -- {} +
  exit 0
fi
if [ "$1" = "exec" ]; then
  case "$*" in
    *"command -v bash"*)
      printf '/usr/bin/bash\n'
      exit 0
      ;;
    *"/lib/ld-musl-"*)
      printf 'glibc\n'
      exit 0
      ;;
  esac
  read k < "$dir/exec_n"
  k=$((k + 1))
  printf '%s\n' "$k" > "$dir/exec_n"
  printf '%s\n' "$*" >> "$dir/exec_calls"
  printf '%s|FOO=%s|KEEP=%s|SEEN=%s\n' "$k" "${FOO:-}" "${KEEP:-}" "${SEEN:-}" >> "$dir/exec_env"
  if [ -f "$dir/exec_$k.sh" ]; then . "$dir/exec_$k.sh"; fi
  if [ -f "$dir/exec_$k.hold" ]; then exec /bin/sleep 30; fi
  if [ -f "$dir/exec_$k.late" ]; then /bin/sleep 0.3; fi
  if [ -f "$dir/exec_$k.out" ]; then /bin/cat "$dir/exec_$k.out"; fi
  if [ ! -f "$dir/exec_$k.code" ]; then exit 0; fi
  read code < "$dir/exec_$k.code"
  exit "$code"
fi
if [ "$1" = "build" ] || [ "$1" = "rmi" ] || { [ "$1" = "run" ] && [ "$2" = "--name" ]; }; then
  printf '%s\n' "$*" >> "$dir/docker_action_calls"
  printf '%s|HOME=%s|WS=%s|IN=%s|EXTRA=%s\n' "$1" "${HOME:-}" "${GITHUB_WORKSPACE:-}" "${INPUT_WHO:-}" "${CUSTOM_VAR:-}" >> "$dir/docker_action_env"
  if [ -f "$dir/docker_action.sh" ]; then . "$dir/docker_action.sh"; fi
  exit 0
fi
if [ "$1" = "pull" ] && [ "$2" != "ubuntu:24.04" ]; then
  printf '%s\n' "$*" >> "$dir/docker_action_calls"
  exit 0
fi
read n < "$dir/count"
n=$((n + 1))
printf '%s\n' "$n" > "$dir/count"
printf '%s\n' "$*" >> "$dir/calls"
if [ -f "$dir/$n.hold" ]; then exec /bin/sleep 30; fi
if [ -f "$dir/$n.out" ]; then /bin/cat "$dir/$n.out"; fi
if [ ! -f "$dir/$n.code" ]; then printf 'no answer %s\n' "$n" >&2; exit 99; fi
read code < "$dir/$n.code"
exit "$code"
"#;

struct ExecSpec {
    out: &'static str,
    code: i32,
    hold: bool,
    late: bool,
}

fn ok_exec() -> ExecSpec {
    ExecSpec {
        out: "",
        code: 0,
        hold: false,
        late: false,
    }
}

fn on_workflow_fake(root: &TempDir, execs: &[ExecSpec]) -> (JobSettings, PathBuf) {
    let settings = with_docker(root.path());
    let dir = root.path().join("fake");
    assert!(fs::create_dir(&dir).is_ok());
    assert!(fs::write(dir.join("count"), "0\n").is_ok());
    assert!(fs::write(dir.join("exec_n"), "0\n").is_ok());
    assert!(fs::write(dir.join("calls"), "").is_ok());
    for (at, line) in START.iter().chain(REMOVE.iter()).enumerate() {
        write_answer(&dir, at + 1, Answer::Recorded(*line));
    }
    for (at, spec) in execs.iter().enumerate() {
        let idx = at + 1;
        if spec.hold {
            assert!(fs::write(dir.join(format!("exec_{idx}.hold")), "").is_ok());
        } else {
            if spec.late {
                assert!(fs::write(dir.join(format!("exec_{idx}.late")), "").is_ok());
            }
            assert!(fs::write(dir.join(format!("exec_{idx}.out")), spec.out).is_ok());
            assert!(
                fs::write(
                    dir.join(format!("exec_{idx}.code")),
                    format!("{}\n", spec.code)
                )
                .is_ok()
            );
        }
    }
    let script = WF_FAKE.replace("DIR", &dir.display().to_string());
    assert!(fs::write(docker_in(&root.path().join("bin")), script).is_ok());
    (settings, dir)
}

fn script_step(id_suffix: &str, name: &str, condition: &str, script: &str) -> Value {
    json!({
        "id": format!("00000000-0000-0000-0000-0000000000{id_suffix}"),
        "type": "action",
        "contextName": name,
        "name": name,
        "displayNameToken": { "type": 0, "lit": name },
        "condition": condition,
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [{ "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": script } }]
        }
    })
}

/// [`script_step`] with the shell `sh`, which every machine of the tests has.
fn sh_step(id_suffix: &str, name: &str, condition: &str, script: &str) -> Value {
    let mut step = script_step(id_suffix, name, condition, script);
    step["inputs"]["map"].as_array_mut().unwrap().push(json!({
        "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "sh" }
    }));
    step
}

async fn step_orders(tls: &TlsMock) -> Vec<(String, i64)> {
    let mut seen: Vec<(String, String, i64)> = Vec::new();
    for update in requests(tls, "POST", crate::setup::tests::STEPS_UPDATE).await {
        let Ok(sent) = serde_json::from_slice::<Value>(&update.body) else {
            panic!("valid steps update json");
        };
        let Some(items) = sent["steps"].as_array() else {
            panic!("steps array");
        };
        for item in items {
            let Some(id) = item["external_id"].as_str() else {
                panic!("external_id");
            };
            let Some(name) = item["name"].as_str() else {
                panic!("name");
            };
            let Some(order) = item["number"].as_i64() else {
                panic!("order");
            };
            if !seen.iter().any(|(known, _, _)| known == id) {
                seen.push((id.to_owned(), name.to_owned(), order));
            }
        }
    }
    seen.into_iter().map(|(_, n, o)| (n, o)).collect()
}

#[test]
fn merge_task_results_matches_all_transitions() {
    use TaskResult::{Abandoned, Canceled, Failed, Skipped, Succeeded, SucceededWithIssues};
    let all = [
        Succeeded,
        SucceededWithIssues,
        Failed,
        Canceled,
        Skipped,
        Abandoned,
    ];
    for coming in all {
        assert_eq!(merge_task_results(None, coming), coming);
        assert_eq!(merge_task_results(Some(coming), coming), coming);
        assert_eq!(merge_task_results(Some(Succeeded), coming), coming);
        assert_eq!(merge_task_results(Some(coming), Succeeded), coming);
    }
    for worse in [Failed, Canceled, Skipped, Abandoned] {
        assert_eq!(merge_task_results(Some(Failed), worse), worse);
        assert_eq!(merge_task_results(Some(Canceled), worse), Canceled);
        assert_eq!(merge_task_results(Some(Skipped), worse), Skipped);
        assert_eq!(merge_task_results(Some(Abandoned), worse), Abandoned);
    }
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn recorded_basic_job_runs_all_script_steps_and_completes_as_succeeded() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ExecSpec {
            out: "",
            code: 3,
            hold: false,
            late: false,
        },
    ];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    let lines = run_job(&tls, hosting(settings)).await;
    assert_eq!(logged(&dir, "exec_calls").len(), 7);
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("Plain run step", SUCCESS),
            step("Expression in run", SUCCESS),
            step("Step env and working directory", SUCCESS),
            step("Write file commands", SUCCESS),
            step("Read file commands", SUCCESS),
            step("Workflow commands", SUCCESS),
            step("Failing step that is allowed", SUCCESS),
            step("Skipped step", SKIPPED),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    assert_eq!(
        step_orders(&tls).await,
        [
            ("Set up job".to_owned(), 1),
            (INITIALIZE.to_owned(), 2),
            ("Plain run step".to_owned(), 3),
            ("Expression in run".to_owned(), 4),
            ("Step env and working directory".to_owned(), 5),
            ("Write file commands".to_owned(), 6),
            ("Read file commands".to_owned(), 7),
            ("Workflow commands".to_owned(), 8),
            ("Failing step that is allowed".to_owned(), 9),
            ("Skipped step".to_owned(), 10),
            (STOP.to_owned(), 20),
            (COMPLETE_JOB.to_owned(), 21),
        ]
    );
    assert_eq!(completion(&tls).await, (json!("succeeded"), json!([])));
    assert!(lines.has("Job basic completed with result: Succeeded"));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn step_env_overrides_job_env_and_failure_marks_step_failed_and_skips_later_success() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["environmentVariables"] = json!([{
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "FOO" }, "Value": { "type": 0, "lit": "job" } },
            { "Key": { "type": 0, "lit": "KEEP" }, "Value": { "type": 0, "lit": "yes" } }
        ]
    }]);
    let mut s1 = script_step("01", "s1", "success()", "echo s1");
    s1["environment"] = json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "FOO" }, "Value": { "type": 0, "lit": "step" } },
            { "Key": { "type": 0, "lit": "SEEN" }, "Value": { "type": 3, "expr": "env.FOO" } }
        ]
    });
    let mut s2 = script_step("02", "s2", "success()", "echo s2");
    s2["environment"] = json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "BAD" }, "Value": { "type": 3, "expr": "fromJSON('oops')" } }
        ]
    });
    let mut s3 = script_step("03", "s3", "success()", "echo s3");
    s3["environment"] = json!({
        "type": 2,
        "map": [{ "Key": { "type": 0, "lit": "AFTER" }, "Value": { "type": 0, "lit": "no" } }]
    });
    body["steps"] = json!([s1, s2, s3]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, dir) = on_workflow_fake(&root, &[ok_exec()]);
    run_job(&tls, hosting(settings)).await;
    assert_eq!(
        logged(&dir, "exec_env"),
        vec!["1|FOO=step|KEEP=yes|SEEN=job"]
    );
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step("s2", FAILURE),
            step("s3", SKIPPED),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn step_conditions_handle_false_failure_always_cancelled_and_expression_errors() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([
        script_step("01", "s1", "success()", "exit 2"),
        script_step("02", "s2", "success()", "echo skipped"),
        script_step("03", "s3", "failure()", "echo on-failure"),
        script_step("04", "s4", "invalid((", "echo bad-if"),
        script_step("05", "s5", "always()", "echo on-always"),
        script_step("06", "s6", "cancelled()", "echo not-cancelled")
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ExecSpec {
            out: "",
            code: 2,
            hold: false,
            late: false,
        },
        ok_exec(),
        ok_exec(),
    ];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;
    assert_eq!(logged(&dir, "exec_calls").len(), 3);
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", FAILURE),
            step("s2", SKIPPED),
            step("s3", SUCCESS),
            step("s4", FAILURE),
            step("s5", SUCCESS),
            step("s6", SKIPPED),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn continue_on_error_records_failure_outcome_and_success_conclusion() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let mut s1 = script_step("01", "s1", "success()", "exit 3");
    s1["continueOnError"] = json!({ "type": 5, "bool": true });
    let mut s2 = script_step("02", "s2", "success()", "echo ok");
    s2["environment"] = json!({
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "SEEN" },
            "Value": { "type": 3, "expr": "format('{0}-{1}', steps.s1.outcome, steps.s1.conclusion)" }
        }]
    });
    body["steps"] = json!([s1, s2]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ExecSpec {
            out: "",
            code: 3,
            hold: false,
            late: false,
        },
        ok_exec(),
    ];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;
    assert_eq!(
        logged(&dir, "exec_env"),
        vec!["1|FOO=|KEEP=|SEEN=", "2|FOO=|KEEP=|SEEN=failure-success"]
    );
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step("s2", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    assert_eq!(completion(&tls).await, (json!("succeeded"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn continue_on_error_expression_error_logs_two_errors_and_fails_job() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let mut s1 = script_step("01", "s1", "success()", "exit 3");
    s1["continueOnError"] = json!({ "type": 0, "lit": "not-a-bool" });
    body["steps"] = json!([s1]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [ExecSpec {
        out: "",
        code: 3,
        hold: false,
        late: false,
    }];
    let (settings, _) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;
    let log = job_log(&tls).await;
    assert!(
        log.contains(&format!("##[error]{CONTINUE_ON_ERROR_MSG}")),
        "{log:?}"
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn cancel_during_running_step_re_evaluates_conditions_and_runs_always_and_cancelled() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([
        script_step("01", "s1", "success()", "sleep 30"),
        script_step("02", "s2", "success()", "echo skip"),
        script_step("03", "s3", "always()", "echo always"),
        script_step("04", "s4", "cancelled()", "echo cancelled")
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ExecSpec {
            out: "",
            code: 0,
            hold: true,
            late: false,
        },
        ok_exec(),
        ok_exec(),
    ];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    let ready = async || logged(&dir, "exec_calls").len() == 1;
    let lines = run_stopped(&tls, hosting(settings), Stop::Cancel, ready).await;
    assert_eq!(logged(&dir, "exec_calls").len(), 3);
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", CANCELLED),
            step("s2", SKIPPED),
            step("s3", SUCCESS),
            step("s4", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(log.contains(&format!("##[error]{CANCELED}")));
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn shutdown_cuts_running_step_skips_always_and_stop_and_logs_signal_once() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([
        script_step("01", "s1", "success()", "sleep 30"),
        script_step("02", "s2", "always()", "echo skipped")
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [ExecSpec {
        out: "",
        code: 0,
        hold: true,
        late: false,
    }];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    let ready = async || logged(&dir, "exec_calls").len() == 1;
    let lines = run_stopped(&tls, hosting(settings), Stop::Shutdown, ready).await;
    assert_eq!(logged(&dir, "exec_calls").len(), 1);
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", CANCELLED),
            step("s2", SKIPPED),
            step(STOP, SKIPPED),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    let shutdown = format!("##[error]{}", crate::job::SHUTDOWN_SIGNAL);
    assert_eq!(log.iter().filter(|l| **l == shutdown).count(), 1, "{log:?}");
    let at_shutdown = log.iter().position(|l| *l == shutdown);
    let at_canceled = log
        .iter()
        .position(|l| *l == format!("##[error]{CANCELED}"));
    assert!(at_shutdown < at_canceled, "{log:?}");
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn job_defaults_run_flows_to_script_steps_and_logs_debug_lines() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    body["defaults"] = json!([{
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "run" },
            "Value": {
                "type": 2,
                "map": [
                    { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } },
                    { "Key": { "type": 0, "lit": "working-directory" }, "Value": { "type": 0, "lit": "sub" } }
                ]
            }
        }]
    }]);
    body["steps"] = json!([script_step("01", "s1", "success()", "echo hi")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, dir) = on_workflow_fake(&root, &[ok_exec()]);
    run_job(&tls, hosting(settings)).await;
    let exec_calls = logged(&dir, "exec_calls");
    assert_eq!(exec_calls.len(), 1);
    assert!(
        exec_calls[0].contains("--workdir /__w/example-4de3a61bce0b/example-4de3a61bce0b/sub "),
        "{exec_calls:?}"
    );
    assert!(
        exec_calls[0].contains(" bash --noprofile --norc -e -o pipefail "),
        "{exec_calls:?}"
    );
    let log = job_log(&tls).await;
    assert!(log.contains(&"##[debug]Evaluating condition for step: 's1'".to_owned()));
    assert!(log.contains(&"##[debug]Starting: s1".to_owned()));
    assert!(
        log.contains(&"##[debug]Overwrite 'working-directory' base on job defaults.".to_owned())
    );
    assert!(log.contains(&"##[debug]Overwrite 'shell' base on job defaults.".to_owned()));
    assert!(log.contains(&"##[debug]Finishing: s1".to_owned()));
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn always_step_after_failed_initialize_fails_cleanly_without_container_id() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step("01", "s1", "always()", "echo hi")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, _) = on_fake(&root, &[Answer::Unreachable]);
    run_job(&tls, hosting(settings)).await;
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, FAILURE),
            step("s1", FAILURE),
            step(STOP, FAILURE),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(
        log.contains(&format!("##[error]{}", ContainerError::NoContainerId)),
        "{log:?}"
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));
}

/// A job on `os` that asks for a container and one that asks only for a
/// service. Each is refused with `error` in "Initialize containers", which
/// leaves nothing to stop, and docker is not called. A step that always runs
/// has no container to run in, but runs on the host next to a service, unless
/// the policy wants every job in a container.
async fn assert_containers_refused(os: &str, policy: ExecutionPolicy, error: &str) {
    let image = json!({ "type": 0, "lit": "alpine:3.20" });
    let services = json!({
        "type": 2,
        "map": [{ "Key": { "type": 0, "lit": "redis" }, "Value": image }]
    });
    let beside_service = if policy == ExecutionPolicy::Container {
        FAILURE
    } else {
        SUCCESS
    };
    for (field, value, always) in [
        ("jobContainer", image.clone(), FAILURE),
        ("jobServiceContainers", services, beside_service),
    ] {
        let tls = TlsMock::start().await;
        let mut body = job_body(&tls);
        body[field] = value;
        let last = sh_step("02", "s2", "always()", "echo hi");
        body["steps"] = json!([script_step("01", "s1", "success()", "echo no"), last]);
        serving(&tls, &body).await;
        blobs(&tls, 201).await;
        let root = TempDir::new().unwrap();
        let (mut settings, dir) = on_fake(&root, &[Answer::Unreachable]);
        settings.execution_mode = policy;
        let shells = shell_path();
        let mut search = vec![root.path().join("bin")];
        search.extend(std::env::split_paths(&shells));
        let search = std::env::join_paths(search).unwrap();
        settings.env = vec![("PATH".to_owned(), search.into_string().unwrap())];
        let mut host = hosting(settings);
        host.identity.os = os.to_owned();
        run_job(&tls, host).await;
        let log = job_log(&tls).await;
        assert_eq!(
            records(&tls).await,
            [
                step("Set up job", SUCCESS),
                step(INITIALIZE, FAILURE),
                step("s1", SKIPPED),
                step("s2", always),
                step(COMPLETE_JOB, SUCCESS),
            ],
            "{os} {field}: {log:?}"
        );
        assert!(log.contains(&format!("##[error]{error}")), "{log:?}");
        assert_eq!(calls(&dir), Vec::<String>::new());
        assert_eq!(completion(&tls).await.0, json!("failed"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_that_runs_only_on_the_host_refuses_containers() {
    for (os, error) in [
        (
            "macOS",
            "Container operations are only supported on Linux runners",
        ),
        (
            "Linux",
            "Container operations are disabled in host execution mode",
        ),
    ] {
        assert_containers_refused(os, ExecutionPolicy::Host, error).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn windows_refuses_containers_also_with_docker_on_the_path() {
    let error = "Container operations are only supported on Linux runners";
    for policy in [
        ExecutionPolicy::Auto,
        ExecutionPolicy::Host,
        ExecutionPolicy::Container,
    ] {
        assert_containers_refused("Windows", policy, error).await;
    }
}

/// Runs a job on `os` whose one step uses an image. The step must fail
/// without a call of docker. Gives the job log.
async fn log_of_refused_image_step(os: &str, policy: ExecutionPolicy) -> Vec<String> {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let mut image = script_step("01", "s1", "success()", "");
    image["reference"] = json!({ "type": "containerRegistry", "image": "alpine:3.20" });
    image["inputs"] = json!(null);
    body["steps"] = json!([image]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let (mut settings, dir) = on_fake(&root, &[Answer::Unreachable]);
    settings.execution_mode = policy;
    let mut host = hosting(settings);
    host.identity.os = os.to_owned();
    run_job(&tls, host).await;
    let log = job_log(&tls).await;
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step("s1", FAILURE),
            step(COMPLETE_JOB, SUCCESS),
        ],
        "{log:?}"
    );
    assert_eq!(calls(&dir), Vec::<String>::new());
    log
}

#[tokio::test(flavor = "current_thread")]
async fn windows_refuses_a_docker_action_also_with_docker_on_the_path() {
    let log = log_of_refused_image_step("Windows", ExecutionPolicy::Auto).await;
    let error = "##[error]Container action is only supported on Linux";
    assert!(log.contains(&error.to_owned()), "{log:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn set_up_tells_that_no_image_is_prepared_where_only_linux_has_containers() {
    let line = "Container action is only supported on Linux, skip pull and build docker images.";
    for (os, policy, count) in [
        ("Windows", ExecutionPolicy::Auto, 1),
        ("macOS", ExecutionPolicy::Host, 1),
        ("Linux", ExecutionPolicy::Host, 0),
    ] {
        let log = log_of_refused_image_step(os, policy).await;
        let found = log.iter().filter(|written| *written == line).count();
        assert_eq!(found, count, "{os}: {log:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn cancel_during_running_always_step_lets_it_finish_and_completes_as_canceled() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    body["steps"] = json!([
        script_step("01", "s1", "always()", "echo always"),
        script_step("02", "s2", "success()", "echo skip")
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [ExecSpec {
        out: "",
        code: 0,
        hold: false,
        late: true,
    }];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    let ready = async || logged(&dir, "exec_calls").len() == 1;
    let _lines = run_stopped(&tls, hosting(settings), Stop::Cancel, ready).await;
    assert_eq!(logged(&dir, "exec_calls").len(), 1);
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step("s2", SKIPPED),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(
        log.contains(
            &"##[debug]Re-evaluate condition on job cancellation for step: 's1'.".to_owned()
        ),
        "{log:?}"
    );
    assert!(!log.contains(&format!("##[error]{CANCELED}")), "{log:?}");
    assert_eq!(completion(&tls).await, (json!("canceled"), json!([])));
}

fn complete_body(raw: &[u8]) -> Value {
    let Ok(sent) = serde_json::from_slice::<Value>(raw) else {
        panic!("valid completejob json");
    };
    sent
}

fn assert_iso_utc(stamp: &Value) {
    let Some(text) = stamp.as_str() else {
        panic!("expected timestamp string: {stamp:?}");
    };
    assert!(text.ends_with('Z') && text.contains('T'), "{text}");
}

fn assert_step_entry(
    entry: &Value,
    name: &str,
    conclusion: &str,
    kind: Option<&str>,
    action: Option<&str>,
) {
    assert_eq!(entry["name"], name);
    assert_eq!(entry["status"], "completed");
    assert_eq!(entry["conclusion"], conclusion);
    assert_eq!(entry.get("type").and_then(Value::as_str), kind);
    assert_eq!(entry.get("action_name").and_then(Value::as_str), action);
    assert_iso_utc(&entry["started_at"]);
    assert_iso_utc(&entry["completed_at"]);
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn completejob_payload_carries_empty_outputs_step_results_and_telemetry_omitted() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ExecSpec {
            out: "",
            code: 3,
            hold: false,
            late: false,
        },
    ];
    let (settings, _) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "succeeded");
    assert_eq!(sent["outputs"], json!({}));
    assert_eq!(sent["annotations"], json!([]));
    assert!(sent.get("telemetry").is_none());
    let Some(results) = sent["stepResults"].as_array() else {
        panic!("stepResults array");
    };
    assert_eq!(results.len(), 12);
    assert_step_entry(
        &results[0],
        "Set up job",
        "succeeded",
        Some("runner"),
        Some("setup_job"),
    );
    assert_step_entry(
        &results[1],
        INITIALIZE,
        "succeeded",
        Some("runner"),
        Some("initialize_containers"),
    );
    assert_step_entry(
        &results[2],
        "Plain run step",
        "succeeded",
        Some("run"),
        Some("sh"),
    );
    assert_step_entry(
        &results[8],
        "Failing step that is allowed",
        "succeeded",
        Some("run"),
        Some("sh"),
    );
    let Some(step_anns) = results[8]["annotations"].as_array() else {
        panic!("failing allowed step annotations");
    };
    assert_eq!(step_anns.len(), 1);
    assert_eq!(step_anns[0]["level"], "failure");
    assert_eq!(step_anns[0]["stepNumber"], 9);
    assert_step_entry(&results[9], "Skipped step", "skipped", None, None);
    assert_step_entry(
        &results[10],
        STOP,
        "succeeded",
        Some("runner"),
        Some("stop_containers"),
    );
    assert_step_entry(
        &results[11],
        COMPLETE_JOB,
        "succeeded",
        Some("runner"),
        Some("complete_job"),
    );
    let log = job_log(&tls).await;
    // The job uses no action.
    let line = |text: &str| log.iter().position(|line| line == text).unwrap();
    assert!(line("Prepare all required actions") < line("Complete job name: basic"));
    for expected in [
        "##[debug]Starting: Complete job",
        "Cleaning up orphan processes",
        "##[debug]Finishing: Complete job",
    ] {
        assert!(log.contains(&expected.to_owned()), "{expected}: {log:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn temp_directory_is_cleaned_before_and_after_job() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let reg = registration(&tls, false);
    let temp = root
        .path()
        .join("work")
        .join(&reg.settings.agent_name)
        .join("_temp");
    assert!(fs::create_dir_all(&temp).is_ok());
    let stale = temp.join("stale.txt");
    assert!(fs::write(&stale, "old").is_ok());
    let execs = core::array::from_fn::<_, 7, _>(|_| ok_exec());
    let (settings, _) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;
    assert!(temp.is_dir());
    let Ok(entries) = fs::read_dir(&temp) else {
        panic!("read _temp dir");
    };
    assert_eq!(entries.count(), 0);
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn actions_send_job_level_annotations_gates_shutdown_annotation() {
    for enabled in [false, true] {
        let tls = TlsMock::start().await;
        let mut body = job_body(&tls);
        if enabled {
            body["variables"]["actions_send_job_level_annotations"] = json!({ "value": "true" });
        }
        body["steps"] = json!([script_step("01", "s1", "success()", "sleep 30")]);
        serving(&tls, &body).await;
        blobs(&tls, 201).await;
        let Ok(root) = TempDir::new() else {
            panic!("create temp dir");
        };
        let execs = [ExecSpec {
            out: "",
            code: 0,
            hold: true,
            late: false,
        }];
        let (settings, dir) = on_workflow_fake(&root, &execs);
        let ready = async || logged(&dir, "exec_calls").len() == 1;
        run_stopped(&tls, hosting(settings), Stop::Shutdown, ready).await;
        let (conclusion, annotations) = completion(&tls).await;
        assert_eq!(conclusion, "failed");
        if enabled {
            let Some(items) = annotations.as_array() else {
                panic!("annotations array");
            };
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["level"], "failure");
            assert_eq!(items[0]["message"], crate::job::SHUTDOWN_SIGNAL);
            assert_eq!(items[0]["startLine"], items[0]["endLine"]);
            assert!(items[0]["startLine"].as_u64() > Some(0));
            assert!(items[0].get("stepNumber").is_none());
        } else {
            assert_eq!(annotations, json!([]));
        }
    }
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn file_command_summary_uploads_and_command_failed_respects_continue_on_error() {
    let tls = TlsMock::start().await;
    let s1 = script_step("01", "s1", "success()", "echo one");
    let mut s2 = script_step("02", "s2", "success()", "echo two");
    s2["continueOnError"] = json!({ "type": 5, "bool": true });
    let mut s3 = script_step("03", "s3", "success()", "echo recovered");
    s3["environment"] = json!({
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "SEEN" },
            "Value": { "type": 3, "expr": "format('{0}-{1}', steps.s2.outcome, steps.s2.conclusion)" }
        }]
    });
    let mut body = job_body(&tls);
    body["steps"] = json!([s1, s2, s3]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let summary_url_path =
        "/results/twirp/results.services.receiver.Receiver/GetStepSummarySignedBlobURL";
    let summary_meta_path =
        "/results/twirp/results.services.receiver.Receiver/CreateStepSummaryMetadata";
    mount(
        &tls,
        "POST",
        summary_url_path,
        json_answer(
            200,
            &json!({
                "summary_url": tls.url("/summary_blob?sp=cw&sig=sig"),
                "soft_size_limit": "1048576",
                "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
            }),
        ),
        10,
    )
    .await;
    mount(
        &tls,
        "POST",
        summary_meta_path,
        json_answer(200, &json!({ "ok": true })),
        10,
    )
    .await;
    mount(
        &tls,
        "PUT",
        "/summary_blob",
        wiremock::ResponseTemplate::new(201),
        10,
    )
    .await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let reg = registration(&tls, false);
    let work_dir = root.path().join("work").join(&reg.settings.agent_name);
    let (settings, dir) = on_workflow_fake(&root, &[ok_exec(), ok_exec(), ok_exec()]);
    let hook1 = format!(
        "to_host() {{ printf '%s%s\\n' \"{}\" \"${{1#/__w}}\"; }}\nprintf '## summary value\\n' > \"$(to_host \"$GITHUB_STEP_SUMMARY\")\"\nprintf '/custom/bin\\n' > \"$(to_host \"$GITHUB_PATH\")\"\n",
        work_dir.display()
    );
    let hook2 = format!(
        "to_host() {{ printf '%s%s\\n' \"{}\" \"${{1#/__w}}\"; }}\nprintf 'BROKEN_ENV_LINE\\n' > \"$(to_host \"$GITHUB_ENV\")\"\n",
        work_dir.display()
    );
    assert!(fs::write(dir.join("exec_1.sh"), hook1).is_ok());
    assert!(fs::write(dir.join("exec_2.sh"), hook2).is_ok());

    run_job(&tls, hosting(settings)).await;
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step("s2", SUCCESS),
            step("s3", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let exec_calls = logged(&dir, "exec_calls");
    assert!(
        exec_calls[1].contains(
            "-e PATH=/custom/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin "
        ),
        "{exec_calls:?}"
    );
    let puts = requests(&tls, "PUT", "/summary_blob").await;
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].body, b"## summary value\n");
    let metas = requests(&tls, "POST", summary_meta_path).await;
    assert_eq!(metas.len(), 1);
    assert_eq!(
        logged(&dir, "exec_env").last().map(String::as_str),
        Some("3|FOO=|KEEP=|SEEN=failure-success")
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn workflow_commands_end_to_end_mask_annotation_and_stop_token_continue_on_error() {
    let tls = TlsMock::start().await;
    let mut s1 = script_step("01", "s1", "success()", "echo cmd");
    s1["continueOnError"] = json!({ "type": 5, "bool": true });
    let mut s2 = script_step("02", "s2", "success()", "echo next");
    s2["environment"] = json!({
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "SEEN" },
            "Value": { "type": 3, "expr": "format('{0}-{1}', steps.s1.outcome, steps.s1.conclusion)" }
        }]
    });
    let mut body = job_body(&tls);
    body["variables"]["DistributedTask.EnhancedAnnotations"]["value"] = json!("true");
    body["steps"] = json!([s1, s2]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [
        ExecSpec {
            out: concat!(
                "::add-mask::dyn-mask-val\n",
                "hidden=dyn-mask-val\n",
                "::error file=/__w/example-4de3a61bce0b/example-4de3a61bce0b/src/app.rs,line=7,title=TitleOne::boom msg\n",
                "::stop-commands::pause-logging\n",
            ),
            code: 0,
            hold: false,
            late: false,
        },
        ExecSpec {
            out: "next-step\n",
            code: 0,
            hold: false,
            late: false,
        },
    ];
    let (settings, dir) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;

    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "succeeded");
    let Some(results) = sent["stepResults"].as_array() else {
        panic!("stepResults array");
    };
    let Some(anns) = results[2]["annotations"].as_array() else {
        panic!("step annotations array");
    };
    assert_eq!(anns.len(), 2);
    assert_eq!(anns[0]["level"], "failure");
    assert_eq!(anns[0]["message"], "boom msg");
    assert_eq!(anns[0]["path"], "src/app.rs");
    assert_eq!(anns[0]["startLine"], 7);
    assert_eq!(anns[0]["title"], "TitleOne");
    let log = job_log(&tls).await;
    assert!(log.contains(&"hidden=***".to_owned()), "{log:?}");
    assert!(!log.contains(&"hidden=dyn-mask-val".to_owned()), "{log:?}");
    assert_eq!(
        logged(&dir, "exec_env").last().map(String::as_str),
        Some("2|FOO=|KEEP=|SEEN=failure-success")
    );
}

fn mapping_entry(key: &str, expr: &str) -> Value {
    json!({
        "Key": { "type": 0, "lit": key },
        "Value": { "type": 3, "expr": expr }
    })
}

fn parse_stored_zip_entry(bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    if bytes.len() < 30 || bytes[0..4] != [0x50, 0x4b, 0x03, 0x04] {
        return None;
    }
    let size = u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]) as usize;
    let name_len = usize::from(u16::from_le_bytes([bytes[26], bytes[27]]));
    let extra_len = usize::from(u16::from_le_bytes([bytes[28], bytes[29]]));
    let name_end = 30 + name_len;
    let data_start = name_end + extra_len;
    let name = String::from_utf8(bytes.get(30..name_end)?.to_vec()).ok()?;
    let data = bytes.get(data_start..data_start + size)?.to_vec();
    Some((name, data))
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn job_outputs_evaluates_skips_empty_or_secrets_and_completes_with_masked_telemetry() {
    let tls = TlsMock::start().await;
    let s1 = script_step("01", "s1", "success()", "echo outputs");
    let mut body = job_body(&tls);
    body["variables"]["SECRET_TELEM_MASK"] = json!({ "value": "set-output", "isSecret": true });
    body["steps"] = json!([s1]);
    body["jobOutputs"] = json!({
        "type": 2,
        "map": [
            mapping_entry("out_a", "steps.s1.outputs.pub"),
            mapping_entry("out_empty", "steps.s1.outputs.empty_key"),
            mapping_entry("out_secret", "steps.s1.outputs.sec"),
            mapping_entry("out_env", "env.FROM_ENV"),
        ]
    });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [ExecSpec {
        out: concat!(
            "::add-mask::secret-out-val\n",
            "::set-output name=pub::hello-world\n",
            "::set-output name=empty_key::\n",
            "::set-output name=sec::secret-out-val\n",
        ),
        code: 0,
        hold: false,
        late: false,
    }];
    let reg = registration(&tls, false);
    let work_dir = root.path().join("work").join(&reg.settings.agent_name);
    let (settings, dir) = on_workflow_fake(&root, &execs);
    let hook1 = format!(
        "to_host() {{ printf '%s%s\\n' \"{}\" \"${{1#/__w}}\"; }}\nprintf 'FROM_ENV=env-value\\n' > \"$(to_host \"$GITHUB_ENV\")\"\n",
        work_dir.display()
    );
    assert!(fs::write(dir.join("exec_1.sh"), hook1).is_ok());

    run_job(&tls, hosting(settings)).await;
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "succeeded");
    assert_eq!(
        sent["outputs"],
        json!({
            "out_a": { "value": "hello-world" },
            "out_env": { "value": "env-value" },
        })
    );
    assert_eq!(
        sent["telemetry"],
        json!([
            { "message": "DeprecatedCommand: ***", "type": "ActionCommand" }
        ])
    );
    let log = job_log(&tls).await;
    assert!(log.contains(&"Set output 'out_a'".to_owned()), "{log:?}");
    assert!(
        log.contains(
            &"##[warning]Skip output 'out_secret' since it may contain secret.".to_owned()
        ),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn job_outputs_evaluation_failure_fails_complete_job_and_job_conclusion() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step("01", "s1", "success()", "echo ok")]);
    body["jobOutputs"] = json!({ "type": 0, "lit": "not-a-mapping" });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, _) = on_workflow_fake(&root, &[ok_exec()]);
    run_job(&tls, hosting(settings)).await;

    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, FAILURE),
        ]
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(sent["outputs"], json!({}));
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[error]Fail to evaluate job outputs".to_owned()),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn runner_debug_uploads_diagnostic_log_zip_with_worker_log_entry() {
    let tls = TlsMock::start().await;
    let diag_url_path =
        "/results/twirp/results.services.receiver.Receiver/GetJobDiagLogsSignedBlobURL";
    mount(
        &tls,
        "POST",
        diag_url_path,
        json_answer(
            200,
            &json!({
                "diag_logs_url": tls.url("/diag_blob?sp=cw&sig=sig"),
                "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
            }),
        ),
        10,
    )
    .await;
    mount(
        &tls,
        "PUT",
        "/diag_blob",
        wiremock::ResponseTemplate::new(201),
        10,
    )
    .await;

    let mut body = job_body(&tls);
    body["variables"]["ACTIONS_RUNNER_DEBUG"] = json!({ "value": "true" });
    body["variables"]["MY_DIAG_SEC"] = json!({ "value": "diag-secret-token", "isSecret": true });
    body["steps"] = json!([script_step("01", "s1", "success()", "echo diag")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let execs = [ExecSpec {
        out: "trace diag-secret-token\n",
        code: 0,
        hold: false,
        late: false,
    }];
    let (settings, _) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;

    let diag_calls = requests(&tls, "POST", diag_url_path).await;
    assert_eq!(diag_calls.len(), 1);
    let puts = requests(&tls, "PUT", "/diag_blob").await;
    assert_eq!(puts.len(), 1);
    let Some((name, data)) = parse_stored_zip_entry(&puts[0].body) else {
        panic!("invalid diag zip archive");
    };
    assert!(
        name.starts_with("Worker_") && name.ends_with("-utc.log"),
        "{name}"
    );
    assert_eq!(name.len(), 30);
    let contents = String::from_utf8_lossy(&data);
    assert!(contents.contains("trace ***"), "{contents}");
    assert!(!contents.contains("diag-secret-token"), "{contents}");
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"Uploading runner diagnostic logs".to_owned()),
        "{log:?}"
    );
    assert!(
        log.contains(&"Completed runner diagnostic log upload".to_owned()),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn problem_matcher_emits_repo_annotation_and_tagged_raw_line_end_to_end() {
    let tls = TlsMock::start().await;
    let body = job_body(&tls);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let reg = registration(&tls, false);
    let ws = root
        .path()
        .join("work")
        .join(&reg.settings.agent_name)
        .join("example-4de3a61bce0b")
        .join("example-4de3a61bce0b");
    assert!(fs::create_dir_all(ws.join(".git")).is_ok());
    assert!(
        fs::write(
            ws.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = https://github.com/example-4de3a61bce0b\n"
        )
        .is_ok()
    );
    assert!(fs::create_dir_all(ws.join("src")).is_ok());
    assert!(fs::write(ws.join("src").join("lib.rs"), "pub fn x() {}\n").is_ok());
    let matcher_json = r#"{"problemMatcher":[{"owner":"warn-owner","severity":"warning","pattern":[{"regexp":"^([^:]+):(\\d+):(\\d+): (.*)$","file":1,"line":2,"column":3,"message":4}]}]}"#;
    assert!(fs::write(ws.join("warn.json"), matcher_json).is_ok());

    let mut execs = core::array::from_fn::<_, 7, _>(|_| ok_exec());
    execs[0] = ExecSpec {
        out: "::add-matcher::warn.json\nsrc/lib.rs:11:5: unused item\n",
        code: 0,
        hold: false,
        late: false,
    };
    let (settings, _) = on_workflow_fake(&root, &execs);
    run_job(&tls, hosting(settings)).await;

    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent = complete_body(&completes[0].body);
    let Some(results) = sent["stepResults"].as_array() else {
        panic!("stepResults array");
    };
    let Some(anns) = results[2]["annotations"].as_array() else {
        panic!("step annotations");
    };
    assert_eq!(anns.len(), 1);
    assert_eq!(anns[0]["level"], "warning");
    assert_eq!(anns[0]["path"], "src/lib.rs");
    assert_eq!(anns[0]["startLine"], 11);
    assert_eq!(anns[0]["startColumn"], 5);
    assert_eq!(anns[0]["message"], "unused item");
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[warning]src/lib.rs:11:5: unused item".to_owned()),
        "{log:?}"
    );
}

async fn run_rejection_case(disable_fork: bool, change: fn(&mut Value), expected_msg: &str) {
    let tls = TlsMock::start().await;
    let mut msg = job_body(&tls);
    change(&mut msg);
    serving(&tls, &msg).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (mut settings, dir) = on_workflow_fake(&root, &[]);
    if disable_fork {
        settings.fork_pull_requests_disabled = vec!["runner".to_owned()];
    }
    run_job(&tls, hosting(settings)).await;
    assert_eq!(records(&tls).await, [step("Set up job", FAILURE)]);
    assert_eq!(logged(&dir, "calls"), Vec::<String>::new());
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "failed");
    assert!(
        job_log(&tls)
            .await
            .contains(&format!("##[error]{expected_msg}"))
    );
}

fn add_fork_pr_event(msg: &mut Value) {
    let Some(arr) = msg["contextData"]["github"]["d"].as_array_mut() else {
        panic!("github context array");
    };
    let repo = json!({ "t": 2, "d": [{ "k": "fork", "v": true }] });
    let head = json!({ "t": 2, "d": [{ "k": "repo", "v": repo }] });
    let pr = json!({ "t": 2, "d": [{ "k": "head", "v": head }] });
    let event = json!({ "t": 2, "d": [{ "k": "pull_request", "v": pr }] });
    arr.push(json!({ "k": "event", "v": event }));
}

#[tokio::test(flavor = "current_thread")]
async fn fork_pr_rejection_fails_set_up_without_docker_calls() {
    run_rejection_case(true, add_fork_pr_event, crate::set_up::FORK_PULL_REQUEST).await;
}

async fn run_cleanup_case(exec_fail: bool, run_fail: bool) -> (Vec<String>, Vec<String>, Value) {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step(
        "01",
        "s1",
        "success()",
        "touch .hidden artifact.txt"
    )]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (settings, dir) = on_workflow_fake(&root, &[ok_exec()]);
    let work_base = root.path().join("work/runner");
    let ws = work_base.join("example-4de3a61bce0b/example-4de3a61bce0b");
    assert!(fs::create_dir_all(&ws).is_ok());
    assert!(fs::write(ws.join(".hidden"), b"1").is_ok());
    assert!(fs::write(ws.join("artifact.txt"), b"2").is_ok());
    let actions = work_base.join("_actions");
    let tool = root.path().join("work/_tool");
    assert!(fs::create_dir_all(&actions).is_ok());
    assert!(fs::create_dir_all(&tool).is_ok());
    assert!(fs::write(actions.join("kept"), b"a").is_ok());
    assert!(fs::write(tool.join("kept"), b"t").is_ok());
    if exec_fail {
        assert!(fs::write(dir.join("clean_exec.code"), "1\n").is_ok());
    }
    if run_fail {
        assert!(fs::write(dir.join("clean_run.code"), "1\n").is_ok());
    }
    run_job(&tls, hosting(settings)).await;
    assert!(actions.join("kept").is_file());
    assert!(tool.join("kept").is_file());
    assert_eq!(ws.join("artifact.txt").exists(), run_fail);
    let recs = records(&tls)
        .await
        .into_iter()
        .map(|(n, c)| format!("{n}:{c}"))
        .collect();
    let cleanup = logged(&dir, "cleanup_calls");
    let completes = requests(&tls, "POST", "/job/completejob").await;
    (
        cleanup,
        recs,
        complete_body(&completes[0].body)["conclusion"].clone(),
    )
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn stop_containers_cleans_workspace_via_exec_then_fallback_and_fails_when_non_empty() {
    let (calls1, recs1, conc1) = run_cleanup_case(false, false).await;
    assert_eq!(calls1.len(), 1);
    assert!(calls1[0].starts_with("exec --user 0 "), "{calls1:?}");
    assert!(recs1.contains(&format!("{STOP}:{SUCCESS}")), "{recs1:?}");
    assert_eq!(conc1, "succeeded");

    let (calls2, recs2, conc2) = run_cleanup_case(true, false).await;
    assert_eq!(calls2.len(), 2);
    assert!(calls2[1].starts_with("run --rm --user 0 "), "{calls2:?}");
    assert!(recs2.contains(&format!("{STOP}:{SUCCESS}")), "{recs2:?}");
    assert_eq!(conc2, "succeeded");

    let (calls3, recs3, conc3) = run_cleanup_case(true, true).await;
    assert_eq!(calls3.len(), 2);
    assert!(recs3.contains(&format!("{STOP}:{FAILURE}")), "{recs3:?}");
    assert_eq!(conc3, "failed");
}

/// The steps, their conditions, the hooks and the outputs of a job that runs
/// on the machine itself.
#[tokio::test(flavor = "current_thread")]
async fn a_job_on_the_machine_runs_its_hooks_conditions_and_outputs() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let script = "echo \"hook $FROM_HOOK\"; echo pub=hello >> \"$GITHUB_OUTPUT\"; exit 3";
    let mut first = sh_step("01", "s1", "success()", script);
    first["continueOnError"] = json!({ "type": 5, "bool": true });
    let mut second = sh_step("02", "s2", "success()", "echo \"seen $SEEN\"; exit 4");
    let seen = "format('{0}-{1}-{2}', steps.s1.outcome, steps.s1.conclusion, steps.s1.outputs.pub)";
    second["environment"] = json!({ "type": 2, "map": [mapping_entry("SEEN", seen)] });
    body["steps"] = json!([
        first,
        second,
        sh_step("03", "s3", "success()", "echo ran s3"),
        sh_step("04", "s4", "failure()", "echo ran s4"),
        sh_step("05", "s5", "cancelled()", "echo ran s5"),
        sh_step("06", "s6", "always()", "echo ran s6"),
    ]);
    body["jobOutputs"] = json!({
        "type": 2, "map": [mapping_entry("out", "steps.s1.outputs.pub")]
    });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let mut settings = crate::setup::tests::settings(root.path());
    settings.execution_mode = ExecutionPolicy::Auto;
    settings.cwd = root.path().display().to_string();
    settings.env = vec![("PATH".to_owned(), shell_path())];
    let marker = root.path().join("completed.ran");
    let ended = format!("printf done > '{}'\n", marker.display());
    for (variable, name, script) in [
        (
            HOOK_JOB_STARTED,
            "started.sh",
            "echo FROM_HOOK=yes >> \"$GITHUB_ENV\"\n",
        ),
        (HOOK_JOB_COMPLETED, "completed.sh", &ended),
    ] {
        let path = root.path().join(name);
        fs::write(&path, script).unwrap();
        let path = path.display().to_string();
        settings.env.push((variable.to_owned(), path));
    }
    run_job(&tls, hosting(settings)).await;

    let log = job_log(&tls).await;
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(SET_UP_RUNNER, SUCCESS),
            step("s1", SUCCESS),
            step("s2", FAILURE),
            step("s3", SKIPPED),
            step("s4", SUCCESS),
            step("s5", SKIPPED),
            step("s6", SUCCESS),
            step(COMPLETE_RUNNER, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ],
        "{log:#?}"
    );
    let wrote = |line: &&String| {
        ["hook ", "seen ", "ran "]
            .iter()
            .any(|start| line.starts_with(start))
    };
    let written: Vec<_> = log.iter().filter(wrote).collect();
    assert_eq!(
        written,
        ["hook yes", "seen failure-success-hello", "ran s4", "ran s6"]
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "done");
    let completes = requests(&tls, "POST", "/job/completejob").await;
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(sent["outputs"], json!({ "out": { "value": "hello" } }));
}

#[cfg(unix)]
fn enable_host_sh(root: &Path) {
    let sh_path = root.join("bin/sh");
    assert!(crate::test_files::symlink("/bin/sh", &sh_path).is_ok());
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn host_job_hooks_run_around_job_and_propagate_env_and_path() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step("01", "s1", "success()", "echo step")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (mut settings, dir) = on_workflow_fake(&root, &[ok_exec()]);
    enable_host_sh(root.path());
    let started = root.path().join("started.sh");
    let post_hook = root.path().join("completed.sh");
    let marker = root.path().join("completed.ran");
    assert!(
        fs::write(
            &started,
            "printf 'FOO=from-hook\\n' >> \"$GITHUB_ENV\"\nprintf '/hook/bin\\n' >> \"$GITHUB_PATH\"\n"
        )
        .is_ok()
    );
    assert!(
        fs::write(
            &post_hook,
            format!("printf 'done' > '{}'\n", marker.display())
        )
        .is_ok()
    );
    settings.env.push((
        HOOK_JOB_STARTED.to_owned(),
        started.to_string_lossy().into_owned(),
    ));
    settings.env.push((
        HOOK_JOB_COMPLETED.to_owned(),
        post_hook.to_string_lossy().into_owned(),
    ));

    run_job(&tls, hosting(settings)).await;
    assert!(marker.is_file());
    assert_eq!(
        logged(&dir, "exec_env"),
        vec!["1|FOO=from-hook|KEEP=|SEEN="]
    );
    assert!(logged(&dir, "exec_calls")[0].contains("-e PATH=/hook/bin:"));
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(SET_UP_RUNNER, SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step(COMPLETE_RUNNER, SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let orders = step_orders(&tls).await;
    assert_eq!(orders[1].0, SET_UP_RUNNER);
    assert_eq!(orders[2].0, INITIALIZE);
    assert!(orders[1].1 < orders[2].1, "{orders:?}");
    assert_eq!(orders[4].0, COMPLETE_RUNNER);
    assert_eq!(orders[5].0, STOP);
    assert!(orders[5].1 < orders[4].1, "{orders:?}");

    let completes = requests(&tls, "POST", "/job/completejob").await;
    let sent = complete_body(&completes[0].body);
    assert_eq!(sent["conclusion"], "succeeded");
    let Some(results) = sent["stepResults"].as_array() else {
        panic!("stepResults array");
    };
    assert_step_entry(
        &results[1],
        SET_UP_RUNNER,
        "succeeded",
        Some("runner"),
        Some("set_up_runner"),
    );
    assert_step_entry(
        &results[5],
        COMPLETE_RUNNER,
        "succeeded",
        Some("runner"),
        Some("complete_runner"),
    );
}

/// The variables of a registration replace those of the process: one with a
/// value is set, and one with an empty value is gone.
#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn a_job_gets_the_variables_and_the_hook_of_its_registration_only() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step("01", "s1", "success()", "echo step")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let (mut settings, dir) = on_workflow_fake(&root, &[ok_exec()]);
    enable_host_sh(root.path());
    let hook = |name: &str| {
        let seen = root.path().join(format!("{name}.seen"));
        let script = format!(
            "echo \"$OWN|$SHARED|${{REMOVED-gone}}|$OTHER\" > '{}'\n",
            seen.display()
        );
        let path = root.path().join(format!("{name}.sh"));
        fs::write(&path, script).unwrap();
        (path.display().to_string(), seen)
    };
    let (process_hook, process_seen) = hook("process");
    let (own_hook, own_seen) = hook("own");
    let text = |(name, value): (&str, &str)| (name.to_owned(), value.to_owned());
    settings.env.extend(
        [
            ("SHARED", "process"),
            ("REMOVED", "process"),
            (HOOK_JOB_STARTED, &process_hook),
        ]
        .map(text),
    );
    let own = [
        ("OWN", "a=b"),
        ("SHARED", "own"),
        ("REMOVED", ""),
        (HOOK_JOB_STARTED, &own_hook),
    ];
    let other = [("OTHER", "x"), ("SHARED", "other")];
    // The listener of the tests serves the registration "runner".
    settings.registration_extra_env = BTreeMap::from([
        ("runner".to_owned(), BTreeMap::from(own.map(text))),
        ("other".to_owned(), BTreeMap::from(other.map(text))),
    ]);

    run_job(&tls, hosting(settings)).await;
    assert_eq!(completion(&tls).await.0, "succeeded");
    assert!(!process_seen.exists());
    assert_eq!(fs::read_to_string(own_seen).unwrap(), "a=b|own|gone|\n");
    // A step in the container of the job gets none of them.
    let calls = logged(&dir, "exec_calls");
    for name in ["OWN", "SHARED", HOOK_JOB_STARTED] {
        let mut words = calls[0].split([' ', '=']);
        assert!(!words.any(|word| word == name), "{calls:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn failed_started_hook_skips_initialize_and_steps_while_completed_hook_still_runs() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([
        script_step("01", "s1", "success()", "echo s1"),
        script_step("02", "s2", "always()", "echo s2")
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (mut settings, dir) = on_workflow_fake(&root, &[]);
    enable_host_sh(root.path());
    let started = root.path().join("fail_start.sh");
    let post_hook = root.path().join("done.sh");
    assert!(fs::write(&started, "exit 4\n").is_ok());
    assert!(fs::write(&post_hook, "echo post-ok\n").is_ok());
    settings.env.push((
        HOOK_JOB_STARTED.to_owned(),
        started.to_string_lossy().into_owned(),
    ));
    settings.env.push((
        HOOK_JOB_COMPLETED.to_owned(),
        post_hook.to_string_lossy().into_owned(),
    ));

    run_job(&tls, hosting(settings)).await;
    assert_eq!(logged(&dir, "calls"), Vec::<String>::new());
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(SET_UP_RUNNER, FAILURE),
            step(INITIALIZE, SKIPPED),
            step("s1", SKIPPED),
            step("s2", FAILURE),
            step(COMPLETE_RUNNER, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "failed");
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn failed_completed_hook_fails_job_and_shutdown_skips_completed_hook() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([script_step("01", "s1", "success()", "echo ok")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (mut settings, _) = on_workflow_fake(&root, &[ok_exec()]);
    enable_host_sh(root.path());
    let completed = root.path().join("fail_post.sh");
    assert!(fs::write(&completed, "exit 9\n").is_ok());
    settings.env.push((
        HOOK_JOB_COMPLETED.to_owned(),
        completed.to_string_lossy().into_owned(),
    ));
    run_job(&tls, hosting(settings)).await;
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", SUCCESS),
            step(COMPLETE_RUNNER, FAILURE),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    assert_eq!(completion(&tls).await, (json!("failed"), json!([])));

    let tls2 = TlsMock::start().await;
    serve(&tls2).await;
    let Ok(root2) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (mut settings2, _) = on_workflow_fake(&root2, &[]);
    enable_host_sh(root2.path());
    let post2 = root2.path().join("post.sh");
    assert!(fs::write(&post2, "echo ran\n").is_ok());
    settings2.env.push((
        HOOK_JOB_COMPLETED.to_owned(),
        post2.to_string_lossy().into_owned(),
    ));
    let ran_shut = Box::pin(steps_after(&tls2, hosting(settings2), Stop::Shutdown)).await;
    assert_eq!(ran_shut.reached, Reached::NotStarted);
    assert_eq!(
        records(&tls2).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SKIPPED),
            step("Skipped step", SKIPPED),
            step(COMPLETE_RUNNER, SKIPPED),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
}

#[cfg(unix)]
#[path = "steps_tests_actions.rs"]
mod action_tests;
#[path = "steps_tests_composite_cancel.rs"]
mod composite_cancel_tests;
#[cfg(unix)]
#[path = "steps_tests_containers.rs"]
mod container_tests;
#[path = "steps_tests_expressions.rs"]
mod expression_tests;
#[path = "steps_tests_markers.rs"]
mod marker_tests;
#[cfg(unix)]
#[path = "steps_tests_orphans.rs"]
mod orphan_tests;
#[path = "steps_tests_resilience.rs"]
mod resilience_tests;
#[path = "steps_tests_self_repository.rs"]
mod self_repository_tests;
