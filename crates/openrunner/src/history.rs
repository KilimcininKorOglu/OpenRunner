//! The job history. While it is on, each job writes its log blocks to a
//! directory of its own under `<data_dir>/history`, and the blocks of its
//! steps stay there after their upload. Next to them are the step summaries
//! (`<step id>` and [`SUMMARY`]) and [`RECORD`], which is written again each
//! time a step changes.
//!
//! A record without a conclusion whose job does not run belongs to a job
//! that the end of its process cut.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::results::{Step, StepConclusion, StepStatus};
use openrunner_protocol::run_service::AcquiredJob;
use openrunner_protocol::timestamp::millisecond_utc;
use openrunner_worker::cache::dir_size;
use openrunner_worker::modes::remove_entry;
use openrunner_worker::queue::{QueueError, Sender, Upload, UploadKind};
use serde::{Deserialize, Serialize};

use crate::files::{self, FileError};
use crate::history_reader::{
    self as reader, Cursor, JobDetail, JobPage, LogPart, ReadError, SummaryPart,
};
use crate::job::Canceller;
use crate::setup::github_field;

/// The record of a job in its directory.
pub const RECORD: &str = "job.json";

/// The end of the file name of a step summary, after the step id.
pub const SUMMARY: &str = ".summary";

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error(transparent)]
    Random(#[from] RandomError),
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    File(#[from] FileError),
    #[error("the job record could not be made: {0}")]
    Json(#[from] serde_json::Error),
    #[error("a blocking file task did not finish")]
    Blocking,
}

/// How a job or a step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Success,
    Failure,
    Cancelled,
    Skipped,
    /// The job lost its lock while it ran.
    Abandoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    Pending,
    InProgress,
    Completed,
}

/// One step of a job; its log blocks are the files `<id>.<number>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    pub id: String,
    pub number: i32,
    pub name: String,
    pub status: Progress,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub conclusion: Option<Verdict>,
}

impl StepRecord {
    fn of(step: &Step<'_>) -> Self {
        Self {
            id: step.external_id.to_owned(),
            number: step.number,
            name: step.name.to_owned(),
            status: match step.status {
                StepStatus::Unknown | StepStatus::Pending => Progress::Pending,
                StepStatus::InProgress => Progress::InProgress,
                StepStatus::Completed => Progress::Completed,
            },
            started_at: step.started_at.map(millisecond_utc),
            finished_at: step.completed_at.map(millisecond_utc),
            conclusion: match step.conclusion {
                StepConclusion::Unknown => None,
                StepConclusion::Success => Some(Verdict::Success),
                StepConclusion::Failure => Some(Verdict::Failure),
                StepConclusion::Cancelled => Some(Verdict::Cancelled),
                StepConclusion::Skipped => Some(Verdict::Skipped),
            },
        }
    }
}

/// What the history keeps of a job beside its logs. A field that the job
/// message leaves out is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub registration: String,
    pub job_id: String,
    pub name: String,
    pub repository: String,
    pub workflow: String,
    pub run_id: String,
    pub run_number: String,
    pub run_attempt: String,
    pub event: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub sha: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub conclusion: Option<Verdict>,
    /// In the order of their numbers.
    pub steps: Vec<StepRecord>,
    /// The errors of the job itself, which are in no step log.
    pub errors: Vec<String>,
}

impl JobRecord {
    /// The record of `job`, which `registration` starts at `now`.
    #[must_use]
    pub fn new(registration: &str, job: &AcquiredJob, now: SystemTime) -> Self {
        let github = |field: &str| {
            job.body
                .as_ref()
                .ok()
                .and_then(|body| github_field(body, field))
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            registration: registration.to_owned(),
            job_id: job.job_id.clone(),
            name: job.display_name.clone(),
            repository: github("repository"),
            workflow: github("workflow"),
            run_id: github("run_id"),
            run_number: github("run_number"),
            run_attempt: github("run_attempt"),
            event: github("event_name"),
            git_ref: github("ref"),
            sha: github("sha"),
            started_at: millisecond_utc(now),
            finished_at: None,
            conclusion: None,
            steps: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn update(&mut self, steps: &[Step<'_>]) {
        for step in steps.iter().map(StepRecord::of) {
            match self.steps.iter_mut().find(|known| known.id == step.id) {
                Some(known) => *known = step,
                None => self.steps.push(step),
            }
        }
        self.steps.sort_by_key(|step| step.number);
    }
}

/// What the ended jobs of the history may take; the oldest go first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_age: Duration,
    pub max_bytes: u64,
}

impl Default for Limits {
    /// 90 days and 5 GiB.
    fn default() -> Self {
        Self {
            max_age: Duration::from_hours(90 * 24),
            max_bytes: 5 * 1024 * 1024 * 1024,
        }
    }
}

/// A job that runs.
#[derive(Clone)]
pub(crate) struct RunningJob {
    pub registration: String,
    pub canceller: Canceller,
}

/// The running jobs by the names of their directories.
pub(crate) type RunningJobs = Arc<Mutex<BTreeMap<String, RunningJob>>>;

pub(crate) fn locked(running: &RunningJobs) -> MutexGuard<'_, BTreeMap<String, RunningJob>> {
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The history of the process; a clone is the same history.
#[derive(Clone)]
pub struct History(Rc<Shared>);

struct Shared {
    dir: PathBuf,
    on: bool,
    limits: Cell<Limits>,
    running: RunningJobs,
}

impl History {
    /// The history in `dir`; it records no job unless it is `on`.
    #[must_use]
    pub fn new(dir: PathBuf, limits: Limits, on: bool) -> Self {
        Self(Rc::new(Shared {
            dir,
            on,
            limits: Cell::new(limits),
            running: RunningJobs::default(),
        }))
    }

    #[must_use]
    pub fn is_on(&self) -> bool {
        self.0.on
    }

    /// Puts other limits in use from the next [`History::prune`] on.
    pub fn set_limits(&self, limits: Limits) {
        self.0.limits.set(limits);
    }

    /// Makes the directory of a job, which `canceller` stops, and writes
    /// `record` to it.
    ///
    /// # Errors
    ///
    /// Fails when the directory or the record cannot be written; the job is
    /// not in the history then.
    pub async fn start(
        &self,
        record: JobRecord,
        canceller: Canceller,
    ) -> Result<Rc<Recorder>, HistoryError> {
        let name = new_guid()?;
        let dir = self.0.dir.join(&name);
        let job = RunningJob {
            registration: record.registration.clone(),
            canceller,
        };
        // Before the directory exists, so that no prune takes it.
        locked(&self.0.running).insert(name.clone(), job);
        let recorder = Recorder {
            name,
            dir: dir.clone(),
            running: Arc::clone(&self.0.running),
            record: RefCell::new(record),
            failure: RefCell::new(None),
        };
        blocking(move || {
            files::create_private_dir(&dir).map_err(|source| HistoryError::Io { path: dir, source })
        })
        .await?;
        recorder.write().await?;
        Ok(Rc::new(recorder))
    }

    /// Removes the ended jobs that are over the limits at `now`, the oldest
    /// first, and returns what could not be done.
    pub async fn prune(&self, now: SystemTime) -> Vec<String> {
        let dir = self.0.dir.clone();
        let running = Arc::clone(&self.0.running);
        let limits = self.0.limits.get();
        tokio::task::spawn_blocking(move || prune(&dir, &running, limits, now))
            .await
            .unwrap_or_else(|_| vec![HistoryError::Blocking.to_string()])
    }

    /// The running jobs, each with its registration.
    #[must_use]
    pub fn running(&self) -> BTreeMap<String, String> {
        locked(&self.0.running)
            .iter()
            .map(|(id, job)| (id.clone(), job.registration.clone()))
            .collect()
    }

    /// Cancels the job `id` with `timeout`; returns false when it does not
    /// run.
    #[must_use]
    pub fn cancel(&self, id: &str, timeout: Duration) -> bool {
        let running = locked(&self.0.running);
        let Some(job) = running.get(id) else {
            return false;
        };
        job.canceller.cancel(timeout);
        true
    }

    /// The jobs of page `page`, counted from 1.
    ///
    /// # Errors
    ///
    /// Fails when the history cannot be read.
    pub async fn page(&self, page: usize) -> Result<JobPage, ReadError> {
        self.read(move |dir, running| reader::page(dir, running, page))
            .await
    }

    /// The job `id` with its steps.
    ///
    /// # Errors
    ///
    /// Fails when there is no such job or it cannot be read.
    pub async fn job(&self, id: String) -> Result<JobDetail, ReadError> {
        self.read(move |dir, running| reader::job(dir, running, &id))
            .await
    }

    /// The log of the step `step` of the job `id` from `from` on, at most
    /// `limit` bytes of it.
    ///
    /// # Errors
    ///
    /// Fails when there is no such job or it cannot be read.
    pub async fn log(
        &self,
        id: String,
        step: String,
        from: Cursor,
        limit: u64,
    ) -> Result<LogPart, ReadError> {
        self.read(move |dir, _| reader::log(dir, &id, &step, from, limit))
            .await
    }

    /// The summary of the step `step` of the job `id` from the byte `offset`
    /// on, at most `limit` bytes of it.
    ///
    /// # Errors
    ///
    /// Fails when there is no such summary or it cannot be read.
    pub async fn summary(
        &self,
        id: String,
        step: String,
        offset: u64,
        limit: u64,
    ) -> Result<SummaryPart, ReadError> {
        self.read(move |dir, _| reader::summary(dir, &id, &step, offset, limit))
            .await
    }

    /// Runs a read off the runtime thread.
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Path, &RunningJobs) -> Result<T, ReadError> + Send + 'static,
    ) -> Result<T, ReadError> {
        let dir = self.0.dir.clone();
        let running = Arc::clone(&self.0.running);
        tokio::task::spawn_blocking(move || work(&dir, &running))
            .await
            .map_err(|_| ReadError::Blocking)?
    }
}

/// Writes the history of one running job.
pub struct Recorder {
    name: String,
    dir: PathBuf,
    running: RunningJobs,
    record: RefCell<JobRecord>,
    /// The first write that failed; the job goes on without it.
    failure: RefCell<Option<HistoryError>>,
}

impl Recorder {
    /// The directory of the job, which its log blocks go to.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Keeps the errors of the job itself for the last write.
    pub fn set_errors(&self, errors: Vec<String>) {
        self.record.borrow_mut().errors = errors;
    }

    /// Writes the end of the job at `now`; returns the first write that
    /// failed since its start.
    pub async fn finish(&self, verdict: Verdict, now: SystemTime) -> Option<HistoryError> {
        {
            let mut record = self.record.borrow_mut();
            record.finished_at = Some(millisecond_utc(now));
            record.conclusion = Some(verdict);
        }
        self.note(self.write().await);
        self.failure.take()
    }

    async fn update(&self, steps: &[Step<'_>]) {
        self.record.borrow_mut().update(steps);
        self.note(self.write().await);
    }

    /// Puts a summary after the ones that `step_id` has already.
    async fn keep_summary(&self, step_id: &str, source: PathBuf) {
        let kept = self.dir.join(format!("{step_id}{SUMMARY}"));
        let copied = blocking(move || {
            let text = fs::read(&source).map_err(|error| HistoryError::Io {
                path: source,
                source: error,
            })?;
            append_block(&kept, &text).map_err(|error| HistoryError::Io {
                path: kept,
                source: error,
            })
        });
        self.note(copied.await);
    }

    async fn write(&self) -> Result<(), HistoryError> {
        let text = serde_json::to_vec(&*self.record.borrow())?;
        let path = self.dir.join(RECORD);
        blocking(move || Ok(files::write_private(&path, &text)?)).await
    }

    fn note(&self, written: Result<(), HistoryError>) {
        if let Err(error) = written {
            self.failure.borrow_mut().get_or_insert(error);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        locked(&self.running).remove(&self.name);
    }
}

/// Adds `text` to the end of `path`, after an empty line when the file has
/// text already.
fn append_block(path: &Path, text: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    let gap: &[u8] = if file.metadata()?.len() == 0 {
        b""
    } else {
        b"\n"
    };
    file.write_all(&[gap, text].concat())
}

/// Runs file work off the runtime thread.
async fn blocking(
    work: impl FnOnce() -> Result<(), HistoryError> + Send + 'static,
) -> Result<(), HistoryError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| HistoryError::Blocking)?
}

/// A sender that also puts the step updates and the step summaries of a job
/// in its history, before they are sent: a results call that waits does not
/// hold them back.
pub struct Recorded<S> {
    pub inner: S,
    pub recorder: Option<Rc<Recorder>>,
}

impl<S: Sender> Sender for Recorded<S> {
    async fn upload(&self, upload: &Upload) -> Result<(), QueueError> {
        if let Some(recorder) = &self.recorder
            && upload.kind == UploadKind::Summary
        {
            let source = upload.block.path.clone();
            recorder.keep_summary(&upload.shown_in, source).await;
        }
        self.inner.upload(upload).await
    }

    async fn update(&self, parent_id: &str, steps: &[Step<'_>]) -> Result<(), QueueError> {
        if let Some(recorder) = &self.recorder {
            recorder.update(steps).await;
        }
        self.inner.update(parent_id, steps).await
    }

    async fn start_feed(&self) -> Vec<QueueError> {
        self.inner.start_feed().await
    }

    async fn feed(&self, step_id: &str, lines: &[&str], start_line: i64) -> Vec<QueueError> {
        self.inner.feed(step_id, lines, start_line).await
    }

    fn close_feed(&self) -> Option<QueueError> {
        self.inner.close_feed()
    }

    fn failed(&self, error: &QueueError) {
        self.inner.failed(error);
    }
}

/// An ended job, or anything else found in the history directory.
struct Ended {
    path: PathBuf,
    changed: SystemTime,
    bytes: u64,
}

impl Ended {
    /// Its age counts from the last write of its record; without one, from
    /// its own last change. No link is followed.
    fn read(path: PathBuf) -> io::Result<Self> {
        let own = fs::symlink_metadata(&path)?;
        let record = if own.is_dir() {
            fs::symlink_metadata(path.join(RECORD)).ok()
        } else {
            None
        };
        Ok(Self {
            changed: record.unwrap_or(own).modified()?,
            bytes: dir_size(&path),
            path,
        })
    }
}

fn prune(dir: &Path, running: &RunningJobs, limits: Limits, now: SystemTime) -> Vec<String> {
    let mut jobs = match ended_jobs(dir, running) {
        Ok(jobs) => jobs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => return vec![format!("'{}' cannot be read: {error}", dir.display())],
    };
    jobs.sort_by_key(|job| job.changed);
    let mut total = jobs
        .iter()
        .fold(0_u64, |total, job| total.saturating_add(job.bytes));
    let mut failures = Vec::new();
    for job in jobs {
        let age = now.duration_since(job.changed).unwrap_or_default();
        if age <= limits.max_age && total <= limits.max_bytes {
            break;
        }
        match remove_entry(&job.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                failures.push(format!(
                    "'{}' cannot be removed: {error}",
                    job.path.display()
                ));
            }
            _ => total = total.saturating_sub(job.bytes),
        }
    }
    failures
}

/// What is in `dir` and belongs to no running job. An entry that another
/// prune removes meanwhile is left out.
fn ended_jobs(dir: &Path, running: &RunningJobs) -> io::Result<Vec<Ended>> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Looked up after the entry was seen: a job is in the set before its
        // directory exists.
        let runs = entry
            .file_name()
            .to_str()
            .is_some_and(|name| locked(running).contains_key(name));
        if runs {
            continue;
        }
        match Ended::read(entry.path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            job => jobs.push(job?),
        }
    }
    Ok(jobs)
}

#[cfg(test)]
#[path = "history_tests.rs"]
pub(crate) mod tests;
