//! Runs programs through the helper process of the `openrunner` binary and
//! checks what they get, how they end and what they leave behind.
#![cfg(windows)]
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::{Duration, Instant};

use openrunner_windows::process::{end, list};
use openrunner_worker::process::{Cancel, Command, Ended, ProcessError, Stream, Waits, run};
use openrunner_worker::step_host;
use tempfile::TempDir;

/// A bound on every run, far above the waits of the tests.
const LIMIT: Duration = Duration::from_secs(60);

/// Far longer than a program needs to end by itself.
const LONG: Duration = Duration::from_secs(30);

const WAITS: Waits = Waits {
    interrupt: LONG,
    terminate: LONG,
    streams: LONG,
};

/// What a run gave: its end, its lines and how long it took.
struct Ran {
    ended: Result<Ended, ProcessError>,
    stdout: Vec<String>,
    stderr: Vec<String>,
    elapsed: Duration,
}

fn system(program: &str) -> String {
    let root = std::env::var("SystemRoot").expect("the directory of the system");
    format!("{root}\\System32\\{program}")
}

fn powershell() -> String {
    system("WindowsPowerShell\\v1.0\\powershell.exe")
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

/// The variables that the programs of the system need.
fn environment() -> Vec<(String, String)> {
    ["SystemRoot", "Path", "PATHEXT", "TEMP"]
        .iter()
        .map(|name| pair(name, &std::env::var(name).expect("a variable")))
        .collect()
}

async fn run_command(command: &Command<'_>, waits: Waits, cancel: Option<&mut Cancel<'_>>) -> Ran {
    step_host::start_through(PathBuf::from(env!("CARGO_BIN_EXE_openrunner")));
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let started = Instant::now();
    let ended = {
        let mut line = |stream, text| match stream {
            Stream::Stdout => stdout.push(text),
            Stream::Stderr => stderr.push(text),
        };
        tokio::time::timeout(LIMIT, run(command, waits, cancel, &mut line))
            .await
            .expect("the run ends within the limit")
    };
    Ran {
        ended,
        stdout,
        stderr,
        elapsed: started.elapsed(),
    }
}

/// Runs `program` in `dir`.
async fn run_in(
    dir: &Path,
    program: &str,
    arguments: &str,
    waits: Waits,
    cancel: Option<&mut Cancel<'_>>,
) -> Ran {
    let command = Command {
        program,
        arguments,
        directory: dir,
        env: &environment(),
    };
    run_command(&command, waits, cancel).await
}

/// Runs `program` in a directory of its own.
async fn run_program(program: &str, arguments: &str) -> Ran {
    let dir = temporary();
    run_in(dir.path(), program, arguments, WAITS, None).await
}

fn temporary() -> TempDir {
    tempfile::tempdir().expect("a temporary directory")
}

/// The arguments that make PowerShell run `script`. Its modules are loaded
/// by their paths, because the search for a command reads every module of the
/// machine and can take half a minute.
fn script(script: &str) -> String {
    let modules = ["Management", "Utility"]
        .map(|name| format!("Import-Module $PSHOME\\Modules\\Microsoft.PowerShell.{name}; "))
        .concat();
    format!("-NoProfile -Command \"{modules}{script}\"")
}

/// A batch file `name` in a directory whose name has a space.
fn batch(name: &str, body: &str) -> (TempDir, String) {
    let dir = tempfile::Builder::new()
        .prefix("with space ")
        .tempdir()
        .expect("a temporary directory");
    let path = dir.path().join(name);
    std::fs::write(&path, body).expect("write the script");
    let path = path.to_str().expect("a UTF-8 path").to_owned();
    (dir, path)
}

/// Runs `text` with PowerShell and cancels it once it made the file `ready`.
async fn canceled(text: &str, waits: Waits) -> (Ran, TempDir) {
    let dir = temporary();
    let ready = dir.path().join("ready");
    let mut signal = pin!(exists(&ready));
    let mut cancel = Cancel::new(signal.as_mut());
    let ran = run_in(
        dir.path(),
        &powershell(),
        &script(text),
        waits,
        Some(&mut cancel),
    )
    .await;
    (ran, dir)
}

async fn exists(path: &Path) {
    while !path.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn read_pid(dir: &TempDir, name: &str) -> u32 {
    let text = std::fs::read_to_string(dir.path().join(name)).expect("a process id file");
    text.trim().parse().expect("a process id")
}

fn runs(pid: u32) -> bool {
    let listed = list().expect("the processes");
    listed.iter().any(|process| process.pid == pid)
}

/// Whether the process `pid` leaves the list, where an ended one stays for a
/// moment.
async fn ends(pid: u32) -> bool {
    let gone = async {
        while runs(pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), gone)
        .await
        .is_ok()
}

#[tokio::test]
async fn the_console_of_a_program_is_utf_8() {
    let text = "[string][char]0xE7 + [char]0x11F + [char]0x20AC";
    let ran = run_program(&powershell(), &script(text)).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(0));
    assert_eq!(ran.stdout, ["çğ€"]);
}

#[tokio::test]
async fn the_argument_text_reaches_the_program_unchanged() {
    let (_dir, path) = batch("a.cmd", "@echo off\r\necho ran ç\r\nexit /b 3\r\n");
    let arguments = format!("/D /E:ON /V:OFF /S /C \"CALL \"{path}\"\"");
    let ran = run_program(&system("cmd.exe"), &arguments).await;
    assert_eq!(
        ran.ended.expect("a run"),
        Ended::Exited(3),
        "{:?}",
        ran.stderr
    );
    assert_eq!(ran.stdout, ["ran ç"]);
    // The shell writes everything after its echo as it got it.
    let ran = run_program(&system("cmd.exe"), "/D /C echo  \"a b\" \\\"c\\ d\\\\").await;
    assert_eq!(ran.stdout, [" \"a b\" \\\"c\\ d\\\\"]);
}

#[tokio::test]
async fn a_batch_file_runs_as_the_program() {
    let (_dir, path) = batch("p.cmd", "@echo off\r\necho [%~1] [%~2]\r\n");
    let ran = run_program(&path, "\"a b\" c").await;
    assert_eq!(
        ran.ended.expect("a run"),
        Ended::Exited(0),
        "{:?}",
        ran.stderr
    );
    assert_eq!(ran.stdout, ["[a b] [c]"]);
}

/// The path of a script holds the name of a directory that somebody else may
/// have chosen, and `&` is a letter like any other in a name.
#[tokio::test]
async fn the_name_of_a_directory_cannot_start_a_command() {
    let dir = temporary();
    let named = dir.path().join("a & echo out & b");
    std::fs::create_dir(&named).expect("a directory");
    let path = named.join("s.cmd");
    std::fs::write(&path, "@echo off\r\necho in\r\nexit /b 3\r\n").expect("write the script");
    let path = path.to_str().expect("a UTF-8 path");
    let arguments = format!("/D /E:ON /V:OFF /S /C \"CALL \"{path}\"\"");
    for ran in [
        run_in(&named, &system("cmd.exe"), &arguments, WAITS, None).await,
        run_in(&named, path, "", WAITS, None).await,
    ] {
        assert_eq!(ran.stdout, ["in"], "{:?}", ran.stderr);
        assert_eq!(ran.ended.expect("a run"), Ended::Exited(3));
    }
}

#[tokio::test]
async fn every_exit_code_comes_back() {
    for (code, expected) in [("0", 0), ("300", 300), ("-1073741819", -1_073_741_819)] {
        let ran = run_program(&system("cmd.exe"), &format!("/D /C exit {code}")).await;
        assert_eq!(ran.ended.expect("a run"), Ended::Exited(expected));
    }
}

#[tokio::test]
async fn the_environment_is_the_given_one_cut_at_zero_characters() {
    let dir = temporary();
    let mut env = environment();
    env.extend([
        pair("ci", "false"),
        pair("Kept\0name", "value\0rest"),
        pair(" ", "blank"),
        pair("\0", "empty"),
    ]);
    let command = Command {
        program: &system("cmd.exe"),
        arguments: "/D /C set",
        directory: dir.path(),
        env: &env,
    };
    let ran = run_command(&command, WAITS, None).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(0));
    for line in ["ci=false", "Kept=value", "GITHUB_ACTIONS=true"] {
        assert!(ran.stdout.iter().any(|found| found == line), "{line}");
    }
    let refused = ["CI=true", " =blank", "=empty", "value\0rest"];
    let wrong = |line: &&String| refused.contains(&line.as_str());
    assert_eq!(ran.stdout.iter().find(wrong), None);
}

#[tokio::test]
async fn the_standard_input_is_closed() {
    let ran = run_program(&system("findstr.exe"), "x").await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(1));
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
}

#[tokio::test]
async fn a_program_that_cannot_start_names_itself_and_the_reason() {
    let dir = temporary();
    let missing = dir.path().join("missing.exe");
    let missing = missing.to_str().expect("a UTF-8 path");
    let gone = dir.path().join("gone");
    let shell = system("cmd.exe");
    let cases = [
        (
            missing,
            dir.path(),
            "The system cannot find the file specified.",
        ),
        (&shell, &gone, "The directory name is invalid."),
    ];
    for (program, directory, reason) in cases {
        let ran = run_in(directory, program, "/D /C exit 0", WAITS, None).await;
        assert_eq!(
            ran.ended.expect_err("no start").to_string(),
            format!(
                "An error occurred trying to start process '{program}' with working directory '{}'. {reason}",
                directory.display()
            )
        );
    }
}

#[tokio::test]
async fn a_cancel_sends_ctrl_c_first() {
    // The shell runs a finally block on Ctrl+C, and not when it is ended.
    let text = "try { Set-Content ready 1; Start-Sleep 50 } \
        finally { [IO.File]::WriteAllText('cleaned', '1') }";
    let (ran, dir) = canceled(text, WAITS).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
    assert!(dir.path().join("cleaned").exists());
}

#[tokio::test]
async fn ctrl_break_and_the_end_of_the_tree_follow_a_ctrl_c_without_effect() {
    // The shell ignores Ctrl+C and hands that on. The program it starts
    // writes its statistics when it gets Ctrl+Break, and runs on.
    let text = "Add-Type -Name Keys -Namespace Test -MemberDefinition \
        '[DllImport(\\\"kernel32\\\")] public static extern bool SetConsoleCtrlHandler(IntPtr h, bool add);'; \
        [void][Test.Keys]::SetConsoleCtrlHandler([IntPtr]::Zero, $true); \
        $p = Start-Process ping '-n 50 127.0.0.1' -NoNewWindow -PassThru; \
        Set-Content own $PID; Set-Content below $p.Id; \
        Start-Sleep 1; Set-Content ready 1; Start-Sleep 50";
    let short = Duration::from_millis(1500);
    let waits = Waits {
        interrupt: short,
        terminate: short,
        streams: LONG,
    };
    let (ran, dir) = canceled(text, waits).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    let statistics = |line: &String| line.contains("Ping statistics");
    assert!(ran.stdout.iter().any(statistics), "{:?}", ran.stdout);
    assert!(ran.elapsed >= short * 2, "{:?}", ran.elapsed);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
    assert!(ends(read_pid(&dir, "own")).await);
    assert!(ends(read_pid(&dir, "below")).await);
}

#[tokio::test]
async fn a_program_outside_the_console_ends_without_the_waits_for_the_keys() {
    let text = "Add-Type -Name Keys -Namespace Test -MemberDefinition \
        '[DllImport(\\\"kernel32\\\")] public static extern bool FreeConsole();'; \
        if (-not [Test.Keys]::FreeConsole()) { exit 1 }; \
        Set-Content ready 1; Start-Sleep 50";
    let (ran, _dir) = canceled(text, WAITS).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
}

/// The program may be in the console already when the cancel comes, and
/// `ping` runs on after Ctrl+Break, so the end can need both waits.
#[tokio::test]
async fn a_cancel_that_fired_before_the_start_ends_the_program() {
    let dir = temporary();
    let mut signal = pin!(std::future::ready(()));
    let mut cancel = Cancel::new(signal.as_mut());
    let short = Duration::from_millis(1500);
    let waits = Waits {
        interrupt: short,
        terminate: short,
        streams: LONG,
    };
    let ran = run_in(
        dir.path(),
        &system("ping.exe"),
        "-n 50 127.0.0.1",
        waits,
        Some(&mut cancel),
    )
    .await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
}

#[tokio::test]
async fn a_cancel_ends_a_program_without_a_console_at_once() {
    let dir = temporary();
    let ready = dir.path().join("ready");
    let text = "CreateObject(\"Scripting.FileSystemObject\").CreateTextFile \"ready\"\r\nWScript.Sleep 50000\r\n";
    std::fs::write(dir.path().join("wait.vbs"), text).expect("write the script");
    let mut signal = pin!(exists(&ready));
    let mut cancel = Cancel::new(signal.as_mut());
    let ran = run_in(
        dir.path(),
        &system("wscript.exe"),
        "//B wait.vbs",
        WAITS,
        Some(&mut cancel),
    )
    .await;
    assert_eq!(ran.ended.expect("a run"), Ended::Canceled);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
}

#[tokio::test]
async fn a_run_that_is_given_up_leaves_no_process() {
    let dir = temporary();
    let ready = dir.path().join("ready");
    let text = "$p = Start-Process ping '-n 50 127.0.0.1' -NoNewWindow -PassThru; \
        Set-Content own $PID; Set-Content below $p.Id; Set-Content ready 1; Start-Sleep 50";
    let (program, arguments) = (powershell(), script(text));
    tokio::select! {
        ran = run_in(dir.path(), &program, &arguments, WAITS, None) => {
            panic!("the run ended by itself: {:?}", ran.stderr)
        }
        () = exists(&ready) => {}
    }
    assert!(ends(read_pid(&dir, "own")).await);
    assert!(ends(read_pid(&dir, "below")).await);
}

/// Starts a program that outlives its shell, with `window` as its options.
async fn left_behind(window: &str, streams: Duration) -> (Ran, u32) {
    let dir = temporary();
    let text = format!(
        "$p = Start-Process ping '-n 40 127.0.0.1' {window} -PassThru; Set-Content below $p.Id; exit 7"
    );
    let waits = Waits { streams, ..WAITS };
    let ran = run_in(dir.path(), &powershell(), &script(&text), waits, None).await;
    (ran, read_pid(&dir, "below"))
}

#[tokio::test]
async fn a_program_left_behind_without_the_output_stays() {
    let (ran, pid) = left_behind("-WindowStyle Hidden", LONG).await;
    // The helper has ended by then, and takes nothing with it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let stayed = runs(pid);
    end(pid).expect("end the program");
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(7));
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
    assert!(stayed);
}

#[tokio::test]
async fn a_program_left_behind_that_holds_the_output_ends_after_the_wait() {
    let wait = Duration::from_millis(1500);
    let (ran, pid) = left_behind("-NoNewWindow", wait).await;
    assert_eq!(ran.ended.expect("a run"), Ended::Exited(7));
    assert!(ran.elapsed >= wait, "{:?}", ran.elapsed);
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
    assert!(ends(pid).await);
}

#[tokio::test]
async fn a_program_that_ends_its_helper_fails_the_run_and_ends_itself() {
    let dir = temporary();
    let text = "Import-Module $PSHOME\\Modules\\CimCmdlets; Set-Content own $PID; \
        $me =Get-CimInstance Win32_Process -Filter ('ProcessId=' + $PID); \
        Stop-Process -Force $me.ParentProcessId; Start-Sleep 50";
    let ran = run_in(dir.path(), &powershell(), &script(text), WAITS, None).await;
    assert!(
        matches!(ran.ended, Err(ProcessError::Wait(_))),
        "{:?}",
        ran.ended
    );
    assert!(ran.elapsed < LONG, "{:?}", ran.elapsed);
    assert!(ends(read_pid(&dir, "own")).await);
}
