//! Reads the job history. A job and a step are named by GUIDs only, so no
//! name of a request can lead out of the history directory, and no link in
//! it is followed.

use std::cmp::Reverse;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use openrunner_worker::log::{BOM, is_guid};
use serde::Serialize;

use crate::history::{JobRecord, RECORD, RunningJobs, SUMMARY, locked};

/// The jobs of one page.
pub const PAGE_SIZE: usize = 25;

/// A larger record is not read: a job on the host can write to the history.
const MAX_RECORD: u64 = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("the history has no such entry")]
    NotFound,
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("a blocking file task did not finish")]
    Blocking,
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> ReadError {
    let path = path.to_path_buf();
    move |source| match source.kind() {
        io::ErrorKind::NotFound => ReadError::NotFound,
        _ => ReadError::Io { path, source },
    }
}

/// A job as a list shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobEntry {
    pub id: String,
    /// A job that neither runs nor has a conclusion was cut by the end of
    /// its process.
    pub running: bool,
    /// The record, which has no steps and no errors here; none when it cannot
    /// be read.
    pub record: Option<JobRecord>,
}

/// One page of the jobs: the running ones, then the ones that ended last.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobPage {
    pub page: usize,
    pub page_size: usize,
    /// The jobs of all pages.
    pub total: usize,
    pub jobs: Vec<JobEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobDetail {
    pub id: String,
    pub running: bool,
    pub record: Option<JobRecord>,
    /// The ids of the steps that have a summary.
    pub summaries: Vec<String>,
}

/// A place in the log of a step: a byte of one of its block files, which are
/// counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Cursor {
    pub block: u32,
    pub offset: u64,
}

impl Cursor {
    pub const START: Self = Self {
        block: 1,
        offset: 0,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogPart {
    pub text: String,
    /// Where the next part starts.
    pub next: Cursor,
    /// Whether more of the log was there already.
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SummaryPart {
    pub text: String,
    /// The byte where the next part starts.
    pub next: u64,
    /// Whether the summary may go on there.
    pub more: bool,
}

/// The jobs of page `page` (counted from 1) of the history in `dir`.
pub(crate) fn page(dir: &Path, running: &RunningJobs, page: usize) -> Result<JobPage, ReadError> {
    let mut jobs = match recorded(dir) {
        Err(ReadError::NotFound) => Vec::new(),
        jobs => jobs?,
    };
    // Taken after the look at the directory: a job runs before its directory
    // exists, and its record has the conclusion before it stops running.
    let runs = locked(running).clone();
    jobs.sort_by_cached_key(|(id, changed)| {
        (!runs.contains_key(id), Reverse(*changed), id.clone())
    });
    let total = jobs.len();
    let first = page.saturating_sub(1).saturating_mul(PAGE_SIZE);
    let jobs = jobs
        .into_iter()
        .skip(first)
        .take(PAGE_SIZE)
        .map(|(id, _)| {
            let record = read_record(&dir.join(&id)).map(|record| JobRecord {
                steps: Vec::new(),
                errors: Vec::new(),
                ..record
            });
            JobEntry {
                running: is_running(runs.contains_key(&id), record.as_ref()),
                id,
                record,
            }
        })
        .collect();
    Ok(JobPage {
        page,
        page_size: PAGE_SIZE,
        total,
        jobs,
    })
}

/// The jobs in `dir` that have a record, with its last change. One that is
/// removed meanwhile is left out.
fn recorded(dir: &Path) -> Result<Vec<(String, SystemTime)>, ReadError> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let entry = entry.map_err(io_error(dir))?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_guid(&id)
            && is_dir(&entry.path())
            && let Ok(record) = fs::symlink_metadata(entry.path().join(RECORD))
            && record.is_file()
        {
            let changed = record.modified().map_err(io_error(dir))?;
            jobs.push((id, changed));
        }
    }
    Ok(jobs)
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir())
}

fn read_record(job: &Path) -> Option<JobRecord> {
    let text = read_part(&job.join(RECORD), 0, MAX_RECORD).ok()?;
    serde_json::from_slice(&text).ok()
}

/// Opens a regular file; anything else is not there for the reader.
fn open(path: &Path) -> Result<File, ReadError> {
    let entry = fs::symlink_metadata(path).map_err(io_error(path))?;
    if !entry.is_file() {
        return Err(ReadError::NotFound);
    }
    File::open(path).map_err(io_error(path))
}

fn is_running(runs: bool, record: Option<&JobRecord>) -> bool {
    runs && record.is_none_or(|record| record.conclusion.is_none())
}

/// The directory of the job `id`.
fn job_dir(dir: &Path, id: &str) -> Result<PathBuf, ReadError> {
    let job = dir.join(id);
    if is_guid(id) && is_dir(&job) {
        Ok(job)
    } else {
        Err(ReadError::NotFound)
    }
}

/// The job `id` with its steps.
pub(crate) fn job(dir: &Path, running: &RunningJobs, id: &str) -> Result<JobDetail, ReadError> {
    let job = job_dir(dir, id)?;
    // Before the record is read, see `page`.
    let runs = locked(running).contains_key(id);
    let record = read_record(&job);
    let mut summaries = Vec::new();
    for entry in fs::read_dir(&job).map_err(io_error(&job))? {
        let name = entry.map_err(io_error(&job))?.file_name();
        let step = name.to_str().and_then(|name| name.strip_suffix(SUMMARY));
        summaries.extend(step.filter(|step| is_guid(step)).map(str::to_owned));
    }
    summaries.sort_unstable();
    Ok(JobDetail {
        id: id.to_owned(),
        running: is_running(runs, record.as_ref()),
        record,
        summaries,
    })
}

/// The log of `step` from `from` on, at most `limit` bytes of it, which must
/// hold more than one character. A step that has written nothing yet has an
/// empty log.
pub(crate) fn log(
    dir: &Path,
    id: &str,
    step: &str,
    from: Cursor,
    limit: u64,
) -> Result<LogPart, ReadError> {
    let job = job_dir(dir, id)?;
    if !is_guid(step) {
        return Err(ReadError::NotFound);
    }
    let block = |number: u32| job.join(format!("{step}.{number}"));
    let following = from.block.saturating_add(1);
    // Looked up before the read: a block has its last line once the next
    // one exists.
    let closed = fs::symlink_metadata(block(following)).is_ok();
    let bytes = match read_part(&block(from.block), from.offset, limit) {
        Err(ReadError::NotFound) => Vec::new(),
        bytes => bytes?,
    };
    let whole = whole_characters(&bytes);
    let at_end = (bytes.len() as u64) < limit;
    let next = if at_end && closed {
        Cursor {
            block: following,
            offset: 0,
        }
    } else {
        Cursor {
            offset: from.offset.saturating_add(whole.len() as u64),
            ..from
        }
    };
    let text = if from.offset == 0 {
        whole.strip_prefix(BOM).unwrap_or(whole)
    } else {
        whole
    };
    Ok(LogPart {
        text: String::from_utf8_lossy(text).into_owned(),
        next,
        more: !at_end || closed,
    })
}

/// The at most `limit` bytes from `offset` on; none after the end.
fn read_part(path: &Path, offset: u64, limit: u64) -> Result<Vec<u8>, ReadError> {
    let mut file = open(path)?;
    let end = file.metadata().map_err(io_error(path))?.len();
    let start = SeekFrom::Start(offset.min(end));
    file.seek(start).map_err(io_error(path))?;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(io_error(path))?;
    Ok(bytes)
}

/// `bytes` without a character at their end that is not complete.
fn whole_characters(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
        _ => bytes,
    }
}

/// The summary of `step` from the byte `offset` on, at most `limit` bytes of
/// it, which must hold more than one character.
pub(crate) fn summary(
    dir: &Path,
    id: &str,
    step: &str,
    offset: u64,
    limit: u64,
) -> Result<SummaryPart, ReadError> {
    let job = job_dir(dir, id)?;
    if !is_guid(step) {
        return Err(ReadError::NotFound);
    }
    let path = job.join(format!("{step}{SUMMARY}"));
    let bytes = read_part(&path, offset, limit)?;
    let whole = whole_characters(&bytes);
    Ok(SummaryPart {
        text: String::from_utf8_lossy(whole).into_owned(),
        next: offset.saturating_add(whole.len() as u64),
        more: bytes.len() as u64 == limit,
    })
}

#[cfg(test)]
#[path = "history_reader_tests.rs"]
mod tests;
