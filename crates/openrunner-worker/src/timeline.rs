//! The timeline records and logs of one job: each step is a `Task` record
//! under the job record
//! with its own paging log, and every line of a step goes to the job log and
//! the live feed too.
//!
//! A run service job sends only `Task` records to the results service, so
//! the job record is not queued.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use openrunner_protocol::run_service::{
    Annotation, AnnotationLevel, Conclusion, StepResult, StepResultStatus,
};
use openrunner_protocol::timestamp::round_trip_utc;

use crate::containers::Log;
use crate::log::{Block, LogError, PagingLog};
use crate::mask::{self, SecretMasker};
use crate::queue::{
    Queues, Record, RecordState, RecordType, Sender, TaskResult, Upload, UploadKind,
};

/// The tag before a command line in a log.
pub const COMMAND_TAG: &str = "##[command]";

/// The tag before an error line.
pub const ERROR_TAG: &str = "##[error]";

/// The tag before a warning line.
pub const WARNING_TAG: &str = "##[warning]";

/// The tag before a notice line.
pub const NOTICE_TAG: &str = "##[notice]";

/// The tag before a debug line.
pub const DEBUG_TAG: &str = "##[debug]";

/// Maximum buffered diagnostic log bytes kept in memory for one job (16 MiB).
const MAX_DIAG_BYTES: usize = 16 * 1024 * 1024;

/// The longest issue message kept, in UTF-16 units.
pub const MAX_ISSUE_LENGTH: usize = 4096;

/// The name of the first record of every job.
pub const SET_UP_JOB: &str = "Set up job";

/// The name of the final record of every job that finishes set up.
pub const COMPLETE_JOB: &str = "Complete job";

/// Maximum recorded annotations per issue type (`Error`, `Warning`) on one record.
pub const MAX_ISSUES_PER_TYPE: usize = 10;

/// Step results and job-level annotations collected over one job timeline.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CompletedTimeline {
    pub step_results: Vec<StepResult>,
    pub job_annotations: Vec<Annotation>,
}

/// Issue payload written to a step's log and annotations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub level: AnnotationLevel,
    pub message: String,
    pub file: Option<String>,
    pub start_line: i64,
    pub end_line: i64,
    pub start_column: i64,
    pub end_column: i64,
    pub title: Option<String>,
    pub log_override: Option<String>,
}

impl Issue {
    /// Plain single-line issue without file, line, column, or title metadata.
    #[must_use]
    pub fn plain(level: AnnotationLevel, message: impl Into<String>) -> Self {
        Self {
            level,
            message: message.into(),
            file: None,
            start_line: 0,
            end_line: 0,
            start_column: 0,
            end_column: 0,
            title: None,
            log_override: None,
        }
    }
}

/// The records and logs of one job; the job log is the log of the job id.
pub struct Timeline<'q, S> {
    queues: &'q Queues<S>,
    masker: SecretMasker,
    dir: PathBuf,
    job_id: String,
    job_log: PagingLog,
    clock: fn() -> SystemTime,
    /// The order of the last child record.
    order: i32,
    /// Whether the child order was already doubled for post job steps.
    expanded: bool,
    /// The number of post job steps registered.
    posts: i32,
    /// Whether `##[debug]` lines are written.
    write_debug: bool,
    /// Whether the lines of a new step are in its log file at once.
    live: bool,
    step_results: Vec<StepResult>,
    job_annotations: Vec<Annotation>,
    job_error_count: usize,
    diag_log: Vec<u8>,
}

/// One step: its record and its log.
pub struct StepRun {
    record: Record,
    log: PagingLog,
    step_type: Option<String>,
    action_name: Option<String>,
    annotations: Vec<Annotation>,
    error_count: usize,
    warning_count: usize,
    notice_count: usize,
}

impl StepRun {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.record.id
    }

    /// Sets telemetry metadata recorded on the completed step result.
    pub fn set_telemetry(&mut self, step_type: &str, action_name: Option<String>) {
        self.step_type = Some(step_type.to_owned());
        self.action_name = action_name;
    }
}

/// The registration values the "Set up job" record writes first.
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
            expanded: false,
            posts: 0,
            write_debug: false,
            live: false,
            step_results: Vec::new(),
            job_annotations: Vec::new(),
            job_error_count: 0,
            diag_log: Vec::new(),
        })
    }

    /// Enables or disables `##[debug]` lines for this timeline.
    pub fn set_debug(&mut self, enabled: bool) {
        self.write_debug = enabled;
    }

    /// Whether `##[debug]` lines are written.
    #[must_use]
    pub fn writes_debug(&self) -> bool {
        self.write_debug
    }

    /// Lets a reader follow the log files of the steps made from now on:
    /// each line is in its file at once.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
    }

    fn step_log(&self, id: &str) -> Result<PagingLog, LogError> {
        Ok(PagingLog::new(&self.dir, id)?.live(self.live))
    }

    /// A new child: a `Pending` record `id` under the job, ordered after the
    /// steps before it.
    ///
    /// # Errors
    ///
    /// `RecordId` when `id` is not a lower-case GUID.
    pub fn step(&mut self, id: &str, name: &str) -> Result<StepRun, LogError> {
        let log = self.step_log(id)?;
        self.order = self.order.saturating_add(1);
        Ok(self.child(id, name, self.order, log))
    }

    /// The record of a post job step. The first one
    /// doubles the child order, which keeps the orders after the children
    /// made so far for post job steps; each one takes the highest order
    /// still free, so the last registered runs first and comes first.
    ///
    /// # Errors
    ///
    /// `RecordId` when `id` is not a lower-case GUID.
    pub fn post_step(&mut self, id: &str, name: &str) -> Result<StepRun, LogError> {
        let log = self.step_log(id)?;
        if !self.expanded {
            self.expanded = true;
            self.order = self.order.saturating_mul(2);
        }
        let order = self.order.saturating_sub(self.posts);
        self.posts = self.posts.saturating_add(1);
        Ok(self.child(id, name, order, log))
    }

    /// Queues the `Pending` record of a new child and returns its step.
    fn child(&self, id: &str, name: &str, order: i32, log: PagingLog) -> StepRun {
        let record = Record {
            id: id.to_owned(),
            parent_id: self.job_id.clone(),
            record_type: RecordType::Task,
            order,
            name: name.to_owned(),
            state: RecordState::Pending,
            start_time: None,
            finish_time: None,
            result: None,
        };
        self.queues.queue_record(record.clone());
        StepRun {
            record,
            log,
            step_type: None,
            action_name: None,
            annotations: Vec::new(),
            error_count: 0,
            warning_count: 0,
            notice_count: 0,
        }
    }

    /// The record is in progress from now.
    pub fn start(&self, step: &mut StepRun) {
        step.record.start_time = Some((self.clock)());
        step.record.state = RecordState::InProgress;
        self.queues.queue_record(step.record.clone());
    }

    /// Updates the record's display name and queues it.
    pub fn rename(&self, step: &mut StepRun, name: &str) {
        name.clone_into(&mut step.record.name);
        self.queues.queue_record(step.record.clone());
    }

    /// The masker used by this timeline.
    #[must_use]
    pub fn masker(&self) -> &SecretMasker {
        &self.masker
    }

    /// Directory holding the job's temporary log and archive files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Registers a secret value with the timeline's masker.
    ///
    /// # Errors
    ///
    /// Fails when the underlying masker rejects the new secret value.
    pub fn add_mask(&mut self, value: &str) -> Result<bool, mask::Error> {
        self.masker.add_mask_command(value)
    }

    /// Masks all known secrets in `text`.
    #[must_use]
    pub fn mask(&self, text: &str) -> String {
        self.masker.mask(text).into_owned()
    }

    /// Appends a timestamped, masked diagnostic trace line to the job's buffer.
    pub fn record_diag(&mut self, message: &str) {
        self.append_diag(&self.masker.mask(message), (self.clock)());
    }

    /// Returns and clears the accumulated masked diagnostic trace bytes.
    pub fn take_diag_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.diag_log)
    }

    /// Queues a scrubbed summary file for upload under `summary_id`, which is
    /// the id of `step` or of a part of it.
    pub fn queue_summary(&self, step: &StepRun, summary_id: &str, path: PathBuf) {
        self.queues.queue_upload(Upload {
            record_id: summary_id.to_owned(),
            shown_in: step.id().to_owned(),
            kind: UploadKind::Summary,
            block: Block {
                path,
                first: true,
                last: true,
                total_lines: 0,
            },
        });
    }

    /// Queues the zipped job diagnostic log archive for upload.
    pub fn queue_diag(&self, path: PathBuf) {
        self.queues.queue_upload(Upload {
            record_id: self.job_id.clone(),
            shown_in: self.job_id.clone(),
            kind: UploadKind::DiagLog,
            block: Block {
                path,
                first: true,
                last: true,
                total_lines: 0,
            },
        });
    }

    fn append_diag(&mut self, masked: &str, now: SystemTime) {
        if self.diag_log.len() >= MAX_DIAG_BYTES {
            return;
        }
        let _ = writeln!(self.diag_log, "{} {masked}", round_trip_utc(now));
    }

    /// `tag` and `message`, masked, go to the step log, the job log and the
    /// live feed; returns the line number in the step log.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn write(&mut self, step: &mut StepRun, tag: &str, message: &str) -> Result<u64, LogError> {
        let text = format!("{tag}{message}");
        let masked = self.masker.mask(&text);
        let now = (self.clock)();
        self.append_diag(&masked, now);
        let written = step.log.write(&masked, now)?;
        self.queue_block(&step.record.id, written.block);
        let job = self.job_log.write(&masked, now)?;
        self.queue_block(&self.job_id, job.block);
        let number = i64::try_from(written.line).unwrap_or(i64::MAX);
        self.queues.queue_line(&step.record.id, &masked, number);
        Ok(written.line)
    }

    /// An output line: a line without a tag.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn output(&mut self, step: &mut StepRun, message: &str) -> Result<u64, LogError> {
        self.write(step, "", message)
    }

    /// An error issue: the message is masked and cut to
    /// [`MAX_ISSUE_LENGTH`], then written with [`ERROR_TAG`]; an empty
    /// message writes no line.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn error(&mut self, step: &mut StepRun, message: &str) -> Result<Option<u64>, LogError> {
        self.issue(step, Issue::plain(AnnotationLevel::Failure, message))
    }

    /// A warning issue: as [`Timeline::error`] with [`WARNING_TAG`]. The
    /// issue itself goes
    /// to the step's annotations, which come with the step results.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn warning(&mut self, step: &mut StepRun, message: &str) -> Result<Option<u64>, LogError> {
        self.issue(step, Issue::plain(AnnotationLevel::Warning, message))
    }

    /// A notice issue written with [`NOTICE_TAG`]; the issue goes to the step's
    /// annotations.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn notice(&mut self, step: &mut StepRun, message: &str) -> Result<Option<u64>, LogError> {
        self.issue(step, Issue::plain(AnnotationLevel::Notice, message))
    }

    /// Records a structured issue (with optional file, line, column, title, and
    /// log override) on `step`.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn issue(&mut self, step: &mut StepRun, issue: Issue) -> Result<Option<u64>, LogError> {
        let Some(cut) = self.cut(&issue.message) else {
            return Ok(None);
        };
        let count = match issue.level {
            AnnotationLevel::Failure => &mut step.error_count,
            AnnotationLevel::Warning => &mut step.warning_count,
            AnnotationLevel::Notice => &mut step.notice_count,
        };
        let within_limit = *count < MAX_ISSUES_PER_TYPE;
        if within_limit {
            *count += 1;
        }
        let line = match issue.log_override.as_deref() {
            Some(over) => self.write(step, tag_for(issue.level), over)?,
            None => self.write(step, tag_for(issue.level), &cut)?,
        };
        if within_limit && !cut.trim().is_empty() {
            step.annotations.push(build_issue_annotation(
                issue,
                cut,
                line,
                i64::from(step.record.order),
            ));
        }
        Ok(Some(line))
    }

    /// A command line: a line with [`COMMAND_TAG`].
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn command(&mut self, step: &mut StepRun, message: &str) -> Result<u64, LogError> {
        self.write(step, COMMAND_TAG, message)
    }

    /// Writes each line of `message` with [`DEBUG_TAG`] when step debug output
    /// is enabled.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn debug(&mut self, step: &mut StepRun, message: &str) -> Result<(), LogError> {
        if !self.write_debug {
            return Ok(());
        }
        let joined = message.replace("\r\n", "\n");
        for line in joined.split('\n') {
            self.write(step, DEBUG_TAG, line)?;
        }
        Ok(())
    }

    /// Writes each line of `message` with [`DEBUG_TAG`] to the job log and
    /// live feed when step debug output is enabled.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn job_debug(&mut self, message: &str) -> Result<(), LogError> {
        if !self.write_debug {
            return Ok(());
        }
        let joined = message.replace("\r\n", "\n");
        for line in joined.split('\n') {
            self.write_job(DEBUG_TAG, line)?;
        }
        Ok(())
    }

    /// An error issue on the job context, such as the issue of a shutdown:
    /// the message as in [`Timeline::error`], then a write on
    /// the job context, which has no parent: the line goes to the job log
    /// alone and to the feed of the job record, numbered by the job log.
    /// Returns its line number in the job log.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be written.
    pub fn job_error(&mut self, message: &str) -> Result<Option<u64>, LogError> {
        let Some(cut) = self.cut(message) else {
            return Ok(None);
        };
        let within_limit = self.job_error_count < MAX_ISSUES_PER_TYPE;
        if within_limit {
            self.job_error_count += 1;
        }
        let line = self.write_job(ERROR_TAG, &cut)?;
        if within_limit && !cut.trim().is_empty() {
            self.job_annotations
                .push(make_annotation(AnnotationLevel::Failure, cut, line, 0));
        }
        Ok(Some(line))
    }

    fn write_job(&mut self, tag: &str, message: &str) -> Result<u64, LogError> {
        let text = format!("{tag}{message}");
        let masked = self.masker.mask(&text);
        let now = (self.clock)();
        self.append_diag(&masked, now);
        let written = self.job_log.write(&masked, now)?;
        self.queue_block(&self.job_id, written.block);
        let number = i64::try_from(written.line).unwrap_or(i64::MAX);
        self.queues.queue_line(&self.job_id, &masked, number);
        Ok(written.line)
    }

    /// The message of an issue: masked, then cut to [`MAX_ISSUE_LENGTH`];
    /// `None` for an empty one, which writes no line.
    fn cut(&self, message: &str) -> Option<String> {
        if message.is_empty() {
            return None;
        }
        let masked = self.masker.mask(message);
        Some(utf16_prefix(&masked, MAX_ISSUE_LENGTH).to_owned())
    }

    /// The record is completed now with `result`, then the step log ends.
    ///
    /// # Errors
    ///
    /// `Io` when the last block cannot be flushed.
    pub fn complete(&mut self, mut step: StepRun, result: TaskResult) -> Result<Record, LogError> {
        step.record.finish_time = Some((self.clock)());
        step.record.result = Some(result);
        step.record.state = RecordState::Completed;
        self.queues.queue_record(step.record.clone());
        let block = step.log.end()?;
        self.queue_block(&step.record.id, block);
        self.step_results.push(StepResult {
            external_id: step.record.id.clone(),
            number: step.record.order,
            name: step.record.name.clone(),
            action_name: step.action_name,
            git_ref: None,
            step_type: step.step_type,
            status: StepResultStatus::Completed,
            conclusion: conclusion_of(result),
            started_at: step.record.start_time,
            completed_at: step.record.finish_time,
            annotations: step.annotations,
        });
        Ok(step.record)
    }

    /// The job context completes: the job log ends and collected timeline
    /// outputs are returned.
    ///
    /// # Errors
    ///
    /// `Io` when the last block cannot be flushed.
    pub fn end(mut self) -> Result<CompletedTimeline, LogError> {
        let block = self.job_log.end()?;
        self.queue_block(&self.job_id, block);
        Ok(CompletedTimeline {
            step_results: self.step_results,
            job_annotations: self.job_annotations,
        })
    }

    fn queue_block(&self, record_id: &str, block: Option<Block>) {
        if let Some(block) = block {
            self.queues.queue_upload(Upload {
                record_id: record_id.to_owned(),
                shown_in: record_id.to_owned(),
                kind: UploadKind::Log,
                block,
            });
        }
    }
}

/// The log of a container step: "Initialize containers" and "Stop
/// containers" write their lines through it into the step's timeline.
///
/// The lines of a streaming docker command arrive in a callback that cannot
/// stop the command, so `StepLog` keeps the first failed block write,
/// writes nothing after it, and [`StepLog::finish`] returns it when the
/// commands are done; the caller then fails the step.
pub struct StepLog<'t, 'q, S> {
    timeline: &'t mut Timeline<'q, S>,
    step: &'t mut StepRun,
    failure: Option<LogError>,
}

impl<'t, 'q, S: Sender> StepLog<'t, 'q, S> {
    pub fn new(timeline: &'t mut Timeline<'q, S>, step: &'t mut StepRun) -> Self {
        Self {
            timeline,
            step,
            failure: None,
        }
    }

    /// The end of the step's docker commands.
    ///
    /// # Errors
    ///
    /// The first write that failed.
    pub fn finish(self) -> Result<(), LogError> {
        self.failure.map_or(Ok(()), Err)
    }

    fn keep<T>(
        &mut self,
        write: impl FnOnce(&mut Timeline<'q, S>, &mut StepRun) -> Result<T, LogError>,
    ) {
        if self.failure.is_none()
            && let Err(error) = write(self.timeline, self.step)
        {
            self.failure = Some(error);
        }
    }
}

impl<S: Sender> Log for StepLog<'_, '_, S> {
    fn command(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.command(step, text));
    }

    fn output(&mut self, line: &str) {
        self.keep(|timeline, step| timeline.output(step, line));
    }

    fn warning(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.warning(step, text));
    }

    fn error(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.error(step, text));
    }

    fn debug(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.debug(step, text));
    }
}

/// The start of "Set up job": its record `step_id`, the first child of the
/// job, starts and writes the version, name, group and machine lines.
///
/// # Errors
///
/// `RecordId` when `step_id` is not a lower-case GUID, `Io` when a block
/// file cannot be written.
pub fn start_setup<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step_id: &str,
    runner: &RunnerLines<'_>,
) -> Result<StepRun, LogError> {
    let mut step = timeline.step(step_id, SET_UP_JOB)?;
    step.set_telemetry("runner", Some("setup_job".to_owned()));
    timeline.start(&mut step);
    timeline.debug(&mut step, "Starting: Set up job")?;
    let version = format!("Current runner version: '{}'", runner.version);
    timeline.output(&mut step, &version)?;
    timeline.output(&mut step, &format!("Runner name: '{}'", runner.name))?;
    if let Some(group) = runner.group {
        timeline.output(&mut step, &format!("Runner group name: '{group}'"))?;
    }
    timeline.output(&mut step, &format!("Machine name: '{}'", runner.machine))?;
    Ok(step)
}

/// A job that fails while it is set up: "Set up job" starts as
/// [`start_setup`] starts it, writes `error`, and completes as failed; then
/// the job log ends.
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
    let mut step = start_setup(&mut timeline, step_id, runner)?;
    timeline.error(&mut step, error)?;
    timeline.complete(step, TaskResult::Failed)?;
    timeline.end().map(drop)
}

fn tag_for(level: AnnotationLevel) -> &'static str {
    match level {
        AnnotationLevel::Failure => ERROR_TAG,
        AnnotationLevel::Warning => WARNING_TAG,
        AnnotationLevel::Notice => NOTICE_TAG,
    }
}

fn build_issue_annotation(
    issue: Issue,
    message: String,
    log_line: u64,
    step_number: i64,
) -> Annotation {
    let mut start_line = issue.start_line;
    let mut end_line = if issue.end_line == 0 {
        issue.start_line
    } else {
        issue.end_line
    };
    let start_column = issue.start_column;
    let end_column = if issue.end_column == 0 {
        issue.start_column
    } else {
        issue.end_column
    };
    let path = issue.file.filter(|path| !path.trim().is_empty());
    if path.is_none() && start_line == 0 && log_line != 0 {
        let line_num = i64::try_from(log_line).unwrap_or(i64::MAX);
        start_line = line_num;
        end_line = line_num;
    }
    Annotation {
        level: issue.level,
        message,
        title: issue.title,
        raw_details: None,
        path,
        is_infrastructure_issue: false,
        start_line,
        end_line,
        start_column,
        end_column,
        step_number,
    }
}

fn make_annotation(
    level: AnnotationLevel,
    message: String,
    line: u64,
    step_number: i64,
) -> Annotation {
    let line_num = i64::try_from(line).unwrap_or(i64::MAX);
    let mut annotation = Annotation::plain(level, message);
    annotation.start_line = line_num;
    annotation.end_line = line_num;
    annotation.step_number = step_number;
    annotation
}

fn conclusion_of(result: TaskResult) -> Conclusion {
    match result {
        TaskResult::Succeeded => Conclusion::Succeeded,
        TaskResult::SucceededWithIssues => Conclusion::SucceededWithIssues,
        TaskResult::Failed => Conclusion::Failed,
        TaskResult::Canceled => Conclusion::Canceled,
        TaskResult::Skipped => Conclusion::Skipped,
        TaskResult::Abandoned => Conclusion::Abandoned,
    }
}

/// The longest start of `text` that holds at most `units` UTF-16 units.
/// A character whose surrogate pair would be split by the limit is left
/// out, since a Rust string cannot hold half a pair.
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
