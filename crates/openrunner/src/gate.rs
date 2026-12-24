//! Whether the process takes a new job: the limit of the jobs that run at the
//! same time over all registrations, and the free space of the disks that
//! jobs fill.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::command::Terminal;
use crate::config::LogLevel;
use crate::doctor::{LIMIT, ask_docker};
use crate::serve::{one_line, turned};

/// The wait between two looks at the disks.
const LOOK_INTERVAL: Duration = Duration::from_secs(5);

/// The wait before docker is asked again where it keeps its files.
const ASK_INTERVAL: Duration = Duration::from_mins(5);

/// Prints the directory of docker and, on the next line, what holds the
/// images.
const DOCKER_DISKS: &str = r#"info --format "{{println .DockerRootDir}}{{json .DriverStatus}}""#;

/// Tells that containerd and not docker holds the images.
const CONTAINERD_IMAGES: &str = "io.containerd.snapshotter.v1";

/// Where containerd keeps them.
const CONTAINERD_DIR: &str = "/var/lib/containerd";

/// The settings of the gate; zero is no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// The jobs that may run at the same time.
    pub max_jobs: u32,
    /// The free bytes that each disk must have for a new job.
    pub min_free_disk: u64,
}

/// Why no new job is taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Hold {
    /// As many jobs run as may run at the same time.
    Jobs { limit: u32 },
    /// A disk has too little free space.
    Disk {
        path: String,
        free: String,
        min: String,
    },
    /// The free space of a disk is not known.
    UnknownDisk { path: String, error: String },
}

impl fmt::Display for Hold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Jobs { limit } => {
                write!(f, "max_concurrent_jobs is {limit} and as many jobs run")
            }
            Self::Disk { path, free, min } => {
                write!(
                    f,
                    "the disk of {path} has {free} free and min_free_disk is {min}"
                )
            }
            Self::UnknownDisk { path, error } => {
                write!(f, "the free space of {path} cannot be read: {error}")
            }
        }
    }
}

/// What every registration of the process asks before it takes a job.
pub struct Gate {
    limits: watch::Sender<Limits>,
    running: Cell<u32>,
    /// A directory on each disk that jobs fill.
    disks: RefCell<Vec<PathBuf>>,
    free: fn(&Path) -> io::Result<u64>,
    /// What the last look at the disks found wrong.
    short: RefCell<Option<Hold>>,
    open: watch::Sender<bool>,
}

/// The place of one job; its end lets the next job in.
#[must_use]
pub struct Slot(Rc<Gate>);

impl Drop for Slot {
    fn drop(&mut self) {
        let gate = &self.0;
        gate.running.set(gate.running.get().saturating_sub(1));
        gate.refresh();
    }
}

impl Gate {
    /// The gate of a process that keeps its files in `data_dir`.
    #[must_use]
    pub fn new(limits: Limits, data_dir: &Path) -> Self {
        Self::with(limits, data_dir, free_space)
    }

    fn with(limits: Limits, data_dir: &Path, free: fn(&Path) -> io::Result<u64>) -> Self {
        let gate = Self {
            limits: watch::Sender::new(limits),
            running: Cell::new(0),
            disks: RefCell::new(vec![data_dir.to_path_buf()]),
            free,
            short: RefCell::new(None),
            open: watch::Sender::new(true),
        };
        gate.look();
        gate
    }

    /// Changes the limits. The running jobs go on.
    pub fn set_limits(&self, limits: Limits) {
        self.limits.send_if_modified(|known| {
            let old = std::mem::replace(known, limits);
            old != limits
        });
        self.look();
    }

    /// Why no new job is taken; none while one is.
    #[must_use]
    pub fn hold(&self) -> Option<Hold> {
        let limit = self.limits.borrow().max_jobs;
        let is_full = limit > 0 && self.running.get() >= limit;
        let short = self.short.borrow().clone();
        short.or_else(|| is_full.then_some(Hold::Jobs { limit }))
    }

    /// The place for one more job, if there is one.
    pub fn take(self: &Rc<Self>) -> Option<Slot> {
        self.look();
        if self.hold().is_some() {
            return None;
        }
        self.running.set(self.running.get().saturating_add(1));
        self.refresh();
        Some(Slot(Rc::clone(self)))
    }

    /// Waits until a new job can be taken.
    pub async fn opened(&self) {
        turned(&mut self.open.subscribe()).await;
    }

    /// Waits until no new job is taken.
    pub async fn closed(&self) {
        let mut open = self.open.subscribe();
        if open.wait_for(|is_open| !*is_open).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Looks at the disks while they have a limit.
    fn look(&self) {
        let min = self.limits.borrow().min_free_disk;
        let disks = self.disks.borrow();
        let short = disks.iter().filter(|_| min > 0).find_map(|disk| {
            let path = || disk.display().to_string();
            match (self.free)(disk) {
                Ok(free) if free >= min => None,
                Ok(free) => Some(Hold::Disk {
                    path: path(),
                    free: gigabytes(free),
                    min: gigabytes(min),
                }),
                Err(error) => Some(Hold::UnknownDisk {
                    path: path(),
                    error: error.to_string(),
                }),
            }
        });
        self.short.replace(short);
        self.refresh();
    }

    fn refresh(&self) {
        let is_open = self.hold().is_none();
        self.open.send_if_modified(|known| {
            let was_open = std::mem::replace(known, is_open);
            was_open != is_open
        });
    }

    /// Looks at the disks now and then while they have a limit, and tells
    /// when they keep new jobs out. `env` leads to docker, which has a disk
    /// of its own on some machines.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn follow<T: Terminal>(
        &self,
        env: &[(String, String)],
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let mut limits = self.limits.subscribe();
        let mut docker = Docker {
            ask_at: Some(Instant::now()),
            has_failed: false,
        };
        let mut is_told = false;
        loop {
            let is_on = limits.borrow_and_update().min_free_disk > 0;
            self.look();
            self.tell(&mut is_told, terminal)?;
            if is_on && docker.ask_at.is_some_and(|at| at <= Instant::now()) {
                self.add_docker(&mut docker, env, terminal).await?;
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep(LOOK_INTERVAL), if is_on => {}
                _ = limits.changed() => {}
            }
        }
    }

    /// Writes a line when the disks begin or stop to keep new jobs out.
    fn tell<T: Terminal>(&self, is_told: &mut bool, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
        let short = self.short.borrow();
        if short.is_some() == *is_told {
            return Ok(());
        }
        *is_told = short.is_some();
        let (level, line) = match &*short {
            Some(hold) => (
                LogLevel::Warn,
                format!("No new job is taken: {}.", one_line(&hold.to_string())),
            ),
            None => (
                LogLevel::Info,
                "The disks have enough free space again for new jobs.".to_owned(),
            ),
        };
        terminal.borrow_mut().log(level, &line)
    }

    /// Asks docker where it keeps its files and adds that disk. A machine
    /// without docker has only the first one.
    async fn add_docker<T: Terminal>(
        &self,
        docker: &mut Docker,
        env: &[(String, String)],
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let answer = ask_docker(env, DOCKER_DISKS, LIMIT).await;
        let found = answer.and_then(|(_, lines)| docker_dirs(&lines));
        docker.ask_at = found.is_err().then(|| Instant::now() + ASK_INTERVAL);
        let reason = match found {
            Ok(dirs) => {
                let here: Vec<_> = dirs
                    .iter()
                    .filter(|dir| fs::metadata(dir).is_ok())
                    .collect();
                self.disks
                    .borrow_mut()
                    .extend(here.iter().copied().cloned());
                here.is_empty()
                    .then(|| "the files of docker are not on this machine".to_owned())
            }
            Err(error) => Some(error),
        };
        let Some(reason) = reason.filter(|_| !docker.has_failed) else {
            return Ok(());
        };
        docker.has_failed = true;
        let line = format!(
            "min_free_disk looks only at the disk of the data directory: {}",
            one_line(&reason)
        );
        terminal.borrow_mut().log(LogLevel::Warn, &line)
    }
}

/// How far the question to docker is.
struct Docker {
    /// None once docker has answered.
    ask_at: Option<Instant>,
    has_failed: bool,
}

/// The directories in the answer to [`DOCKER_DISKS`].
fn docker_dirs(lines: &[String]) -> Result<Vec<PathBuf>, String> {
    let root = lines.first().map_or_default(PathBuf::from);
    if !root.is_absolute() {
        return Err("docker does not tell where it keeps its files".to_owned());
    }
    let has_containerd = lines.iter().any(|line| line.contains(CONTAINERD_IMAGES));
    let containerd = has_containerd.then(|| PathBuf::from(CONTAINERD_DIR));
    Ok([root].into_iter().chain(containerd).collect())
}

/// The bytes that a process without privileges can still write on the disk of
/// `path`, or of the directory where it will be.
fn free_space(path: &Path) -> io::Result<u64> {
    let mut found = Err(io::ErrorKind::NotFound.into());
    for path in path.ancestors() {
        found = free_on(path);
        if !matches!(&found, Err(error) if error.kind() == io::ErrorKind::NotFound) {
            break;
        }
    }
    found
}

/// The free space of the disk that the directory `path` is on.
#[cfg(unix)]
fn free_on(path: &Path) -> io::Result<u64> {
    let disk = rustix::fs::statvfs(path)?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

/// The free space of the disk that the directory `path` is on.
#[cfg(windows)]
fn free_on(path: &Path) -> io::Result<u64> {
    openrunner_windows::disk::free_bytes(path)
}

/// `bytes` in gigabytes with one digit after the point.
fn gigabytes(bytes: u64) -> String {
    let tenths = u128::from(bytes) * 10 / (1024 * 1024 * 1024);
    format!("{}.{}GB", tenths / 10, tenths % 10)
}

#[cfg(test)]
#[path = "gate_tests.rs"]
pub(crate) mod tests;
