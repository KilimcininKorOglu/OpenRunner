//! The reload of a serving process: it follows its config file and its
//! registrations, gives the changed settings to the jobs that start later
//! and sends the changed registrations to the roster. `openrunner reload`
//! asks for a reload at once over a socket in the data directory.

use std::cell::RefCell;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::access::Access;
use crate::app::lookup;
use crate::command::Terminal;
use crate::config::{Config, ConfigError};
use crate::followed::{Followed, States};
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

/// The one request the socket takes.
const REQUEST: &[u8] = b"reload\n";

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
pub enum ReloadError {
    #[error("no running openrunner process answers at {path}: {source}")]
    NoProcess { path: PathBuf, source: io::Error },
    #[error("the openrunner process did not answer the reload: {0}")]
    NoAnswer(io::Error),
    #[error(transparent)]
    Terminal(io::Error),
}

/// What tells one content of a file from the next: the device, the inode,
/// the size and the time of the last change, which a new owner or mode
/// moves too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileState([i128; 5]);

impl FileState {
    /// The state of `path`; none when it cannot be read.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let file = fs::metadata(path).ok()?;
        Some(Self([
            file.dev().into(),
            file.ino().into(),
            file.len().into(),
            file.ctime().into(),
            file.ctime_nsec().into(),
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
    jobs: CurrentSettings,
    access: Rc<Access>,
    followed: Followed,
}

impl Reloader {
    /// Follows the file at `path`, which was in the state `file` before
    /// `config` was read from it, and gives its changes to `jobs` and
    /// `access`; follows the registrations of `followed` too.
    #[must_use]
    pub fn new(
        path: &Path,
        file: Option<FileState>,
        config: Config,
        jobs: CurrentSettings,
        access: Rc<Access>,
        followed: Followed,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            seen: Look {
                file,
                registrations: Ok(followed.known().clone()),
            },
            from_file: file.is_some(),
            config,
            jobs,
            access,
            followed,
        }
    }

    /// Reloads after each change and on each request, for as long as the
    /// process serves. Without the socket the files are still followed.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn run<T: Terminal>(mut self, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
        let socket = match ControlSocket::bind(&self.config.data_dir).await {
            Ok(socket) => Some(socket),
            Err(error) => {
                terminal
                    .borrow_mut()
                    .write_error(&format!("'openrunner reload' cannot be answered: {error}"))?;
                None
            }
        };
        loop {
            let client = tokio::select! {
                () = self.changed() => None,
                client = next_client(socket.as_ref()) => Some(client),
            };
            match client {
                None => {
                    write_report(&self.reload(), terminal)?;
                }
                Some(client) => self.serve(client, terminal).await?,
            }
        }
    }

    fn look(&self) -> Look {
        Look {
            file: FileState::of(&self.path),
            registrations: self.followed.look(),
        }
    }

    /// Waits until something differs from the last look and is complete.
    async fn changed(&self) {
        loop {
            tokio::time::sleep(CHECK_INTERVAL).await;
            let look = self.look();
            if look != self.seen {
                return self.settled(look).await;
            }
        }
    }

    /// Waits until `look` and the looks after it stay the same.
    async fn settled(&self, mut look: Look) {
        loop {
            tokio::time::sleep(SETTLE).await;
            let now = self.look();
            if now == look {
                return;
            }
            look = now;
        }
    }

    /// Answers one client. A client that fails costs a line and no more.
    /// The answer tells what was started: a registration may still end.
    async fn serve<T: Terminal>(
        &mut self,
        client: io::Result<UnixStream>,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let mut client = match read_request(client).await {
            Ok(client) => client,
            Err(error) => return write_client_error(&error, terminal),
        };
        // A registration is several files, which another command may be
        // writing or deleting now.
        let look = self.look();
        if look.registrations != self.seen.registrations {
            self.settled(look).await;
        }
        let report = self.reload();
        write_report(&report, terminal)?;
        let answer = answer(&report);
        match within(CLIENT_LIMIT, client.write_all(answer.as_bytes())).await {
            Ok(()) => Ok(()),
            Err(error) => write_client_error(&error, terminal),
        }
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
        let env = self.jobs.get();
        let next = Config::load(&self.path, self.from_file, &|name| lookup(&env.env, name))?;
        next.check_serving()?;
        self.from_file = self.seen.file.is_some();
        let live = live_changes(&self.config, &next);
        let web = web_changes(&self.config, &next);
        let later = restart_changes(&self.config, &next);
        self.apply(next);
        let mut lines = Vec::new();
        if !live.is_empty() {
            lines.push(format!(
                "Settings reloaded: {}. Jobs that start now use them.",
                live.join(", ")
            ));
        }
        if !web.is_empty() {
            lines.push(format!(
                "Settings of the web interface reloaded: {}.",
                web.join(", ")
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
        let mut jobs = JobSettings::clone(&self.jobs.get());
        jobs.image.clone_from(&next.default_image);
        jobs.execution_mode = next.execution_mode;
        jobs.fork_pull_requests_disabled
            .clone_from(&next.fork_pull_requests_disabled);
        jobs.registration_limits
            .clone_from(&next.registration_limits);
        jobs.registration_execution_modes
            .clone_from(&next.registration_execution_modes);
        // The cache and the history are one for all jobs, so their limits hold
        // for the running ones too.
        jobs.cache.set_max_bytes(next.cache_max_size);
        jobs.history.set_limits(next.history);
        self.jobs.replace(jobs);
        self.access.update(&next);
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

/// The names of the pairs that differ.
fn names(pairs: &[(&'static str, bool)]) -> Vec<&'static str> {
    pairs
        .iter()
        .filter(|(_, differs)| *differs)
        .map(|(name, _)| *name)
        .collect()
}

/// The changed settings that a job reads when it starts.
fn live_changes(old: &Config, new: &Config) -> Vec<&'static str> {
    let registrations = (&old.registration_limits, &old.registration_execution_modes)
        != (&new.registration_limits, &new.registration_execution_modes);
    names(&[
        ("default_image", old.default_image != new.default_image),
        ("execution_mode", old.execution_mode != new.execution_mode),
        (
            "fork_pull_requests_disabled",
            old.fork_pull_requests_disabled != new.fork_pull_requests_disabled,
        ),
        ("cache_max_size", old.cache_max_size != new.cache_max_size),
        (
            "history_max_days",
            old.history.max_age != new.history.max_age,
        ),
        (
            "history_max_size",
            old.history.max_bytes != new.history.max_bytes,
        ),
        ("registrations", registrations),
    ])
}

/// The changed settings of the web interface that hold at once.
fn web_changes(old: &Config, new: &Config) -> Vec<&'static str> {
    names(&[
        ("web_url", old.web_url != new.web_url),
        ("web_admin_user", old.web_admin_user != new.web_admin_user),
        (
            "web_admin_password_hash",
            old.web_admin_password_hash != new.web_admin_password_hash,
        ),
    ])
}

/// The changed settings that only the start of the process reads.
fn restart_changes(old: &Config, new: &Config) -> Vec<&'static str> {
    names(&[
        ("data_dir", old.data_dir != new.data_dir),
        ("bin_link", old.bin_link != new.bin_link),
        ("metrics_listen", old.metrics_listen != new.metrics_listen),
        ("web_listen", old.web_listen != new.web_listen),
        (
            "reported_version",
            old.reported_version != new.reported_version,
        ),
    ])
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
        .write_error(&format!("A reload request failed: {error}"))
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

/// The client once it has sent the request, and nothing else.
async fn read_request(client: io::Result<UnixStream>) -> io::Result<UnixStream> {
    let mut client = client?;
    let mut request = [0; REQUEST.len()];
    within(CLIENT_LIMIT, client.read_exact(&mut request)).await?;
    if request != REQUEST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the request is not known",
        ));
    }
    Ok(client)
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

/// Asks the process that serves `data_dir` for a reload and writes its
/// answer; returns whether nothing failed.
///
/// # Errors
///
/// Fails when no process answers or the answer cannot be written.
pub async fn request<T: Terminal>(data_dir: &Path, terminal: &mut T) -> Result<bool, ReloadError> {
    let path = data_dir.join(SOCKET);
    let stream = match UnixStream::connect(&path).await {
        Ok(stream) => stream,
        Err(source) => return Err(ReloadError::NoProcess { path, source }),
    };
    let answer = within(ANSWER_LIMIT, exchange(stream))
        .await
        .map_err(ReloadError::NoAnswer)?;
    let written = match answer.split_once('\n') {
        Some((DONE, lines)) => terminal.write(lines).map(|()| true),
        Some((REFUSED, error)) => terminal.write_error(error.trim_end()).map(|()| false),
        _ => {
            let error = io::Error::new(io::ErrorKind::InvalidData, "the answer is not known");
            return Err(ReloadError::NoAnswer(error));
        }
    };
    written.map_err(ReloadError::Terminal)
}

async fn exchange(mut stream: UnixStream) -> io::Result<String> {
    stream.write_all(REQUEST).await?;
    let mut answer = String::new();
    stream.take(MAX_ANSWER).read_to_string(&mut answer).await?;
    Ok(answer)
}

#[cfg(test)]
#[path = "reload_tests.rs"]
mod tests;
