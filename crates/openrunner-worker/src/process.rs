//! The processes a job starts.
//!
//! A command is one argument text. It is split into arguments by these
//! rules: a space or a tab outside double quotes ends an argument, a double
//! quote opens or closes a quoted part and is dropped, two double quotes
//! inside a quoted part give one double quote, and backslashes are literal
//! unless a double quote follows them: then each pair gives one backslash,
//! and an odd one makes that double quote literal.
//!
//! A process gets the environment it is given, `GITHUB_ACTIONS=true`, and
//! `CI=true` unless the environment has `CI`. Its standard input is closed.
//! On Linux its OOM score is `PIPELINE_JOB_OOMSCOREADJ` when that
//! holds an integer from -1000 to 1000, else 500. Each line of its output
//! goes to the caller as the line ends; when both streams have lines, the
//! standard error lines go first. Once the process exited, its streams get
//! a wait to close, and output after that wait is not read.
//!
//! On Windows the process gets the argument text as it is and splits it
//! itself, and a console of its own that shows no window. A name or a value
//! of its environment ends at the first zero character, a blank name is left
//! out, and `CI` counts in any case. When a stream is still open after its
//! wait, the processes below the exited one end.

use std::ffi::OsStr;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::{Pin, pin};
use std::process::{ExitStatus, Stdio};
use std::task::{Context, Waker};
use std::time::Duration;

#[cfg(unix)]
use rustix::process::{Pid, Signal, kill_process};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::process::Child;
use tokio::process::{ChildStderr, ChildStdout};

use crate::output::LineReader;
#[cfg(windows)]
use crate::step_host::{Running, start};

/// The bytes one read of an output stream takes at most.
const READ_SIZE: usize = 4096;

/// The creation flag that gives a process a console without a window.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

/// The output stream of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// A process to run.
pub struct Command<'a> {
    /// The program, also the first argument the process gets.
    pub program: &'a str,
    /// The argument text.
    pub arguments: &'a str,
    pub directory: &'a Path,
    /// The environment, before the variables every process gets.
    pub env: &'a [(String, String)],
}

/// The waits of a run.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// From SIGINT to SIGTERM; on Windows from Ctrl+C to Ctrl+Break.
    pub interrupt: Duration,
    /// From SIGTERM or Ctrl+Break to the forced end.
    pub terminate: Duration,
    /// From the exit of the process to the end of its output.
    pub streams: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            interrupt: Duration::from_millis(7500),
            terminate: Duration::from_millis(2500),
            streams: Duration::from_secs(5),
        }
    }
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The exit code; a process a signal ended has 128 plus the signal
    /// number.
    Exited(i32),
    /// The cancel fired before the run ended.
    Canceled,
}

/// Why a run failed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error(
        "An error occurred trying to start process '{program}' with working directory '{directory}'. {reason}"
    )]
    Start {
        program: String,
        directory: String,
        reason: String,
    },
    /// The wait for the exit of the process failed.
    #[error("{0}")]
    Wait(io::Error),
}

/// The signal that cancels runs. Once it fired, it cancels every later run
/// that takes it as the run starts.
pub struct Cancel<'a> {
    signal: Pin<&'a mut (dyn Future<Output = ()> + 'a)>,
    fired: bool,
}

impl<'a> Cancel<'a> {
    /// A cancel that fires when `signal` ends.
    #[must_use]
    pub fn new(signal: Pin<&'a mut (dyn Future<Output = ()> + 'a)>) -> Self {
        Self {
            signal,
            fired: false,
        }
    }

    /// Waits until the signal fires.
    pub(crate) async fn wait(&mut self) {
        if !self.fired {
            self.signal.as_mut().await;
            self.fired = true;
        }
    }

    /// Whether the signal fired, without a wait.
    pub fn fired(&mut self) -> bool {
        if !self.fired {
            let mut context = Context::from_waker(Waker::noop());
            self.fired = self.signal.as_mut().poll(&mut context).is_ready();
        }
        self.fired
    }
}

/// Runs `command` with optional closed/written standard input and gives each output line to `line`.
///
/// # Errors
///
/// [`ProcessError::Start`] when the process could not start, and
/// [`ProcessError::Wait`] when the wait for its exit failed.
pub async fn run_with_stdin(
    command: &Command<'_>,
    waits: Waits,
    stdin_input: Option<&[u8]>,
    mut cancel: Option<&mut Cancel<'_>>,
    line: &mut dyn FnMut(Stream, String),
) -> Result<Ended, ProcessError> {
    #[cfg(unix)]
    let mut running = spawn(command)?;
    #[cfg(windows)]
    let mut running = start(command, stdin_input.is_some()).await?;
    let child = &mut running.child;
    if let Some(bytes) = stdin_input {
        write_stdin(child.stdin.take(), bytes).await?;
    }
    let output = read_output(child.stdout.take(), child.stderr.take(), line);
    let (status, closed) = wait_both(&mut running, waits, cancel.as_deref_mut(), output)
        .await
        .map_err(ProcessError::Wait)?;
    running.finish(closed).await;
    if cancel.is_some_and(Cancel::fired) {
        return Ok(Ended::Canceled);
    }
    Ok(Ended::Exited(exit_code(status)))
}

#[cfg(unix)]
fn exit_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or_else(|| status.into_raw())
}

/// Every process that ended on Windows has an exit code.
#[cfg(windows)]
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

async fn write_stdin(
    stdin: Option<tokio::process::ChildStdin>,
    bytes: &[u8],
) -> Result<(), ProcessError> {
    let Some(mut stdin) = stdin else {
        return Ok(());
    };
    if let Err(err) = stdin.write_all(bytes).await
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(ProcessError::Wait(err));
    }
    if let Err(err) = stdin.shutdown().await
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(ProcessError::Wait(err));
    }
    Ok(())
}

/// Runs `command` and gives each line of its output to `line`.
///
/// With a `cancel` that fires, the process gets SIGINT, SIGTERM after
/// `waits.interrupt` and SIGKILL after `waits.terminate`, each only while
/// it runs, and the run ends as [`Ended::Canceled`] once it exited. On
/// Windows it gets Ctrl+C and Ctrl+Break instead, and at last the process
/// and every process below it are ended.
///
/// # Errors
///
/// [`ProcessError::Start`] when the process could not start, and
/// [`ProcessError::Wait`] when the wait for its exit failed.
pub async fn run(
    command: &Command<'_>,
    waits: Waits,
    cancel: Option<&mut Cancel<'_>>,
    line: &mut dyn FnMut(Stream, String),
) -> Result<Ended, ProcessError> {
    run_with_stdin(command, waits, None, cancel, line).await
}

/// A started program.
#[cfg(unix)]
struct Running {
    child: Child,
}

#[cfg(unix)]
fn spawn(command: &Command<'_>) -> Result<Running, ProcessError> {
    let mut process = prepared(OsStr::new(command.program), command);
    // The wait for the exit closes the standard input.
    let child = process
        .args(split_arguments(command.arguments))
        // A run that is given up leaves no process behind.
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| start_error(command, &error))?;
    lower_priority(&child, command.env);
    Ok(Running { child })
}

/// `program` with the directory and the environment of `command`, and
/// without arguments.
pub(crate) fn prepared(program: &OsStr, command: &Command<'_>) -> tokio::process::Command {
    let mut process = tokio::process::Command::new(program);
    process
        .current_dir(command.directory)
        .env_clear()
        .envs(variables(command.env))
        .env("GITHUB_ACTIONS", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !variables(command.env).any(|(name, _)| is_ci(name)) {
        process.env("CI", "true");
    }
    #[cfg(windows)]
    process.creation_flags(NO_WINDOW);
    process
}

#[cfg(unix)]
fn variables(env: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    env.iter().map(|(name, value)| (&**name, &**value))
}

#[cfg(unix)]
fn is_ci(name: &str) -> bool {
    name == "CI"
}

/// The variables of `env`, each name and value up to its first zero
/// character, without the ones that have a blank name.
#[cfg(windows)]
fn variables(env: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    let cut = |text| str::split(text, '\0').next().unwrap_or_default();
    env.iter()
        .map(move |(name, value)| (cut(name), cut(value)))
        .filter(|(name, _)| !name.trim().is_empty())
}

#[cfg(windows)]
fn is_ci(name: &str) -> bool {
    name.eq_ignore_ascii_case("CI")
}

/// The error of a process that could not start; the reason is the text of
/// the system error.
pub(crate) fn start_error(command: &Command<'_>, error: &io::Error) -> ProcessError {
    let text = error.to_string();
    let reason = error
        .raw_os_error()
        .and_then(|code| text.strip_suffix(&format!(" (os error {code})")))
        .unwrap_or(&text)
        .to_owned();
    ProcessError::Start {
        program: command.program.to_owned(),
        directory: command.directory.display().to_string(),
        reason,
    }
}

#[cfg(target_os = "linux")]
fn lower_priority(child: &Child, env: &[(String, String)]) {
    let Some(id) = child.id() else {
        return;
    };
    let path = format!("/proc/{id}/oom_score_adj");
    if Path::new(&path).exists() {
        // A score that cannot be written leaves the process with the score
        // it has.
        let _ = std::fs::write(&path, oom_score(env).to_string());
    }
}

#[cfg(target_os = "macos")]
fn lower_priority(_: &Child, _: &[(String, String)]) {}

/// The OOM score of the processes.
#[cfg(any(target_os = "linux", test))]
fn oom_score(env: &[(String, String)]) -> i32 {
    env.iter()
        .rev()
        .find(|(name, _)| name == "PIPELINE_JOB_OOMSCOREADJ")
        .and_then(|(_, value)| {
            value
                .trim_matches(|c| matches!(c, '\t'..='\r' | ' '))
                .parse::<i32>()
                .ok()
        })
        .filter(|score| (-1000..=1000).contains(score))
        .unwrap_or(500)
}

/// The exit of `running` and whether `output` ended, whose wait starts once
/// the process exited.
async fn wait_both(
    running: &mut Running,
    waits: Waits,
    cancel: Option<&mut Cancel<'_>>,
    output: impl Future<Output = ()>,
) -> io::Result<(ExitStatus, bool)> {
    let mut output = pin!(output);
    let mut exited = pin!(exit(running, waits, cancel));
    let first = tokio::select! {
        biased;
        () = &mut output => None,
        status = &mut exited => Some(status),
    };
    let Some(status) = first else {
        return Ok((exited.await?, true));
    };
    // Output that is still open after the wait is not read.
    let ended = tokio::time::timeout(waits.streams, output).await;
    Ok((status?, ended.is_ok()))
}

/// The exit of `running`, which a fired `cancel` stops.
async fn exit(
    running: &mut Running,
    waits: Waits,
    cancel: Option<&mut Cancel<'_>>,
) -> io::Result<ExitStatus> {
    let Some(cancel) = cancel else {
        return running.wait().await;
    };
    tokio::select! {
        biased;
        () = cancel.wait() => {}
        status = running.wait() => return status,
    }
    running.stop(waits).await
}

#[cfg(unix)]
impl Running {
    async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// SIGINT, then SIGTERM, then SIGKILL, each after the wait of the one
    /// before ran out.
    async fn stop(&mut self, waits: Waits) -> io::Result<ExitStatus> {
        let child = &mut self.child;
        for (signal, wait) in [
            (Signal::INT, waits.interrupt),
            (Signal::TERM, waits.terminate),
        ] {
            if signalled(child, signal)
                && let Ok(status) = tokio::time::timeout(wait, child.wait()).await
            {
                return status;
            }
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        child.start_kill()?;
        child.wait().await
    }

    /// Nothing is left to do: the processes below an exited one are not
    /// below it any more.
    #[expect(clippy::unused_async, reason = "the caller awaits it on every system")]
    async fn finish(self, _closed: bool) {}
}

/// Whether `signal` was sent to `child`.
#[cfg(unix)]
fn signalled(child: &Child, signal: Signal) -> bool {
    child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .is_some_and(|pid| kill_process(pid, signal).is_ok())
}

/// Ends every process below `root`, each after the ones it started, and
/// then `root`.
///
/// # Errors
///
/// The processes could not be listed, or `root` could not be ended. A
/// process below it that cannot be ended stays.
#[cfg(windows)]
pub(crate) fn end_tree(root: u32) -> io::Result<()> {
    use openrunner_windows::{process, tree};

    let listed = process::list()?;
    let mut ended = Ok(());
    for pid in tree::ending_order(root, &listed) {
        ended = process::end(pid);
    }
    ended
}

/// One output stream and its lines.
struct Pipe<R> {
    source: R,
    lines: LineReader,
    buffer: Box<[u8]>,
}

impl<R> Pipe<R> {
    fn new(source: R) -> Self {
        Self {
            source,
            lines: LineReader::default(),
            buffer: vec![0; READ_SIZE].into_boxed_slice(),
        }
    }
}

/// Gives each line of both streams to `line` until both streams ended.
async fn read_output(
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    line: &mut dyn FnMut(Stream, String),
) {
    let mut stdout = stdout.map(Pipe::new);
    let mut stderr = stderr.map(Pipe::new);
    while stdout.is_some() || stderr.is_some() {
        let (stream, lines) = tokio::select! {
            biased;
            lines = next_lines(&mut stderr) => (Stream::Stderr, lines),
            lines = next_lines(&mut stdout) => (Stream::Stdout, lines),
        };
        for text in lines {
            line(stream, text);
        }
    }
}

/// The lines the next read of `pipe` ends. At the end of the stream, or
/// when it cannot be read, the last line, and `pipe` is closed. A closed
/// pipe has no next read.
async fn next_lines<R: AsyncRead + Unpin>(pipe: &mut Option<Pipe<R>>) -> Vec<String> {
    let Some(open) = pipe else {
        return std::future::pending().await;
    };
    let mut lines = Vec::new();
    match open.source.read(&mut open.buffer).await {
        Ok(read) if read > 0 => open.lines.read(&open.buffer[..read], &mut lines),
        _ => {
            if let Some(closed) = pipe.take() {
                closed.lines.finish(&mut lines);
            }
        }
    }
    lines
}

/// The arguments of `text`.
#[must_use]
pub fn split_arguments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut arguments = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        while chars.get(at).copied().is_some_and(is_blank) {
            at += 1;
        }
        if at == chars.len() {
            break;
        }
        arguments.push(next_argument(&chars, &mut at));
        // The blank that ended the argument.
        at += 1;
    }
    arguments
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// The argument that starts at `at`; `at` ends on the blank after it or
/// at the end.
fn next_argument(chars: &[char], at: &mut usize) -> String {
    let mut argument = String::new();
    let mut quoted = false;
    while let Some(&c) = chars.get(*at) {
        if c == '\\' {
            backslashes(chars, at, &mut argument);
        } else if c == '"' {
            quote(chars, at, &mut argument, &mut quoted);
        } else if is_blank(c) && !quoted {
            break;
        } else {
            argument.push(c);
            *at += 1;
        }
    }
    argument
}

/// A run of backslashes at `at`.
fn backslashes(chars: &[char], at: &mut usize, argument: &mut String) {
    let start = *at;
    while chars.get(*at) == Some(&'\\') {
        *at += 1;
    }
    let count = *at - start;
    if chars.get(*at) != Some(&'"') {
        argument.extend(std::iter::repeat_n('\\', count));
        return;
    }
    argument.extend(std::iter::repeat_n('\\', count / 2));
    if !count.is_multiple_of(2) {
        argument.push('"');
        *at += 1;
    }
}

/// A double quote at `at`.
fn quote(chars: &[char], at: &mut usize, argument: &mut String, quoted: &mut bool) {
    if *quoted && chars.get(*at + 1) == Some(&'"') {
        argument.push('"');
        *at += 1;
    } else {
        *quoted = !*quoted;
    }
    *at += 1;
}

#[cfg(test)]
#[cfg(unix)]
#[path = "process_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "process_split_tests.rs"]
mod split_tests;
