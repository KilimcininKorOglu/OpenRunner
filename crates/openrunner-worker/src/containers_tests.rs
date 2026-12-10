// Every expected line comes from the runner's source at the commit in
// `.github/upstream-runner.sha`: `ContainerOperationProvider.cs`,
// `DockerCommandManager.cs`, `DockerUtil.cs` and `ProcessInvoker.cs:907`.
// The fixed texts of the happy path also match the "Initialize containers"
// and "Stop containers" logs the official runner wrote in the recorded run.
// The docker output the engine stands in for is synthetic.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::{Ready, ready};
use std::path::PathBuf;

use openrunner_protocol::proxy::Proxies;

use super::*;
use crate::container::{Directories, Names, Spec};

const DOCKER: &str = "/usr/bin/docker";
const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NETWORK: &str = "github_network_cccccccccccccccccccccccccccccccc";
const NAME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa_ubuntu2404_bbbbbb";

/// One scripted command: the parts it streams, then its output.
struct Answer {
    parts: Vec<(Stream, &'static [u8])>,
    output: Output,
}

fn out(stdout: &str, stderr: &str, code: i32) -> Answer {
    Answer {
        parts: Vec::new(),
        output: Output {
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            code,
        },
    }
}

fn streamed(parts: Vec<(Stream, &'static [u8])>, code: i32) -> Answer {
    Answer {
        parts,
        output: Output {
            code,
            ..Output::default()
        },
    }
}

/// An engine that answers each command with the next scripted answer and
/// keeps the commands it was asked for.
#[derive(Default)]
struct Script {
    answers: RefCell<VecDeque<Answer>>,
    calls: RefCell<Vec<String>>,
}

impl Script {
    fn new(answers: Vec<Answer>) -> Self {
        Self {
            answers: RefCell::new(answers.into()),
            calls: RefCell::default(),
        }
    }

    fn next(&self, call: &str, out: &mut dyn FnMut(Stream, &[u8])) -> Ready<Output> {
        self.calls.borrow_mut().push(call.to_owned());
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| panic!("no answer left for {call}"));
        for (stream, bytes) in answer.parts {
            out(stream, bytes);
        }
        ready(answer.output)
    }

    fn plain(&self, call: &str) -> Ready<Output> {
        self.next(call, &mut |_, _| panic!("a plain command streams nothing"))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

// Each answer is ready at once, so the methods return a ready future.
impl Engine for Script {
    fn version(&self, part: VersionPart) -> impl Future<Output = Output> {
        self.plain(&format!("version {part:?}"))
    }
    fn ps(&self, query: &Ps) -> impl Future<Output = Output> {
        self.plain(&format!("ps {query:?}"))
    }
    fn rm(&self, id: &ContainerId) -> impl Future<Output = Output> {
        self.plain(&format!("rm {id}"))
    }
    fn network_prune(&self, label: &Name) -> impl Future<Output = Output> {
        self.plain(&format!("network prune {label}"))
    }
    fn network_create(&self, label: &Name, network: &Name) -> impl Future<Output = Output> {
        self.plain(&format!("network create {label} {network}"))
    }
    fn network_rm(&self, network: &Name) -> impl Future<Output = Output> {
        self.plain(&format!("network rm {network}"))
    }
    fn pull(&self, image: &str, stdout: &mut dyn FnMut(&[u8])) -> impl Future<Output = Output> {
        self.next(&format!("pull {image}"), &mut |stream, bytes| {
            assert_eq!(stream, Stream::Stdout);
            stdout(bytes);
        })
    }
    fn create(
        &self,
        spec: &Create,
        lookup: &dyn Fn(&str) -> Option<String>,
        stderr: &mut dyn FnMut(&[u8]),
    ) -> impl Future<Output = Output> {
        assert_eq!(lookup("HOME"), None);
        self.next(&format!("create {}", spec.name), &mut |stream, bytes| {
            assert_eq!(stream, Stream::Stderr);
            stderr(bytes);
        })
    }
    fn start(&self, id: &ContainerId) -> impl Future<Output = Output> {
        self.plain(&format!("start {id}"))
    }
    fn logs(
        &self,
        id: &ContainerId,
        out: &mut dyn FnMut(Stream, &[u8]),
    ) -> impl Future<Output = Output> {
        self.next(&format!("logs {id}"), out)
    }
    fn inspect_env(&self, id: &ContainerId) -> impl Future<Output = Output> {
        self.plain(&format!("inspect {id}"))
    }
}

/// The step's log as the runner writes it.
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

/// The `docker create` line of [`job`] without proxies, written from
/// `DockerCommandManager.cs:110-188`.
fn create_line() -> String {
    [
        "##[command]/usr/bin/docker create --name ",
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

fn no_backoff() -> u64 {
    panic!("no pull failed")
}

/// The mount step of [`run`]: it joins the engine's calls as `mount`.
const MOUNT: &str = "mount";

async fn run(
    script: &Script,
    cgroup: &[u8],
    backoff: &mut dyn FnMut() -> u64,
) -> (Result<(), ContainerError>, State, Vec<String>) {
    let mut mount = || {
        script.calls.borrow_mut().push(MOUNT.to_owned());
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
        docker: DOCKER,
        cgroup,
        container: &container,
        selinux: false,
        lookup: &|_| None,
        backoff,
        mount,
    };
    let mut state = State::default();
    let mut lines = Lines::default();
    let result = run_start(script, &mut start, &mut state, &mut lines).await;
    (result, state, lines.0)
}

const CGROUP: &[u8] = b"0::/init.scope\n";

fn version_ok() -> Vec<Answer> {
    vec![out("'1.47'\n", "", 0), out("'1.47'\n", "", 0)]
}

fn version_lines() -> Vec<String> {
    [
        "##[group]Checking docker version",
        "##[command]/usr/bin/docker version --format '{{.Server.APIVersion}}'",
        "'1.47'",
        "Docker daemon API version: '1.47'",
        "##[command]/usr/bin/docker version --format '{{.Client.APIVersion}}'",
        "'1.47'",
        "Docker client API version: '1.47'",
        "##[endgroup]",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The answers up to a created network, with nothing left to clean.
fn to_network() -> Vec<Answer> {
    let mut answers = version_ok();
    answers.extend([out("", "", 0), out("", "", 0), out("4f2a\n", "", 0)]);
    answers
}

fn network_lines() -> Vec<String> {
    let mut lines = version_lines();
    lines.extend(
        [
            "##[group]Clean up resources from previous jobs",
            "##[command]/usr/bin/docker ps --all --quiet --no-trunc --filter \"label=714225\"",
            "##[command]/usr/bin/docker network prune --force --filter \"label=714225\"",
            "##[endgroup]",
            "##[group]Create local container network",
            &format!("##[command]/usr/bin/docker network create --label 714225 {NETWORK}"),
            "4f2a",
            "##[endgroup]",
            "##[group]Starting job container",
        ]
        .map(str::to_owned),
    );
    lines
}

fn pulled() -> Answer {
    streamed(
        vec![
            (Stream::Stdout, b"24.04: Pulling from library/ubuntu\nDigest: sha256:"),
            (Stream::Stdout, b"0f\nStatus: Image is up to date for ubuntu:24.04\ndocker.io/library/ubuntu:24.04\n"),
        ],
        0,
    )
}

fn pull_lines() -> Vec<String> {
    [
        "##[command]/usr/bin/docker pull ubuntu:24.04",
        "24.04: Pulling from library/ubuntu",
        "Digest: sha256:0f",
        "Status: Image is up to date for ubuntu:24.04",
        "docker.io/library/ubuntu:24.04",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn running_ps() -> String {
    format!(
        "##[command]/usr/bin/docker ps --all --filter id={ID} --filter status=running --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\""
    )
}

fn inspect_line() -> String {
    format!(
        "##[command]/usr/bin/docker inspect --format \"{{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}}\" {ID}"
    )
}

/// The answers from the pull to a running container's environment.
fn to_inspect() -> Vec<Answer> {
    let mut answers = to_network();
    answers.extend([
        pulled(),
        out(&format!("{ID}\n"), "", 0),
        out(&format!("{ID}\n"), "", 0),
        out(&format!("{ID} Up Less than a second\n"), "", 0),
    ]);
    answers
}

fn to_inspect_lines() -> Vec<String> {
    let mut lines = network_lines();
    lines.extend(pull_lines());
    lines.extend([
        create_line(),
        ID.to_owned(),
        format!("##[command]/usr/bin/docker start {ID}"),
        ID.to_owned(),
        running_ps(),
        format!("{ID} Up Less than a second"),
        inspect_line(),
    ]);
    lines
}

#[tokio::test]
async fn a_job_container_starts_with_the_runners_commands_and_lines() {
    let mut answers = to_inspect();
    answers.push(out("HOME=/github/home\nPATH=/usr/bin:/bin\n\n", "", 0));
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
    assert_eq!(state.network, Some(Name::new(NETWORK).unwrap()));
    assert_eq!(state.id, Some(ContainerId::new(ID).unwrap()));
    assert_eq!(state.path.as_deref(), Some("/usr/bin:/bin"));
    assert_eq!(
        script.calls(),
        [
            "version Server".to_owned(),
            "version Client".to_owned(),
            "ps Label(\"714225\")".to_owned(),
            "network prune 714225".to_owned(),
            format!("network create 714225 {NETWORK}"),
            "pull ubuntu:24.04".to_owned(),
            MOUNT.to_owned(),
            format!("create {NAME}"),
            format!("start {ID}"),
            format!("ps Running(ContainerId(\"{ID}\"))"),
            format!("inspect {ID}"),
        ]
    );
}

/// `MountWellKnownDirectories` throws between the pull and the create: the
/// step fails with that text, and the network stays for "Stop containers".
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
    assert_eq!(state.network, Some(Name::new(NETWORK).unwrap()));
    assert!(state.id.is_none());
    let mut expected = network_lines();
    expected.extend(pull_lines());
    assert_eq!(lines, expected);
    assert_eq!(
        script.calls().last().map(String::as_str),
        Some("pull ubuntu:24.04")
    );
}

/// A pull that fails three times ends the step before the directories.
#[tokio::test(start_paused = true)]
async fn a_failed_pull_makes_no_directories() {
    let mut answers = to_network();
    for _ in 0..3 {
        answers.push(out("", "Error response from daemon: x\n", 1));
    }
    let script = Script::new(answers);
    let (result, _, _) = run(&script, CGROUP, &mut || 1000).await;
    assert_eq!(result, Err(ContainerError::Pull(1)));
    assert!(!script.calls().iter().any(|call| call == MOUNT));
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
    let script = Script::new(vec![out("'1.34'\n", "", 0), out("'1.34'\n", "", 0)]);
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
    let unreachable = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n";
    let script = Script::new(vec![out("\n", unreachable, 1)]);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Exit code 1 returned from process: file name '/usr/bin/docker', arguments 'version --format '{{.Server.APIVersion}}''."
    );
    assert_eq!(
        lines,
        [
            "##[group]Checking docker version",
            "##[command]/usr/bin/docker version --format '{{.Server.APIVersion}}'",
            unreachable.trim_end(),
        ]
    );
}

#[tokio::test]
async fn a_version_command_without_a_line_has_no_server_version() {
    let script = Script::new(vec![out("\n\n", "", 0)]);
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
        out(&format!("{ID}\n\n{other}\n"), "", 0),
        out(&format!("{ID}\n"), "", 0),
        out("", "Error response from daemon: busy\n", 1),
        out("", "\nboom\n", 1),
        out("", "", 1),
    ]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result.unwrap_err(), ContainerError::NetworkCreate(1));
    let expected: Vec<String> = [
        "##[group]Clean up resources from previous jobs",
        "##[command]/usr/bin/docker ps --all --quiet --no-trunc --filter \"label=714225\"",
        ID,
        other,
        &format!("##[command]/usr/bin/docker rm --force {ID}"),
        ID,
        &format!("##[command]/usr/bin/docker rm --force {other}"),
        "Error response from daemon: busy",
        &format!(
            "##[warning]Delete stale containers failed, docker rm fail with exit code 1 for container {other}"
        ),
        "##[command]/usr/bin/docker network prune --force --filter \"label=714225\"",
        "",
        "boom",
        "##[warning]Delete stale container networks failed, docker network prune fail with exit code 1",
        "##[endgroup]",
        "##[group]Create local container network",
        &format!("##[command]/usr/bin/docker network create --label 714225 {NETWORK}"),
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(lines[8..], expected);
}

#[tokio::test]
async fn a_failed_network_create_leaves_no_network_to_remove() {
    let mut answers = version_ok();
    answers.extend([
        out("", "", 0),
        out("", "", 0),
        out("", "Error response from daemon: x\n", 1),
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

#[tokio::test]
async fn a_stale_id_the_engine_names_outside_plain_characters_is_refused() {
    let mut answers = version_ok();
    answers.push(out("../x\n", "", 0));
    let script = Script::new(answers);
    let (result, _, _) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(result, Err(ContainerError::BadName(_))));
    assert_eq!(script.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_pull_is_tried_three_times_with_a_wait_between() {
    let mut answers = to_network();
    for _ in 0..3 {
        answers.push(streamed(vec![(Stream::Stdout, b"x")], 1));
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
    let pull = "##[command]/usr/bin/docker pull ubuntu:24.04";
    assert_eq!(
        lines[network_lines().len()..],
        [
            pull,
            "x",
            "##[warning]Docker pull failed with exit code 1, back off 1.5 seconds before retry.",
            pull,
            "x",
            "##[warning]Docker pull failed with exit code 1, back off 9.999 seconds before retry.",
            pull,
            "x",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_pull_that_succeeds_on_the_second_try_goes_on_to_create() {
    let mut answers = to_network();
    answers.push(streamed(Vec::new(), 1));
    answers.push(pulled());
    answers.push(out("", "Error response from daemon: Conflict.\n", 125));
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

// `DockerPull` returns its exit code, so the runner writes every line of
// its output, the empty ones too; a final `\r` ends an empty line at the
// end of the stream (`StreamReader.ReadLine`).
#[tokio::test]
async fn the_pull_writes_its_empty_lines() {
    let mut answers = to_network();
    answers.push(streamed(
        vec![(Stream::Stdout, b"a\n\n"), (Stream::Stdout, b"\nb\n\r")],
        0,
    ));
    answers.push(out("", "x\n", 125));
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(
        result,
        Err(ContainerError::Exit { code: 125, .. })
    ));
    assert_eq!(
        lines[network_lines().len()..],
        [
            "##[command]/usr/bin/docker pull ubuntu:24.04",
            "a",
            "",
            "",
            "b",
            "",
            create_line().as_str(),
            "x",
        ]
    );
}

#[tokio::test]
async fn a_failed_create_throws_with_the_create_arguments() {
    let mut answers = to_network();
    answers.push(pulled());
    answers.push(Answer {
        parts: vec![(
            Stream::Stderr,
            b"Unable to find image 'ubuntu:24.04' locally\n\nfailed\n",
        )],
        output: Output {
            code: 125,
            ..Output::default()
        },
    });
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    let arguments = create_line().replace("##[command]/usr/bin/docker ", "");
    assert_eq!(
        result.unwrap_err().to_string(),
        format!(
            "Exit code 125 returned from process: file name '/usr/bin/docker', arguments '{arguments}'."
        )
    );
    assert!(state.id.is_none());
    assert_eq!(
        lines[lines.len() - 3..],
        [
            create_line().as_str(),
            "Unable to find image 'ubuntu:24.04' locally",
            "failed"
        ]
    );
}

#[tokio::test]
async fn a_create_that_names_no_container_has_no_id() {
    let mut answers = to_network();
    answers.push(pulled());
    answers.push(out("\n", "", 0));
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
    answers.push(out(&format!("{ID}\n"), "", 0));
    answers.push(out("", "Error response from daemon: no\n", 1));
    let script = Script::new(answers);
    let (result, state, _) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "Docker start fail with exit code 1"
    );
    assert_eq!(state.id, Some(ContainerId::new(ID).unwrap()));
    assert!(state.path.is_none());
}

/// The answers to the container's start.
fn to_start() -> Vec<Answer> {
    let mut answers = to_network();
    answers.extend([
        pulled(),
        out(&format!("{ID}\n"), "", 0),
        out(&format!("{ID}\n"), "", 0),
    ]);
    answers
}

#[tokio::test]
async fn a_container_that_does_not_run_gets_its_logs_and_two_warnings() {
    let mut answers = to_start();
    answers.extend([
        out("", "", 0),
        out(&format!("{ID} Exited (1) 1 second ago\n"), "", 0),
        streamed(
            vec![
                (Stream::Stdout, b"out "),
                (Stream::Stderr, b"err\n"),
                (Stream::Stdout, b"line\n\n"),
            ],
            1,
        ),
        out("PATH=/bin\n", "", 0),
    ]);
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    assert_eq!(state.path.as_deref(), Some("/bin"));
    let start = network_lines().len() + pull_lines().len() + 4;
    assert_eq!(
        lines[start..start + 9],
        [
            running_ps(),
            format!(
                "##[command]/usr/bin/docker ps --all --filter id={ID} --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\""
            ),
            format!("{ID} Exited (1) 1 second ago"),
            format!("##[command]/usr/bin/docker logs --details {ID}"),
            "err".to_owned(),
            "out line".to_owned(),
            String::new(),
            "##[warning]Docker logs fail with exit code 1".to_owned(),
            format!("##[warning]Docker container {ID} is not in running state."),
        ]
    );
}

#[tokio::test]
async fn a_failed_running_check_is_swallowed() {
    let mut answers = to_start();
    answers.extend([out("", "boom\n", 1), out("PATH=/bin\n", "", 0)]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    let start = network_lines().len() + pull_lines().len() + 4;
    assert_eq!(
        lines[start..start + 3],
        [running_ps(), "boom".to_owned(), inspect_line()]
    );
}

#[tokio::test]
async fn a_failed_second_listing_skips_the_logs_and_the_warnings() {
    let mut answers = to_start();
    answers.extend([
        out("x Up\n", "", 0),
        out("", "", 1),
        out("PATH=/bin\n", "", 0),
    ]);
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert_eq!(result, Ok(()));
    assert!(!lines.iter().any(|line| line.starts_with("##[warning]")));
    assert!(!script.calls().iter().any(|call| call.starts_with("logs")));
}

#[tokio::test]
async fn a_failed_inspect_throws_and_leaves_the_group_open() {
    let mut answers = to_inspect();
    answers.push(out("\n", "error: no such object\n", 1));
    let script = Script::new(answers);
    let (result, state, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(result, Err(ContainerError::Exit { code: 1, .. })));
    assert!(state.path.is_none());
    assert_eq!(
        lines.last().map(String::as_str),
        Some("error: no such object")
    );
}

async fn stop_lines(script: &Script, state: &State) -> (Result<(), ContainerError>, Vec<String>) {
    let mut lines = Lines::default();
    let result = run_stop(script, DOCKER, &job(&Proxies::default()), state, &mut lines).await;
    (result, lines.0)
}

fn started() -> State {
    State {
        network: Some(Name::new(NETWORK).unwrap()),
        id: Some(ContainerId::new(ID).unwrap()),
        path: Some("/bin".to_owned()),
    }
}

#[tokio::test]
async fn the_stop_removes_the_container_then_the_network() {
    let script = Script::new(vec![
        out(&format!("{ID}\n"), "", 0),
        out(&format!("{NETWORK}\n"), "", 0),
    ]);
    let (result, lines) = stop_lines(&script, &started()).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        lines,
        [
            format!("Stop and remove container: {NAME}"),
            format!("##[command]/usr/bin/docker rm --force {ID}"),
            ID.to_owned(),
            format!("Remove container network: {NETWORK}"),
            format!("##[command]/usr/bin/docker network rm {NETWORK}"),
            NETWORK.to_owned(),
        ]
    );
}

#[tokio::test]
async fn failed_removals_are_warnings() {
    let script = Script::new(vec![out("", "a\n", 1), out("", "b\n", 1)]);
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
    let script = Script::new(vec![out("", "", 0)]);
    let (result, lines) = stop_lines(&script, &state).await;
    assert_eq!(result, Ok(()));
    assert_eq!(lines[0], format!("Remove container network: {NETWORK}"));
    assert_eq!(script.calls(), [format!("network rm {NETWORK}")]);
}

// The runner writes the lines of both streams as they come; OpenRunner gets
// the output of these commands at their end and writes stdout first
// (deviation, not runner behaviour, `containers.rs` module text).
#[tokio::test]
async fn a_command_that_returns_its_code_writes_stdout_before_stderr() {
    let state = State {
        id: None,
        path: None,
        ..started()
    };
    let script = Script::new(vec![out("x\n", "y\n", 0)]);
    let (result, lines) = stop_lines(&script, &state).await;
    assert_eq!(result, Ok(()));
    assert_eq!(lines[2..], ["x", "y"]);
}

#[tokio::test]
async fn a_command_that_returns_lines_writes_stdout_before_stderr() {
    let mut answers = to_inspect();
    answers.push(out("PATH=/bin\n", "warning: y\n", 1));
    let script = Script::new(answers);
    let (result, _, lines) = run(&script, CGROUP, &mut no_backoff).await;
    assert!(matches!(result, Err(ContainerError::Exit { code: 1, .. })));
    assert_eq!(lines[lines.len() - 2..], ["PATH=/bin", "warning: y"]);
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
fn escape_follows_the_runners_two_regexes() {
    // `(\\*)"` -> `$1$1\"`, then `(\\+)$` -> `$1$1`, where .NET's `$` also
    // matches before a final line feed (DockerUtil.cs:110-113).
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
