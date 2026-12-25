//! The restart of a serving process, on a newly installed binary or at the
//! request of its admin: once its registrations have ended, the process
//! replaces itself with the binary behind the link it was started through.

use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::time::Duration;

use tokio::sync::watch;

use crate::app::lookup;
#[cfg(unix)]
use crate::cli;
use crate::config::{Config, ConfigError};
use crate::files::{FileId, can_make_files, file_id};

/// The wait between two looks at the link.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The binary this process runs, as its link showed it at the start.
#[derive(Debug)]
pub struct Installed {
    link: PathBuf,
    file: FileId,
}

impl Installed {
    /// The binary behind `link` when this process runs it. A process started
    /// from another file is not replaced by what is installed at `link`.
    /// Neither is a Windows process, which cannot replace itself.
    #[must_use]
    pub fn running(link: &Path) -> Option<Self> {
        if cfg!(windows) {
            return None;
        }
        let running = std::env::current_exe().and_then(|path| file_id(&path));
        Self::matching(link, running.ok()?)
    }

    fn matching(link: &Path, running: FileId) -> Option<Self> {
        let file = file_id(link).ok()?;
        (file == running).then(|| Self {
            link: link.to_path_buf(),
            file,
        })
    }

    /// Waits until another binary is behind the link: the link points to
    /// another file, or its file was replaced. A link that cannot be read
    /// shows no new binary, so the wait goes on.
    pub async fn replaced(&self) {
        loop {
            tokio::time::sleep(CHECK_INTERVAL).await;
            if file_id(&self.link).is_ok_and(|file| file != self.file) {
                return;
            }
        }
    }

    /// Replaces this process with `run` of the binary behind the link. The
    /// process id, the environment and the current directory stay. Returns
    /// only when that fails.
    #[cfg(unix)]
    #[must_use]
    pub fn restart(&self) -> io::Error {
        use std::os::unix::process::CommandExt;
        Command::new(&self.link).arg(cli::RUN).exec()
    }

    /// Replaces nothing: a Windows process cannot replace itself.
    #[cfg(windows)]
    #[must_use]
    pub fn restart(&self) -> io::Error {
        io::Error::from(io::ErrorKind::Unsupported)
    }

    /// The link this process was started through.
    #[must_use]
    pub fn link(&self) -> &Path {
        &self.link
    }
}

/// Why a process could not start with some settings.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("{key}: cannot listen on {address}: {source}")]
    Listen {
        key: &'static str,
        address: SocketAddr,
        source: io::Error,
    },
    #[error("data_dir: {path} cannot be used: {source}")]
    DataDir { path: PathBuf, source: io::Error },
}

impl StartError {
    /// The setting that is wrong; none when the file as a whole is.
    #[must_use]
    pub fn key(&self) -> Option<&'static str> {
        match self {
            Self::Config(error) => error.key(),
            Self::Listen { key, .. } => Some(key),
            Self::DataDir { .. } => Some("data_dir"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RestartError {
    #[error("the process was not started through its link")]
    NoLink,
    #[error("the service cannot start with its config file: {0}")]
    Settings(#[from] StartError),
}

/// Tells whether a new process could start with some settings. It has no
/// old ones to go on with, so nothing would serve when it cannot.
#[derive(Clone)]
pub struct StartCheck {
    config_path: PathBuf,
    /// Whether this process started with a config file. Its loss is an error
    /// then, not a change to the defaults.
    from_file: bool,
    env: Vec<(String, String)>,
    data_dir: PathBuf,
    /// The ports this process listens on and leaves to the next one.
    ports: Vec<u16>,
}

impl StartCheck {
    /// The check for the process that started with `config`, which it read
    /// from `config_path` when `from_file` is true, and `env`.
    #[must_use]
    pub fn new(
        config_path: &Path,
        from_file: bool,
        config: &Config,
        env: &[(String, String)],
    ) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            from_file,
            env: env.to_vec(),
            data_dir: config.data_dir.clone(),
            ports: ports(config),
        }
    }

    /// Checks the settings on disk.
    fn on_disk(&self) -> Result<(), StartError> {
        let next = Config::load(&self.config_path, self.from_file, &|name| {
            lookup(&self.env, name)
        })?;
        self.settings(&next)
    }

    /// Checks `next`.
    ///
    /// # Errors
    ///
    /// Fails when a process that starts with `next` would end at once.
    pub fn settings(&self, next: &Config) -> Result<(), StartError> {
        next.check_serving()?;
        if next.data_dir != self.data_dir {
            check_data_dir(&next.data_dir)?;
        }
        check_addresses(next, &self.ports)
    }
}

/// Checks whether a process could start with `config` now, its data directory
/// aside. While one `runs`, the addresses are held for the next one.
///
/// # Errors
///
/// Fails when a process that starts with `config` would end at once.
pub fn check_start(config: &Config, runs: bool) -> Result<(), StartError> {
    config.check_serving()?;
    let held = if runs { ports(config) } else { Vec::new() };
    check_addresses(config, &held)
}

/// Checks that files can be listed and made in the data directory `path`.
///
/// # Errors
///
/// Fails when they cannot.
pub fn check_data_dir(path: &Path) -> Result<(), StartError> {
    usable_dir(path).map_err(|source| StartError::DataDir {
        path: path.to_path_buf(),
        source,
    })
}

/// The ports a process with `config` listens on.
fn ports(config: &Config) -> Vec<u16> {
    let addresses = [config.metrics_listen, config.web_listen];
    addresses.iter().flatten().map(SocketAddr::port).collect()
}

/// Checks that a process could listen on the addresses of `next`; the ports
/// `held` for it are free then.
fn check_addresses(next: &Config, held: &[u16]) -> Result<(), StartError> {
    let failed = |key, address, source| StartError::Listen {
        key,
        address,
        source,
    };
    let same = next.web_listen.filter(|web| web.port() != 0);
    if let Some(address) = same.filter(|_| same == next.metrics_listen) {
        let source = io::Error::from(io::ErrorKind::AddrInUse);
        return Err(failed("web_listen", address, source));
    }
    for (key, address) in [
        ("metrics_listen", next.metrics_listen),
        ("web_listen", next.web_listen),
    ] {
        let new = address.filter(|address| !held.contains(&address.port()));
        if let Some(address) = new {
            TcpListener::bind(address).map_err(|source| failed(key, address, source))?;
        }
    }
    Ok(())
}

/// Fails unless files can be listed and made in the directory `path`.
fn usable_dir(path: &Path) -> io::Result<()> {
    fs::read_dir(path)?;
    can_make_files(path)
}

/// Restarts the process for its admin.
pub struct Restarter {
    /// None for a process that cannot replace itself.
    check: Option<StartCheck>,
    requested: watch::Sender<bool>,
}

impl Restarter {
    /// A restarter that asks for the restart with `requested`; without
    /// `check` it never does. The process turns `requested` true for a
    /// restart of its own.
    #[must_use]
    pub fn new(check: Option<StartCheck>, requested: watch::Sender<bool>) -> Self {
        Self { check, requested }
    }

    /// Whether the process can replace itself.
    #[must_use]
    pub fn is_possible(&self) -> bool {
        self.check.is_some()
    }

    /// Whether the process takes no new job and ends with the running ones.
    #[must_use]
    pub fn is_restarting(&self) -> bool {
        *self.requested.borrow()
    }

    /// Lets the process take no new job and restart after the running ones.
    /// Asking again changes nothing.
    ///
    /// # Errors
    ///
    /// Fails when the process cannot replace itself or the next one could
    /// not start.
    pub fn restart(&self) -> Result<(), RestartError> {
        if !self.is_restarting() {
            self.check()?;
            self.requested.send_replace(true);
        }
        Ok(())
    }

    /// Checks that the process can replace itself and the next one could
    /// start.
    ///
    /// # Errors
    ///
    /// Fails when one of the two is not so.
    pub fn check(&self) -> Result<(), RestartError> {
        let check = self.check.as_ref().ok_or(RestartError::NoLink)?;
        Ok(check.on_disk()?)
    }
}

#[cfg(test)]
#[path = "restart_tests.rs"]
mod tests;
