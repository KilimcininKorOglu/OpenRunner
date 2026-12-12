// The fixed texts of the happy path match the "Initialize containers" and
// "Stop containers" logs of the recorded run. The docker output the script
// stands in for is synthetic. Which commands the cancel stops: the commands
// that return an exit code (pull, start, rm, logs, network create, rm and
// prune) take it; the commands that return lines (version, ps, create,
// inspect) do not.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use openrunner_protocol::proxy::Proxies;

use super::*;
use crate::container::{Directories, Names, Spec};

const DOCKER: &str = "/usr/bin/docker";
const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NETWORK: &str = "github_network_cccccccccccccccccccccccccccccccc";
const NAME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa_ubuntu2404_bbbbbb";

/// One scripted command: the lines it gives, in order, and how it ends.
struct Answer {
    lines: Vec<(Stream, String)>,
    ended: Ended,
}

fn answer(lines: &[(Stream, &str)], code: i32) -> Answer {
    Answer {
        lines: lines
            .iter()
            .map(|(stream, line)| (*stream, (*line).to_owned()))
            .collect(),
        ended: Ended::Exited(code),
    }
}

/// Standard output lines and an exit code.
fn out(lines: &[&str], code: i32) -> Answer {
    let lines: Vec<(Stream, &str)> = lines.iter().map(|line| (Stream::Stdout, *line)).collect();
    answer(&lines, code)
}

/// Standard error lines and an exit code.
fn err(lines: &[&str], code: i32) -> Answer {
    let lines: Vec<(Stream, &str)> = lines.iter().map(|line| (Stream::Stderr, *line)).collect();
    answer(&lines, code)
}

fn canceled() -> Answer {
    Answer {
        lines: Vec::new(),
        ended: Ended::Canceled,
    }
}

/// Commands that answer each run with the next scripted answer and keep
/// the argument texts they ran, each with whether the cancel could stop it.
#[derive(Default)]
struct Script {
    answers: RefCell<VecDeque<Answer>>,
    calls: RefCell<Vec<(String, bool)>>,
}

impl Script {
    fn new(answers: Vec<Answer>) -> Self {
        Self {
            answers: RefCell::new(answers.into()),
            calls: RefCell::default(),
        }
    }

    fn calls(&self) -> Vec<(String, bool)> {
        self.calls.borrow().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.calls().into_iter().map(|(text, _)| text).collect()
    }
}

impl Run for &Script {
    async fn run(
        &mut self,
        arguments: &str,
        cancellable: bool,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError> {
        self.calls
            .borrow_mut()
            .push((arguments.to_owned(), cancellable));
        // A command gives way before its output, as a process does.
        tokio::task::yield_now().await;
        let Some(answer) = self.answers.borrow_mut().pop_front() else {
            let missing = std::io::Error::other(format!("no answer left for {arguments}"));
            return Err(ProcessError::Wait(missing));
        };
        for (stream, text) in answer.lines {
            line(stream, text);
        }
        Ok(answer.ended)
    }
}

/// The step's log lines with their `##[command]` and `##[warning]` tags.
#[derive(Default)]
struct Lines(Vec<String>);

impl Log for Lines {
    fn command(&mut self, text: &str) {
        self.0.push(format!("##[command]{text}"));
    }
    fn output(&mut self, line: &str) {
        self.0.push(line.to_owned());
    }
    fn warning(&mut self, text: &str) {
        self.0.push(format!("##[warning]{text}"));
    }
    fn debug(&mut self, _: &str) {}
}

fn job(proxies: &Proxies) -> JobContainer {
    let directories = Directories::new(
        PathBuf::from("/srv/openrunner/work/r1"),
        PathBuf::from("/srv/openrunner/externals"),
        &|_| None,
    );
    let names = Names::from_ids("ubuntu:24.04", &"a".repeat(32), "bbbbbb", &"c".repeat(32));
    JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "714225",
        names: &names,
        directories: &directories,
        workspace: &directories.work.join("repo/repo"),
        proxies,
    })
}

/// The argument text of `docker create` for [`job`] without proxies.
fn create_text() -> String {
    [
        "create --name ",
        NAME,
        " --label 714225 --workdir /__w/repo/repo --network ",
        NETWORK,
        "  -e \"HOME=/github/home\" -e GITHUB_ACTIONS=true -e CI=true",
        " -v \"/var/run/docker.sock\":\"/var/run/docker.sock\"",
        " -v \"/srv/openrunner/work/r1\":\"/__w\"",
        " -v \"/srv/openrunner/externals\":\"/__e\":ro",
        " -v \"/srv/openrunner/work/r1/_temp\":\"/__w/_temp\"",
        " -v \"/srv/openrunner/work/r1/_actions\":\"/__w/_actions\"",
        " -v \"/srv/openrunner/work/r1/_tool\":\"/__w/_tool\"",
        " -v \"/srv/openrunner/work/r1/_temp/_github_home\":\"/github/home\"",
        " -v \"/srv/openrunner/work/r1/_temp/_github_workflow\":\"/github/workflow\"",
        " --entrypoint \"tail\" ubuntu:24.04 \"-f\" \"/dev/null\"",
    ]
    .concat()
}

/// The `##[command]` line of `text`.
fn command(text: &str) -> String {
    format!("##[command]/usr/bin/docker {text}")
}

fn no_backoff() -> u64 {
    panic!("no pull failed")
}

/// The mount step of [`run`]: it joins the calls as `mount`.
const MOUNT: &str = "mount";

async fn run(
    script: &Script,
    cgroup: &[u8],
    backoff: &mut dyn FnMut() -> u64,
) -> (Result<(), ContainerError>, State, Vec<String>) {
    let mut mount = || {
        script.calls.borrow_mut().push((MOUNT.to_owned(), false));
        Ok(())
    };
    run_with(script, cgroup, backoff, &mut mount).await
}

async fn run_with(
    script: &Script,
    cgroup: &[u8],
    backoff: &mut dyn FnMut() -> u64,
    mount: &mut dyn FnMut() -> Result<(), String>,
) -> (Result<(), ContainerError>, State, Vec<String>) {
    let container = job(&Proxies::default());
    let mut start = Start {
        cgroup,
        container: &container,
        selinux: false,
        backoff,
        mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let mut runner = script;
    let result = run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await;
    (result, state, lines.0)
}

const CGROUP: &[u8] = b"0::/init.scope\n";

const SERVER_VERSION: &str = "version --format '{{.Server.APIVersion}}'";
const CLIENT_VERSION: &str = "version --format '{{.Client.APIVersion}}'";
const STALE: &str = "ps --all --quiet --no-trunc --filter \"label=714225\"";
const PRUNE: &str = "network prune --force --filter \"label=714225\"";

fn network_create() -> String {
    format!("network create --label 714225 {NETWORK}")
}

fn running_ps() -> String {
    format!(
        "ps --all --filter id={ID} --filter status=running --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\""
    )
}

fn any_ps() -> String {
    format!("ps --all --filter id={ID} --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\"")
}

fn inspect() -> String {
    format!("inspect --format \"{{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}}\" {ID}")
}

fn version_ok() -> Vec<Answer> {
    vec![out(&["'1.47'"], 0), out(&["'1.47'"], 0)]
}

fn version_lines() -> Vec<String> {
    vec![
        "##[group]Checking docker version".to_owned(),
        command(SERVER_VERSION),
        "'1.47'".to_owned(),
        "Docker daemon API version: '1.47'".to_owned(),
        command(CLIENT_VERSION),
        "'1.47'".to_owned(),
        "Docker client API version: '1.47'".to_owned(),
        "##[endgroup]".to_owned(),
    ]
}

/// The answers up to a created network, with nothing left to clean.
fn to_network() -> Vec<Answer> {
    let mut answers = version_ok();
    answers.extend([out(&[], 0), out(&[], 0), out(&["4f2a"], 0)]);
    answers
}

fn network_lines() -> Vec<String> {
    let mut lines = version_lines();
    lines.extend([
        "##[group]Clean up resources from previous jobs".to_owned(),
        command(STALE),
        command(PRUNE),
        "##[endgroup]".to_owned(),
        "##[group]Create local container network".to_owned(),
        command(&network_create()),
        "4f2a".to_owned(),
        "##[endgroup]".to_owned(),
        "##[group]Starting job container".to_owned(),
    ]);
    lines
}

const PULLED: [&str; 4] = [
    "24.04: Pulling from library/ubuntu",
    "Digest: sha256:0f",
    "Status: Image is up to date for ubuntu:24.04",
    "docker.io/library/ubuntu:24.04",
];

fn pulled() -> Answer {
    out(&PULLED, 0)
}

fn pull_lines() -> Vec<String> {
    let mut lines = vec![command("pull ubuntu:24.04")];
    lines.extend(PULLED.map(str::to_owned));
    lines
}

/// The answers from the pull to a running container's environment.
fn to_inspect() -> Vec<Answer> {
    let mut answers = to_network();
    answers.extend([
        pulled(),
        out(&[ID], 0),
        out(&[ID], 0),
        out(&[&format!("{ID} Up Less than a second")], 0),
    ]);
    answers
}

fn to_inspect_lines() -> Vec<String> {
    let mut lines = network_lines();
    lines.extend(pull_lines());
    lines.extend([
        command(&create_text()),
        ID.to_owned(),
        command(&format!("start {ID}")),
        ID.to_owned(),
        command(&running_ps()),
        format!("{ID} Up Less than a second"),
        command(&inspect()),
    ]);
    lines
}

#[tokio::test]
async fn a_job_container_starts_with_the_recorded_commands_and_lines() {
    let mut answers = to_inspect();
    answers.push(out(&["HOME=/github/home", "PATH=/usr/bin:/bin", ""], 0));
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    let mut expected = to_inspect_lines();
    expected.extend(
        [
            "HOME=/github/home",
            "PATH=/usr/bin:/bin",
            "##[endgroup]",
            "##[group]Waiting for all services to be ready",
            "##[endgroup]",
        ]
        .map(str::to_owned),
    );
    assert_eq!(lines, expected);
    assert_eq!(state.network.as_deref(), Some(NETWORK));
    assert_eq!(state.id.as_deref(), Some(ID));
    assert_eq!(state.path.as_deref(), Some("/usr/bin:/bin"));
    let calls = [
        (SERVER_VERSION.to_owned(), false),
        (CLIENT_VERSION.to_owned(), false),
        (STALE.to_owned(), false),
        (PRUNE.to_owned(), true),
        (network_create(), true),
        ("pull ubuntu:24.04".to_owned(), true),
        (MOUNT.to_owned(), false),
        (create_text(), false),
        (format!("start {ID}"), true),
        (running_ps(), false),
        (inspect(), false),
    ];
    assert_eq!(script.calls(), calls);
}

/// The directory mounts fail between the pull and the create: the step
/// fails with that text, and the network stays for "Stop containers".
#[tokio::test]
async fn a_failed_mount_ends_the_start_before_the_create() {
    let mut answers = to_network();
    answers.push(pulled());
    let script = Script::new(answers);
    let mut mount = || Err("the directory could not be made".to_owned());
    let (result, state, lines) = run_with(&script, CGROUP, &mut no_backoff, &mut mount).await;
    assert_eq!(
        result,
        Err(ContainerError::Mount(
            "the directory could not be made".to_owned()
        ))
    );
    assert_eq!(state.network.as_deref(), Some(NETWORK));
    assert!(state.id.is_none());
    let mut expected = network_lines();
    expected.extend(pull_lines());
    assert_eq!(lines, expected);
    assert_eq!(
        script.texts().last().map(String::as_str),
        Some("pull ubuntu:24.04")
    );
}

/// A pull that fails three times ends the step before the directories.
#[tokio::test(start_paused = true)]
async fn a_failed_pull_makes_no_directories() {
    let mut answers = to_network();
    for _ in 0..3 {
        answers.push(err(&["Error response from daemon: x"], 1));
    }
    let script = Script::new(answers);
    let (result, _, _) = run(&script, CGROUP, &mut || 1000).await;
    assert_eq!(result, Err(ContainerError::Pull(1)));
    assert!(!script.texts().iter().any(|call| call == MOUNT));
}

#[tokio::test]
async fn a_runner_inside_a_docker_container_runs_no_command() {
    let script = Script::new(Vec::new());
    let cgroup = b"12:cpu:/Docker/abc\n";
    let (result, state, lines) = run(&script, cgroup, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Container feature is not supported when runner is already running inside container."
    );
    assert!(lines.is_empty() && script.calls().is_empty());
    assert_eq!(state, State::default());
}

#[tokio::test]
async fn an_old_engine_is_refused_after_the_version_group_closes() {
    let script = Script::new(vec![out(&["'1.34'"], 0), out(&["'1.34'"], 0)]);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Min required docker engine API server version is '1.35', your docker ('/usr/bin/docker') server version is '1.34'"
    );
    assert_eq!(lines.last().map(String::as_str), Some("##[endgroup]"));
    assert_eq!(lines.len(), 8);
}

#[tokio::test]
async fn a_failed_version_command_throws_with_its_arguments_and_leaves_the_group_open() {
    let unreachable = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";
    let script = Script::new(vec![answer(
        &[(Stream::Stdout, ""), (Stream::Stderr, unreachable)],
        1,
    )]);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Exit code 1 returned from process: file name '/usr/bin/docker', arguments 'version --format '{{.Server.APIVersion}}''."
    );
    assert_eq!(
        lines,
        [
            "##[group]Checking docker version".to_owned(),
            command(SERVER_VERSION),
            unreachable.to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_version_command_without_a_line_has_no_server_version() {
    let script = Script::new(vec![out(&["", ""], 0)]);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Value cannot be null. (Parameter 'Docker.Server.Version')"
    );
    assert_eq!(lines.len(), 2);
}

#[tokio::test]
async fn stale_containers_and_networks_are_removed_with_warnings_for_failures() {
    let other = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let mut answers = version_ok();
    answers.extend([
        out(&[ID, "", other], 0),
        out(&[ID], 0),
        err(&["Error response from daemon: busy"], 1),
        err(&["", "boom"], 1),
        out(&[], 1),
    ]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result.unwrap_err(), ContainerError::NetworkCreate(1));
    let expected = [
        "##[group]Clean up resources from previous jobs".to_owned(),
        command(STALE),
        ID.to_owned(),
        other.to_owned(),
        command(&format!("rm --force {ID}")),
        ID.to_owned(),
        command(&format!("rm --force {other}")),
        "Error response from daemon: busy".to_owned(),
        format!(
            "##[warning]Delete stale containers failed, docker rm fail with exit code 1 for container {other}"
        ),
        command(PRUNE),
        String::new(),
        "boom".to_owned(),
        "##[warning]Delete stale container networks failed, docker network prune fail with exit code 1".to_owned(),
        "##[endgroup]".to_owned(),
        "##[group]Create local container network".to_owned(),
        command(&network_create()),
    ];
    assert_eq!(lines[8..], expected);
}

#[tokio::test]
async fn a_failed_network_create_leaves_no_network_to_remove() {
    let mut answers = version_ok();
    answers.extend([
        out(&[], 0),
        out(&[], 0),
        err(&["Error response from daemon: x"], 1),
    ]);
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Docker network create failed with exit code 1"
    );
    assert_eq!(state, State::default());
    assert_eq!(
        lines.last().map(String::as_str),
        Some("Error response from daemon: x")
    );
}

#[tokio::test(start_paused = true)]
async fn the_pull_is_tried_three_times_with_a_wait_between() {
    let mut answers = to_network();
    for _ in 0..3 {
        answers.push(out(&["x"], 1));
    }
    let script = Script::new(answers);
    let mut waits = vec![1500, 9999].into_iter();
    let mut backoff = || waits.next().expect("two waits");
    let before = tokio::time::Instant::now();
    let (result, state, lines) = run(&script, CGROUP, &mut backoff).await;
    assert_eq!(before.elapsed(), Duration::from_millis(11_499));
    assert_eq!(
        result.unwrap_err().to_string(),
        "Docker pull failed with exit code 1"
    );
    assert!(state.id.is_none());
    let pull = command("pull ubuntu:24.04");
    assert_eq!(
        lines[network_lines().len()..],
        [
            pull.clone(),
            "x".to_owned(),
            "##[warning]Docker pull failed with exit code 1, back off 1.5 seconds before retry."
                .to_owned(),
            pull.clone(),
            "x".to_owned(),
            "##[warning]Docker pull failed with exit code 1, back off 9.999 seconds before retry."
                .to_owned(),
            pull,
            "x".to_owned(),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_pull_that_succeeds_on_the_second_try_goes_on_to_create() {
    let mut answers = to_network();
    answers.push(out(&[], 1));
    answers.push(pulled());
    answers.push(err(&["Error response from daemon: Conflict."], 125));
    let script = Script::new(answers);
    let mut backoff = || 1000;
    let (result, state, lines) = run(&script, CGROUP, &mut backoff).await;
    assert!(matches!(
        result,
        Err(ContainerError::Exit { code: 125, .. })
    ));
    assert!(state.id.is_none());
    assert_eq!(
        lines[network_lines().len() + 1],
        "##[warning]Docker pull failed with exit code 1, back off 1 seconds before retry."
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("Error response from daemon: Conflict.")
    );
}

// The pull returns its exit code, so every line of its output is written,
// the empty ones too.
#[tokio::test]
async fn the_pull_writes_its_empty_lines() {
    let mut answers = to_network();
    answers.push(answer(
        &[
            (Stream::Stdout, "a"),
            (Stream::Stdout, ""),
            (Stream::Stderr, ""),
            (Stream::Stdout, "b"),
        ],
        0,
    ));
    answers.push(err(&["x"], 125));
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(
        result,
        Err(ContainerError::Exit { code: 125, .. })
    ));
    assert_eq!(
        lines[network_lines().len()..],
        [
            command("pull ubuntu:24.04"),
            "a".to_owned(),
            String::new(),
            String::new(),
            "b".to_owned(),
            command(&create_text()),
            "x".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_failed_create_throws_with_the_create_arguments() {
    let mut answers = to_network();
    answers.push(pulled());
    answers.push(err(
        &["Unable to find image 'ubuntu:24.04' locally", "", "failed"],
        125,
    ));
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        format!(
            "Exit code 125 returned from process: file name '/usr/bin/docker', arguments '{}'.",
            create_text()
        )
    );
    assert!(state.id.is_none());
    assert_eq!(
        lines[lines.len() - 3..],
        [
            command(&create_text()),
            "Unable to find image 'ubuntu:24.04' locally".to_owned(),
            "failed".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_create_that_names_no_container_has_no_id() {
    let mut answers = to_network();
    answers.push(pulled());
    answers.push(out(&[""], 0));
    let script = Script::new(answers);
    let (result, state, _) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Value cannot be null. (Parameter 'ContainerId')"
    );
    assert!(state.id.is_none());
}

#[tokio::test]
async fn a_failed_start_keeps_the_id_for_the_stop() {
    let mut answers = to_network();
    answers.push(pulled());
    answers.push(out(&[ID], 0));
    answers.push(err(&["Error response from daemon: no"], 1));
    let script = Script::new(answers);
    let (result, state, _) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Docker start fail with exit code 1"
    );
    assert_eq!(state.id.as_deref(), Some(ID));
    assert!(state.path.is_none());
}

/// The answers to the container's start.
fn to_start() -> Vec<Answer> {
    let mut answers = to_network();
    answers.extend([pulled(), out(&[ID], 0), out(&[ID], 0)]);
    answers
}

/// Where the lines of the running check start.
fn check_start() -> usize {
    network_lines().len() + pull_lines().len() + 4
}

#[tokio::test]
async fn a_container_that_does_not_run_gets_its_logs_and_two_warnings() {
    let mut answers = to_start();
    answers.extend([
        out(&[], 0),
        out(&[&format!("{ID} Exited (1) 1 second ago")], 0),
        answer(
            &[
                (Stream::Stderr, "err"),
                (Stream::Stdout, "out line"),
                (Stream::Stdout, ""),
            ],
            1,
        ),
        out(&["PATH=/bin"], 0),
    ]);
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    assert_eq!(state.path.as_deref(), Some("/bin"));
    let start = check_start();
    assert_eq!(
        lines[start..start + 9],
        [
            command(&running_ps()),
            command(&any_ps()),
            format!("{ID} Exited (1) 1 second ago"),
            command(&format!("logs --details {ID}")),
            "err".to_owned(),
            "out line".to_owned(),
            String::new(),
            "##[warning]Docker logs fail with exit code 1".to_owned(),
            format!("##[warning]Docker container {ID} is not in running state."),
        ]
    );
    let logs = (format!("logs --details {ID}"), true);
    assert!(script.calls().contains(&logs));
}

#[tokio::test]
async fn a_failed_running_check_is_swallowed() {
    let mut answers = to_start();
    answers.extend([err(&["boom"], 1), out(&["PATH=/bin"], 0)]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    let start = check_start();
    assert_eq!(
        lines[start..start + 3],
        [
            command(&running_ps()),
            "boom".to_owned(),
            command(&inspect())
        ]
    );
}

/// A cancel that stops the logs of a container that does not run ends the
/// check like any failure in it; the environment is read all the same.
#[tokio::test]
async fn a_canceled_check_of_the_container_is_swallowed_too() {
    let mut answers = to_start();
    answers.extend([
        out(&[], 0),
        out(&[&format!("{ID} Exited (1) 1 second ago")], 0),
        canceled(),
        out(&["PATH=/bin"], 0),
    ]);
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    assert_eq!(state.path.as_deref(), Some("/bin"));
    assert!(!lines.iter().any(|line| line.starts_with("##[warning]")));
    assert_eq!(script.texts().last(), Some(&inspect()));
}

#[tokio::test]
async fn a_failed_second_listing_skips_the_logs_and_the_warnings() {
    let mut answers = to_start();
    answers.extend([out(&["x Up"], 0), out(&[], 1), out(&["PATH=/bin"], 0)]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    assert!(!lines.iter().any(|line| line.starts_with("##[warning]")));
    assert!(!script.texts().iter().any(|call| call.starts_with("logs")));
}

#[tokio::test]
async fn a_failed_inspect_throws_and_leaves_the_group_open() {
    let mut answers = to_inspect();
    answers.push(answer(
        &[
            (Stream::Stdout, ""),
            (Stream::Stderr, "error: no such object"),
        ],
        1,
    ));
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(result, Err(ContainerError::Exit { code: 1, .. })));
    assert!(state.path.is_none());
    assert_eq!(
        lines.last().map(String::as_str),
        Some("error: no such object")
    );
}

/// A command the cancel stopped ends the step as canceled, and no command
/// runs after it.
#[tokio::test]
async fn a_canceled_command_ends_the_start_and_runs_no_later_command() {
    let mut answers = version_ok();
    answers.extend([out(&[], 0), canceled()]);
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Err(ContainerError::Canceled));
    assert_eq!(state, State::default());
    assert_eq!(script.texts().last().map(String::as_str), Some(PRUNE));
    assert_eq!(lines.last(), Some(&command(PRUNE)));
}

async fn stop_lines(script: &Script, state: &State) -> (Result<(), ContainerError>, Vec<String>) {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create empty temp dir");
    };
    stop_lines_in(script, state, dir.path(), false).await
}

async fn stop_lines_in(
    script: &Script,
    state: &State,
    workspace: &Path,
    selinux: bool,
) -> (Result<(), ContainerError>, Vec<String>) {
    let mut lines = Lines::default();
    let mut runner = script;
    let container = job(&Proxies::default());
    let options = StopOptions { workspace, selinux };
    let result = run_stop(&mut runner, DOCKER, &container, state, options, &mut lines).await;
    (result, lines.0)
}

fn started() -> State {
    State {
        network: Some(NETWORK.to_owned()),
        id: Some(ID.to_owned()),
        path: Some("/bin".to_owned()),
    }
}

#[tokio::test]
async fn the_stop_removes_the_container_then_the_network() {
    let script = Script::new(vec![out(&[ID], 0), out(&[NETWORK], 0)]);
    let (result, lines) = stop_lines(&script, &started()).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        lines,
        [
            format!("Stop and remove container: {NAME}"),
            command(&format!("rm --force {ID}")),
            ID.to_owned(),
            format!("Remove container network: {NETWORK}"),
            command(&format!("network rm {NETWORK}")),
            NETWORK.to_owned(),
        ]
    );
    assert_eq!(
        script.calls(),
        [
            (format!("rm --force {ID}"), true),
            (format!("network rm {NETWORK}"), true),
        ]
    );
}

#[tokio::test]
async fn failed_removals_are_warnings() {
    let script = Script::new(vec![err(&["a"], 1), err(&["b"], 1)]);
    let (result, lines) = stop_lines(&script, &started()).await;
    assert_eq!(result, Ok(()));
    assert_eq!(lines[3], "##[warning]Docker rm fail with exit code 1");
    assert_eq!(
        lines[7],
        "##[warning]Docker network rm failed with exit code 1"
    );
}

#[tokio::test]
async fn a_stop_without_a_container_removes_the_network_alone() {
    let state = State {
        id: None,
        path: None,
        ..started()
    };
    let script = Script::new(vec![out(&[], 0)]);
    let (result, lines) = stop_lines(&script, &state).await;
    assert_eq!(result, Ok(()));
    assert_eq!(lines[0], format!("Remove container network: {NETWORK}"));
    assert_eq!(script.texts(), [format!("network rm {NETWORK}")]);
}

/// A cancel that stops the container's removal leaves the network.
#[tokio::test]
async fn a_canceled_removal_ends_the_stop_before_the_network() {
    let script = Script::new(vec![canceled()]);
    let (result, lines) = stop_lines(&script, &started()).await;
    assert_eq!(result, Err(ContainerError::Canceled));
    assert_eq!(script.texts(), [format!("rm --force {ID}")]);
    assert_eq!(lines.len(), 2);
}

#[tokio::test]
async fn a_stop_without_a_network_fails_before_any_line() {
    let script = Script::new(Vec::new());
    let (result, lines) = stop_lines(&script, &State::default()).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Value cannot be null. (Parameter 'network')"
    );
    assert_eq!(lines, Vec::<String>::new());
}

#[test]
fn the_create_arguments_quote_the_variables_and_not_the_watermark() {
    let proxies = Proxies::from_env(&|name| {
        (name == "https_proxy").then(|| "http://u:p@proxy.example:3128".to_owned())
    })
    .0;
    let text = create_arguments(&job(&proxies), false);
    assert!(
        text.contains(&format!(
            "--network {NETWORK}  -e \"HTTPS_PROXY=http://u:p@proxy.example:3128\" -e \"https_proxy=http://u:p@proxy.example:3128\" -e \"HOME=/github/home\" -e GITHUB_ACTIONS=true -e CI=true -v "
        )),
        "{text}"
    );
}

#[test]
fn with_selinux_each_mount_shows_its_relabel_option() {
    let text = create_arguments(&job(&Proxies::default()), true);
    assert!(
        text.contains(" -v \"/srv/openrunner/work/r1\":\"/__w\":z "),
        "{text}"
    );
    assert!(
        text.contains(" -v \"/srv/openrunner/externals\":\"/__e\":ro,z "),
        "{text}"
    );
}

#[test]
fn escape_applies_both_regexes() {
    // `(\\*)"` -> `$1$1\"`, then `(\\+)$` -> `$1$1`, where `$` also
    // matches before a final line feed.
    let cases = [
        ("a", "\"a\""),
        ("a\"b", "\"a\\\"b\""),
        ("a\\\"b", "\"a\\\\\\\"b\""),
        ("a\\b", "\"a\\b\""),
        ("a\\", "\"a\\\\\""),
        ("a\\\\", "\"a\\\\\\\\\""),
        ("a\\\n", "\"a\\\\\n\""),
        ("a\"", "\"a\\\"\""),
    ];
    for (value, expected) in cases {
        assert_eq!(args::escape(value), expected, "{value:?}");
    }
}

#[test]
fn a_variable_with_an_empty_value_is_written_by_name() {
    assert_eq!(args::variable("NO_PROXY="), "-e \"NO_PROXY\"");
    assert_eq!(args::variable("A=b=c"), "-e \"A=b=c\"");
}

#[test]
fn the_exit_error_debug_hides_the_arguments() {
    let error = ContainerError::Exit {
        code: 125,
        docker: DOCKER.to_owned(),
        arguments: "create -e \"HTTPS_PROXY=http://u:s3cr3t@proxy.example:3128\"".to_owned(),
    };
    let debug = format!("{error:?}");
    assert!(!debug.contains("s3cr3t"), "{debug}");
    assert!(debug.contains("create"), "{debug}");
}

#[test]
fn whole_seconds_are_written_without_a_fraction() {
    assert_eq!(total_seconds(1000), "1");
    assert_eq!(total_seconds(1500), "1.5");
    assert_eq!(total_seconds(9999), "9.999");
    assert_eq!(total_seconds(4120), "4.12");
    assert_eq!(total_seconds(1050), "1.05");
    assert_eq!(total_seconds(10000), "10");
}

#[test]
fn clean_workspace_arguments_preserve_shell_positional_arg_and_selinux() {
    let exec_args = args::clean_workspace_exec_arguments(ID, "/__w/repo/repo");
    let parts = process::split_arguments(&exec_args);
    assert_eq!(
        parts,
        [
            "exec",
            "--user",
            "0",
            ID,
            "sh",
            "-c",
            "find \"$1\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +",
            "_",
            "/__w/repo/repo"
        ]
    );
    let run_args = args::clean_workspace_run_arguments(&job(&Proxies::default()), "/srv/ws", true);
    let run_parts = process::split_arguments(&run_args);
    assert!(
        run_parts.contains(&"/srv/ws:/__w/repo/repo:z".to_owned()),
        "{run_parts:?}"
    );
    assert_eq!(run_parts.last().map(String::as_str), Some("/__w/repo/repo"));
    assert!(
        run_parts.contains(&"find \"$1\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +".to_owned()),
        "{run_parts:?}"
    );
}

#[tokio::test]
async fn real_sh_cleanup_command_removes_regular_and_dot_files() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let ws = dir.path();
    assert!(std::fs::write(ws.join("plain.txt"), b"x").is_ok());
    assert!(std::fs::write(ws.join(".hidden"), b"y").is_ok());
    assert!(std::fs::create_dir_all(ws.join("sub/.nested")).is_ok());
    let cmd_str = args::clean_workspace_exec_arguments(ID, &ws.to_string_lossy());
    let parts = process::split_arguments(&cmd_str);
    let sh_script = &parts[6];
    let target = &parts[8];
    let status = std::process::Command::new("sh")
        .args(["-c", sh_script, "_", target])
        .status();
    let Ok(status) = status else {
        panic!("run sh");
    };
    assert!(status.success());
    assert_eq!(crate::prepare::is_dir_empty(ws).ok(), Some(true));
}

#[tokio::test]
async fn stop_cleans_non_empty_workspace_via_exec_then_removes_container() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let ws = dir.path();
    assert!(std::fs::write(ws.join("artifact.txt"), b"data").is_ok());
    let script = Script::new(vec![out(&[], 0), out(&[ID], 0), out(&[NETWORK], 0)]);
    // Simulate container exec actually deleting the file when called.
    let ws_str = ws.to_string_lossy().into_owned();
    let mut runner = ExecSideEffect {
        inner: &script,
        action: Box::new(move |args| {
            if args.starts_with("exec --user 0 ") {
                assert!(std::fs::remove_file(Path::new(&ws_str).join("artifact.txt")).is_ok());
            }
        }),
    };
    let mut lines = Lines::default();
    let result = run_stop(
        &mut runner,
        DOCKER,
        &job(&Proxies::default()),
        &started(),
        StopOptions {
            workspace: ws,
            selinux: false,
        },
        &mut lines,
    )
    .await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        script.texts()[0],
        args::clean_workspace_exec_arguments(ID, "/__w/repo/repo")
    );
    assert_eq!(script.texts()[1], format!("rm --force {ID}"));
    assert_eq!(script.texts()[2], format!("network rm {NETWORK}"));
}

#[tokio::test]
async fn stop_falls_back_to_cleanup_container_when_exec_fails_and_fails_if_not_empty() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let ws = dir.path();
    assert!(std::fs::write(ws.join("root-owned"), b"locked").is_ok());
    let script = Script::new(vec![
        err(&["exec failed"], 1),
        err(&["run failed"], 1),
        out(&[ID], 0),
        out(&[NETWORK], 0),
    ]);
    let (result, lines) = stop_lines_in(&script, &started(), ws, true).await;
    assert!(
        matches!(result, Err(ContainerError::WorkspaceCleanup(_))),
        "{result:?}"
    );
    assert_eq!(
        script.texts()[0],
        args::clean_workspace_exec_arguments(ID, "/__w/repo/repo")
    );
    assert!(
        script.texts()[1].contains("run --rm --user 0 --label "),
        "{:?}",
        script.texts()
    );
    assert!(script.texts()[1].contains(":z "), "{:?}", script.texts());
    assert!(lines.contains_warning("Workspace cleanup via container exec failed with exit code 1"));
}

trait ContainsWarning {
    fn contains_warning(&self, text: &str) -> bool;
}

impl ContainsWarning for Vec<String> {
    fn contains_warning(&self, text: &str) -> bool {
        self.iter().any(|line| line.contains(text))
    }
}

struct ExecSideEffect<'a> {
    inner: &'a Script,
    action: Box<dyn FnMut(&str)>,
}

impl Run for ExecSideEffect<'_> {
    async fn run(
        &mut self,
        arguments: &str,
        cancellable: bool,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError> {
        (self.action)(arguments);
        let mut r = self.inner;
        r.run(arguments, cancellable, line).await
    }
}

#[test]
fn container_action_helpers_format_dockerfile_build_and_run_args() {
    assert!(!is_dockerfile("docker://alpine:3.20"));
    assert!(!is_dockerfile("DOCKER://ubuntu:latest"));
    assert!(is_dockerfile("Dockerfile"));
    assert!(is_dockerfile("docker/dockerfile.prod"));
    assert!(is_dockerfile("sub/CustomDockerfile"));
    assert!(!is_dockerfile("ubuntu:24.04"));

    let build_cmd = action_build_arguments(
        "lbl123:abc",
        Path::new("/tmp/act/Dockerfile"),
        Path::new("/tmp/act"),
    );
    assert_eq!(
        build_cmd,
        "build -t lbl123:abc -f \"/tmp/act/Dockerfile\" \"/tmp/act\""
    );

    let env_keys = ["INPUT_GREETING", "GITHUB_WORKSPACE", "CI"];
    let args = action_run_arguments(
        &ActionRunArgs {
            name: "stepname",
            label: "lbl123",
            image: "lbl123:abc",
            entrypoint: Some("/entrypoint.sh"),
            network: Some("github_network_1"),
            env_keys: &env_keys,
            args: Some("\"hello\" \"world\""),
            temp_dir: Path::new("/tmp/work/_temp"),
            home_dir: Path::new("/tmp/work/_temp/_github_home"),
            workflow_dir: Path::new("/tmp/work/_temp/_github_workflow"),
            file_commands_dir: Path::new("/tmp/work/_temp/_runner_file_commands"),
            workspace_dir: Path::new("/tmp/work/r/r"),
        },
        false,
    );
    assert!(
        args.starts_with("run --name stepname --label lbl123 --workdir /github/workspace --rm ")
    );
    assert!(args.contains("-e \"INPUT_GREETING\""));
    assert!(args.contains("-e GITHUB_ACTIONS=true"));
    assert!(!args.contains("-e CI=true"));
    assert!(args.contains("--entrypoint \"/entrypoint.sh\""));
    assert!(args.contains("--network github_network_1"));
    assert!(args.contains("-v \"/var/run/docker.sock\":\"/var/run/docker.sock\""));
    assert!(args.contains("-v \"/tmp/work/_temp/_github_home\":\"/github/home\""));
    assert!(args.contains("-v \"/tmp/work/r/r\":\"/github/workspace\""));
    assert!(args.ends_with("lbl123:abc \"hello\" \"world\""));
}
