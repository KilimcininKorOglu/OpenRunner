//! The timeline records and logs of one job as the runner's
//! `ExecutionContext` keeps them: each step is a `Task` record under the job
//! record with its own paging log, and every line of a step goes to the job
//! log and the live feed too (`ExecutionContext.cs:385-480`, `:503-630`,
//! `:1099-1120`).
//!
//! A run service job sends only `Task` records to the results service
//! (`ResultsHttpClient.cs:587`), so the job record is not queued.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::log::{Block, LogError, PagingLog};
use crate::mask::SecretMasker;
use crate::queue::{Queues, Record, RecordState, RecordType, Sender, TaskResult, Upload};

/// `WellKnownTags.Error` (`ExecutionContext.cs:1688`).
pub const ERROR_TAG: &str = "##[error]";

/// `_maxIssueMessageLength` (`ExecutionContext.cs:146`), in UTF-16 units.
pub const MAX_ISSUE_LENGTH: usize = 4096;

/// The name of the first record of every job (`JobExtension.cs:70`).
pub const SET_UP_JOB: &str = "Set up job";

/// The records and logs of one job; the job log is the log of the job id.
pub struct Timeline<'q, S> {
    queues: &'q Queues<S>,
    masker: SecretMasker,
    dir: PathBuf,
    job_id: String,
    job_log: PagingLog,
    clock: fn() -> SystemTime,
    /// `_childTimelineRecordOrder`.
    order: i32,
}

/// One step: its record and its log.
pub struct StepRun {
    record: Record,
    log: PagingLog,
}

impl StepRun {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.record.id
    }
}

/// What the "Set up job" record of a self-hosted runner writes first
/// (`JobExtension.cs:83-100`): an OAuth registration takes the `clientId`
/// branch.
pub struct RunnerLines<'a> {
    pub version: &'a str,
    pub name: &'a str,
    /// The variable `system.runnerGroupName`, when the job message has it.
    pub group: Option<&'a str>,
    pub machine: &'a str,
}

impl<'q, S: Sender> Timeline<'q, S> {
    /// The timeline of the job `job_id`, whose block files go to `dir`.
    ///
    /// # Errors
    ///
    /// `RecordId` when `job_id` is not a lower-case GUID.
    pub fn new(
        queues: &'q Queues<S>,
        masker: SecretMasker,
        dir: &Path,
        job_id: &str,
        clock: fn() -> SystemTime,
    ) -> Result<Self, LogError> {
        Ok(Self {
            queues,
            masker,
            dir: dir.to_path_buf(),
            job_id: job_id.to_owned(),
            job_log: PagingLog::new(dir, job_id)?,
            clock,
            order: 0,
        })
    }

    /// `CreateChild`: a `Pending` record `id` under the job, ordered after
    /// the steps before it (`InitializeTimelineRecord`,
    /// `ExecutionContext.cs:1338-1370`).
    ///
    /// # Errors
    ///
    /// `RecordId` when `id` is not a lower-case GUID.
    pub fn step(&mut self, id: &str, name: &str) -> Result<StepRun, LogError> {
        let log = PagingLog::new(&self.dir, id)?;
        self.order = self.order.saturating_add(1);
        let record = Record {
            id: id.to_owned(),
            parent_id: self.job_id.clone(),
            record_type: RecordType::Task,
            order: self.order,
            name: name.to_owned(),
            state: RecordState::Pending,
            start_time: None,
            finish_time: None,
            result: None,
        };
        self.queues.queue_record(record.clone());
        Ok(StepRun { record, log })
    }

    /// `Start`: the record is in progress from now.
    pub fn start(&self, step: &mut StepRun) {
        step.record.start_time = Some((self.clock)());
        step.record.state = RecordState::InProgress;
        self.queues.queue_record(step.record.clone());
    }

    /// `Write(tag, message)`: the masked text goes to the step log, the job
    /// log and the live feed; returns its line number in the step log.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn write(&mut self, step: &mut StepRun, tag: &str, message: &str) -> Result<u64, LogError> {
        let text = format!("{tag}{message}");
        let masked = self.masker.mask(&text);
        let now = (self.clock)();
        let written = step.log.write(&masked, now)?;
        self.queue_block(&step.record.id, written.block);
        let job = self.job_log.write(&masked, now)?;
        self.queue_block(&self.job_id, job.block);
        let number = i64::try_from(written.line).unwrap_or(i64::MAX);
        self.queues.queue_line(&step.record.id, &masked, number);
        Ok(written.line)
    }

    /// `Output`: a line without a tag.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn output(&mut self, step: &mut StepRun, message: &str) -> Result<u64, LogError> {
        self.write(step, "", message)
    }

    /// `Error(message)`: `AddIssue` masks the message and cuts it to
    /// [`MAX_ISSUE_LENGTH`], then writes it with [`ERROR_TAG`]; an empty
    /// message writes no line (`ExecutionContext.cs:796-860`).
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn error(&mut self, step: &mut StepRun, message: &str) -> Result<Option<u64>, LogError> {
        if message.is_empty() {
            return Ok(None);
        }
        let masked = self.masker.mask(message).into_owned();
        self.write(step, ERROR_TAG, utf16_prefix(&masked, MAX_ISSUE_LENGTH))
            .map(Some)
    }

    /// `Complete(result)`: the record is completed now with `result`, then
    /// the step log ends.
    ///
    /// # Errors
    ///
    /// `Io` when the last block cannot be flushed.
    pub fn complete(&self, mut step: StepRun, result: TaskResult) -> Result<Record, LogError> {
        step.record.finish_time = Some((self.clock)());
        step.record.result = Some(result);
        step.record.state = RecordState::Completed;
        self.queues.queue_record(step.record.clone());
        let block = step.log.end()?;
        self.queue_block(&step.record.id, block);
        Ok(step.record)
    }

    /// The job context's `Complete`: the job log ends.
    ///
    /// # Errors
    ///
    /// `Io` when the last block cannot be flushed.
    pub fn end(mut self) -> Result<(), LogError> {
        let block = self.job_log.end()?;
        self.queue_block(&self.job_id, block);
        Ok(())
    }

    fn queue_block(&self, record_id: &str, block: Option<Block>) {
        if let Some(block) = block {
            self.queues.queue_upload(Upload {
                record_id: record_id.to_owned(),
                block,
            });
        }
    }
}

/// A job that fails while it is set up: the "Set up job" record `step_id`
/// starts, writes the runner lines and `error`, and completes as failed
/// (`JobExtension.cs:63-100`, `:710-737`); then the job log ends, as
/// `CompleteJobAsync` completes the job context (`JobRunner.cs:290-293`).
///
/// # Errors
///
/// `RecordId` when `step_id` is not a lower-case GUID, `Io` when a block
/// file cannot be written.
pub fn fail_setup<S: Sender>(
    mut timeline: Timeline<'_, S>,
    step_id: &str,
    runner: &RunnerLines<'_>,
    error: &str,
) -> Result<(), LogError> {
    let mut step = timeline.step(step_id, SET_UP_JOB)?;
    timeline.start(&mut step);
    let version = format!("Current runner version: '{}'", runner.version);
    timeline.output(&mut step, &version)?;
    timeline.output(&mut step, &format!("Runner name: '{}'", runner.name))?;
    if let Some(group) = runner.group {
        timeline.output(&mut step, &format!("Runner group name: '{group}'"))?;
    }
    timeline.output(&mut step, &format!("Machine name: '{}'", runner.machine))?;
    timeline.error(&mut step, error)?;
    timeline.complete(step, TaskResult::Failed)?;
    timeline.end()
}

/// The longest start of `text` that holds at most `units` UTF-16 units.
/// .NET cuts a string by units and may split a surrogate pair; a Rust
/// string cannot hold half a pair, so that character is left out.
fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (index, c) in text.char_indices() {
        count += c.len_utf16();
        if count > units {
            return &text[..index];
        }
    }
    text
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
