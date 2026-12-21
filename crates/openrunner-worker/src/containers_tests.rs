// The fixed texts of the happy path match the "Initialize containers" and
// "Stop containers" logs of the recorded run. The docker output the script
// stands in for is synthetic. Which commands the cancel stops: the commands
// that return an exit code (pull, start, rm, logs, network create, rm and
// prune) take it; the commands that return lines (version, ps, create,
// inspect) do not.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use openrunner_protocol::proxy::Proxies;

use super::*;
use crate::container::{
    ContainerOptions, Directories, Names, RegistryCredentials, ServiceSpec, Spec,
};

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
    stdins: RefCell<Vec<Option<Vec<u8>>>>,
    sleeps: RefCell<Vec<(Duration, bool)>>,
    fail_sleep_cancel: bool,
}

impl Script {
    fn new(answers: Vec<Answer>) -> Self {
        Self {
            answers: RefCell::new(answers.into()),
            calls: RefCell::default(),
            stdins: RefCell::default(),
            sleeps: RefCell::default(),
            fail_sleep_cancel: false,
        }
    }

    fn calls(&self) -> Vec<(String, bool)> {
        self.calls.borrow().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.calls().into_iter().map(|(text, _)| text).collect()
    }

    fn stdins(&self) -> Vec<Option<Vec<u8>>> {
        self.stdins.borrow().clone()
    }

    fn sleeps(&self) -> Vec<(Duration, bool)> {
        self.sleeps.borrow().clone()
    }
}

impl Run for &Script {
    async fn run_with_stdin(
        &mut self,
        arguments: &str,
        cancellable: bool,
        stdin_input: Option<&[u8]>,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError> {
        self.calls
            .borrow_mut()
            .push((arguments.to_owned(), cancellable));
        self.stdins
            .borrow_mut()
            .push(stdin_input.map(<[u8]>::to_vec));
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

    async fn sleep(&mut self, duration: Duration, cancellable: bool) -> Result<(), ContainerError> {
        self.sleeps.borrow_mut().push((duration, cancellable));
        if self.fail_sleep_cancel && cancellable {
            return Err(ContainerError::Canceled);
        }
        tokio::time::sleep(duration).await;
        Ok(())
    }
}

/// The step's log lines with their `##[command]`, `##[warning]` and `##[error]` tags.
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
    fn error(&mut self, text: &str) {
        self.0.push(format!("##[error]{text}"));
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
    let temp = tempfile::tempdir();
    let Ok(temp) = temp else {
        panic!("temp dir");
    };
    let mut start = Start {
        cgroup,
        container: &container,
        services: &[],
        temp_dir: temp.path(),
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
    let options = StopOptions {
        workspace,
        selinux,
        tools: None,
    };
    let result = run_stop(&mut runner, DOCKER, &container, state, options, &mut lines).await;
    (result, lines.0)
}

fn started() -> State {
    State {
        network: Some(NETWORK.to_owned()),
        id: Some(ID.to_owned()),
        path: Some("/bin".to_owned()),
        services: Vec::new(),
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
            tools: None,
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

/// The group id the tool cache entries go back to in the owner restore tests.
const TOOLS_GID: u32 = 4242;

/// The effective user id of the test process.
fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// The argument text of the owner restore of [`ID`]'s `/__t` for `uid`.
fn own_text(uid: u32) -> String {
    format!(
        "exec --user 0 {ID} sh -c \"find \\\"$1\\\" ! -user \\\"$2\\\" -exec chown -h \\\"$2:$3\\\" {{}} +\" _ \"/__t\" {uid} {TOOLS_GID}"
    )
}

/// Runs the stop with a tool cache that holds one file of the test user,
/// maps to `/__t`, and whose entries go back to `uid`.
async fn stop_with_tools(
    script: &Script,
    state: &State,
    uid: u32,
) -> (Result<(), ContainerError>, Vec<String>) {
    let (Ok(tools), Ok(workspace)) = (tempfile::tempdir(), tempfile::tempdir()) else {
        panic!("create temp dirs");
    };
    assert!(std::fs::write(tools.path().join("tool"), b"x").is_ok());
    let host = tools.path().to_string_lossy().into_owned();
    let container = job(&Proxies::default()).with_translations(vec![(host, "/__t".to_owned())]);
    let options = StopOptions {
        workspace: workspace.path(),
        selinux: false,
        tools: Some(ToolsOwner {
            dir: tools.path(),
            uid,
            gid: TOOLS_GID,
        }),
    };
    let mut lines = Lines::default();
    let mut runner = script;
    let result = run_stop(&mut runner, DOCKER, &container, state, options, &mut lines).await;
    (result, lines.0)
}

/// An entry another user owns goes back to the service's ids while the job
/// container still mounts the tool cache, so before the container is removed.
#[tokio::test]
async fn a_foreign_tool_cache_entry_goes_back_before_the_container_is_removed() {
    let uid = own_uid().wrapping_add(1);
    let script = Script::new(vec![out(&[], 0), out(&[ID], 0), out(&[NETWORK], 0)]);
    let (result, lines) = stop_with_tools(&script, &started(), uid).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        script.calls(),
        [
            (own_text(uid), true),
            (format!("rm --force {ID}"), true),
            (format!("network rm {NETWORK}"), true),
        ]
    );
    assert_eq!(
        lines[..2],
        [
            "Restore tool cache owner: /__t".to_owned(),
            command(&own_text(uid))
        ]
    );
}

/// A tool cache whose entries all belong to the service needs no command,
/// so the stop runs the same commands as without a tool cache.
#[tokio::test]
async fn a_tool_cache_the_service_owns_gets_no_owner_restore() {
    let script = Script::new(vec![out(&[ID], 0), out(&[NETWORK], 0)]);
    let (result, lines) = stop_with_tools(&script, &started(), own_uid()).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        script.texts(),
        [format!("rm --force {ID}"), format!("network rm {NETWORK}")]
    );
    assert!(
        !lines.iter().any(|line| line.contains("tool cache")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_failed_owner_restore_is_a_warning_and_the_container_is_still_removed() {
    let uid = own_uid().wrapping_add(1);
    let script = Script::new(vec![
        err(&["chown: denied"], 1),
        out(&[ID], 0),
        out(&[NETWORK], 0),
    ]);
    let (result, lines) = stop_with_tools(&script, &started(), uid).await;
    assert_eq!(result, Ok(()));
    assert!(
        lines.contains(&"##[warning]Tool cache owner restore failed with exit code 1".to_owned()),
        "{lines:?}"
    );
    assert_eq!(
        script.texts()[1..],
        [format!("rm --force {ID}"), format!("network rm {NETWORK}")]
    );
}

/// A cancel during the owner restore ends the stop there, as it ends every
/// later command of the step.
#[tokio::test]
async fn a_canceled_owner_restore_ends_the_stop() {
    let uid = own_uid().wrapping_add(1);
    let script = Script::new(vec![canceled()]);
    let (result, _) = stop_with_tools(&script, &started(), uid).await;
    assert_eq!(result, Err(ContainerError::Canceled));
    assert_eq!(script.texts(), [own_text(uid)]);
}

/// The shell gets the script as one argument and the directory and the ids
/// as its positional parameters, so a directory text is never shell code.
#[test]
fn the_owner_restore_passes_the_script_and_its_parameters_apart() {
    let script = "find \"$1\" ! -user \"$2\" -exec chown -h \"$2:$3\" {} +";
    for dir in ["/__t", "/t \"$(id)\" \\"] {
        let text = args::own_dir_exec_arguments(ID, dir, 1001, 1002);
        assert_eq!(
            crate::process::split_arguments(&text),
            [
                "exec", "--user", "0", ID, "sh", "-c", script, "_", dir, "1001", "1002"
            ]
        );
    }
}

/// The host path reaches the bind mount as one argument and the script and
/// the ids reach the shell apart from it.
#[test]
fn the_repair_container_mounts_the_host_path_as_one_argument() {
    let script = "find \"$1\" ! -user \"$2\" -exec chown -h \"$2:$3\" {} +";
    let host = "/srv/a b\"c";
    let text = args::own_dir_run_arguments("ubuntu:24.04", host, (1001, 1002), true);
    assert_eq!(
        crate::process::split_arguments(&text),
        [
            "run",
            "--rm",
            "--user",
            "0",
            "-v",
            "/srv/a b\"c:/__t:z",
            "--entrypoint",
            "sh",
            "ubuntu:24.04",
            "-c",
            script,
            "_",
            "/__t",
            "1001",
            "1002"
        ]
    );
}

/// The repair of a tool cache at `dir` that gives entries back to `uid`.
fn repair_spec<'a>(dir: &'a Path, uid: u32, image: &'a str) -> ToolsRepair<'a> {
    ToolsRepair {
        owner: Some(ToolsOwner {
            dir,
            uid,
            gid: TOOLS_GID,
        }),
        cwd: dir,
        env: &[],
        waits: Waits::default(),
        image,
        selinux: false,
    }
}

/// A tool cache with one file of the test user and one directory the walk
/// cannot list until the returned path gets its mode back.
fn tools_with_locked_dir() -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let Ok(tools) = tempfile::tempdir() else {
        panic!("create tools dir");
    };
    assert!(std::fs::write(tools.path().join("tool"), b"x").is_ok());
    let locked = tools.path().join("go");
    assert!(std::fs::create_dir(&locked).is_ok());
    assert!(std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).is_ok());
    (tools, locked)
}

/// The repair container step of `spec`, run by `runner`.
async fn run_repair<R: Run>(runner: &mut R, spec: &ToolsRepair<'_>) -> Vec<String> {
    let Some(owner) = spec.owner else {
        panic!("repair without owner");
    };
    cleanup::run_repair_tools_owner(runner, DOCKER, owner, spec).await
}

fn unlock(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    assert!(std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).is_ok());
}

/// A tool cache the service owns, or no owner at all, needs no repair, so
/// startup looks up no docker program for it.
#[tokio::test]
async fn a_tool_cache_the_service_owns_needs_no_repair_and_no_docker() {
    let Ok(tools) = tempfile::tempdir() else {
        panic!("create tools dir");
    };
    assert!(std::fs::write(tools.path().join("tool"), b"x").is_ok());
    let looked_up = std::cell::Cell::new(false);
    let find = || {
        looked_up.set(true);
        Some(DOCKER.to_owned())
    };
    let spec = repair_spec(tools.path(), own_uid(), "ubuntu:24.04");
    assert_eq!(repair_tools_owner(&spec, &find).await, Vec::<String>::new());
    let none = ToolsRepair {
        owner: None,
        ..spec
    };
    assert_eq!(repair_tools_owner(&none, &find).await, Vec::<String>::new());
    assert!(!looked_up.get());
}

#[tokio::test]
async fn a_foreign_tool_cache_without_docker_is_a_warning() {
    let Ok(tools) = tempfile::tempdir() else {
        panic!("create tools dir");
    };
    let spec = repair_spec(tools.path(), own_uid().wrapping_add(1), "ubuntu:24.04");
    assert_eq!(
        repair_tools_owner(&spec, &|| None).await,
        [format!(
            "Docker CLI unavailable; tool cache '{}' keeps entries another user owns.",
            tools.path().display()
        )]
    );
}

/// The root container gives the entries back; once the walk finds no foreign
/// entry, the repair ends without a warning.
#[tokio::test]
async fn the_repair_container_gives_the_tool_cache_back_without_a_warning() {
    let (tools, locked) = tools_with_locked_dir();
    let uid = own_uid();
    let script = Script::new(vec![out(&[], 0)]);
    let unlocked = locked.clone();
    let mut runner = ExecSideEffect {
        inner: &script,
        action: Box::new(move |arguments| {
            if arguments.starts_with("run --rm --user 0 -v ") {
                unlock(&unlocked);
            }
        }),
    };
    let spec = repair_spec(tools.path(), uid, "ubuntu:24.04");
    let warnings = run_repair(&mut runner, &spec).await;
    unlock(&locked);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(
        script.calls(),
        [(
            format!(
                "run --rm --user 0 -v \"{}\":\"/__t\" --entrypoint sh ubuntu:24.04 -c \"find \\\"$1\\\" ! -user \\\"$2\\\" -exec chown -h \\\"$2:$3\\\" {{}} +\" _ \"/__t\" {uid} {TOOLS_GID}",
                tools.path().display()
            ),
            false
        )]
    );
}

#[tokio::test]
async fn a_failed_repair_container_warns_with_its_code_and_the_entries_left() {
    let (tools, locked) = tools_with_locked_dir();
    let script = Script::new(vec![err(&["denied"], 1)]);
    let mut runner = &script;
    let spec = repair_spec(tools.path(), own_uid(), "ubuntu:24.04");
    let warnings = run_repair(&mut runner, &spec).await;
    unlock(&locked);
    assert_eq!(
        warnings,
        [
            "Tool cache owner restore container exited with code 1.".to_owned(),
            format!(
                "Tool cache '{}' still has entries another user owns.",
                tools.path().display()
            ),
        ]
    );
}

#[tokio::test]
async fn an_empty_image_skips_the_repair_container() {
    let Ok(tools) = tempfile::tempdir() else {
        panic!("create tools dir");
    };
    let script = Script::new(Vec::new());
    let mut runner = &script;
    let spec = repair_spec(tools.path(), own_uid().wrapping_add(1), " ");
    let warnings = run_repair(&mut runner, &spec).await;
    assert_eq!(
        warnings,
        ["Skipped tool cache owner restore container due to an empty image."]
    );
    assert_eq!(script.texts(), Vec::<String>::new());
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
    async fn run_with_stdin(
        &mut self,
        arguments: &str,
        cancellable: bool,
        stdin_input: Option<&[u8]>,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError> {
        (self.action)(arguments);
        let mut r = self.inner;
        r.run_with_stdin(arguments, cancellable, stdin_input, line)
            .await
    }

    async fn sleep(&mut self, duration: Duration, cancellable: bool) -> Result<(), ContainerError> {
        let mut r = self.inner;
        r.sleep(duration, cancellable).await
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

fn redis_service(network_suffix: &str) -> JobContainer {
    let names = Names::from_ids("redis:7-alpine", &"b".repeat(32), "111111", network_suffix);
    JobContainer::service(&ServiceSpec {
        alias: "redis",
        image: "redis:7-alpine",
        label: "714225",
        names: &names,
        proxies: &Proxies::default(),
        config: ContainerOptions {
            options: "--health-cmd redis-cli".to_owned(),
            env: vec![("ALLOW_EMPTY_PASSWORD".to_owned(), "yes".to_owned())],
            ports: vec!["6379/tcp".to_owned()],
            volumes: vec!["/tmp/redis-data".to_owned()],
            credentials: None,
            cpus: Some("2".to_owned()),
            memory: Some("2g".to_owned()),
        },
        entrypoint: None,
        command_args: None,
    })
}

fn job_with_options(options: ContainerOptions) -> JobContainer {
    let directories = Directories::new(
        PathBuf::from("/srv/openrunner/work/r1"),
        PathBuf::from("/srv/openrunner/externals"),
        &|_| None,
    );
    let names = Names::from_ids("ubuntu:24.04", &"a".repeat(32), "bbbbbb", &"c".repeat(32));
    JobContainer::with_options(
        &Spec {
            image: "ubuntu:24.04",
            label: "714225",
            names: &names,
            directories: &directories,
            workspace: &directories.work.join("repo/repo"),
            proxies: &Proxies::default(),
        },
        options,
    )
}

#[test]
fn create_arguments_includes_options_ports_volumes_limits_ci_and_service_fields() {
    let configured = job_with_options(ContainerOptions {
        options: "--cpus 1".to_owned(),
        env: vec![
            ("CI".to_owned(), "false".to_owned()),
            ("FOO".to_owned(), "bar".to_owned()),
        ],
        ports: vec!["8080:80".to_owned()],
        volumes: vec![
            "/tmp/anon".to_owned(),
            "/tmp/ro:ro".to_owned(),
            "myvol:/named".to_owned(),
            "/host/src:/ctr:ro".to_owned(),
        ],
        credentials: None,
        cpus: Some("2".to_owned()),
        memory: Some("2g".to_owned()),
    });
    let args = create_arguments(&configured, true);
    let opts_idx = args.find("-p 8080:80 --cpus 1 --cpus 2 --memory 2g");
    assert!(opts_idx.is_some(), "expected limits after options: {args}");
    assert!(args.contains("-v \"/tmp/anon\" -v \"/tmp/ro\":ro -v \"myvol\":\"/named\" -v \"/host/src\":\"/ctr\":ro,z "), "{args}");
    assert!(!args.contains("-e CI=true"), "{args}");
    assert!(args.contains("-e GITHUB_ACTIONS=true"), "{args}");

    let svc = redis_service(&"c".repeat(32));
    let svc_args = create_arguments(&svc, false);
    assert!(
        svc_args.contains(
            "--network-alias redis -p 6379/tcp --health-cmd redis-cli --cpus 2 --memory 2g"
        ),
        "{svc_args}"
    );
    assert!(!svc_args.contains("--workdir"), "{svc_args}");
    assert!(!svc_args.contains("--entrypoint"), "{svc_args}");
    assert!(svc_args.ends_with("redis:7-alpine"), "{svc_args}");
}

#[test]
fn docker_login_pull_port_and_healthcheck_argument_builders() {
    let cfg = Path::new("/tmp/work/_temp/.docker_1");
    assert_eq!(
        login_arguments(cfg, "ghcr.io", "octo"),
        "--config /tmp/work/_temp/.docker_1 login ghcr.io -u octo --password-stdin"
    );
    assert_eq!(
        login_arguments(cfg, "", "octo"),
        "--config /tmp/work/_temp/.docker_1 login -u octo --password-stdin"
    );
    assert_eq!(
        pull_arguments(None, "redis:7-alpine"),
        "pull redis:7-alpine"
    );
    assert_eq!(
        pull_arguments(Some(cfg), "ghcr.io/o/a:1"),
        "--config /tmp/work/_temp/.docker_1 pull ghcr.io/o/a:1"
    );
    assert_eq!(port_arguments("cid123"), "port cid123");
    assert_eq!(
        healthcheck_inspect_arguments("cid123"),
        "inspect --format=\"{{if .Config.Healthcheck}}{{print .State.Health.Status}}{{end}}\" cid123"
    );
}

fn service_start_answers(svc_id: &str) -> Vec<Answer> {
    let mut answers = version_ok();
    answers.extend([
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[ID], 0),
        out(&[], 0),
        out(&[&format!("{ID} Up 1s")], 0),
        out(&["PATH=/usr/bin"], 0),
        out(&[], 0),
        out(&[svc_id], 0),
        out(&[], 0),
        out(&[&format!("{svc_id} Up 1s")], 0),
        out(&["6379/tcp -> 0.0.0.0:32768", "6379/tcp -> [::]:32768"], 0),
        out(&["starting"], 0),
        out(&["starting"], 0),
        out(&["healthy"], 0),
    ]);
    answers
}

#[tokio::test(start_paused = true)]
async fn start_and_stop_manage_services_ports_and_healthcheck_backoff() {
    let job_ctr = job(&Proxies::default());
    let svc_ctr = redis_service(&"c".repeat(32));
    let svc_id = "fedcba9876543210";
    let script = Script::new(service_start_answers(svc_id));
    let Ok(temp) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let services = [svc_ctr.clone()];
    let mut mount = || Ok(());
    let mut backoff = no_backoff;
    let mut start = Start {
        cgroup: CGROUP,
        container: &job_ctr,
        services: &services,
        temp_dir: temp.path(),
        selinux: false,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let mut runner = &script;
    assert_eq!(
        run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await,
        Ok(())
    );
    assert_eq!(
        script.sleeps(),
        vec![
            (Duration::from_secs(2), true),
            (Duration::from_secs(4), true)
        ]
    );
    assert_eq!(state.services.len(), 1);
    assert_eq!(state.services[0].alias, "redis");
    assert_eq!(state.services[0].ports.len(), 2);
    assert_eq!(state.services[0].ports[0].host_port, "32768");
    assert_eq!(state.services[0].ports[0].container_port, "6379");
    assert_eq!(state.services[0].ports[0].protocol, "tcp");
    assert!(
        lines
            .0
            .contains(&"##[group]Starting redis service container".to_owned())
    );
    assert!(lines.0.contains(
        &"redis service is starting, waiting 2 seconds before checking again.".to_owned()
    ));
    assert!(lines.0.contains(
        &"redis service is starting, waiting 4 seconds before checking again.".to_owned()
    ));
    assert!(lines.0.contains(&"redis service is healthy.".to_owned()));

    let stop_script = Script::new(vec![
        out(&[], 0),
        out(&["redis ready"], 0),
        out(&[], 0),
        out(&[], 0),
    ]);
    let mut stop_runner = &stop_script;
    let mut stop_lines = Lines::default();
    let ws = temp.path().join("ws");
    assert!(std::fs::create_dir_all(&ws).is_ok());
    let stop_res = run_stop(
        &mut stop_runner,
        DOCKER,
        &job_ctr,
        &state,
        StopOptions {
            workspace: &ws,
            selinux: false,
            tools: None,
        },
        &mut stop_lines,
    )
    .await;
    assert_eq!(stop_res, Ok(()));
    assert_eq!(
        stop_script.texts(),
        vec![
            format!("rm --force {ID}"),
            format!("logs --details {svc_id}"),
            format!("rm --force {svc_id}"),
            format!("network rm {NETWORK}"),
        ]
    );
    assert!(
        stop_lines
            .0
            .contains(&format!("Print service container logs: {}", svc_ctr.name))
    );
}

#[tokio::test]
async fn unhealthy_service_logs_error_marks_failed_and_skips_duplicate_stop_logs() {
    let job_ctr = job(&Proxies::default());
    let svc_ctr = redis_service(&"c".repeat(32));
    let svc_id = "badsvc1234";
    let mut answers = version_ok();
    answers.extend([
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[ID], 0),
        out(&[], 0),
        out(&[&format!("{ID} Up 1s")], 0),
        out(&["PATH=/usr/bin"], 0),
        out(&[], 0),
        out(&[svc_id], 0),
        out(&[], 0),
        out(&[&format!("{svc_id} Up 1s")], 0),
        out(&[], 0),
        out(&["unhealthy"], 0),
        out(&["fatal db error"], 0),
    ]);
    let script = Script::new(answers);
    let temp = tempfile::tempdir();
    let Ok(temp) = temp else {
        panic!("temp dir");
    };
    let services = [svc_ctr.clone()];
    let mut mount = || Ok(());
    let mut backoff = no_backoff;
    let mut start = Start {
        cgroup: CGROUP,
        container: &job_ctr,
        services: &services,
        temp_dir: temp.path(),
        selinux: false,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let mut runner = &script;
    let res = run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await;
    assert_eq!(res, Err(ContainerError::ServicesFailed));
    assert!(state.services[0].failed_initialization);
    assert!(
        lines
            .0
            .contains(&"##[group]Service container redis failed.".to_owned())
    );
    assert!(
        lines
            .0
            .contains(&"##[error]Failed to initialize container redis:7-alpine".to_owned())
    );

    let stop_script = Script::new(vec![out(&[], 0), out(&[], 0), out(&[], 0)]);
    let mut stop_runner = &stop_script;
    let mut stop_lines = Lines::default();
    let ws = temp.path().join("ws");
    assert!(std::fs::create_dir_all(&ws).is_ok());
    let stop_res = run_stop(
        &mut stop_runner,
        DOCKER,
        &job_ctr,
        &state,
        StopOptions {
            workspace: &ws,
            selinux: false,
            tools: None,
        },
        &mut stop_lines,
    )
    .await;
    assert_eq!(stop_res, Ok(()));
    assert_eq!(
        stop_script.texts(),
        vec![
            format!("rm --force {ID}"),
            format!("rm --force {svc_id}"),
            format!("network rm {NETWORK}"),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn registry_login_retries_sends_password_on_stdin_and_cleans_config_dir() {
    let mut job_ctr = job(&Proxies::default());
    job_ctr.image = "ghcr.io/o/app:1".to_owned();
    job_ctr.credentials = Some(RegistryCredentials {
        username: "octo".to_owned(),
        password: "tok_123".to_owned(),
    });
    let mut answers = version_ok();
    answers.extend([
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        // login retry 1, 2, 3
        err(&["unauthorized"], 1),
        err(&["unauthorized"], 1),
        out(&["Login Succeeded"], 0),
        // pull, create, start, ps, inspect
        out(&[], 0),
        out(&[ID], 0),
        out(&[], 0),
        out(&[&format!("{ID} Up 1s")], 0),
        out(&["PATH=/usr/bin"], 0),
    ]);
    let script = Script::new(answers);
    let temp = tempfile::tempdir();
    let Ok(temp) = temp else {
        panic!("temp dir");
    };
    let mut mount = || Ok(());
    let mut backoff = || 1000;
    let mut start = Start {
        cgroup: CGROUP,
        container: &job_ctr,
        services: &[],
        temp_dir: temp.path(),
        selinux: false,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let mut runner = &script;
    let res = run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await;
    assert_eq!(res, Ok(()));
    let texts = script.texts();
    assert!(
        texts[5].contains(" login ghcr.io -u octo --password-stdin"),
        "{texts:?}"
    );
    assert!(
        texts[8].contains("--config ") && texts[8].ends_with(" pull ghcr.io/o/app:1"),
        "{texts:?}"
    );
    assert_eq!(script.stdins()[5], Some(b"tok_123".to_vec()));
    let leftover = std::fs::read_dir(temp.path()).map_or(0, Iterator::count);
    assert_eq!(leftover, 0, "temp docker config dir must be deleted");

    // 3 failed login tries still cleans up .docker_* dir and returns Login error
    let mut fail_answers = version_ok();
    fail_answers.extend([
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        err(&["denied"], 1),
        err(&["denied"], 1),
        err(&["denied"], 1),
    ]);
    let fail_script = Script::new(fail_answers);
    let mut fail_runner = &fail_script;
    let mut fail_state = State::default();
    let mut fail_lines = Lines::default();
    let mut fail_start = Start {
        cgroup: CGROUP,
        container: &job_ctr,
        services: &[],
        temp_dir: temp.path(),
        selinux: false,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    let fail_res = run_start(
        &mut fail_runner,
        DOCKER,
        &mut fail_start,
        &mut fail_state,
        &mut fail_lines,
    )
    .await;
    assert_eq!(
        fail_res,
        Err(ContainerError::Login {
            registry: "ghcr.io".to_owned(),
            code: 1,
        })
    );
    let leftover_fail = std::fs::read_dir(temp.path()).map_or(0, Iterator::count);
    assert_eq!(leftover_fail, 0, "failed login must also delete config dir");
}

type ContainerMutator = fn(&mut JobContainer);

#[tokio::test]
async fn start_warns_on_root_mount_and_rejects_hostile_inputs() {
    let hostile_cases: [(&str, ContainerMutator); 6] = [
        ("empty-image", |c| c.image.clear()),
        ("dash-image", |c| c.image = "--privileged".to_owned()),
        ("newline-image", |c| c.image = "alpine\nrm".to_owned()),
        ("newline-username", |c| {
            c.credentials = Some(RegistryCredentials {
                username: "octo\n--evil".to_owned(),
                password: "pw".to_owned(),
            });
        }),
        ("dash-port", |c| c.ports = vec!["-p 1:1".to_owned()]),
        ("newline-cpus", |c| c.cpus = Some("2\n--rm".to_owned())),
    ];
    let temp = tempfile::tempdir();
    let Ok(temp) = temp else {
        panic!("temp dir");
    };
    for (label, mutate) in hostile_cases {
        let mut c = job(&Proxies::default());
        mutate(&mut c);
        let script = Script::new(Vec::new());
        let mut runner = &script;
        let mut mount = || Ok(());
        let mut backoff = no_backoff;
        let mut start = Start {
            cgroup: CGROUP,
            container: &c,
            services: &[],
            temp_dir: temp.path(),
            selinux: false,
            backoff: &mut backoff,
            mount: &mut mount,
        };
        let mut state = State::default();
        let mut lines = Lines::default();
        let err = run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await;
        assert!(
            matches!(err, Err(ContainerError::InvalidInput(_))),
            "{label}: got {err:?}"
        );
        assert!(
            script.texts().is_empty(),
            "{label}: ran docker unexpectedly"
        );
    }

    let root_ctr = job_with_options(ContainerOptions {
        volumes: vec!["/:/host_root:ro".to_owned()],
        ..ContainerOptions::default()
    });
    let mut answers = version_ok();
    answers.extend([
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[], 0),
        out(&[ID], 0),
        out(&[], 0),
        out(&[&format!("{ID} Up 1s")], 0),
        out(&["PATH=/usr/bin"], 0),
    ]);
    let script = Script::new(answers);
    let mut runner = &script;
    let mut mount = || Ok(());
    let mut backoff = no_backoff;
    let mut start = Start {
        cgroup: CGROUP,
        container: &root_ctr,
        services: &[],
        temp_dir: temp.path(),
        selinux: false,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let ok = run_start(&mut runner, DOCKER, &mut start, &mut state, &mut lines).await;
    assert_eq!(ok, Ok(()));
    assert!(
        lines
            .0
            .contains_warning("is going to mount '/' into the container")
    );
}

fn cleanup_spec<'a>(
    label: &'a str,
    reg_work: &'a Path,
    docker: Option<&'a str>,
) -> StaleCleanup<'a> {
    StaleCleanup {
        docker,
        cwd: reg_work,
        env: &[],
        waits: Waits::default(),
        label,
        reg_work,
        image: "ubuntu:24.04",
        selinux: false,
        host_only: false,
        quiet_docker_errors: false,
    }
}

#[tokio::test]
async fn cleanup_stale_removes_containers_networks_temp_and_workspaces_keeping_cache_dirs() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let work = dir.path();
    assert!(std::fs::create_dir_all(work.join("_temp/sub")).is_ok());
    assert!(std::fs::write(work.join("_temp/sub/leftover.sh"), "sleep").is_ok());
    assert!(std::fs::create_dir_all(work.join("_actions/act/v1")).is_ok());
    assert!(std::fs::write(work.join("_actions/act/v1/index.js"), "ok").is_ok());
    assert!(std::fs::create_dir_all(work.join("_tool/node/20")).is_ok());
    assert!(std::fs::write(work.join("_tool/node/20/bin"), "ok").is_ok());
    assert!(std::fs::create_dir_all(work.join("my-repo/my-repo")).is_ok());
    assert!(std::fs::write(work.join("my-repo/my-repo/file.txt"), "stale").is_ok());

    let script = Script::new(vec![
        out(&["ctr-1", "ctr-2"], 0),
        out(&[], 0),
        out(&[], 0),
        out(&["net-1"], 0),
        out(&[], 0),
    ]);
    let mut runner = &script;
    let spec = cleanup_spec("714225", work, Some(DOCKER));
    let report = cleanup::run_cleanup_stale(Some((&mut runner, DOCKER)), &spec).await;

    assert_eq!(report.containers_removed, 2);
    assert_eq!(report.networks_removed, 1);
    assert_eq!(report.workspaces_removed, 1);
    assert!(report.temp_cleaned);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(
        script.texts(),
        [
            "ps --all --quiet --no-trunc --filter \"label=714225\"",
            "rm --force ctr-1",
            "rm --force ctr-2",
            "network ls --quiet --no-trunc --filter \"label=714225\"",
            "network rm net-1",
        ]
    );
    assert!(work.join("_temp").is_dir());
    assert_eq!(
        crate::prepare::is_dir_empty(&work.join("_temp")).ok(),
        Some(true)
    );
    assert!(!work.join("my-repo").exists());
    assert_eq!(
        std::fs::read_to_string(work.join("_actions/act/v1/index.js"))
            .ok()
            .as_deref(),
        Some("ok")
    );
    assert_eq!(
        std::fs::read_to_string(work.join("_tool/node/20/bin"))
            .ok()
            .as_deref(),
        Some("ok")
    );
}

#[tokio::test]
async fn cleanup_stale_uses_fallback_container_on_locked_workspace_and_handles_missing_docker() {
    use std::os::unix::fs::PermissionsExt;

    let Ok(dir) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let work = dir.path();
    let locked = work.join("locked-repo/sub");
    assert!(std::fs::create_dir_all(&locked).is_ok());
    assert!(std::fs::write(locked.join("rootfile"), "x").is_ok());
    assert!(std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).is_ok());

    let script = Script::new(vec![out(&[], 0), out(&[], 0), out(&[], 0)]);
    let mut runner = &script;
    let spec = cleanup_spec("714225", work, Some(DOCKER));
    let report = cleanup::run_cleanup_stale(Some((&mut runner, DOCKER)), &spec).await;
    assert!(std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).is_ok());

    assert!(
        script
            .texts()
            .iter()
            .any(|cmd| cmd.starts_with("run --rm --user 0 --label 714225")),
        "{:?}",
        script.texts()
    );
    assert!(
        !report.warnings.is_empty(),
        "still-unremovable dir after fake script fallback should warn"
    );

    let Ok(no_docker_dir) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let work2 = no_docker_dir.path();
    assert!(std::fs::create_dir_all(work2.join("_temp/a")).is_ok());
    assert!(std::fs::create_dir_all(work2.join("stale-ws")).is_ok());
    let no_docker = cleanup_spec("714225", work2, None);
    let report2 = cleanup::run_cleanup_stale::<&Script>(None, &no_docker).await;
    assert!(report2.temp_cleaned);
    assert_eq!(report2.workspaces_removed, 1);
    assert!(!work2.join("stale-ws").exists());
    assert_ne!(report2.warnings, [] as [String; 0]);

    let hostile = Script::new(Vec::new());
    let mut hostile_runner = &hostile;
    for bad in ["", "714 225", "714\"225", "714\nrm"] {
        let spec_bad = cleanup_spec(bad, work2, Some(DOCKER));
        let report_bad =
            cleanup::run_cleanup_stale(Some((&mut hostile_runner, DOCKER)), &spec_bad).await;
        assert!(
            hostile.texts().is_empty(),
            "bad label {bad:?} invoked docker"
        );
        assert!(
            !report_bad.warnings.is_empty(),
            "bad label {bad:?} should warn"
        );
    }
}

#[tokio::test]
async fn cleanup_stale_host_only_cleans_temp_and_workspaces_without_docker_warning() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let work = dir.path();
    assert!(std::fs::create_dir_all(work.join("_temp/nested")).is_ok());
    assert!(std::fs::write(work.join("_temp/nested/file"), "tmp").is_ok());
    assert!(std::fs::create_dir_all(work.join("_actions/org/act")).is_ok());
    assert!(std::fs::write(work.join("_actions/org/act/main.js"), "keep").is_ok());
    assert!(std::fs::create_dir_all(work.join("_tool/node/20")).is_ok());
    assert!(std::fs::write(work.join("_tool/node/20/bin"), "keep").is_ok());
    assert!(std::fs::create_dir_all(work.join("stale-repo/stale-repo")).is_ok());

    let mut spec = cleanup_spec("", work, None);
    spec.host_only = true;
    let report = cleanup_stale(&spec).await;
    assert_eq!(report.containers_removed, 0);
    assert_eq!(report.networks_removed, 0);
    assert!(report.temp_cleaned);
    assert_eq!(report.workspaces_removed, 1);
    assert_eq!(report.warnings, [] as [String; 0]);
    assert!(!work.join("stale-repo").exists());
    assert_eq!(
        crate::prepare::is_dir_empty(&work.join("_temp")).ok(),
        Some(true)
    );
    assert!(work.join("_actions/org/act/main.js").is_file());
    assert!(work.join("_tool/node/20/bin").is_file());
}

#[tokio::test]
async fn cleanup_stale_quiet_docker_errors_cleans_when_up_and_suppresses_warnings_when_down() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("temp dir");
    };
    let work = dir.path();
    assert!(std::fs::create_dir_all(work.join("_temp/a")).is_ok());
    assert!(std::fs::create_dir_all(work.join("stale-repo")).is_ok());

    let mut missing = cleanup_spec("714225", work, None);
    missing.quiet_docker_errors = true;
    let report_missing = cleanup::run_cleanup_stale::<&Script>(None, &missing).await;
    assert_eq!(report_missing.warnings, [] as [String; 0]);
    assert!(report_missing.temp_cleaned);
    assert_eq!(report_missing.workspaces_removed, 1);

    let failing = Script::new(vec![
        err(&["Cannot connect to the Docker daemon"], 1),
        err(&["Cannot connect to the Docker daemon"], 1),
    ]);
    let mut failing_runner = &failing;
    let mut down = cleanup_spec("714225", work, Some(DOCKER));
    down.quiet_docker_errors = true;
    let report_down = cleanup::run_cleanup_stale(Some((&mut failing_runner, DOCKER)), &down).await;
    assert_eq!(report_down.warnings, [] as [String; 0]);

    let working = Script::new(vec![
        out(&["ctr-mac"], 0),
        out(&[], 0),
        out(&["net-mac"], 0),
        out(&[], 0),
    ]);
    let mut working_runner = &working;
    let mut up = cleanup_spec("714225", work, Some(DOCKER));
    up.quiet_docker_errors = true;
    let report_up = cleanup::run_cleanup_stale(Some((&mut working_runner, DOCKER)), &up).await;
    assert_eq!(report_up.containers_removed, 1);
    assert_eq!(report_up.networks_removed, 1);
    assert_eq!(report_up.warnings, [] as [String; 0]);
}
