//! Expected values are worked out by hand from the rules in the module
//! documentation and in the documentation of [`run`]. The programs are
//! `sh` scripts in a temporary directory.

use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::time::Instant;

use rustix::process::test_kill_process;
use tempfile::TempDir;

use super::*;

/// A bound on every run, far above the waits of the tests.
const LIMIT: Duration = Duration::from_secs(10);

fn short() -> Waits {
    Waits {
        interrupt: Duration::from_millis(300),
        terminate: Duration::from_millis(300),
        streams: Duration::from_millis(300),
    }
}

/// A temporary directory with `script.sh` holding `body`.
fn script(body: &str) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("script.sh");
    std::fs::write(&path, body).expect("write the script");
    (dir, path)
}

/// What a run gave: its end and its lines.
struct Ran {
    ended: Result<Ended, ProcessError>,
    stdout: Vec<String>,
    stderr: Vec<String>,
}

/// Runs `sh` with `arguments` in `dir`.
async fn run_in(
    dir: &Path,
    arguments: &str,
    env: &[(String, String)],
    cancel: Option<&mut Cancel<'_>>,
) -> Ran {
    let command = Command {
        program: "/bin/sh",
        arguments,
        directory: dir,
        env,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ended = {
        let mut line = |stream, text| match stream {
            Stream::Stdout => stdout.push(text),
            Stream::Stderr => stderr.push(text),
        };
        tokio::time::timeout(LIMIT, run(&command, short(), cancel, &mut line))
            .await
            .expect("the run ends within the limit")
    };
    Ran {
        ended,
        stdout,
        stderr,
    }
}

/// Runs `body` as a script with a `PATH` and no other variable.
async fn run_script(body: &str, cancel: Option<&mut Cancel<'_>>) -> Ran {
    let (dir, path) = script(body);
    let env = [pair("PATH", "/usr/bin:/bin")];
    let arguments = path.to_str().expect("a UTF-8 path").to_owned();
    run_in(dir.path(), &arguments, &env, cancel).await
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

/// The variables of `lines` whose names are in `names`, as `NAME=value`.
fn variables(lines: &[String], names: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = lines
        .iter()
        .filter(|line| {
            names
                .iter()
                .any(|name| line.starts_with(&format!("{name}=")))
        })
        .cloned()
        .collect();
    found.sort();
    found
}

/// Ends the process `id` a script left behind.
fn end_left(id: &str) {
    let pid = id
        .parse::<i32>()
        .ok()
        .and_then(Pid::from_raw)
        .expect("a process id");
    // The process may have ended by itself.
    let _ = kill_process(pid, Signal::KILL);
}

#[tokio::test]
async fn the_process_gets_the_split_arguments_the_directory_and_only_the_given_environment() {
    let (dir, path) = script("for a in \"$@\"; do echo \"arg:$a\"; done\npwd -P\nenv\n");
    let directory = dir.path().canonicalize().expect("a real path");
    let env = [pair("PATH", "/usr/bin:/bin"), pair("KEEP", "1 2")];
    let arguments = format!("{} \"a b\" c\\\"d \"\"", path.display());
    let ran = run_in(&directory, &arguments, &env, None).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(0));
    assert_eq!(ran.stdout[..3], ["arg:a b", "arg:c\"d", "arg:"]);
    assert_eq!(ran.stdout[3], directory.display().to_string());
    assert_eq!(
        variables(
            &ran.stdout,
            &["PATH", "KEEP", "GITHUB_ACTIONS", "CI", "HOME"]
        ),
        [
            "CI=true",
            "GITHUB_ACTIONS=true",
            "KEEP=1 2",
            "PATH=/usr/bin:/bin"
        ]
    );
}

#[tokio::test]
async fn a_given_ci_is_kept_and_github_actions_is_always_true() {
    let (dir, path) = script("env\n");
    let env = [
        pair("PATH", "/usr/bin:/bin"),
        pair("CI", "false"),
        pair("GITHUB_ACTIONS", "false"),
    ];
    let arguments = path.to_str().expect("a UTF-8 path").to_owned();
    let ran = run_in(dir.path(), &arguments, &env, None).await;
    assert_eq!(
        variables(&ran.stdout, &["CI", "GITHUB_ACTIONS"]),
        ["CI=false", "GITHUB_ACTIONS=true"]
    );
}

#[tokio::test]
async fn the_standard_input_is_closed() {
    let ran = run_script("cat\necho done\n", None).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(0));
    assert_eq!(ran.stdout, ["done"]);
}

#[tokio::test]
async fn each_line_comes_with_its_stream_and_empty_and_unended_lines_are_kept() {
    let ran = run_script("printf 'a\\n\\nb'\nprintf 'e1\\r\\ne2\\n' >&2\n", None).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(0));
    assert_eq!(ran.stdout, ["a", "", "b"]);
    assert_eq!(ran.stderr, ["e1", "e2"]);
}

#[tokio::test]
async fn the_exit_code_is_returned_and_a_signal_gives_128_plus_its_number() {
    let exited = run_script("exit 3\n", None).await;
    assert_eq!(exited.ended.expect("a run"), Ended::Exited(3));
    let terminated = run_script("kill -TERM $$\n", None).await;
    assert_eq!(terminated.ended.expect("a run"), Ended::Exited(128 + 15));
    let killed = run_script("kill -KILL $$\n", None).await;
    assert_eq!(killed.ended.expect("a run"), Ended::Exited(128 + 9));
}

#[tokio::test]
async fn a_process_that_cannot_start_names_the_program_the_directory_and_the_reason() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let missing = Command {
        program: "/nonexistent/openrunner-docker",
        arguments: "version",
        directory: dir.path(),
        env: &[],
    };
    let error = run(&missing, short(), None, &mut |_, _| {})
        .await
        .expect_err("no program");
    assert_eq!(
        error.to_string(),
        format!(
            "An error occurred trying to start process '/nonexistent/openrunner-docker' with working directory '{}'. No such file or directory",
            dir.path().display()
        )
    );
    let gone = Command {
        program: "/bin/sh",
        arguments: "-c true",
        directory: &dir.path().join("gone"),
        env: &[],
    };
    let error = run(&gone, short(), None, &mut |_, _| {})
        .await
        .expect_err("no directory");
    assert_eq!(
        error.to_string(),
        format!(
            "An error occurred trying to start process '/bin/sh' with working directory '{}'. No such file or directory",
            dir.path().join("gone").display()
        )
    );
}

/// A script that writes `ready`, makes the file `ready`, then loops until a
/// signal ends it.
fn looping(traps: &str) -> String {
    format!("{traps}\necho ready\n: > ready\nwhile :; do sleep 0.05; done\n")
}

/// Runs `body` with a cancel that fires once `due` holds for the directory
/// of the script, so a slow start of the script changes nothing. The time
/// is the one from the cancel to the end of the run.
async fn canceled_once(body: &str, due: impl Fn(&Path) -> bool) -> (Ran, Duration) {
    let (dir, path) = script(body);
    let fired = Cell::new(None);
    let mut signal = pin!(async {
        while !due(dir.path()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        fired.set(Some(Instant::now()));
    });
    let mut cancel = Cancel::new(signal.as_mut());
    let env = [pair("PATH", "/usr/bin:/bin")];
    let arguments = path.to_str().expect("a UTF-8 path");
    let ran = run_in(dir.path(), arguments, &env, Some(&mut cancel)).await;
    let fired: Instant = fired.get().expect("the cancel fired");
    (ran, fired.elapsed())
}

fn is_ready(dir: &Path) -> bool {
    dir.join("ready").exists()
}

/// Whether the process that wrote its id to the file `pid` is gone.
fn has_exited(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("pid"))
        .ok()
        .and_then(|text| text.strip_suffix('\n')?.parse().ok())
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process(pid).is_err())
}

fn soon() -> impl Future<Output = ()> {
    tokio::time::sleep(Duration::from_millis(200))
}

#[tokio::test]
async fn a_cancel_sends_sigint_and_the_run_ends_canceled() {
    let body = looping("trap 'echo int; exit 0' INT\ntrap 'echo term; exit 0' TERM");
    let (ran, _) = canceled_once(&body, is_ready).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert_eq!(ran.stdout, ["ready", "int"]);
}

#[tokio::test]
async fn sigterm_follows_a_sigint_that_does_not_end_the_process() {
    let body = looping("trap 'echo int' INT\ntrap 'echo term; exit 0' TERM");
    let (ran, elapsed) = canceled_once(&body, is_ready).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert_eq!(ran.stdout, ["ready", "int", "term"]);
    assert!(elapsed >= short().interrupt, "{elapsed:?}");
}

#[tokio::test]
async fn sigkill_follows_sigint_and_sigterm_that_do_not_end_the_process() {
    let body = looping("trap 'echo int' INT\ntrap 'echo term' TERM");
    let (ran, elapsed) = canceled_once(&body, is_ready).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert_eq!(ran.stdout, ["ready", "int", "term"]);
    assert!(
        elapsed >= short().interrupt + short().terminate,
        "{elapsed:?}"
    );
}

#[tokio::test]
async fn a_cancel_that_fired_in_an_earlier_run_stops_the_next_process_as_it_starts() {
    let body = looping("trap 'exit 0' INT");
    let mut signal = pin!(soon());
    let mut cancel = Cancel::new(signal.as_mut());
    let first = run_script(&body, Some(&mut cancel)).await;
    assert_eq!(first.ended.expect("a run"), Ended::Canceled);
    let started = Instant::now();
    let next = run_script(&body, Some(&mut cancel)).await;
    let elapsed = started.elapsed();
    assert_eq!(next.ended.expect("a run"), Ended::Canceled);
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[tokio::test]
async fn a_cancel_that_fires_after_the_exit_still_ends_the_run_canceled() {
    // The background process holds both streams open past the exit.
    let body = "sleep 3 &\necho $! >&2\necho $$ > pid\nexit 0\n";
    let (ran, _) = canceled_once(body, has_exited).await;
    end_left(&ran.stderr[0]);
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
}

#[tokio::test]
async fn output_still_open_after_the_exit_is_read_for_the_wait_and_then_dropped() {
    let started = Instant::now();
    let ran = run_script("sleep 3 &\necho $!\nexit 7\n", None).await;
    let elapsed = started.elapsed();
    end_left(&ran.stdout[0]);
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(7));
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn on_linux_the_process_gets_its_oom_score() {
    let (dir, path) = script("sleep 0.3\ncat /proc/$$/oom_score_adj\n");
    let arguments = path.to_str().expect("a UTF-8 path").to_owned();
    let given = [
        pair("PATH", "/usr/bin:/bin"),
        pair("PIPELINE_JOB_OOMSCOREADJ", "321"),
    ];
    let ran = run_in(dir.path(), &arguments, &given, None).await;
    assert_eq!(ran.stdout, ["321"]);
    let ran = run_in(
        dir.path(),
        &arguments,
        &[pair("PATH", "/usr/bin:/bin")],
        None,
    )
    .await;
    assert_eq!(ran.stdout, ["500"]);
}

#[tokio::test]
async fn run_with_stdin_delivers_bytes_then_closes_stdin() {
    let (dir, path) = script("cat; echo ':eof'\n");
    let env = [pair("PATH", "/usr/bin:/bin")];
    let cmd = Command {
        program: "/bin/sh",
        arguments: &path.to_string_lossy(),
        directory: dir.path(),
        env: &env,
    };
    let mut out = Vec::new();
    let ended = run_with_stdin(
        &cmd,
        short(),
        Some(b"secret-pw"),
        None,
        &mut |stream, text| {
            if stream == Stream::Stdout {
                out.push(text);
            }
        },
    )
    .await;
    assert!(matches!(ended, Ok(Ended::Exited(0))), "{ended:?}");
    assert_eq!(out, vec!["secret-pw:eof"]);
}
