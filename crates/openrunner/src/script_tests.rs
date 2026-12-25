// The tests of steps in a container are left out on Windows, so their helpers
// have no user there.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::fs::{self, Permissions};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::{Duration, Instant};

use openrunner_protocol::job_message::{self, ContextData, JobBody};
use openrunner_protocol::proxy::Proxies;
use openrunner_worker::container::{Directories, JobContainer, Names, Spec};
use openrunner_worker::node::NodeLocks;
use openrunner_worker::process::{Cancel, Waits};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::contexts::{JobContexts, RunnerFacts};
use crate::listener::tests::fixture_body;
use crate::test_files::{PermissionsExt, install_node, shell_path, symlink};

// Expected values come from the script step of the recorded job message,
// the setup and run order of a script step in the job container, its
// `docker exec` argument text, the file command files and the variables a
// step gets.

/// A recorded job message with one `run:` step.
const ACQUIRE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-basic.json");

/// The script of the recorded step.
const SCRIPT: &str = "echo \"hello from the basic job\"";

/// The access token of the system connection in these tests.
const TOKEN: &str = "id-token-access-value";

/// The job container id in these tests.
const ID: &str = "cid";

#[cfg(windows)]
#[test]
fn the_case_of_a_variable_does_not_count_when_a_program_is_looked_up() {
    let dir = TempDir::new().unwrap();
    let tool = dir.path().join("tool.TST");
    fs::write(&tool, "").unwrap();
    let mut env = vec![
        ("PATH".to_owned(), "C:\\missing".to_owned()),
        ("pathext".to_owned(), ".TST".to_owned()),
    ];
    let added = dir.path().to_str().unwrap().to_owned();
    let body = body(|_| {});
    let mut job = job(&body);
    job.prepend_path = vec![added.clone()];
    prepend_to_path(&mut env, &job, &mut Lines::default());
    assert_eq!(env.len(), 2, "{env:?}");
    assert_eq!(env[0].1, format!("{added};C:\\missing"));
    let directories = Directories::new(dir.path().into(), dir.path().into(), &|_| None);
    let host = Host {
        docker: "",
        directories: &directories,
        container: None,
        id: None,
        runtime_path: None,
        cwd: &added,
        env: &env,
        waits: WAITS,
    };
    let shell = host_shell(&host, &[], Some("tool {0}")).unwrap();
    assert_eq!(Path::new(&shell.program), tool);
}

#[cfg(windows)]
#[test]
fn the_default_shell_is_pwsh_and_powershell_without_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_str().unwrap().to_owned();
    let directories = Directories::new(dir.path().into(), dir.path().into(), &|_| None);
    let env = [("Path".to_owned(), root.clone())];
    let host = Host {
        docker: "",
        directories: &directories,
        container: None,
        id: None,
        runtime_path: None,
        cwd: &root,
        env: &env,
        waits: WAITS,
    };
    let missing = host_shell(&host, &[], None).unwrap_err();
    let message = "powershell: command not found".to_owned();
    assert_eq!(missing, Outcome::Error(message));
    for command in ["powershell", "pwsh"] {
        let program = dir.path().join(format!("{command}.exe"));
        fs::write(&program, "").unwrap();
        let shell = host_shell(&host, &[], None).unwrap();
        assert_eq!(shell.command, command);
        assert!(
            shell
                .program
                .eq_ignore_ascii_case(program.to_str().unwrap()),
            "{}",
            shell.program
        );
        assert_eq!(shell.format, "-command \". '{0}'\"");
    }
}

/// Runs `script` with the shell option `shell` on the machine itself. Gives
/// the result, the log and the script file.
#[cfg(windows)]
async fn run_on_windows(shell: &str, script: &str) -> (Ran, Vec<String>, String) {
    let fixture = fixture();
    let body = with_inputs(&[("script", script), ("shell", shell)]);
    let mut contexts = fixture.contexts(&body);
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    let policy = "PSExecutionPolicyPreference".to_owned();
    set(&mut env, policy, "Bypass".to_owned());
    let host = Host {
        docker: "",
        container: None,
        id: None,
        runtime_path: None,
        env: &env,
        ..fixture.host()
    };
    let mut job = job(&body);
    let (ran, sink) = run_step_with_host(&host, &mut job, &body.steps[0], &mut contexts).await;
    let file = fs::read_dir(fixture.directories.temp())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_file())
        .unwrap();
    (ran, sink.lines, fs::read_to_string(file).unwrap())
}

#[cfg(windows)]
#[tokio::test]
async fn a_powershell_step_stops_at_an_error_and_fails_with_its_last_program() {
    let script = "cmd /C exit 7\necho ran";
    let (ran, lines, file) = run_on_windows("powershell", script).await;
    assert_eq!(ran.outcome, Outcome::Failed(1), "{lines:?}");
    assert_eq!(ran.shell.as_deref(), Some("powershell"));
    assert!(lines.contains(&"ran".to_owned()), "{lines:?}");
    assert!(file.starts_with("$ErrorActionPreference = 'stop'\r\ncmd /C exit 7\r\necho ran\r\n"));
    let (ran, lines, _) = run_on_windows("powershell", "Get-Item Z:\\none\necho after").await;
    assert_eq!(ran.outcome, Outcome::Failed(1), "{lines:?}");
    assert!(!lines.contains(&"after".to_owned()), "{lines:?}");
}

/// The file commands of the default shell: `>>` writes UTF-16 and
/// `Out-File -Encoding utf8` a byte order mark.
#[cfg(windows)]
#[tokio::test]
async fn a_powershell_step_sets_variables_in_every_encoding_it_writes() {
    let fixture = fixture();
    let script = "\"A=$([char]0xE7)\" >> $env:GITHUB_ENV\n\
        \"added\" | Out-File -FilePath $env:GITHUB_PATH -Encoding utf8 -Append\n\
        \"B<<EOF`none`r`ntwo`r`nEOF\" | Out-File -FilePath $env:GITHUB_STATE -Encoding utf8 -Append";
    let body = with_inputs(&[("script", script), ("shell", "powershell")]);
    let mut contexts = fixture.contexts(&body);
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    let policy = "PSExecutionPolicyPreference".to_owned();
    set(&mut env, policy, "Bypass".to_owned());
    let host = Host {
        docker: "",
        container: None,
        id: None,
        runtime_path: None,
        env: &env,
        ..fixture.host()
    };
    let mut job = job(&body);
    let (ran, sink) = run_step_with_host(&host, &mut job, &body.steps[0], &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded, "{:?}", sink.lines);
    assert_eq!(job.env, [("A".to_owned(), "\u{e7}".to_owned())]);
    assert_eq!(job.prepend_path, ["added"]);
    let states: Vec<_> = job.step_states.values().flatten().collect();
    assert_eq!(states, [&("B".to_owned(), "one\r\ntwo".to_owned())]);
}

#[test]
fn the_files_of_a_step_are_read_in_the_encoding_of_their_byte_order_mark() {
    let fixture = fixture();
    let body = with_inputs(&[]);
    let mut contexts = fixture.contexts(&body);
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend("A=\u{e7}\n".encode_utf16().flat_map(u16::to_le_bytes));
    let files: [(&str, &[u8]); 4] = [
        ("env", &utf16),
        ("path", b"\xEF\xBB\xBF/opt/a\n"),
        ("state", b"\xEF\xBB\xBFB=2\n"),
        ("output", b"C=\xE7\n"),
    ];
    for (name, contents) in files {
        let path = Path::new(&fixture.workspace).join(name);
        fs::write(&path, contents).unwrap();
        let path = ContextData::String(path.to_str().unwrap().to_owned());
        contexts.set_github(name, Some(path));
    }
    let mut job = job(&body);
    let mut log = DebugLines::default();
    let mut failed = false;
    FileRunner {
        job: &mut job,
        contexts: &mut contexts,
        log: &mut log,
    }
    .process_files("record", "state", "step", &mut failed);
    assert!(!failed, "{:?}", log.lines);
    assert_eq!(job.prepend_path, ["/opt/a"]);
    assert_eq!(
        log.lines,
        [
            "##[debug]A='\u{e7}'",
            "##[debug]Save intra-action state B = 2",
            "##[debug]Set output C = \u{FFFD}",
        ]
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_cmd_step_runs_every_line_of_its_script() {
    let (ran, lines, file) = run_on_windows("cmd", "echo one\necho two\nexit /b 5").await;
    assert_eq!(ran.outcome, Outcome::Failed(5), "{lines:?}");
    assert_eq!(file, "@echo off\r\necho one\r\necho two\r\nexit /b 5");
    let output: Vec<&String> = lines
        .iter()
        .filter(|line| *line == "one" || *line == "two")
        .collect();
    assert_eq!(output, ["one", "two"]);
}

/// The fake docker: it counts its calls and writes each call's arguments
/// and environment, NUL separated, and its working directory. A call whose
/// second argument is `-i` runs a script; any other call looks up bash.
/// Each kind answers with its `out` and `err` files and exits with its
/// `code` file; a `hold` file makes it wait first.
const FAKE: &str = r#"#!/bin/sh
dir='DIR'
read n < "$dir/count"
n=$((n + 1))
printf '%s\n' "$n" > "$dir/count"
for a in "$@"; do printf '%s\0' "$a"; done > "$dir/argv.$n"
env -0 > "$dir/env.$n"
pwd -P > "$dir/cwd.$n"
if [ "$2" = "-i" ]; then kind=run; else kind=lookup; fi
if [ -f "$dir/$kind.hold" ]; then sleep 5; fi
if [ -f "$dir/$kind.out" ]; then cat "$dir/$kind.out"; fi
if [ -f "$dir/$kind.err" ]; then cat "$dir/$kind.err" >&2; fi
code=0
if [ -f "$dir/$kind.code" ]; then read code < "$dir/$kind.code"; fi
exit "$code"
"#;

const WAITS: Waits = Waits {
    interrupt: Duration::from_millis(100),
    terminate: Duration::from_millis(100),
    streams: Duration::from_secs(1),
};

/// The lines a step wrote.
#[derive(Default)]
#[expect(
    clippy::struct_field_names,
    reason = "test sink keeps short `lines` field for assertions"
)]
pub(crate) struct Lines {
    pub(crate) lines: Vec<String>,
    summaries: Vec<(String, PathBuf)>,
    issues: Vec<openrunner_worker::timeline::Issue>,
    masks: Vec<String>,
}

fn apply_masks(masks: &[String], text: &str) -> String {
    let mut out = text.replace("top-secret", "***");
    for secret in masks {
        if !secret.is_empty() {
            out = out.replace(secret, "***");
        }
    }
    out
}

fn record_mask(masks: &mut Vec<String>, value: &str) -> bool {
    if value.trim().is_empty() {
        return false;
    }
    masks.push(value.to_owned());
    for part in value
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if part != value {
            masks.push(part.to_owned());
        }
    }
    true
}

fn push_issue(
    lines: &mut Vec<String>,
    issues: &mut Vec<openrunner_worker::timeline::Issue>,
    masks: &[String],
    issue: openrunner_worker::timeline::Issue,
) {
    let tag = match issue.level {
        openrunner_protocol::run_service::AnnotationLevel::Failure => "##[error]",
        openrunner_protocol::run_service::AnnotationLevel::Warning => "##[warning]",
        openrunner_protocol::run_service::AnnotationLevel::Notice => "##[notice]",
    };
    let text = issue.log_override.as_deref().unwrap_or(&issue.message);
    let msg = apply_masks(masks, text);
    if !msg.trim().is_empty() {
        lines.push(format!("{tag}{msg}"));
    }
    issues.push(issue);
}

impl Sink for Lines {
    fn command(&mut self, text: &str) {
        self.lines.push(format!("##[command]{}", self.mask(text)));
    }

    fn output(&mut self, line: &str) {
        let masked = self.mask(line);
        self.lines.push(masked);
    }

    fn error(&mut self, text: &str) {
        self.lines.push(format!("##[error]{}", self.mask(text)));
    }

    fn warning(&mut self, text: &str) {
        self.lines.push(format!("##[warning]{}", self.mask(text)));
    }

    fn debug(&mut self, _: &str) {}

    fn writes_debug(&self) -> bool {
        false
    }

    fn issue(&mut self, issue: openrunner_worker::timeline::Issue) {
        push_issue(&mut self.lines, &mut self.issues, &self.masks, issue);
    }

    fn mask(&self, text: &str) -> String {
        apply_masks(&self.masks, text)
    }

    fn add_mask(&mut self, value: &str) -> Result<bool, openrunner_worker::mask::Error> {
        Ok(record_mask(&mut self.masks, value))
    }

    fn queue_summary(&mut self, step_id: &str, path: PathBuf) {
        self.summaries.push((step_id.to_owned(), path));
    }
}

#[derive(Default)]
struct DebugLines {
    lines: Vec<String>,
    summaries: Vec<(String, PathBuf)>,
    issues: Vec<openrunner_worker::timeline::Issue>,
    masks: Vec<String>,
}

impl Sink for DebugLines {
    fn command(&mut self, text: &str) {
        self.lines.push(format!("##[command]{}", self.mask(text)));
    }

    fn output(&mut self, line: &str) {
        let masked = self.mask(line);
        self.lines.push(masked);
    }

    fn error(&mut self, text: &str) {
        self.lines.push(format!("##[error]{}", self.mask(text)));
    }

    fn warning(&mut self, text: &str) {
        self.lines.push(format!("##[warning]{}", self.mask(text)));
    }

    fn debug(&mut self, text: &str) {
        for line in text.replace("\r\n", "\n").split('\n') {
            self.lines.push(format!("##[debug]{}", self.mask(line)));
        }
    }

    fn writes_debug(&self) -> bool {
        true
    }

    fn issue(&mut self, issue: openrunner_worker::timeline::Issue) {
        push_issue(&mut self.lines, &mut self.issues, &self.masks, issue);
    }

    fn mask(&self, text: &str) -> String {
        apply_masks(&self.masks, text)
    }

    fn add_mask(&mut self, value: &str) -> Result<bool, openrunner_worker::mask::Error> {
        Ok(record_mask(&mut self.masks, value))
    }

    fn queue_summary(&mut self, step_id: &str, path: PathBuf) {
        self.summaries.push((step_id.to_owned(), path));
    }
}

/// A work directory, a fake docker and the job container on them.
struct Fixture {
    _dir: TempDir,
    fake: PathBuf,
    docker: String,
    directories: Directories,
    container: JobContainer,
    workspace: String,
    env: Vec<(String, String)>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::set_up::real_path(dir.path()).unwrap();
    let work = root.join("work");
    let workspace = work.join("repo/repo");
    fs::create_dir_all(&workspace).unwrap();
    let fake = root.join("fake");
    fs::create_dir_all(&fake).unwrap();
    fs::write(fake.join("count"), "0\n").unwrap();
    let docker = fake.join("docker");
    fs::write(&docker, FAKE.replace("DIR", fake.to_str().unwrap())).unwrap();
    fs::set_permissions(&docker, Permissions::from_mode(0o755)).unwrap();
    let directories = Directories::new(work, root.join("externals"), &|_| None);
    let container = JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "a1b2c3",
        names: &Names::new("ubuntu:24.04").unwrap(),
        directories: &directories,
        workspace: &workspace,
        proxies: &Proxies::default(),
    });
    Fixture {
        _dir: dir,
        docker: docker.to_string_lossy().into_owned(),
        fake,
        directories,
        container,
        workspace: workspace.to_string_lossy().into_owned(),
        env: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
    }
}

impl Fixture {
    /// Makes calls of `kind` (`run` or `lookup`) answer `out` and exit with
    /// `code`.
    fn answer(&self, kind: &str, out: &str, code: i32) {
        fs::write(self.fake.join(format!("{kind}.out")), out).unwrap();
        fs::write(self.fake.join(format!("{kind}.code")), format!("{code}\n")).unwrap();
    }

    fn mark(&self, name: &str, text: &str) {
        fs::write(self.fake.join(name), text).unwrap();
    }

    fn calls(&self) -> usize {
        let count = fs::read_to_string(self.fake.join("count")).unwrap();
        count.trim().parse().unwrap()
    }

    fn argv(&self, call: usize) -> Vec<String> {
        split_nul(&self.fake.join(format!("argv.{call}")))
    }

    fn env(&self, call: usize) -> Vec<(String, String)> {
        split_nul(&self.fake.join(format!("env.{call}")))
            .into_iter()
            .map(|entry| {
                let (name, value) = entry.split_once('=').unwrap_or((&entry, ""));
                (name.to_owned(), value.to_owned())
            })
            .collect()
    }

    fn cwd(&self, call: usize) -> String {
        let text = fs::read_to_string(self.fake.join(format!("cwd.{call}"))).unwrap();
        text.trim_end().to_owned()
    }

    fn work(&self) -> String {
        self.directories.work.to_string_lossy().into_owned()
    }

    fn host(&self) -> Host<'_> {
        Host {
            docker: &self.docker,
            directories: &self.directories,
            container: Some(&self.container),
            id: Some(ID),
            runtime_path: None,
            cwd: "/",
            env: &self.env,
            waits: WAITS,
        }
    }

    /// The job contexts of `body` on this host.
    fn contexts(&self, body: &JobBody) -> JobContexts {
        let temp = self.directories.temp().to_string_lossy().into_owned();
        let tools = self.directories.tools.to_string_lossy().into_owned();
        let facts = RunnerFacts {
            name: "runner-1",
            os: "Linux",
            arch: "ARM64",
            tool_cache: &tools,
            temp: &temp,
            workspace: &self.work(),
        };
        let mut contexts = JobContexts::from_message(body).unwrap();
        contexts.add_host(body, &facts, &self.workspace);
        contexts
    }
}

fn split_nul(path: &std::path::Path) -> Vec<String> {
    let bytes = fs::read(path).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let mut parts: Vec<String> = text.split('\0').map(str::to_owned).collect();
    parts.pop();
    parts
}

/// The recorded job message with the name and access token of its system
/// connection, changed by `change`.
fn body(change: impl FnOnce(&mut Value)) -> JobBody {
    let mut body = fixture_body(ACQUIRE);
    let endpoint = &mut body["resources"]["endpoints"][0];
    endpoint["name"] = json!("SystemVssConnection");
    endpoint["authorization"]["parameters"]["AccessToken"] = json!(TOKEN);
    change(&mut body);
    job_message::parse(&body.to_string()).unwrap()
}

/// The recorded job message whose step has the text inputs `pairs`.
fn with_inputs(pairs: &[(&str, &str)]) -> JobBody {
    let map: Vec<Value> = pairs
        .iter()
        .map(|(key, value)| json!({ "Key": { "type": 0, "lit": key }, "Value": { "type": 0, "lit": value } }))
        .collect();
    body(|body| body["steps"][0]["inputs"] = json!({ "type": 2, "map": map }))
}

fn job(body: &JobBody) -> Job<'_> {
    Job {
        body,
        defaults: None,
        default_shell: None,
        env: Vec::new(),
        prepend_path: Vec::new(),
        step_states: HashMap::new(),
        command_state: openrunner_worker::workflow_commands::CommandState::default(),
        matchers: openrunner_worker::matcher::MatcherSet::default(),
        telemetry: Vec::new(),
    }
}

async fn run_with_log(
    fixture: &Fixture,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
    log: &mut dyn Sink,
) -> Ran {
    let never = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(never);
    let step = &job.body.steps[0];
    run(&fixture.host(), job, step, contexts, &mut cancel, log).await
}

/// Runs the step of `body` once with a cancel that never fires.
async fn run_once(
    fixture: &Fixture,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
) -> (Ran, Vec<String>) {
    let mut lines = Lines::default();
    let ran = run_with_log(fixture, job, contexts, &mut lines).await;
    (ran, lines.lines)
}

fn cyan(line: &str) -> String {
    format!("\u{1b}[36;1m{line}\u{1b}[0m")
}

/// The name of the script file in `_temp` that `path` names in the
/// container.
fn script_name(path: &str) -> &str {
    path.strip_prefix("/__w/_temp/").unwrap()
}

/// The variable names among the options of `docker exec`, before the
/// container id.
fn names_of(argv: &[String]) -> Vec<String> {
    let options = argv.iter().position(|arg| arg == ID).unwrap();
    argv[..options]
        .windows(2)
        .filter(|pair| pair[0] == "-e")
        .map(|pair| pair[1].clone())
        .collect()
}

fn value<'e>(env: &'e [(String, String)], name: &str) -> Option<&'e str> {
    env.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// The `github` context entry `name`: `Err` when the key is absent, else its
/// value, which may be null.
fn github(contexts: &JobContexts, name: &str) -> Result<Option<ContextData>, ()> {
    match contexts.get("github") {
        Some(ContextData::Dictionary(pairs)) => pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .ok_or(()),
        other => panic!("github is not a dictionary: {other:?}"),
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_run_step_writes_its_details_then_runs_its_script_file_in_the_container() {
    let fixture = fixture();
    fixture.answer("lookup", "\n/opt/tools/bash\n", 0);
    fixture.answer("run", "hello\n", 0);
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job = job(&body);
    let (ran, lines) = run_once(&fixture, &mut job, &mut contexts).await;
    assert_eq!(
        ran,
        Ran {
            outcome: Outcome::Succeeded,
            shell: Some("sh".to_owned()),
            entered_handler: true,
            command_failed: false,
        }
    );
    let details = [
        format!("##[group]Run {SCRIPT}"),
        cyan(SCRIPT),
        "shell: /opt/tools/bash -e {0}".to_owned(),
        "##[endgroup]".to_owned(),
        "hello".to_owned(),
    ];
    assert_eq!(lines, details);
    assert_eq!(fixture.calls(), 2);
    assert_eq!(fixture.argv(1), ["exec", ID, "sh", "-c", "command -v bash"]);
    let argv = fixture.argv(2);
    assert_eq!(argv[..4], ["exec", "-i", "--workdir", "/__w/repo/repo"]);
    let tail = &argv[argv.len() - 4..];
    assert_eq!(tail[..3], [ID, "/opt/tools/bash", "-e"]);
    let file = fixture.directories.temp().join(script_name(&tail[3]));
    assert_eq!(fs::read_to_string(&file).unwrap(), SCRIPT);
    assert_eq!(
        Path::new(script_name(&tail[3])).extension(),
        Some("sh".as_ref())
    );
    assert_eq!(
        (fixture.cwd(1), fixture.cwd(2)),
        (fixture.work(), fixture.work())
    );
}

#[tokio::test]
#[cfg(unix)]
async fn output_lines_of_both_streams_are_written_with_the_action_markers_escaped() {
    let fixture = fixture();
    fixture.answer("run", "##[start-action x\n\n", 0);
    fixture.mark("run.err", "##[end-action y\n");
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    let (_, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    let mut output = lines[lines.len() - 3..].to_vec();
    output.sort();
    assert_eq!(output, ["", "##[\\end-action y", "##[\\start-action x"]);
}

#[tokio::test]
#[cfg(unix)]
async fn the_variables_go_to_docker_by_name_and_with_container_paths_by_value() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    let held = format!("{}/x", fixture.work());
    contexts.set_env("A", "1");
    contexts.set_env("GITHUB_WORKSPACE", "mine");
    contexts.set_env("HELD", &held);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    let env_lines = [
        "env:".to_owned(),
        "  A: 1".to_owned(),
        "  GITHUB_WORKSPACE: mine".to_owned(),
        format!("  HELD: {held}"),
    ];
    assert_eq!(lines[lines.len() - 5..lines.len() - 1], env_lines);
    let mut expected: Vec<String> = ["A", "GITHUB_WORKSPACE", "HELD"]
        .map(str::to_owned)
        .to_vec();
    let added = contexts.step_variables().into_iter().map(|(name, _)| name);
    expected.extend(added.filter(|name| name != "GITHUB_WORKSPACE"));
    expected.extend(
        [
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        ]
        .map(str::to_owned),
    );
    let argv = fixture.argv(1);
    assert_eq!(names_of(&argv), expected);
    assert!(!argv.iter().any(|arg| arg.contains(TOKEN)));
    let env = fixture.env(1);
    assert_eq!(value(&env, "ACTIONS_ID_TOKEN_REQUEST_TOKEN"), Some(TOKEN));
    assert_eq!(value(&env, "GITHUB_WORKSPACE"), Some("/__w/repo/repo"));
    assert_eq!(value(&env, "HELD"), Some("/__w/x"));
    assert_eq!(value(&env, "PATH"), Some("/usr/bin:/bin"));
}

#[tokio::test]
#[cfg(unix)]
async fn the_file_command_paths_are_host_paths_in_the_context_and_container_paths_in_the_step() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    run_once(&fixture, &mut job(&body), &mut contexts).await;
    let directory = fixture.directories.temp().join("_runner_file_commands");
    let Ok(Some(ContextData::String(output))) = github(&contexts, "output") else {
        panic!("github.output is not a text");
    };
    let name = output
        .strip_prefix(&format!("{}/", directory.display()))
        .unwrap();
    let env = fixture.env(1);
    let expected = format!("/__w/_temp/_runner_file_commands/{name}");
    assert_eq!(value(&env, "GITHUB_OUTPUT"), Some(expected.as_str()));
}

#[tokio::test]
#[cfg(unix)]
async fn the_file_command_files_are_made_empty_under_one_name_before_the_inputs() {
    let fixture = fixture();
    let body = with_script_expression("github.output");
    let mut contexts = fixture.contexts(&body);
    let (_, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    let directory = fixture.directories.temp().join("_runner_file_commands");
    let names = [
        ("path", "add_path_"),
        ("env", "set_env_"),
        ("step_summary", "step_summary_"),
        ("state", "save_state_"),
        ("output", "set_output_"),
        ("artifacts", "artifacts_"),
        ("artifacts_list", "artifacts_list_"),
    ];
    let mut suffixes = Vec::new();
    for (context, prefix) in names {
        let Ok(Some(ContextData::String(path))) = github(&contexts, context) else {
            panic!("github.{context} is not a text");
        };
        let name = path
            .strip_prefix(&format!("{}/{prefix}", directory.display()))
            .unwrap();
        suffixes.push(name.to_owned());
        assert_eq!(fs::read(&path).unwrap(), b"");
    }
    suffixes.dedup();
    assert_eq!(suffixes.len(), 1);
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 7);
    let output = format!("{}/set_output_{}", directory.display(), suffixes[0]);
    assert_eq!(lines[0], format!("##[group]Run {output}"));
    assert_eq!(github(&contexts, "action_repository"), Ok(None));
    assert_eq!(github(&contexts, "action_ref"), Ok(None));
}

/// The recorded job message whose step runs `bash` with the `script` input
/// `expression`.
fn with_script_expression(expression: &str) -> JobBody {
    body(|body| {
        body["steps"][0]["inputs"] = json!({ "type": 2, "map": [
            { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 3, "expr": expression } },
            { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } },
        ] });
    })
}

#[tokio::test]
#[cfg(unix)]
async fn a_script_that_exits_with_a_code_fails_the_step_with_that_code() {
    let fixture = fixture();
    fixture.answer("run", "", 3);
    let body = with_inputs(&[("script", "exit 3"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    let (ran, _) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Failed(3));
    let line = ran.outcome.error();
    assert_eq!(line.as_deref(), Some("Process completed with exit code 3."));
}

#[tokio::test]
async fn a_shell_format_without_0_ends_the_step_after_its_details_without_a_script_file() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "x"), ("shell", "perl")]);
    let mut contexts = fixture.contexts(&body);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    let refused = "Invalid shell option. Shell must be a valid built-in (bash, sh, cmd, powershell, pwsh) or a format string containing '{0}'";
    assert_eq!(
        ran,
        Ran {
            outcome: Outcome::Error(refused.to_owned()),
            shell: Some("perl".to_owned()),
            entered_handler: true,
            command_failed: false,
        }
    );
    assert_eq!(lines[lines.len() - 2..], ["shell: perl ", "##[endgroup]"]);
    assert_eq!(fixture.calls(), 0);
    let mut entries: Vec<String> = fs::read_dir(fixture.directories.temp())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["_github_workflow", "_runner_file_commands"]);
}

#[tokio::test]
async fn a_shell_option_with_an_empty_command_ends_the_step_after_its_details() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "x"), ("shell", " bash {0}")]);
    let mut contexts = fixture.contexts(&body);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(
        ran,
        Ran {
            outcome: Outcome::Error("Value cannot be null. (Parameter 'command')".to_owned()),
            shell: None,
            entered_handler: true,
            command_failed: false,
        }
    );
    assert_eq!(
        lines[lines.len() - 2..],
        ["shell:  bash {0}", "##[endgroup]"]
    );
    assert_eq!(fixture.calls(), 0);
    let mut entries: Vec<String> = fs::read_dir(fixture.directories.temp())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["_github_workflow", "_runner_file_commands"]);
}

#[tokio::test]
#[cfg(unix)]
async fn the_default_shell_is_looked_up_once_per_job_and_is_sh_without_bash() {
    let fixture = fixture();
    fixture.answer("lookup", "", 1);
    let body = with_inputs(&[("script", "true")]);
    let mut contexts = fixture.contexts(&body);
    let mut job = job(&body);
    let (_, lines) = run_once(&fixture, &mut job, &mut contexts).await;
    run_once(&fixture, &mut job, &mut contexts).await;
    assert_eq!(lines[2], format!("shell: {} -e {{0}}", "sh"));
    assert_eq!(fixture.calls(), 3);
    assert_eq!(fixture.argv(2)[fixture.argv(2).len() - 3], "sh");
    assert_eq!(fixture.argv(3)[fixture.argv(3).len() - 3], "sh");
    assert_eq!(job.default_shell.as_deref(), Some("sh"));
}

#[tokio::test]
#[cfg(unix)]
async fn an_empty_shell_input_takes_the_job_default_shell() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true"), ("shell", "")]);
    let defaults = [("shell".to_owned(), "bash".to_owned())];
    let mut contexts = fixture.contexts(&body);
    let mut job = Job {
        defaults: Some(&defaults),
        ..job(&body)
    };
    let (_, lines) = run_once(&fixture, &mut job, &mut contexts).await;
    assert_eq!(
        lines[2],
        "shell: bash --noprofile --norc -e -o pipefail {0}"
    );
    let argv = fixture.argv(1);
    assert_eq!(
        argv[argv.len() - 8..argv.len() - 1],
        [ID, "bash", "--noprofile", "--norc", "-e", "-o", "pipefail"]
    );
}

/// The working directory the step of `inputs` gets with the job defaults
/// `defaults`.
async fn working_directory(inputs: &[(&str, &str)], defaults: &[(String, String)]) -> String {
    let fixture = fixture();
    let body = with_inputs(inputs);
    let mut contexts = fixture.contexts(&body);
    let mut job = Job {
        defaults: Some(defaults),
        ..job(&body)
    };
    run_once(&fixture, &mut job, &mut contexts).await;
    fixture.argv(1)[3].clone()
}

#[tokio::test]
#[cfg(unix)]
async fn the_working_directory_is_the_input_else_the_job_default_under_the_workspace() {
    let defaults = [("working-directory".to_owned(), "sub".to_owned())];
    let base = [("script", "true"), ("shell", "bash")];
    let cases: [(&[(&str, &str)], &str); 4] = [
        (&[("workingDirectory", "")], "/__w/repo/repo"),
        (&[], "/__w/repo/repo/sub"),
        (&[("workingDirectory", "rel/dir")], "/__w/repo/repo/rel/dir"),
        (&[("workingDirectory", "/abs/dir")], "/abs/dir"),
    ];
    for (given, expected) in cases {
        let inputs = [&base[..], given].concat();
        assert_eq!(
            working_directory(&inputs, &defaults).await,
            expected,
            "{given:?}"
        );
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_cancel_stops_the_script_and_cancels_the_step() {
    let fixture = fixture();
    fixture.mark("run.hold", "");
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    let fired = pin!(async {});
    let mut cancel = Cancel::new(fired);
    let started = Instant::now();
    let mut lines = Lines::default();
    let mut job = job(&body);
    let step = &body.steps[0];
    let ran = run(
        &fixture.host(),
        &mut job,
        step,
        &mut contexts,
        &mut cancel,
        &mut lines,
    )
    .await;
    assert_eq!(ran.outcome, Outcome::Canceled);
    assert!(started.elapsed() < Duration::from_secs(4));
}

/// The step variables of a run of the step of `body`.
async fn variables_of(body: &JobBody) -> (Outcome, Vec<(String, String)>) {
    let fixture = fixture();
    let mut contexts = fixture.contexts(body);
    let (ran, _) = run_once(&fixture, &mut job(body), &mut contexts).await;
    let env = if fixture.calls() == 1 {
        fixture.env(1)
    } else {
        Vec::new()
    };
    (ran.outcome, env)
}

fn step_inputs(body: &mut Value) {
    body["steps"][0]["inputs"] = json!({ "type": 2, "map": [
        { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "true" } },
        { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } },
    ] });
}

fn orchestration(flag: &str) -> JobBody {
    body(|body| {
        step_inputs(body);
        body["variables"]["actions_set_orchestration_id_env_for_actions"] =
            json!({ "value": flag });
        body["variables"]["system.orchestrationId"] = json!({ "value": "orchestration-1" });
    })
}

#[tokio::test]
#[cfg(unix)]
async fn the_orchestration_id_goes_to_the_step_only_when_the_job_turns_it_on() {
    let (_, on) = variables_of(&orchestration(" True ")).await;
    assert_eq!(
        value(&on, "ACTIONS_ORCHESTRATION_ID"),
        Some("orchestration-1")
    );
    for flag in ["1", "false", "yes"] {
        let (_, off) = variables_of(&orchestration(flag)).await;
        assert_eq!(value(&off, "ACTIONS_ORCHESTRATION_ID"), None, "{flag}");
    }
}

#[tokio::test]
async fn the_id_token_needs_one_system_connection_and_its_token() {
    let none = body(|body| {
        step_inputs(body);
        body["resources"]["endpoints"][0]["name"] = json!("Other");
    });
    let two = body(|body| {
        step_inputs(body);
        let first = body["resources"]["endpoints"][0].clone();
        body["resources"]["endpoints"] = json!([first.clone(), first]);
    });
    let no_token = body(|body| {
        step_inputs(body);
        body["resources"]["endpoints"][0]["authorization"]["parameters"] = json!({});
    });
    let cases = [
        (none, "Sequence contains no matching element"),
        (two, "Sequence contains more than one matching element"),
        (
            no_token,
            "The given key 'AccessToken' was not present in the dictionary.",
        ),
    ];
    for (body, text) in cases {
        assert_eq!(variables_of(&body).await.0, Outcome::Error(text.to_owned()));
    }
}

#[tokio::test]
#[cfg(unix)]
async fn an_empty_id_token_url_gives_no_id_token_variables() {
    let body = body(|body| {
        step_inputs(body);
        body["resources"]["endpoints"][0]["data"]["GenerateIdTokenUrl"] = json!("");
    });
    let (outcome, env) = variables_of(&body).await;
    assert_eq!(outcome, Outcome::Succeeded);
    assert_eq!(value(&env, "ACTIONS_ID_TOKEN_REQUEST_URL"), None);
    assert_eq!(value(&env, "ACTIONS_ID_TOKEN_REQUEST_TOKEN"), None);
}

#[tokio::test]
#[cfg(unix)]
async fn variable_names_reach_docker_exec_as_written_and_a_nul_fails_the_start() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    contexts.set_env("", "empty");
    contexts.set_env("A=B", "v");
    let (ran, _) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert_eq!(names_of(&fixture.argv(1))[0], "A=B");
    contexts.set_env("NUL", "a\0b");
    let (ran, _) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert!(matches!(ran.outcome, Outcome::Error(_)), "{ran:?}");
    assert_eq!(fixture.calls(), 1);
}

#[tokio::test]
async fn inputs_that_cannot_be_evaluated_end_the_step_before_any_detail() {
    let fixture = fixture();
    let body = with_script_expression("nope()");
    let mut contexts = fixture.contexts(&body);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert!(
        matches!(&ran.outcome, Outcome::Error(text) if text.starts_with("The template is not valid.")),
        "{ran:?}"
    );
    assert_eq!(
        (ran.shell, ran.entered_handler, lines.len(), fixture.calls()),
        (None, false, 0, 0)
    );
}

#[tokio::test]
#[cfg(unix)]
async fn the_event_payload_file_is_written_before_inputs_and_replaced_between_steps() {
    let fixture = fixture();
    let body = with_script_expression("github.event_path");
    let mut contexts = fixture.contexts(&body);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    let event_file = fixture.directories.github_workflow().join("event.json");
    assert_eq!(lines[0], format!("##[group]Run {}", event_file.display()));
    assert_eq!(
        github(&contexts, "event_path"),
        Ok(Some(ContextData::String(
            event_file.to_string_lossy().into_owned()
        )))
    );
    assert_eq!(
        value(&fixture.env(1), "GITHUB_EVENT_PATH"),
        Some("/github/workflow/event.json")
    );
    let Ok(first) = fs::read_to_string(&event_file) else {
        panic!("expected event.json");
    };
    assert!(first.contains('\n'), "expected indented JSON: {first}");

    let second = ContextData::Dictionary(vec![(
        "note".to_owned(),
        Some(ContextData::String("updated".to_owned())),
    )]);
    contexts.set_github("event", Some(second));
    let (ran, _) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert_eq!(
        fs::read_to_string(&event_file).ok().as_deref(),
        Some("{\n  \"note\": \"updated\"\n}")
    );
}

#[tokio::test]
#[cfg(unix)]
async fn without_github_event_the_workflow_directory_is_made_without_an_event_file() {
    let fixture = fixture();
    let body = body(|body| {
        step_inputs(body);
        body["contextData"]["github"] = json!({ "t": 2, "d": [{ "k": "workspace", "v": "/w" }] });
    });
    let mut contexts = fixture.contexts(&body);
    let (ran, _) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(fixture.directories.github_workflow().is_dir());
    assert!(
        !fixture
            .directories
            .github_workflow()
            .join("event.json")
            .exists()
    );
    assert_eq!(github(&contexts, "event_path"), Err(()));
    assert_eq!(value(&fixture.env(1), "GITHUB_EVENT_PATH"), None);
}

#[tokio::test]
async fn null_or_repeated_key_github_event_fails_before_details_and_docker() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    contexts.set_github("event", None);
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(
        ran,
        Ran {
            outcome: Outcome::Error(
                "Object reference not set to an instance of an object.".to_owned()
            ),
            shell: None,
            entered_handler: false,
            command_failed: false,
        }
    );
    assert_eq!((lines.len(), fixture.calls()), (0, 0));

    let repeated = ContextData::Dictionary(vec![
        ("a".to_owned(), Some(ContextData::String("1".to_owned()))),
        ("a".to_owned(), Some(ContextData::String("2".to_owned()))),
    ]);
    contexts.set_github("event", Some(repeated));
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert!(
        matches!(&ran.outcome, Outcome::Error(text) if text.contains("Property with the same name already exists on object.")),
        "{ran:?}"
    );
    assert_eq!((lines.len(), fixture.calls()), (0, 0));
}

#[tokio::test]
#[cfg(unix)]
async fn step_inputs_translate_container_paths_only_when_feature_flag_is_true() {
    let expr = "format('{0}|{1}|{2}|{3}|{4}|{5}|{6}', github.workspace, github.event_path, github.output, runner.temp, runner.tool_cache, github['host-workspace'], github.event.quoted)";
    let make_body = |flag: Option<&str>| {
        body(|body| {
            body["steps"][0]["inputs"] = json!({ "type": 2, "map": [
                { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 3, "expr": expr } },
                { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } },
            ] });
            if let Some(flag) = flag {
                body["variables"]["DistributedTask.UseContainerPathForTemplate"] =
                    json!({ "value": flag });
            }
        })
    };

    for flag in [None, Some("false"), Some("1"), Some("yes")] {
        let fixture = fixture();
        let body = make_body(flag);
        let mut contexts = fixture.contexts(&body);
        contexts.set_github(
            "host-workspace",
            Some(ContextData::String(fixture.workspace.clone())),
        );
        let quoted_path = format!("\"{}/sub\"", fixture.directories.work.display());
        contexts.set_github(
            "event",
            Some(ContextData::Dictionary(vec![(
                "quoted".to_owned(),
                Some(ContextData::String(quoted_path.clone())),
            )])),
        );
        let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
        assert_eq!(ran.outcome, Outcome::Succeeded, "{flag:?}");
        assert!(
            lines[0].contains(&fixture.workspace),
            "expected host path for {flag:?}: {}",
            lines[0]
        );
        assert!(lines[0].contains(&quoted_path), "{}", lines[0]);
    }

    let fixture = fixture();
    let body = make_body(Some(" True "));
    let mut contexts = fixture.contexts(&body);
    contexts.set_github(
        "host-workspace",
        Some(ContextData::String(fixture.workspace.clone())),
    );
    let quoted_path = format!("\"{}/sub\"", fixture.directories.work.display());
    contexts.set_github(
        "event",
        Some(ContextData::Dictionary(vec![(
            "quoted".to_owned(),
            Some(ContextData::String(quoted_path)),
        )])),
    );
    let (ran, lines) = run_once(&fixture, &mut job(&body), &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    let Ok(Some(ContextData::String(output_host))) = github(&contexts, "output") else {
        panic!("expected host github.output");
    };
    let output_name = Path::new(&output_host)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let expected = format!(
        "##[group]Run /__w/repo/repo|/github/workflow/event.json|/__w/_temp/_runner_file_commands/{output_name}|/__w/_temp|/__w/_tool|{}|/__w/sub",
        fixture.workspace
    );
    assert_eq!(lines[0], expected);
    assert_eq!(
        github(&contexts, "workspace"),
        Ok(Some(ContextData::String(fixture.workspace.clone())))
    );
}

#[tokio::test]
#[cfg(unix)]
async fn step_debug_lines_follow_the_step_order_and_default_overwrites() {
    let fixture = fixture();
    let body = with_inputs(&[("script", "true")]);
    let defaults = [
        ("working-directory".to_owned(), "sub".to_owned()),
        ("shell".to_owned(), "bash".to_owned()),
    ];
    let mut contexts = fixture.contexts(&body);
    let mut job = Job {
        defaults: Some(&defaults),
        ..job(&body)
    };
    let mut log = DebugLines::default();
    let ran = run_with_log(&fixture, &mut job, &mut contexts, &mut log).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    let argv = fixture.argv(1);
    let Some(script_path) = argv.last() else {
        panic!("expected script path");
    };
    let expected = [
        "##[debug]Loading inputs".to_owned(),
        "##[debug]Loading env".to_owned(),
        "##[group]Run true".to_owned(),
        cyan("true"),
        "shell: bash --noprofile --norc -e -o pipefail {0}".to_owned(),
        "##[endgroup]".to_owned(),
        "##[debug]Overwrite 'working-directory' base on job defaults.".to_owned(),
        "##[debug]Overwrite 'shell' base on job defaults.".to_owned(),
        format!("##[debug]bash --noprofile --norc -e -o pipefail {script_path}"),
    ];
    assert_eq!(log.lines, expected);
}

#[tokio::test]
#[cfg(unix)]
async fn empty_working_directory_input_suppresses_default_debug_while_empty_shell_keeps_it() {
    let fixture = fixture();
    let defaults = [
        ("working-directory".to_owned(), "sub".to_owned()),
        ("shell".to_owned(), "bash".to_owned()),
    ];
    let explicit_body = with_inputs(&[("script", "true"), ("workingDirectory", ""), ("shell", "")]);
    let mut explicit_contexts = fixture.contexts(&explicit_body);
    let mut explicit_job = Job {
        defaults: Some(&defaults),
        ..job(&explicit_body)
    };
    let mut explicit_log = DebugLines::default();
    let explicit_ran = run_with_log(
        &fixture,
        &mut explicit_job,
        &mut explicit_contexts,
        &mut explicit_log,
    )
    .await;
    assert_eq!(explicit_ran.outcome, Outcome::Succeeded);
    assert!(
        !explicit_log
            .lines
            .iter()
            .any(|line| line.contains("Overwrite 'working-directory'")),
        "{:?}",
        explicit_log.lines
    );
    assert!(
        explicit_log
            .lines
            .iter()
            .any(|line| line == "##[debug]Overwrite 'shell' base on job defaults."),
        "{:?}",
        explicit_log.lines
    );
}

const FILE_CMD_DOCKER: &str = r#"#!/bin/sh
dir='DIR'
work='WORK'
read n < "$dir/count"
n=$((n + 1))
printf '%s\n' "$n" > "$dir/count"
for a in "$@"; do printf '%s\0' "$a"; done > "$dir/argv.$n"
env -0 > "$dir/env.$n"
to_host() {
  case "$1" in
    /__w*) printf '%s%s\n' "$work" "${1#/__w}" ;;
    *) printf '%s\n' "$1" ;;
  esac
}
if [ -f "$dir/write.$n.env" ]; then /bin/cp "$dir/write.$n.env" "$(to_host "$GITHUB_ENV")"; fi
if [ -f "$dir/write.$n.output" ]; then /bin/cp "$dir/write.$n.output" "$(to_host "$GITHUB_OUTPUT")"; fi
if [ -f "$dir/write.$n.path" ]; then /bin/cp "$dir/write.$n.path" "$(to_host "$GITHUB_PATH")"; fi
if [ -f "$dir/write.$n.state" ]; then /bin/cp "$dir/write.$n.state" "$(to_host "$GITHUB_STATE")"; fi
if [ -f "$dir/write.$n.summary" ]; then /bin/cp "$dir/write.$n.summary" "$(to_host "$GITHUB_STEP_SUMMARY")"; fi
code=0
if [ -f "$dir/code.$n" ]; then read code < "$dir/code.$n"; fi
exit "$code"
"#;

fn install_file_cmd_docker(fixture: &Fixture) {
    let work = fixture.directories.work.to_string_lossy();
    let script = FILE_CMD_DOCKER
        .replace("DIR", &fixture.fake.to_string_lossy())
        .replace("WORK", &work);
    assert!(fs::write(fixture.fake.join("docker"), script).is_ok());
}

fn write_step_payload(fixture: &Fixture, call: usize, kind: &str, text: &str) {
    assert!(fs::write(fixture.fake.join(format!("write.{call}.{kind}")), text).is_ok());
}

fn write_step_code(fixture: &Fixture, call: usize, code: i32) {
    assert!(
        fs::write(
            fixture.fake.join(format!("code.{call}")),
            format!("{code}\n")
        )
        .is_ok()
    );
}

#[tokio::test]
#[cfg(unix)]
async fn file_commands_update_env_output_path_state_and_queue_masked_summary() {
    let fixture = fixture();
    install_file_cmd_docker(&fixture);
    write_step_payload(
        &fixture,
        1,
        "env",
        "FOO=bar\nMULTI<<EOF\nline1\nline2\nEOF\n",
    );
    write_step_payload(&fixture, 1, "output", "ver=1.2.3\n");
    write_step_payload(&fixture, 1, "path", "/opt/a\n/opt/b\n");
    write_step_payload(&fixture, 1, "state", "cursor=99\n");
    write_step_payload(&fixture, 1, "summary", "# Header top-secret\n");
    write_step_code(&fixture, 1, 7);

    let body = body(|b| {
        b["steps"] = json!([
            {
                "type": "action",
                "id": "11111111-1111-1111-1111-111111111111",
                "contextName": "s1",
                "condition": "success()",
                "reference": { "type": "script" },
                "inputs": { "type": 2, "map": [
                    { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "step1" } },
                    { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } }
                ]}
            },
            {
                "type": "action",
                "id": "22222222-2222-2222-2222-222222222222",
                "contextName": "s2",
                "condition": "always()",
                "reference": { "type": "script" },
                "inputs": { "type": 2, "map": [
                    { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 3, "expr": "format('{0}:{1}', env.FOO, steps.s1.outputs.ver)" } },
                    { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } }
                ]}
            }
        ]);
    });
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let host = Host {
        runtime_path: Some("/usr/local/bin:/usr/bin"),
        ..fixture.host()
    };

    let ran1 = run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert_eq!(ran1.0.outcome, Outcome::Failed(7));
    assert!(!ran1.0.command_failed);
    assert_eq!(ran1.1.summaries.len(), 1);
    assert_eq!(
        ran1.1.summaries[0].0,
        "11111111-1111-1111-1111-111111111111"
    );
    assert_eq!(
        fs::read_to_string(&ran1.1.summaries[0].1).ok().as_deref(),
        Some("# Header ***\n")
    );

    contexts.clear_env();
    for (k, v) in &job_state.env {
        contexts.set_env(k, v);
    }
    let ran2 = run_step_with_host(&host, &mut job_state, &body.steps[1], &mut contexts).await;
    assert_eq!(ran2.0.outcome, Outcome::Succeeded);
    assert!(
        ran2.1.lines[0].contains("##[group]Run bar:1.2.3"),
        "{:?}",
        ran2.1.lines
    );
    let env2 = fixture.env(2);
    assert_eq!(value(&env2, "MULTI"), Some("line1\nline2"));
    assert_eq!(value(&env2, "STATE_cursor"), None);
    let argv2 = fixture.argv(2);
    assert!(
        argv2
            .windows(2)
            .any(|w| w == ["-e", "PATH=/opt/b:/opt/a:/usr/local/bin:/usr/bin"]),
        "{argv2:?}"
    );
    assert_eq!(
        job_state
            .step_states
            .get("11111111-1111-1111-1111-111111111111")
            .map(Vec::as_slice),
        Some(&[("cursor".to_owned(), "99".to_owned())][..])
    );
    let (ran_again, _) =
        run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert_eq!(ran_again.outcome, Outcome::Succeeded);
    assert_eq!(value(&fixture.env(3), "STATE_cursor"), Some("99"));
}

#[tokio::test]
#[cfg(unix)]
async fn file_commands_reject_bad_env_with_command_failed_and_block_node_options() {
    let fixture = fixture();
    install_file_cmd_docker(&fixture);
    write_step_payload(&fixture, 1, "env", "NODE_OPTIONS=--inspect\nBADLINE\n");
    let big_summary = "a".repeat((1024 * 1024) + 16);
    write_step_payload(&fixture, 1, "summary", &big_summary);

    let body = with_inputs(&[("script", "true"), ("shell", "bash")]);
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let host = fixture.host();
    let (ran, sink) =
        run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(ran.command_failed);
    assert_eq!(job_state.env, Vec::<(String, String)>::new());
    assert_eq!(sink.summaries, Vec::<(String, PathBuf)>::new());
    assert!(
        sink.lines
            .iter()
            .any(|l| l.contains("NODE_OPTIONS") && l.starts_with("##[error]")),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines
            .iter()
            .any(|l| l.contains("Invalid format 'BADLINE'") && l.starts_with("##[error]")),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines.iter().any(
            |l| l.contains("$GITHUB_STEP_SUMMARY upload aborted") && l.starts_with("##[error]")
        ),
        "{:?}",
        sink.lines
    );
}

async fn run_step_with_host(
    host: &Host<'_>,
    job: &mut Job<'_>,
    step: &Step,
    contexts: &mut JobContexts,
) -> (Ran, Lines) {
    let never = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(never);
    let mut sink = Lines::default();
    let ran = run(host, job, step, contexts, &mut cancel, &mut sink).await;
    (ran, sink)
}

/// Runs a step with the inputs `inputs` on the machine itself, with `path`
/// as the search path of the step and `added` as the added directories.
#[cfg(unix)]
async fn run_on_machine(
    fixture: &Fixture,
    inputs: &[(&str, &str)],
    path: Option<&str>,
    added: &[&Path],
) -> (Ran, Vec<String>) {
    let body = with_inputs(inputs);
    let mut contexts = fixture.contexts(&body);
    if let Some(path) = path {
        contexts.set_env("PATH", path);
    }
    let mut job = job(&body);
    job.prepend_path = added
        .iter()
        .map(|directory| directory.to_str().unwrap().to_owned())
        .collect();
    let host = Host {
        docker: "",
        container: None,
        id: None,
        runtime_path: None,
        ..fixture.host()
    };
    let (ran, sink) = run_step_with_host(&host, &mut job, &body.steps[0], &mut contexts).await;
    (ran, sink.lines)
}

/// A directory with a program `name` that runs `sh` after it wrote `line`.
#[cfg(unix)]
fn shell_directory(fixture: &Fixture, directory: &str, name: &str, line: &str) -> PathBuf {
    let directory = fixture.fake.join(directory);
    fs::create_dir_all(&directory).unwrap();
    let program = directory.join(name);
    let text = format!("#!/bin/sh\necho {line}\nexec /bin/sh \"$@\"\n");
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    directory
}

#[cfg(unix)]
#[tokio::test]
async fn a_shell_on_the_machine_is_shown_and_run_with_its_path() {
    let fixture = fixture();
    let own = shell_directory(&fixture, "own", "myshell", "from-own");
    let inputs = [("script", "echo ran"), ("shell", "myshell -e {0}")];
    let (ran, lines) = run_on_machine(&fixture, &inputs, None, &[&own]).await;
    assert_eq!(ran.outcome, Outcome::Succeeded, "{lines:?}");
    assert_eq!(ran.shell.as_deref(), Some("myshell"));
    assert_eq!(
        lines[2],
        format!("shell: {}/myshell -e {{0}}", own.display())
    );
    assert_eq!(lines[lines.len() - 2..], ["from-own", "ran"]);
}

#[cfg(unix)]
#[tokio::test]
async fn the_default_shell_on_the_machine_follows_the_added_directories() {
    let fixture = fixture();
    let own = shell_directory(&fixture, "own", "bash", "from-own");
    let body = with_inputs(&[("script", "true")]);
    let mut contexts = fixture.contexts(&body);
    let mut job = job(&body);
    let host = Host {
        container: None,
        id: None,
        ..fixture.host()
    };
    let step = &body.steps[0];
    let (_, first) = run_step_with_host(&host, &mut job, step, &mut contexts).await;
    assert!(!first.lines.contains(&"from-own".to_owned()));
    job.prepend_path = vec![own.to_str().unwrap().to_owned()];
    let (_, second) = run_step_with_host(&host, &mut job, step, &mut contexts).await;
    let line = format!("shell: {}/bash -e {{0}}", own.display());
    assert_eq!(second.lines[2], line);
    assert_eq!(second.lines.last().unwrap(), "from-own");
}

#[cfg(unix)]
#[tokio::test]
async fn a_shell_that_the_machine_lacks_ends_the_step_after_the_script_lines() {
    let cases = [
        ("no-such-shell {0}", "no-such-shell: command not found"),
        (" bash {0}", EMPTY_COMMAND),
    ];
    for (shell, message) in cases {
        let fixture = fixture();
        let inputs = [("script", "echo ran"), ("shell", shell)];
        let (ran, lines) = run_on_machine(&fixture, &inputs, None, &[]).await;
        assert_eq!(ran.outcome, Outcome::Error(message.to_owned()));
        assert_eq!(ran.shell, None);
        assert_eq!(
            lines,
            ["##[group]Run echo ran".to_owned(), cyan("echo ran")]
        );
        let scripts = fs::read_dir(fixture.directories.temp())
            .unwrap()
            .filter(|entry| {
                !entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_str()
                    .unwrap()
                    .starts_with('_')
            })
            .count();
        assert_eq!(scripts, 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_added_directories_come_before_the_search_path_of_the_step() {
    let fixture = fixture();
    let own = shell_directory(&fixture, "own", "tool", "tool");
    let step = shell_directory(&fixture, "step", "sh", "wrong-shell");
    let path = format!("{}:/usr/bin:/bin", step.display());
    let inputs = [("script", "echo \"$PATH\""), ("shell", "sh")];
    let (ran, lines) = run_on_machine(&fixture, &inputs, Some(&path), &[&own]).await;
    assert_eq!(ran.outcome, Outcome::Succeeded, "{lines:?}");
    assert_eq!(*lines.last().unwrap(), format!("{}:{path}", own.display()));
    assert!(!lines.contains(&"wrong-shell".to_owned()), "{lines:?}");
}

#[test]
fn a_job_variable_replaces_the_search_path_only_when_a_directory_is_added() {
    let name = EnvNames::HOST.path();
    let separator = EnvNames::HOST.path_separator();
    let body = body(|body| body["variables"]["PATH"] = json!({ "value": "of-the-job" }));
    let mut job = job(&body);
    let mut env = vec![(name.to_owned(), "of-the-step".to_owned())];
    prepend_to_path(&mut env, &job, &mut Lines::default());
    assert_eq!(env[0].1, "of-the-step");
    job.prepend_path = vec!["first".to_owned(), "second".to_owned()];
    prepend_to_path(&mut env, &job, &mut Lines::default());
    assert_eq!(
        env[0].1,
        format!("second{separator}first{separator}of-the-job")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn directories_that_already_come_first_are_not_added_again() {
    let fixture = fixture();
    let own = shell_directory(&fixture, "own", "tool", "tool");
    let inputs = [("script", "echo \"$PATH\""), ("shell", "sh")];
    let held = format!("{}:/usr/bin:/bin", own.display());
    let (_, lines) = run_on_machine(&fixture, &inputs, Some(&held), &[&own]).await;
    assert_eq!(*lines.last().unwrap(), held);
    let other = format!("{}-more:/usr/bin:/bin", own.display());
    let (_, lines) = run_on_machine(&fixture, &inputs, Some(&other), &[&own]).await;
    assert_eq!(*lines.last().unwrap(), format!("{}:{other}", own.display()));
}

#[test]
fn only_linux_tells_the_case_of_the_added_directories_apart() {
    let name = EnvNames::HOST.path();
    let separator = EnvNames::HOST.path_separator();
    let body = body(|_| {});
    let mut job = job(&body);
    job.prepend_path = vec!["added".to_owned()];
    let held = format!("ADDED{separator}rest");
    let mut env = vec![(name.to_owned(), held.clone())];
    prepend_to_path(&mut env, &job, &mut Lines::default());
    let expected = if cfg!(target_os = "linux") {
        format!("added{separator}{held}")
    } else {
        held
    };
    assert_eq!(env[0].1, expected);
}

#[test]
fn a_value_of_more_than_32766_utf16_units_is_too_long() {
    assert_eq!(long_value("A", &"x".repeat(32_766)), None);
    assert_eq!(long_value("A", &"\u{1F600}".repeat(16_383)), None);
    let text = "Environment variable 'A' exceeds the maximum supported length. Environment variable length: 32768 , Maximum supported length: 32766";
    assert_eq!(
        long_value("A", &"\u{1F600}".repeat(16_384)).as_deref(),
        Some(text)
    );
    let text = text.replace("32768", "32767");
    assert_eq!(long_value("A", &"x".repeat(32_767)), Some(text));
}

#[test]
fn a_search_path_that_is_too_long_is_set_with_a_warning_on_windows_only() {
    let body = body(|_| {});
    let mut job = job(&body);
    let mut log = Lines::default();
    let mut env = Vec::new();
    prepend_to_path(&mut env, &job, &mut log);
    assert_eq!(log.lines, [""; 0]);
    job.prepend_path = vec!["x".repeat(32_767)];
    prepend_to_path(&mut env, &job, &mut log);
    assert_eq!(env[0].1.len(), 32_767);
    assert_eq!(log.lines.len(), usize::from(cfg!(windows)));
}

#[test]
fn the_path_of_an_issue_is_relative_to_the_workspace_on_windows() {
    for (file, workspace, expected) in [
        (r"d:\src\project\foo.cpp", r"d:\src", "project/foo.cpp"),
        (r"D:\SRC\project\foo.cpp", r"d:\src", "project/foo.cpp"),
        (r"d:/src/project/foo.cpp", r"d:\src", "project/foo.cpp"),
        (r"d:\project\foo.cpp", r"d:\", "project/foo.cpp"),
        // Outside the workspace: only a path that has a slash is rewritten.
        (r"d:\", r"d:\specs", r"d:\"),
        (
            r"d:/src/project/foo.cpp",
            r"d:\src\proj",
            "d:/src/project/foo.cpp",
        ),
        (r"project\foo.cpp", r"d:\src", r"project\foo.cpp"),
        (r"d:/src\project", r"D:\src\project", r"d:/src\project"),
        (r"d:/src\project\", r"d:\src\project", r"d:/src\project\"),
    ] {
        assert_eq!(issue_path(file, workspace, true, true), expected, "{file}");
    }
}

#[test]
fn the_path_of_an_issue_keeps_a_backslash_where_it_is_part_of_a_name() {
    let path = |file: &str, dir: &str| issue_path(file, dir, false, false);
    assert_eq!(path("/user/src/a/foo.cpp", "/user/src"), "a/foo.cpp");
    assert_eq!(path("/user/src/a/foo.cpp", "/user/src/"), "a/foo.cpp");
    assert_eq!(path(r"/user/src/a\b.cpp", "/user/src"), r"a\b.cpp");
    for (file, dir) in [
        ("/user", "/user/specs"),
        ("/user/src/project/foo.cpp", "/user/src/proj"),
        ("/user/src/project", "/user/src/project"),
        ("/User/src/foo.cpp", "/user/src"),
    ] {
        assert_eq!(path(file, dir), file);
    }
    let ignoring_case = issue_path("/User/src/foo.cpp", "/user/src", false, true);
    assert_eq!(ignoring_case, "foo.cpp");
}

#[tokio::test]
#[cfg(unix)]
async fn workflow_commands_mask_stop_tokens_issues_echo_and_escape_action_markers() {
    let fixture = fixture();
    fixture.answer(
        "run",
        concat!(
            "::add-mask::runtime-secret\n",
            "leaked=runtime-secret\n",
            "::error file=/__w/repo/repo/src/lib.rs,line=12,endLine=12,col=3,endColumn=9,title=MyTitle::bad line\n",
            "::notice::should be ignored\n",
            "::stop-commands::stop-xyz-123\n",
            "::error::ignored while stopped\n",
            "literal=stop-xyz-123\n",
            "::stop-xyz-123::\n",
            "::warning::after resume\n",
            "::echo::on\n",
            "::group::Section One\n",
            "::endgroup::\n",
            "##[start-action]\n",
            "##[end-action]\n",
        ),
        0,
    );
    let body = body(|b| {
        b["variables"]["DistributedTask.EnhancedAnnotations"]["value"] = json!("true");
    });
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let host = fixture.host();
    let (ran, sink) =
        run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(!ran.command_failed);
    assert!(
        sink.lines.iter().any(|l| l == "leaked=***"),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines.iter().any(|l| l == "literal=***"),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines
            .iter()
            .any(|l| l == "::error::ignored while stopped"),
        "{:?}",
        sink.lines
    );
    assert!(
        !sink
            .lines
            .iter()
            .any(|l| l == "##[error]ignored while stopped"),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines.iter().any(|l| l == "##[warning]after resume"),
        "{:?}",
        sink.lines
    );
    assert!(sink.lines.iter().any(|l| l == "::group::Section One"));
    assert!(sink.lines.iter().any(|l| l == "##[group]Section One"));
    assert!(sink.lines.iter().any(|l| l == "##[endgroup]"));
    assert!(sink.lines.iter().any(|l| l == "##[\\start-action]"));
    assert!(sink.lines.iter().any(|l| l == "##[\\end-action]"));
    assert_eq!(sink.issues.len(), 3);
    assert_eq!(sink.issues[0].file.as_deref(), Some("src/lib.rs"));
    assert_eq!(sink.issues[0].start_line, 12);
    assert_eq!(sink.issues[0].end_line, 12);
    assert_eq!(sink.issues[0].start_column, 3);
    assert_eq!(sink.issues[0].end_column, 9);
    assert_eq!(sink.issues[0].title.as_deref(), Some("MyTitle"));
    assert_eq!(
        sink.issues[1].level,
        openrunner_protocol::run_service::AnnotationLevel::Notice
    );
}

#[tokio::test]
#[cfg(unix)]
async fn workflow_commands_gate_notice_unsecure_commands_and_stop_tokens() {
    let fixture = fixture();
    fixture.answer(
        "run",
        "::notice::skipped without flag\n::set-env name=X::1\n::add-path::/bad\n::stop-commands::pause-logging\n",
        0,
    );
    let body = body(|b| {
        b["variables"]["DistributedTask.EnhancedAnnotations"]["value"] = json!("false");
    });
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let mut debug_sink = DebugLines::default();
    let ran = run_with_log(&fixture, &mut job_state, &mut contexts, &mut debug_sink).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(ran.command_failed);
    assert_eq!(job_state.env, Vec::<(String, String)>::new());
    assert_eq!(job_state.prepend_path, Vec::<String>::new());
    assert!(
        debug_sink
            .lines
            .iter()
            .any(|l| l.contains("Enhanced Annotations not enabled on the server"))
    );
    assert!(
        debug_sink
            .lines
            .iter()
            .any(|l| l == "::notice::skipped without flag")
    );
    assert_eq!(job_state.telemetry.len(), 1);
    assert_eq!(job_state.telemetry[0].telemetry_type, "ActionCommand");
    assert_eq!(
        job_state.telemetry[0].message,
        "Invoked ::stopCommand:: with token: [pause-logging]"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn workflow_commands_apply_unsecure_env_path_and_dedup_deprecation_telemetry() {
    let fixture = fixture();
    fixture.answer(
        "run",
        "::set-env name=APP_MODE::fast\n::add-path::/opt/tools/bin\n::set-output name=out1::val1\n::save-state name=cur::42\n",
        0,
    );
    let body = body(|b| {
        b["variables"]["DistributedTask.DeprecateStepOutputCommands"]["value"] = json!("true");
        let second = b["steps"][0].clone();
        if let Some(arr) = b["steps"].as_array_mut() {
            arr[0]["contextName"] = json!("s1");
            arr.push(second);
            arr[1]["id"] = json!("22222222-2222-2222-2222-222222222222");
            arr[1]["contextName"] = json!("s2");
        }
    });
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let mut host = fixture.host();
    let mut env_with_allow = host.env.to_vec();
    env_with_allow.push((
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    ));
    host.env = &env_with_allow;

    let (ran1, sink1) =
        run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert!(!ran1.command_failed);
    assert_eq!(
        job_state.env,
        vec![("APP_MODE".to_owned(), "fast".to_owned())]
    );
    assert_eq!(job_state.prepend_path, vec!["/opt/tools/bin".to_owned()]);
    assert_eq!(sink1.issues.len(), 2);
    assert_eq!(job_state.telemetry.len(), 2);
    let (ran2, sink2) =
        run_step_with_host(&host, &mut job_state, &body.steps[1], &mut contexts).await;
    assert!(!ran2.command_failed);
    assert_eq!(sink2.issues.len(), 2);
    assert_eq!(job_state.telemetry.len(), 2);
    assert_eq!(
        step_output_value(&contexts, "s2", "out1").as_deref(),
        Some("val1")
    );
    let state_len = job_state.step_states.get(&body.steps[0].id).map(Vec::len);
    assert_eq!(state_len, Some(1));
}

fn step_output_value(contexts: &JobContexts, step: &str, key: &str) -> Option<String> {
    let ContextData::Dictionary(steps) = contexts.get("steps")? else {
        return None;
    };
    let Some(ContextData::Dictionary(entry)) = steps
        .iter()
        .find(|(k, _)| k == step)
        .and_then(|(_, v)| v.as_ref())
    else {
        return None;
    };
    let Some(ContextData::Dictionary(outputs)) = entry
        .iter()
        .find(|(k, _)| k == "outputs")
        .and_then(|(_, v)| v.as_ref())
    else {
        return None;
    };
    match outputs
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_ref())
    {
        Some(ContextData::String(val)) => Some(val.clone()),
        _ => None,
    }
}

fn setup_matcher_repo(fixture: &Fixture, contexts: &mut JobContexts) -> PathBuf {
    let ws = PathBuf::from(&fixture.workspace);
    assert!(fs::create_dir_all(ws.join(".git")).is_ok());
    assert!(
        fs::write(
            ws.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = https://github.com/org/repo\n"
        )
        .is_ok()
    );
    assert!(fs::create_dir_all(ws.join("src")).is_ok());
    assert!(fs::write(ws.join("src").join("mod.rs"), "pub fn f() {}\n").is_ok());
    contexts.set_github(
        "server_url",
        Some(ContextData::String("https://github.com".to_owned())),
    );
    contexts.set_github(
        "repository",
        Some(ContextData::String("org/repo".to_owned())),
    );
    ws
}

#[tokio::test]
#[cfg(unix)]
async fn workflow_commands_add_and_remove_problem_matchers() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let ws = setup_matcher_repo(&fixture, &mut contexts);
    let matcher_json = r#"{
        "problemMatcher": [{
            "owner": "lint-tool",
            "severity": "warning",
            "pattern": [
                { "regexp": "^IN (.+)$", "file": 1 },
                { "regexp": "^  (\\d+):(\\d+) (.*)$", "line": 1, "column": 2, "message": 3, "loop": true }
            ]
        }]
    }"#;
    assert!(fs::write(ws.join("matcher.json"), matcher_json).is_ok());
    fixture.answer(
        "run",
        concat!(
            "::add-matcher::/__w/repo/repo/matcher.json\n",
            "IN src/mod.rs\n",
            "  7:2 unused var\n",
            "::remove-matcher owner=lint-tool::\n",
            "  9:1 plain after remove\n",
        ),
        0,
    );
    let mut job_state = job(&body);
    let mut sink = DebugLines::default();
    let ran = run_with_log(&fixture, &mut job_state, &mut contexts, &mut sink).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(!ran.command_failed);
    assert!(job_state.matchers.is_empty());
    assert!(
        sink.lines
            .iter()
            .any(|l| l == "##[debug]Added matchers: 'lint-tool'. Problem matchers scan action output for known warning or error strings and report these inline."),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines
            .iter()
            .any(|l| l == "##[warning]  7:2 unused var")
    );
    assert!(sink.lines.iter().any(|l| l == "  9:1 plain after remove"));
    assert_eq!(sink.issues.len(), 1);
    assert_eq!(sink.issues[0].file.as_deref(), Some("src/mod.rs"));
    assert_eq!(sink.issues[0].start_line, 7);
    assert_eq!(sink.issues[0].start_column, 2);
}

#[tokio::test]
#[cfg(unix)]
async fn a_matcher_that_backtracks_without_end_goes_with_a_warning_and_the_line_stays() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let ws = setup_matcher_repo(&fixture, &mut contexts);
    let endless = r#"{"problemMatcher":[{"owner":"endless","pattern":[{"regexp":"^((a|aa)+)(?<!a)$","message":1}]}]}"#;
    assert!(fs::write(ws.join("endless.json"), endless).is_ok());
    let line = "a".repeat(3000);
    fixture.answer("run", &format!("::add-matcher::endless.json\n{line}\n"), 0);
    let mut job_state = job(&body);
    let mut sink = DebugLines::default();
    let ran = run_with_log(&fixture, &mut job_state, &mut contexts, &mut sink).await;
    assert_eq!(ran.outcome, Outcome::Succeeded);
    assert!(!ran.command_failed && job_state.matchers.is_empty());
    let warned = "##[warning]Removing issue matcher 'endless'.";
    assert!(sink.lines.iter().any(|text| text.starts_with(warned)));
    assert!(sink.lines.contains(&line));
}

#[tokio::test]
#[cfg(unix)]
async fn workflow_commands_remove_matcher_by_file_and_fail_on_invalid_matcher() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let ws = setup_matcher_repo(&fixture, &mut contexts);
    let valid_json =
        r#"{"problemMatcher":[{"owner":"m1","pattern":[{"regexp":"^E: (.*)$","message":1}]}]}"#;
    assert!(fs::write(ws.join("m1.json"), valid_json).is_ok());
    assert!(fs::write(ws.join("bad.json"), r#"{"problemMatcher":[{"owner":""}]}"#).is_ok());
    fixture.answer(
        "run",
        "::add-matcher::m1.json\nE: hit one\n::remove-matcher::m1.json\nE: plain line\n::add-matcher::bad.json\n",
        0,
    );
    let mut job_state = job(&body);
    let (ran, sink) = run_step_with_host(
        &fixture.host(),
        &mut job_state,
        &body.steps[0],
        &mut contexts,
    )
    .await;
    assert!(ran.command_failed);
    assert!(job_state.matchers.is_empty());
    assert_eq!(sink.issues.len(), 1);
    assert!(sink.lines.iter().any(|l| l == "##[error]E: hit one"));
    assert!(sink.lines.iter().any(|l| l == "E: plain line"));
    assert!(
        sink.lines
            .iter()
            .any(|l| l == "##[error]Owner must not be empty"),
        "{:?}",
        sink.lines
    );
}

#[tokio::test]
#[cfg(unix)]
async fn a_matcher_file_is_read_in_the_encoding_of_its_byte_order_mark() {
    let json = |owner: &str| {
        format!(
            r#"{{"problemMatcher":[{{"owner":"{owner}","pattern":[{{"regexp":"^E: (.*)$","message":1}}]}}]}}"#
        )
    };
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(json("m\u{e7}").encode_utf16().flat_map(u16::to_le_bytes));
    let mut invalid = json("m").into_bytes();
    let owner = invalid
        .windows(3)
        .position(|part| part == b"\"m\"")
        .unwrap();
    invalid[owner + 1] = 0xE7;
    let files = [
        (format!("\u{feff}{}", json("m")).into_bytes(), "m"),
        (utf16, "m\u{e7}"),
        (invalid, "\u{FFFD}"),
    ];
    for (contents, owner) in files {
        let fixture = fixture();
        let body = body(|_| {});
        let mut contexts = fixture.contexts(&body);
        let ws = setup_matcher_repo(&fixture, &mut contexts);
        fs::write(ws.join("m.json"), contents).unwrap();
        let output = "::add-matcher::m.json\nE: hit\n::remove-matcher::m.json\nE: plain\n";
        fixture.answer("run", output, 0);
        let mut job_state = job(&body);
        let mut sink = DebugLines::default();
        let ran = run_with_log(&fixture, &mut job_state, &mut contexts, &mut sink).await;
        assert!(!ran.command_failed, "{:?}", sink.lines);
        assert!(job_state.matchers.is_empty());
        assert_eq!(sink.issues.len(), 1);
        let removed = format!("##[debug]Removed matchers: '{owner}'");
        assert!(sink.lines.contains(&removed), "{:?}", sink.lines);
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_matcher_file_without_a_value_changes_nothing() {
    for contents in ["", "\u{feff}", " \n", "null"] {
        let fixture = fixture();
        let body = body(|_| {});
        let mut contexts = fixture.contexts(&body);
        let ws = setup_matcher_repo(&fixture, &mut contexts);
        fs::write(ws.join("m.json"), contents).unwrap();
        fixture.answer(
            "run",
            "::add-matcher::m.json\n::remove-matcher::m.json\n",
            0,
        );
        let mut job_state = job(&body);
        let mut sink = DebugLines::default();
        let ran = run_with_log(&fixture, &mut job_state, &mut contexts, &mut sink).await;
        assert!(!ran.command_failed, "{contents:?}: {:?}", sink.lines);
        assert!(job_state.matchers.is_empty());
    }
}

/// A `PATH` that holds `sh`, and `bash` when `with_bash` asks for it.
#[cfg(windows)]
fn make_hook_shell_bin(_root: &Path, _with_bash: bool) -> String {
    shell_path()
}

/// A `PATH` that holds `sh`, and `bash` only when `with_bash` asks for it.
#[cfg(unix)]
fn make_hook_shell_bin(root: &Path, with_bash: bool) -> String {
    let bin = root.join("hook_bin");
    assert!(fs::create_dir_all(&bin).is_ok());
    let sh_link = bin.join("sh");
    assert!(symlink("/bin/sh", &sh_link).is_ok());
    if with_bash {
        let fake_bash = bin.join("bash");
        assert!(fs::write(&fake_bash, "#!/bin/sh\nexec /bin/sh \"$@\"\n").is_ok());
        assert!(fs::set_permissions(&fake_bash, Permissions::from_mode(0o755)).is_ok());
    }
    bin.to_string_lossy().into_owned()
}

/// A client whose every request fails, so no test downloads a runtime.
fn offline_client() -> reqwest::Client {
    let nowhere = reqwest::Proxy::all("http://127.0.0.1:1").unwrap();
    reqwest::Client::builder().proxy(nowhere).build().unwrap()
}

async fn exec_hook(
    host: &HookHost<'_>,
    job_state: &mut Job<'_>,
    spec: HookSpec<'_>,
    contexts: &mut JobContexts,
    sink: &mut DebugLines,
) -> Ran {
    let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
    let never = pin!(async move {
        let _ = rx.await;
    });
    let mut cancel = Cancel::new(never);
    run_hook(host, job_state, spec, contexts, &mut cancel, sink).await
}

#[tokio::test]
async fn run_hook_sh_processes_files_commands_masks_and_warnings() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let root = fixture
        .directories
        .work
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let bin_path = make_hook_shell_bin(&root, true);
    let ws = PathBuf::from(&fixture.workspace);
    assert!(fs::create_dir_all(ws.join("src")).is_ok());
    let hook_path = root.join("started.sh");
    let hook_body = format!(
        "test -f \"$GITHUB_EVENT_PATH\" || exit 11\n\
         printf 'FROM_HOOK=ok\\n' >> \"$GITHUB_ENV\"\n\
         printf '/hook/bin\\n' >> \"$GITHUB_PATH\"\n\
         printf '::add-mask::hook-sec\\n'\n\
         printf 'leak=hook-sec\\n'\n\
         printf '::warning file=%s/src/a.rs,line=4::hook warn\\n' '{}'\n",
        ws.display()
    );
    assert!(fs::write(&hook_path, hook_body).is_ok());
    let env = vec![("PATH".to_owned(), bin_path)];
    let host = HookHost {
        directories: &fixture.directories,
        cwd: &root.to_string_lossy(),
        env: &env,
        waits: WAITS,
        node_locks: &NodeLocks::default(),
        http_client: &offline_client(),
        pause: |_| Duration::ZERO,
    };
    let mut sink = DebugLines::default();
    let hook_str = hook_path.to_string_lossy().into_owned();
    let ran = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Pre,
            path: &hook_str,
            step_id: "11111111-1111-1111-1111-111111111111",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    assert_eq!(ran.outcome, Outcome::Succeeded, "{:?}", sink.lines);
    assert_eq!(
        sink.lines.first().map(String::as_str),
        Some("A job started hook has been configured by the self-hosted runner administrator")
    );
    assert!(sink.lines.iter().any(|l| l.starts_with("##[group]Run '")));
    assert!(
        sink.lines
            .iter()
            .any(|l| l.ends_with(" --noprofile --norc -e -o pipefail {0}")),
        "{:?}",
        sink.lines
    );
    assert!(
        sink.lines.iter().any(|l| l == "leak=***"),
        "{:?}",
        sink.lines
    );
    assert_eq!(sink.issues.len(), 1);
    assert_eq!(sink.issues[0].file.as_deref(), Some("src/a.rs"));
    assert_eq!(
        job_state.env,
        vec![("FROM_HOOK".to_owned(), "ok".to_owned())]
    );
    assert_eq!(job_state.prepend_path, vec!["/hook/bin".to_owned()]);
}

#[tokio::test]
async fn run_hook_rejects_missing_files_and_unsupported_extensions() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let root = fixture
        .directories
        .work
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let env = vec![("PATH".to_owned(), "/bin".to_owned())];
    let host = HookHost {
        directories: &fixture.directories,
        cwd: &root.to_string_lossy(),
        env: &env,
        waits: WAITS,
        node_locks: &NodeLocks::default(),
        http_client: &offline_client(),
        pause: |_| Duration::ZERO,
    };
    let mut sink = DebugLines::default();
    let missing = root.join("nope.sh").to_string_lossy().into_owned();
    let ran_missing = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Post,
            path: &missing,
            step_id: "22222222-2222-2222-2222-222222222222",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    assert_eq!(
        ran_missing.outcome,
        Outcome::Error("File doesn't exist".to_owned())
    );

    let bad_ext = root.join("hook.txt");
    assert!(fs::write(&bad_ext, "echo hi\n").is_ok());
    let bad_str = bad_ext.to_string_lossy().into_owned();
    let ran_bad = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Pre,
            path: &bad_str,
            step_id: "33333333-3333-3333-3333-333333333333",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    assert_eq!(
        ran_bad.outcome,
        Outcome::Error(format!(
            "{bad_str} is not a valid path to a script. Make sure it ends in '.sh', '.ps1' or '.js'."
        ))
    );
}

/// The variable that once chose another version changes nothing.
#[tokio::test]
async fn run_hook_js_always_runs_on_node24() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let root = fixture
        .directories
        .work
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);

    let externals = &fixture.directories.externals;
    let node = install_node(externals);
    let lib = node.ancestors().nth(2).unwrap().join("lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("libgcc_s.so.1"), "").unwrap();
    fs::create_dir_all(externals.join("node20/bin")).unwrap();
    fs::copy(&node, externals.join("node20/bin/node")).unwrap();
    let js_hook = root.join("hook.js");
    fs::write(&js_hook, "echo \"libraries=$LD_LIBRARY_PATH\"\n").unwrap();
    let js_str = js_hook.to_string_lossy().into_owned();

    let env = vec![
        ("PATH".to_owned(), shell_path()),
        (
            "ACTIONS_RUNNER_FORCE_INTERNAL_NODE_VERSION".to_owned(),
            "node20".to_owned(),
        ),
    ];
    let host = HookHost {
        directories: &fixture.directories,
        cwd: &root.to_string_lossy(),
        env: &env,
        waits: WAITS,
        node_locks: &NodeLocks::default(),
        http_client: &offline_client(),
        pause: |_| Duration::ZERO,
    };
    let mut sink = DebugLines::default();
    let ran = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Pre,
            path: &js_str,
            step_id: "44444444-4444-4444-4444-444444444444",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    assert_eq!(ran.outcome, Outcome::Succeeded, "{:?}", sink.lines);
    let mut expected = vec![format!("shell: {} {{0}}", node.display())];
    if cfg!(unix) {
        expected.push(format!("libraries=/usr/lib:/lib:{}", lib.display()));
    }
    for line in expected {
        assert!(sink.lines.contains(&line), "{line}: {:?}", sink.lines);
    }
    let ran = |line: &String| line.starts_with("libraries=");
    assert!(sink.lines.iter().any(ran), "{:?}", sink.lines);
}

/// A runtime of another version is not good enough for a hook, and it stays
/// in place when the right one cannot be downloaded.
#[tokio::test]
async fn run_hook_js_gets_the_runtime_like_an_action_does() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let root = fixture.directories.work.parent().unwrap().to_path_buf();
    let node = install_node(&fixture.directories.externals);
    let marker = node.ancestors().nth(2).unwrap().join(".completed");
    fs::write(marker, "").unwrap();
    let before = fs::read(&node).unwrap();
    let js_hook = root.join("hook.js");
    fs::write(&js_hook, "echo ran\n").unwrap();
    let js_str = js_hook.to_string_lossy().into_owned();
    let env = vec![("PATH".to_owned(), shell_path())];
    let host = HookHost {
        directories: &fixture.directories,
        cwd: &root.to_string_lossy(),
        env: &env,
        waits: WAITS,
        node_locks: &NodeLocks::default(),
        http_client: &offline_client(),
        pause: |_| Duration::ZERO,
    };
    let mut sink = DebugLines::default();
    let ran = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Pre,
            path: &js_str,
            step_id: "77777777-7777-7777-7777-777777777777",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    let Outcome::Error(message) = &ran.outcome else {
        panic!("the hook ran: {:?} {:?}", ran.outcome, sink.lines);
    };
    assert!(message.contains("https://nodejs.org/dist/"), "{message}");
    assert!(!sink.lines.contains(&"ran".to_owned()), "{:?}", sink.lines);
    assert_eq!(fs::read(&node).unwrap(), before);
}

#[tokio::test]
async fn run_hook_failing_script_still_processes_env_file() {
    let fixture = fixture();
    let body = body(|_| {});
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let root = fixture
        .directories
        .work
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let bin_path = make_hook_shell_bin(&root, false);
    let env = vec![("PATH".to_owned(), bin_path)];
    let host = HookHost {
        directories: &fixture.directories,
        cwd: &root.to_string_lossy(),
        env: &env,
        waits: WAITS,
        node_locks: &NodeLocks::default(),
        http_client: &offline_client(),
        pause: |_| Duration::ZERO,
    };
    let mut sink = DebugLines::default();
    let fail_sh = root.join("fail.sh");
    assert!(
        fs::write(
            &fail_sh,
            "printf 'AFTER_FAIL=kept\\n' >> \"$GITHUB_ENV\"\nexit 7\n"
        )
        .is_ok()
    );
    let fail_str = fail_sh.to_string_lossy().into_owned();
    let ran_fail = exec_hook(
        &host,
        &mut job_state,
        HookSpec {
            stage: HookStage::Pre,
            path: &fail_str,
            step_id: "66666666-6666-6666-6666-666666666666",
        },
        &mut contexts,
        &mut sink,
    )
    .await;
    assert_eq!(ran_fail.outcome, Outcome::Failed(7));
    assert!(
        job_state
            .env
            .contains(&("AFTER_FAIL".to_owned(), "kept".to_owned())),
        "{:?}",
        job_state.env
    );
}

#[tokio::test(flavor = "current_thread")]
async fn host_script_runs_without_docker_and_handles_files_and_workdir() {
    let fixture = fixture();
    let sub = Path::new(&fixture.workspace).join("sub");
    assert!(fs::create_dir_all(&sub).is_ok());
    let tool_dir = fixture.fake.join("host_tools");
    assert!(fs::create_dir_all(&tool_dir).is_ok());
    let tool = tool_dir.join("hello-tool");
    assert!(fs::write(&tool, "#!/bin/sh\necho from-added-path\n").is_ok());
    assert!(fs::set_permissions(&tool, Permissions::from_mode(0o755)).is_ok());

    let body = body(|message| {
        message["steps"] = json!([
            {
                "type": "action",
                "id": "11111111-1111-1111-1111-111111111111",
                "contextName": "s1",
                "condition": "always()",
                "reference": { "type": "script" },
                "inputs": { "type": 2, "map": [
                    { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": format!(
                        "pwd\necho 'MY_ENV=host_val' >> \"$GITHUB_ENV\"\necho 'ans=ok' >> \"$GITHUB_OUTPUT\"\necho '{}' >> \"$GITHUB_PATH\"\n",
                        tool_dir.display()
                    ) } },
                    { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "sh" } },
                    { "Key": { "type": 0, "lit": "workingDirectory" }, "Value": { "type": 0, "lit": "sub" } }
                ]}
            },
            {
                "type": "action",
                "id": "22222222-2222-2222-2222-222222222222",
                "contextName": "s2",
                "condition": "always()",
                "reference": { "type": "script" },
                "inputs": { "type": 2, "map": [
                    { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 3, "expr": "format('echo {0}:{1}; hello-tool', env.MY_ENV, steps.s1.outputs.ans)" } },
                    { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "sh" } }
                ]}
            }
        ]);
    });
    let mut contexts = fixture.contexts(&body);
    let mut job_state = job(&body);
    let cwd = fixture.directories.work.to_string_lossy().into_owned();
    let env = [("PATH".to_owned(), shell_path())];
    let host = Host {
        docker: "",
        directories: &fixture.directories,
        container: None,
        id: None,
        runtime_path: None,
        cwd: &cwd,
        env: &env,
        waits: WAITS,
    };

    let ran1 = run_step_with_host(&host, &mut job_state, &body.steps[0], &mut contexts).await;
    assert_eq!(ran1.0.outcome, Outcome::Succeeded);
    assert!(
        ran1.1.lines.iter().any(|l| l.ends_with("/sub")),
        "{:?}",
        ran1.1.lines
    );

    contexts.clear_env();
    for (k, v) in &job_state.env {
        contexts.set_env(k, v);
    }
    let ran2 = run_step_with_host(&host, &mut job_state, &body.steps[1], &mut contexts).await;
    assert_eq!(ran2.0.outcome, Outcome::Succeeded);
    assert!(
        ran2.1.lines.iter().any(|l| l == "host_val:ok"),
        "{:?}",
        ran2.1.lines
    );
    assert!(
        ran2.1.lines.iter().any(|l| l == "from-added-path"),
        "{:?}",
        ran2.1.lines
    );
}
