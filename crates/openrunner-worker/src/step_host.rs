//! The helper process that a program of a job starts through on Windows.
//!
//! A key like Ctrl+C reaches every process of a console, so each program
//! gets a helper with a console of its own. The helper is this program again,
//! started with [`MARK`]. It sets the console to UTF-8, starts the program in
//! it with the environment, the directory and the output it was given
//! itself, and then waits for orders.
//!
//! An order is one byte on the standard input of the helper: [`INTERRUPT`]
//! and [`BREAK`] send the key, [`END`] ends the program and every process
//! below it, and [`QUIT`] ends the helper alone. An input that closes without
//! [`QUIT`] is the end of the run or of the process that wanted it, so the
//! helper ends the program and every process below it.
//!
//! The helper tells over a named pipe that the program started, that it could
//! not start, or that it exited. It keeps the handle of the program until its
//! own end, so no other process gets the id of the program before.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::os::windows::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use openrunner_windows::console::{self, Key};
use openrunner_windows::{pipe, process as system};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::process::{Child, ChildStdin};

use crate::process::{Command, ProcessError, Waits, end_tree, prepared, start_error};

/// The first argument of a helper.
const MARK: &str = "--step-host";

const INTERRUPT: u8 = b'c';
const BREAK: u8 = b'b';
const END: u8 = b'k';
const QUIT: u8 = b'q';

/// How long a started program may take to come into the console.
const JOINS_WITHIN: Duration = Duration::from_secs(1);

/// The size of a report: its kind and a number.
const REPORT: usize = 5;

/// The error codes of a program that was not found and of a start that failed
/// without a code.
const NOT_FOUND: u32 = 2;
const INVALID_PARAMETER: u32 = 87;

/// The program that runs as the helper. Without one, programs start directly.
static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// Makes `program` the helper of every program that starts from now on. It
/// must call [`serve`] first. The first call counts.
pub fn start_through(program: PathBuf) {
    HELPER.get_or_init(|| program);
}

/// Makes the running program the helper. A link on its path is resolved, so
/// an update does not change the helper of a running process.
///
/// # Errors
///
/// The path of the program could not be read.
pub fn start_through_this_program() -> io::Result<()> {
    start_through(std::env::current_exe()?.canonicalize()?);
    Ok(())
}

/// Does the work of a helper when `arguments`, without the program name, are
/// the ones of a helper; `None` when they are not.
pub fn serve(arguments: impl IntoIterator<Item = OsString>) -> Option<io::Result<()>> {
    let mut arguments = arguments.into_iter();
    if arguments.next()? != MARK {
        return None;
    }
    let rest: Vec<OsString> = arguments.collect();
    let [pipe, program, text] = rest.as_slice() else {
        return Some(Err(io::ErrorKind::InvalidInput.into()));
    };
    Some(host(pipe, program, text))
}

/// What a helper tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    /// The program runs with this process id.
    Started(u32),
    /// The program could not start, with this error code.
    Failed(u32),
    /// The program exited with this code.
    Exited(u32),
}

impl Report {
    fn bytes(self) -> [u8; REPORT] {
        let (kind, number) = match self {
            Self::Started(pid) => (b's', pid),
            Self::Failed(code) => (b'f', code),
            Self::Exited(code) => (b'x', code),
        };
        let [a, b, c, d] = number.to_le_bytes();
        [kind, a, b, c, d]
    }

    fn read([kind, a, b, c, d]: [u8; REPORT]) -> io::Result<Self> {
        let number = u32::from_le_bytes([a, b, c, d]);
        match kind {
            b's' => Ok(Self::Started(number)),
            b'f' => Ok(Self::Failed(number)),
            b'x' => Ok(Self::Exited(number)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// Starts `program` with the argument text `text` and serves its run.
fn host(pipe: &OsStr, program: &OsStr, text: &OsStr) -> io::Result<()> {
    let mut reports = OpenOptions::new().write(true).open(pipe)?;
    console::prepare()?;
    let started = std::process::Command::new(program)
        .raw_arg(text)
        .stdin(Stdio::piped())
        .spawn();
    console::close_output();
    let mut program = match started {
        Ok(program) => program,
        Err(error) => return refuse(&mut reports, &error),
    };
    drop(program.stdin.take());
    let pid = program.id();
    let orders = std::thread::spawn(move || obey(&mut io::stdin(), pid));
    // The other side may be gone already; its closed orders end the program.
    let _ = reports.write_all(&Report::Started(pid).bytes());
    let code = program.wait()?.code().unwrap_or(-1);
    let _ = reports.write_all(&Report::Exited(code.cast_unsigned()).bytes());
    orders
        .join()
        .map_err(|_| io::Error::other("the orders of the run could not be read"))
}

/// Tells why the program could not start. The report is read before the pipe
/// closes, because the helper waits for its next order.
fn refuse(reports: &mut File, error: &io::Error) -> io::Result<()> {
    let code = match error.raw_os_error() {
        Some(code) => code.cast_unsigned(),
        None if error.kind() == io::ErrorKind::NotFound => NOT_FOUND,
        None => INVALID_PARAMETER,
    };
    reports.write_all(&Report::Failed(code).bytes())?;
    io::stdin().read(&mut [0]).map(|_| ())
}

/// Follows the orders for the program `pid` until the helper may end.
fn obey(orders: &mut impl Read, pid: u32) {
    let mut order = [0];
    while orders.read_exact(&mut order).is_ok() {
        // An order that has no effect is followed by a stronger one when its
        // wait runs out.
        let _ = match order[0] {
            INTERRUPT => press(Key::Interrupt, pid),
            BREAK => press(Key::Break, pid),
            QUIT => return,
            _ => end_tree(pid),
        };
    }
    // Nobody is left to tell.
    let _ = end_tree(pid);
}

/// Sends `key` once the program `pid` is in the console, or after
/// [`JOINS_WITHIN`], because a program without a console never comes into it.
fn press(key: Key, pid: u32) -> io::Result<()> {
    let limit = Instant::now() + JOINS_WITHIN;
    while !console::shares(pid)? && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(5));
    }
    console::send(key)
}

/// A started program.
pub(crate) struct Running {
    /// The program, or its helper.
    pub(crate) child: Child,
    helper: Option<Helper>,
}

/// This side of a helper.
struct Helper {
    orders: ChildStdin,
    reports: NamedPipeServer,
    /// The part of a report that was read already.
    read: Vec<u8>,
    pid: u32,
    /// Keeps the id of the program when the helper is gone.
    _program: OwnedHandle,
}

/// Starts `command` through the helper. A command that gets `input`, or a
/// process without a helper, starts it directly.
pub(crate) async fn start(command: &Command<'_>, input: bool) -> Result<Running, ProcessError> {
    let failed = |error: io::Error| start_error(command, &error);
    let Some(helper) = HELPER.get().filter(|_| !input) else {
        let mut process = prepared(OsStr::new(command.program), command);
        // A run that is given up leaves no process behind.
        process.raw_arg(command.arguments).kill_on_drop(true);
        let child = process.spawn().map_err(failed)?;
        return Ok(Running {
            child,
            helper: None,
        });
    };
    let name = pipe_name().map_err(failed)?;
    let mut reports = pipe::open(&name, true).map_err(failed)?;
    let mut process = prepared(helper.as_os_str(), command);
    process
        .arg(MARK)
        .arg(&name)
        .arg(command.program)
        .arg(command.arguments);
    let mut child = process.spawn().map_err(failed)?;
    let Some(orders) = child.stdin.take() else {
        return Err(failed(gone()));
    };
    tokio::select! {
        biased;
        connected = reports.connect() => connected.map_err(failed)?,
        _ = child.wait() => return Err(failed(gone())),
    }
    let mut read = Vec::new();
    let pid = match next_report(&mut reports, &mut read).await.map_err(failed)? {
        Report::Started(pid) => pid,
        Report::Failed(code) => {
            return Err(failed(io::Error::from_raw_os_error(code.cast_signed())));
        }
        Report::Exited(_) => return Err(failed(io::ErrorKind::InvalidData.into())),
    };
    let helper = Helper {
        orders,
        reports,
        read,
        pid,
        _program: system::hold(pid).map_err(failed)?,
    };
    Ok(Running {
        child,
        helper: Some(helper),
    })
}

/// A name for a pipe that no other process can know before.
fn pipe_name() -> io::Result<OsString> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| io::Error::other("no random bytes"))?;
    let number = u128::from_le_bytes(bytes);
    Ok(format!(r"\\.\pipe\openrunner-step-{number:032x}").into())
}

/// The error of a helper that ended before its program.
fn gone() -> io::Error {
    io::Error::other("The helper process of the program ended unexpectedly.")
}

/// The next report. A wait that is given up loses no byte: `read` keeps them.
async fn next_report(reports: &mut NamedPipeServer, read: &mut Vec<u8>) -> io::Result<Report> {
    loop {
        if let Ok(report) = <[u8; REPORT]>::try_from(read.as_slice()) {
            read.clear();
            return Report::read(report);
        }
        let mut buffer = [0; REPORT];
        let count = reports.read(&mut buffer[read.len()..]).await?;
        if count == 0 {
            return Err(gone());
        }
        let start = read.len();
        read.extend_from_slice(&buffer[start..start + count]);
    }
}

impl Running {
    /// Waits for the exit of the program.
    ///
    /// # Errors
    ///
    /// The wait failed, or the helper ended before the program; the program
    /// and every process below it are ended then.
    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let Some(helper) = &mut self.helper else {
            return self.child.wait().await;
        };
        match next_report(&mut helper.reports, &mut helper.read).await {
            Ok(Report::Exited(code)) => Ok(ExitStatus::from_raw(code)),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(_) => {
                end_in_background(helper.pid).await?;
                Err(gone())
            }
        }
    }

    /// Ctrl+C, then Ctrl+Break, each with its wait, and then the end of the
    /// program and every process below it. Without a helper the end comes at
    /// once.
    pub(crate) async fn stop(&mut self, waits: Waits) -> io::Result<ExitStatus> {
        if self.helper.is_none() {
            return self.end_directly().await;
        }
        for (order, wait) in [(INTERRUPT, waits.interrupt), (BREAK, waits.terminate)] {
            if let Some(status) = self.ordered(order, wait).await {
                return status;
            }
        }
        self.order(END).await;
        self.wait().await
    }

    /// The exit of the program within `wait` after `order`.
    async fn ordered(&mut self, order: u8, wait: Duration) -> Option<io::Result<ExitStatus>> {
        self.order(order).await;
        tokio::time::timeout(wait, self.wait()).await.ok()
    }

    /// Gives `order` to the helper. A helper that is gone takes none, and the
    /// next wait tells that.
    async fn order(&mut self, order: u8) {
        if let Some(helper) = &mut self.helper
            && helper.orders.write_all(&[order]).await.is_ok()
        {
            let _ = helper.orders.flush().await;
        }
    }

    async fn end_directly(&mut self) -> io::Result<ExitStatus> {
        if let Some(root) = self.child.id()
            && end_in_background(root).await.is_err()
        {
            self.child.start_kill()?;
        }
        self.child.wait().await
    }

    /// Ends the run after the exit of the program. The processes below it
    /// stay when its output is `closed`, and end when one of them still
    /// holds the output.
    pub(crate) async fn finish(mut self, closed: bool) {
        if !closed {
            self.order(END).await;
        }
        self.order(QUIT).await;
    }
}

/// [`end_tree`] off the runtime thread, because it lists all processes.
async fn end_in_background(root: u32) -> io::Result<()> {
    tokio::task::spawn_blocking(move || end_tree(root))
        .await
        .map_err(io::Error::from)
        .flatten()
}
