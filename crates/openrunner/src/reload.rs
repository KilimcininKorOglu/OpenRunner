//! The reload of a serving process: it follows its config file and its
//! registrations, gives the changed settings to the jobs that start later
//! and sends the changed registrations to the roster. Over a socket in the
//! data directory, `openrunner reload` asks for a reload at once and
//! `openrunner status` for what the process does.

use std::cell::{Cell, RefCell};
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};

use crate::access::Access;
use crate::app::lookup;
use crate::command::Terminal;
use crate::config::{Config, ConfigError, LogFormat, LogLevel};
use crate::configure::Host;
use crate::followed::{Followed, States};
use crate::settings::{Applies, changed};
use crate::setup::{CurrentSettings, JobSettings};

/// The wait between two looks at the config file and the registrations.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// A change is taken once it stayed the same this long, so a file an editor
/// is still writing or a directory that is still copied is not taken.
pub const SETTLE: Duration = Duration::from_secs(1);

/// The one line of a reload without a change.
const NOTHING: &str = "No setting and no registration of the running service changed.";

/// The socket in the data directory of a serving process.
pub const SOCKET: &str = "control.sock";

/// What a command asks the process for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Reload,
    Status,
}

impl Request {
    /// What the command sends. Every request is as long as the first one,
    /// since a process of another version reads that many bytes.
    const fn bytes(self) -> [u8; 7] {
        match self {
            Self::Reload => *b"reload\n",
            Self::Status => *b"status\n",
        }
    }
}

/// The first line of an answer.
const DONE: &str = "ok";
const REFUSED: &str = "error";

/// How long the process waits for the bytes of one client.
const CLIENT_LIMIT: Duration = Duration::from_secs(2);

/// How long the command waits for the answer: the process may be serving
/// another client first.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// The longest answer the command reads.
const MAX_ANSWER: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error("no running openrunner process answers at {path}: {source}")]
    NoProcess { path: PathBuf, source: io::Error },
    #[error("the openrunner process did not answer: {0}")]
    NoAnswer(io::Error),
    #[error(
        "the openrunner process gave no answer; an older version that still runs does not know this command, and a restart of the service ends it"
    )]
    NotKnown,
    #[error(transparent)]
    Terminal(io::Error),
}

/// What tells one content of a file from the next: the identity of the
/// file, the size and the time of the last change, which a new owner, mode
/// or access list moves too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileState([i128; 5]);

impl FileState {
    /// The state of `path`; none when it cannot be read.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let (device, number, size, seconds, rest) = crate::files::file_state(path).ok()?;
        Some(Self([
            device.into(),
            number.into(),
            size.into(),
            seconds.into(),
            rest.into(),
        ]))
    }
}

/// The config file and the registrations as one look shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Look {
    file: Option<FileState>,
    registrations: Result<States, String>,
}

/// A line for each outcome of a reload, the failures as errors.
type Report = Vec<Result<String, String>>;

/// Why a reload starts.
enum Cause {
    Change,
    /// A client of the socket asks for it.
    Client(io::Result<UnixStream>),
    /// This process asks for it and is told when it is done.
    Process(oneshot::Sender<()>),
}

/// The settings and the registrations a process serves with and the files
/// they came from.
pub struct Reloader {
    path: PathBuf,
    /// The last look.
    seen: Look,
    /// Whether the settings in use came from the file. Its loss is an error
    /// then, not a change to the defaults.
    from_file: bool,
    /// The settings in use.
    config: Config,
    in_use: InUse,
    followed: Followed,
    requests: mpsc::Receiver<oneshot::Sender<()>>,
}

/// Where a serving process holds the settings that a reload changes.
pub struct InUse {
    pub jobs: CurrentSettings,
    pub access: Rc<Access>,
    pub log_level: Rc<Cell<LogLevel>>,
    pub log_format: Rc<Cell<LogFormat>>,
    /// Told only of a change.
    pub auto_update: watch::Sender<bool>,
    /// Told only of a change.
    pub github_app_sync: watch::Sender<bool>,
    /// What the registrations that this process adds tell about the machine.
    pub host: Rc<RefCell<Host>>,
}

impl Reloader {
    /// Follows the file at `path`, which was in the state `file` before
    /// `config` was read from it, and gives its changes to `in_use`; follows
    /// the registrations of `followed` too. Each of `requests` is a reload
    /// the process itself asks for.
    #[must_use]
    pub fn new(
        path: &Path,
        file: Option<FileState>,
        config: Config,
        in_use: InUse,
        followed: Followed,
        requests: mpsc::Receiver<oneshot::Sender<()>>,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            seen: Look {
                file,
                registrations: Ok(followed.known().clone()),
            },
            from_file: file.is_some(),
            config,
            in_use,
            followed,
            requests,
        }
    }

    /// Reloads after each change and on each request, for as long as the
    /// process serves, and tells `status` to the one who asks for it.
    /// Without the socket the files are still followed.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn run<T: Terminal>(
        mut self,
        status: impl Fn() -> String,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let socket = match ControlSocket::bind(&self.config.data_dir).await {
            Ok(socket) => Some(socket),
            Err(error) => {
                let line = format!(
                    "'openrunner reload' and 'openrunner status' cannot be answered: {error}"
                );
                terminal.borrow_mut().log(LogLevel::Warn, &line)?;
                None
            }
        };
        loop {
            match self.cause(socket.as_ref()).await {
                Cause::Change => write_report(&self.reload(), terminal)?,
                Cause::Client(client) => self.serve(client, &status, terminal).await?,
                Cause::Process(done) => {
                    self.reload_now(terminal).await?;
                    // The one who asked may have gone.
                    done.send(()).ok();
                }
            }
        }
    }

    async fn cause(&mut self, socket: Option<&ControlSocket>) -> Cause {
        let change = changed_look(&self.path, &self.followed, &self.seen);
        tokio::select! {
            () = change => Cause::Change,
            client = next_client(socket) => Cause::Client(client),
            Some(done) = self.requests.recv() => Cause::Process(done),
        }
    }

    fn look(&self) -> Look {
        look(&self.path, &self.followed)
    }

    /// Answers one client. A client that fails costs a line and no more.
    /// The answer to a reload tells what was started: a registration may
    /// still end.
    async fn serve<T: Terminal>(
        &mut self,
        client: io::Result<UnixStream>,
        status: impl Fn() -> String,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let (request, mut client) = match read_request(client).await {
            Ok(read) => read,
            Err(error) => return write_client_error(&error, terminal),
        };
        let answer = match request {
            Request::Reload => answer(&self.reload_now(terminal).await?),
            Request::Status => format!("{DONE}\n{}", status()),
        };
        match within(CLIENT_LIMIT, client.write_all(answer.as_bytes())).await {
            Ok(()) => Ok(()),
            Err(error) => write_client_error(&error, terminal),
        }
    }

    /// Reloads for the one who asks for it and writes the report.
    async fn reload_now<T: Terminal>(&mut self, terminal: &Rc<RefCell<T>>) -> io::Result<Report> {
        // A registration is several files, which another command may be
        // writing or deleting now.
        let now = self.look();
        if now.registrations != self.seen.registrations {
            settled(&self.path, &self.followed, now).await;
        }
        let report = self.reload();
        write_report(&report, terminal)?;
        Ok(report)
    }

    /// Puts the changed settings and registrations in use. A file that
    /// cannot be used changes no setting, and registrations that cannot be
    /// listed stay; neither keeps the other from its change.
    fn reload(&mut self) -> Report {
        self.seen = self.look();
        let settings = self
            .reload_settings()
            .map_err(|error| format!("The settings were not reloaded, the old ones stay: {error}"));
        let registrations = self
            .seen
            .registrations
            .clone()
            .map(|now| self.followed.apply(now))
            .map_err(|error| format!("The registrations stay as they are: {error}"));
        let mut report: Report = [settings, registrations]
            .into_iter()
            .flat_map(|part| match part {
                Ok(lines) => lines.into_iter().map(Ok).collect(),
                Err(error) => vec![Err(error)],
            })
            .collect();
        if report.is_empty() {
            report.push(Ok(NOTHING.to_owned()));
        }
        report
    }

    /// Reads the file and puts the changed settings in use; returns a line
    /// for each kind of change.
    fn reload_settings(&mut self) -> Result<Vec<String>, ConfigError> {
        let env = self.in_use.jobs.get();
        let next = Config::load(&self.path, self.from_file, &|name| lookup(&env.env, name))?;
        next.check_serving()?;
        self.from_file = self.seen.file.is_some();
        let live = changed(&self.config, &next, Applies::NewJobs);
        let at_once = changed(&self.config, &next, Applies::AtOnce);
        let later = changed(&self.config, &next, Applies::Restart);
        self.apply(next);
        let mut lines = Vec::new();
        if !live.is_empty() {
            lines.push(format!(
                "Settings reloaded: {}. Jobs that start now use them.",
                live.join(", ")
            ));
        }
        if !at_once.is_empty() {
            lines.push(format!(
                "Settings reloaded: {}. They hold from now on.",
                at_once.join(", ")
            ));
        }
        if !later.is_empty() {
            lines.push(format!(
                "These settings change only with a restart of the service: {}.",
                later.join(", ")
            ));
        }
        Ok(lines)
    }

    /// Puts `next` in use. What only a start reads stays as it is.
    fn apply(&mut self, next: Config) {
        let mut jobs = JobSettings::clone(&self.in_use.jobs.get());
        jobs.image.clone_from(&next.default_image);
        jobs.execution_mode = next.execution_mode;
        jobs.fork_pull_requests_disabled
            .clone_from(&next.fork_pull_requests_disabled);
        jobs.registration_limits
            .clone_from(&next.registration_limits);
        jobs.registration_execution_modes
            .clone_from(&next.registration_execution_modes);
        jobs.registration_extra_env
            .clone_from(&next.registration_extra_env);
        jobs.cache_server.is_on = next.cache_server;
        jobs.cache_server
            .registrations
            .clone_from(&next.registration_cache_servers);
        // The gate, the caches and the history are one for all jobs, so their
        // limits hold for the running ones too.
        jobs.gate.set_limits(next.gate);
        jobs.cache.set_max_bytes(next.cache_max_size);
        if let Some(server) = &jobs.cache_server.server {
            server.set_max_bytes(next.cache_server_max_size);
        }
        jobs.history.set_limits(next.history);
        self.in_use.jobs.replace(jobs);
        self.in_use.access.update(&next);
        self.in_use.log_level.set(next.log_level);
        self.in_use.log_format.set(next.log_format);
        self.in_use.auto_update.send_if_modified(|is_on| {
            let was_on = std::mem::replace(is_on, next.auto_update);
            was_on != next.auto_update
        });
        self.in_use.github_app_sync.send_if_modified(|is_on| {
            let was_on = std::mem::replace(is_on, next.github_app_sync);
            was_on != next.github_app_sync
        });
        self.in_use.host.borrow_mut().label.clone_from(&next.label);
        let started = &self.config;
        self.config = Config {
            data_dir: started.data_dir.clone(),
            bin_link: started.bin_link.clone(),
            metrics_listen: started.metrics_listen,
            web_listen: started.web_listen,
            reported_version: started.reported_version.clone(),
            ..next
        };
    }
}

fn look(path: &Path, followed: &Followed) -> Look {
    Look {
        file: FileState::of(path),
        registrations: followed.look(),
    }
}

/// Waits until something differs from `seen` and is complete.
async fn changed_look(path: &Path, followed: &Followed, seen: &Look) {
    loop {
        tokio::time::sleep(CHECK_INTERVAL).await;
        let now = look(path, followed);
        if now != *seen {
            return settled(path, followed, now).await;
        }
    }
}

/// Waits until `last` and the looks after it stay the same.
async fn settled(path: &Path, followed: &Followed, mut last: Look) {
    loop {
        tokio::time::sleep(SETTLE).await;
        let now = look(path, followed);
        if now == last {
            return;
        }
        last = now;
    }
}

fn write_report<T: Terminal>(report: &Report, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
    let mut terminal = terminal.borrow_mut();
    report.iter().try_for_each(|line| match line {
        Ok(line) => terminal.write(&format!("{line}\n")),
        Err(error) => terminal.write_error(error),
    })
}

fn write_client_error<T: Terminal>(error: &io::Error, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
    terminal
        .borrow_mut()
        .write_error(&format!("The request of a command failed: {error}"))
}

/// The outcome in the first line, then every line of the report.
fn answer(report: &Report) -> String {
    let failed = report.iter().any(Result::is_err);
    let mut answer = String::from(if failed { REFUSED } else { DONE });
    for Ok(line) | Err(line) in report {
        answer.push('\n');
        answer.push_str(line);
    }
    answer.push('\n');
    answer
}

/// The end of `work`, or a timeout error after `limit`.
async fn within<R>(limit: Duration, work: impl Future<Output = io::Result<R>>) -> io::Result<R> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// The client and what it asks for, once it has sent that.
async fn read_request(client: io::Result<UnixStream>) -> io::Result<(Request, UnixStream)> {
    let mut client = client?;
    let mut sent = Request::Reload.bytes();
    within(CLIENT_LIMIT, client.read_exact(&mut sent)).await?;
    [Request::Reload, Request::Status]
        .into_iter()
        .find(|request| request.bytes() == sent)
        .map(|request| (request, client))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the request is not known"))
}

/// The next client; without a socket there is never one. An accept that
/// fails returns after a wait, since the next one may fail at once too.
async fn next_client(socket: Option<&ControlSocket>) -> io::Result<UnixStream> {
    let Some(socket) = socket else {
        return std::future::pending().await;
    };
    match socket.listener.accept().await {
        Ok((client, _)) => Ok(client),
        Err(error) => {
            tokio::time::sleep(CHECK_INTERVAL).await;
            Err(error)
        }
    }
}

/// The socket a serving process answers on; its file goes with it.
struct ControlSocket {
    listener: UnixListener,
    path: PathBuf,
}

impl ControlSocket {
    /// Fails when another process answers at the path or something other
    /// than a socket is there. A socket nobody answers is replaced.
    async fn bind(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(SOCKET);
        if let Ok(file) = fs::symlink_metadata(&path) {
            if !file.file_type().is_socket() {
                return Err(in_use(&path, "is not a socket"));
            }
            match UnixStream::connect(&path).await {
                Ok(_) => return Err(in_use(&path, "belongs to another running process")),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(&path)?;
                }
                Err(error) => return Err(error),
            }
        }
        let listener = UnixListener::bind(&path)?;
        let socket = Self { listener, path };
        fs::set_permissions(&socket.path, Permissions::from_mode(0o600))?;
        Ok(socket)
    }
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        // A file that stays is replaced by the next process.
        fs::remove_file(&self.path).ok();
    }
}

fn in_use(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("{} {reason}", path.display()),
    )
}

/// Sends `request` to the process that serves `data_dir` and writes its
/// answer; returns whether nothing failed.
///
/// # Errors
///
/// Fails when no process answers or the answer cannot be written.
pub async fn ask<T: Terminal>(
    data_dir: &Path,
    request: Request,
    terminal: &mut T,
) -> Result<bool, RequestError> {
    let (done, lines) = send(data_dir, request).await?;
    let written = if done {
        terminal.write(&lines)
    } else {
        terminal.write_error(lines.trim_end())
    };
    written.map(|()| done).map_err(RequestError::Terminal)
}

/// Sends `request` to the process that serves `data_dir`; returns whether it
/// did what was asked, and the lines of its answer.
///
/// # Errors
///
/// Fails when no process answers.
pub async fn send(data_dir: &Path, request: Request) -> Result<(bool, String), RequestError> {
    let path = data_dir.join(SOCKET);
    let stream = match UnixStream::connect(&path).await {
        Ok(stream) => stream,
        Err(source) => return Err(RequestError::NoProcess { path, source }),
    };
    let answer = within(ANSWER_LIMIT, exchange(stream, request))
        .await
        .map_err(RequestError::NoAnswer)?;
    match answer.split_once('\n') {
        Some((DONE, lines)) => Ok((true, lines.to_owned())),
        Some((REFUSED, error)) => Ok((false, error.to_owned())),
        _ if answer.is_empty() => Err(RequestError::NotKnown),
        _ => {
            let error = io::Error::new(io::ErrorKind::InvalidData, "the answer is not known");
            Err(RequestError::NoAnswer(error))
        }
    }
}

async fn exchange(mut stream: UnixStream, request: Request) -> io::Result<String> {
    stream.write_all(&request.bytes()).await?;
    let mut answer = String::new();
    stream.take(MAX_ANSWER).read_to_string(&mut answer).await?;
    Ok(answer)
}

#[cfg(test)]
#[path = "reload_tests.rs"]
mod tests;
