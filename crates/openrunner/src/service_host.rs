//! The service process of Windows. It starts the serving process, writes its
//! output to the log file and starts it again when it ends too early or wants
//! to run a new version.

use std::io::{self, BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use openrunner_windows::{process, service};

use crate::hosted::{RESTART, SERVE};
use crate::log_file::{LIMIT, LogFile};

/// The command that starts this process.
pub const COMMAND: &str = "service";

/// The process starts without a console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The wait before a process that failed is started again.
const RETRY: Duration = Duration::from_secs(5);

/// The time that the process has to end its jobs and close its connections.
const STOP_LIMIT: Duration = Duration::from_secs(90);

/// The wait for the last lines of a process that ended.
const LAST_LINES: Duration = Duration::from_secs(5);

/// What the service manager is told to wait, in milliseconds: longer than
/// [`STOP_LIMIT`] and [`LAST_LINES`].
const STOP_HINT: u32 = 100_000;

enum Event {
    /// The service has to end.
    Stop,
    Exited(io::Result<ExitStatus>),
}

/// Serves until the service manager stops the service. In a process that it
/// did not start, the end of the standard input is the stop.
///
/// # Errors
///
/// The service manager could not be reached, or the service could not run.
pub fn run(config_path: &Path) -> io::Result<()> {
    let (events, seen) = mpsc::channel();
    let host = Host {
        log_path: log_path(config_path),
        events: events.clone(),
        seen,
    };
    let work: service::Work = Box::new(move || host.serve_and_tell());
    let stop = events.clone();
    let stopper = Box::new(move || {
        let _ = stop.send(Event::Stop);
    });
    let Some(work) = service::run(work, stopper, STOP_HINT)? else {
        return Ok(());
    };
    thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        let _ = events.send(Event::Stop);
    })?;
    if work() {
        return Ok(());
    }
    Err(io::Error::other("the service could not run"))
}

/// `logs\openrunner.log` beside the config file.
fn log_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name("logs").join("openrunner.log")
}

/// How a serving process ended.
struct Ended {
    status: ExitStatus,
    /// The end was asked for.
    stopped: bool,
}

struct Host {
    log_path: PathBuf,
    events: Sender<Event>,
    seen: Receiver<Event>,
}

/// A started process, with the input whose end stops it.
struct Serving {
    input: Option<ChildStdin>,
    pid: u32,
    /// Closes when the last line of the process is in the log.
    lines: Receiver<()>,
}

impl Host {
    /// Whether the service ended as it should. A failure goes to the event
    /// log, because there may be no log file.
    fn serve_and_tell(self) -> bool {
        match self.serve() {
            Ok(()) => true,
            Err(error) => {
                report(&format!("The OpenRunner service cannot run: {error}"));
                false
            }
        }
    }

    fn serve(&self) -> io::Result<()> {
        let log = Arc::new(Mutex::new(LogFile::open(&self.log_path, LIMIT)?));
        let mut told = false;
        loop {
            let reason = match self.serve_once(&log) {
                Ok(ended) if ended.stopped || ended.status.success() => return Ok(()),
                Ok(ended) if ended.status.code() == Some(i32::from(RESTART)) => continue,
                Ok(ended) => format!("ended with {}", ended.status),
                Err(error) => format!("could not run: {error}"),
            };
            // The same failure comes every few seconds until it is repaired.
            if !told {
                told = true;
                report(&format!(
                    "OpenRunner {reason}. It is started again until it runs. Its log is {}.",
                    self.log_path.display()
                ));
            }
            if self.is_stopped_within(RETRY) {
                return Ok(());
            }
        }
    }

    /// Runs one process to its end.
    fn serve_once(&self, log: &Arc<Mutex<LogFile>>) -> io::Result<Ended> {
        let mut serving = self.start(log)?;
        // No other process gets the id while the handle is open, so none can
        // be ended in its place.
        let _held = process::hold(serving.pid);
        let mut stopped = false;
        let status = loop {
            match self.next(stopped) {
                Some(Event::Exited(status)) => break status?,
                Some(Event::Stop) => {
                    stopped = true;
                    drop(serving.input.take());
                }
                None => process::end(serving.pid)?,
            }
        };
        // A program that kept the output keeps the lines open.
        let _ = serving.lines.recv_timeout(LAST_LINES);
        Ok(Ended { status, stopped })
    }

    /// The next event; `None` when a stopped process takes too long.
    fn next(&self, stopped: bool) -> Option<Event> {
        if stopped {
            self.seen.recv_timeout(STOP_LIMIT).ok()
        } else {
            self.seen.recv().ok()
        }
    }

    /// Starts the program behind the path of this one. The link on the path
    /// is resolved at each start, so a new version runs after an update.
    fn start(&self, log: &Arc<Mutex<LogFile>>) -> io::Result<Serving> {
        let program = std::env::current_exe()?.canonicalize()?;
        let (output, lines) = io::pipe()?;
        let mut child = Command::new(program)
            .arg(SERVE)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(lines.try_clone()?)
            .stderr(lines)
            .spawn()?;
        let input = child.stdin.take();
        let pid = child.id();
        let events = self.events.clone();
        thread::Builder::new().spawn(move || wait(child, &events))?;
        let log = Arc::clone(log);
        let (done, lines) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            copy_lines(output, &log);
            drop(done);
        })?;
        Ok(Serving { input, pid, lines })
    }

    fn is_stopped_within(&self, wait: Duration) -> bool {
        !matches!(self.seen.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
    }
}

/// Tells the end of `child`.
fn wait(mut child: Child, events: &Sender<Event>) {
    let _ = events.send(Event::Exited(child.wait()));
}

/// Writes each line of `output` to `log`. A line that cannot be written is
/// lost, because the process stops when nobody reads its output.
fn copy_lines(output: impl Read, log: &Mutex<LogFile>) {
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    while output
        .read_until(b'\n', &mut line)
        .is_ok_and(|count| count > 0)
    {
        let _ = log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(&line);
        line.clear();
    }
}

/// Writes `text` to the event log. Nothing is left to tell a failure to.
fn report(text: &str) {
    let _ = service::log_error(text);
}
