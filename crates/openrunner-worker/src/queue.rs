//! The results half of the runner's `JobServerQueue` as a run service job
//! starts it (`resultsServiceOnly: true`, `JobRunner.cs:85`): one queue of
//! live console lines, one FIFO of log blocks for every record and one queue
//! of timeline records, each emptied by its own loop
//! (`JobServerQueue.cs:336-449`, `:522-612`, `:627-777`).
//!
//! In that mode no timeline goes to the pipelines service, no detail timeline
//! is ever created (`:674`), so only the job timeline is read, and the results
//! client is never switched off after failures (`:585`, `:714`). Every queue
//! is best effort: a failure is reported and the next item goes on.
//!
//! The live feed connects before the line loop takes its first pass, and
//! only that connect, with its own limits, may hold the loop longer than a
//! batch's [`FEED_TIMEOUT`]. The runner starts the connect at the start of
//! the queue and lets the first send wait for it, so a batch it took is
//! held instead; here those lines wait in the queue, under
//! [`feed::QUEUE_LIMIT`].

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, SystemTime};

use openrunner_protocol::feed::FeedError;
use openrunner_protocol::results::{ResultsError, Step, StepConclusion, StepStatus};

use crate::feed;
use crate::log::Block;

/// Live lines one pass of the line loop takes: it stops once it holds more
/// than 500 (`JobServerQueue.cs:362-366`).
pub const FEED_LINES: usize = 501;

/// Lines in one feed message (`JobServerQueue.cs:372-390`).
pub const FEED_BATCH: usize = 100;

/// The batches of each step the drain still sends: the last ones
/// (`JobServerQueue.cs:394-402`).
pub const FEED_DRAIN_BATCHES: usize = 2;

/// The limit on each feed message (`JobServerQueue.cs:409-410`).
pub const FEED_TIMEOUT: Duration = Duration::from_secs(60);

/// Passes of the line loop that wait [`FEED_FAST_DELAY`]; later ones wait
/// [`FEED_DELAY`] (`JobServerQueue.cs:92`, `:340-344`).
pub const FEED_FAST_PASSES: u32 = 240;

/// `_aggressiveDelayForWebConsoleLineDequeue` (`JobServerQueue.cs:32`).
pub const FEED_FAST_DELAY: Duration = Duration::from_millis(250);

/// `_delayForWebConsoleLineDequeue` (`JobServerQueue.cs:33`).
pub const FEED_DELAY: Duration = Duration::from_millis(500);

/// Log blocks one pass of the loop takes: it stops once it holds more than
/// 10 (`JobServerQueue.cs:533-537`).
pub const UPLOAD_BATCH: usize = 11;

/// Records one pass of the loop takes: it stops once it holds more than 25
/// (`JobServerQueue.cs:642-646`).
pub const RECORD_BATCH: usize = 26;

/// `_delayForResultsUploadDequeue` (`JobServerQueue.cs:36`).
pub const UPLOAD_DELAY: Duration = Duration::from_millis(1000);

/// `_delayForTimelineUpdateDequeue` (`JobServerQueue.cs:34`).
pub const RECORD_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error(transparent)]
    Results(#[from] ResultsError),
    #[error("a log block could not be read")]
    Read(#[source] io::Error),
    #[error("an uploaded log block could not be removed")]
    Remove(#[source] io::Error),
    #[error("a blocking file task did not finish")]
    Blocking,
    #[error(transparent)]
    Feed(#[from] FeedError),
    #[error("a live feed message took longer than {0:?}")]
    FeedTimeout(Duration),
}

/// A line of a step's output for the live feed (`ConsoleLineInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    pub step_id: String,
    pub line: String,
    /// The number of the line in the step's log.
    pub number: i64,
}

/// A closed block of the log of `record_id` (`QueueResultsUpload` of
/// `PagingLogger.EndBlock`, `Logging.cs:164`).
#[derive(Debug, PartialEq, Eq)]
pub struct Upload {
    pub record_id: String,
    pub block: Block,
}

/// `TimelineRecordState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordState {
    Pending,
    InProgress,
    Completed,
}

/// `TaskResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskResult {
    Succeeded,
    SucceededWithIssues,
    Failed,
    Canceled,
    Skipped,
    Abandoned,
}

/// `RecordType`: only `Task` records reach the results service
/// (`ResultsHttpClient.cs:587`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordType {
    Job,
    Task,
}

/// The fields of a `TimelineRecord` the step update reads. The runner queues
/// a copy of the whole record each time it changes (`ExecutionContext.cs:509`,
/// `:543`), so the fields that are set once a record exists are not optional.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub parent_id: String,
    pub record_type: RecordType,
    pub order: i32,
    pub name: String,
    pub state: RecordState,
    pub start_time: Option<SystemTime>,
    pub finish_time: Option<SystemTime>,
    pub result: Option<TaskResult>,
}

/// Where the queues send their items, and where their failures go.
pub trait Sender {
    /// Uploads one log block and, after the last one, its metadata.
    fn upload(&self, upload: &Upload) -> impl Future<Output = Result<(), QueueError>>;

    /// `WorkflowStepsUpdate` for the steps of the job `parent_id`.
    fn update(
        &self,
        parent_id: &str,
        steps: &[Step<'_>],
    ) -> impl Future<Output = Result<(), QueueError>>;

    /// Connects the live feed of a job that has one
    /// (`InitializeWebsocketClient`); the failures it went past.
    fn start_feed(&self) -> impl Future<Output = Vec<QueueError>>;

    /// `AppendLiveConsoleFeedAsync` for one batch of the lines of `step_id`,
    /// the first of them numbered `start_line`; the failures it went past.
    fn feed(
        &self,
        step_id: &str,
        lines: &[&str],
        start_line: i64,
    ) -> impl Future<Output = Vec<QueueError>>;

    /// Closes the live feed (`DisposeAsync`); it takes nothing after this.
    fn close_feed(&self) -> Option<QueueError>;

    /// A failure the queue went past (`Trace.Error`).
    fn failed(&self, error: &QueueError);
}

/// The live line queue, the log block queue and the timeline record queue
/// of one job.
pub struct Queues<S> {
    sender: S,
    lines: RefCell<VecDeque<ConsoleLine>>,
    uploads: RefCell<VecDeque<Upload>>,
    records: RefCell<VecDeque<Record>>,
    stopping: Cell<bool>,
}

impl<S: Sender> Queues<S> {
    pub fn new(sender: S) -> Self {
        Self {
            sender,
            lines: RefCell::new(VecDeque::new()),
            uploads: RefCell::new(VecDeque::new()),
            records: RefCell::new(VecDeque::new()),
            stopping: Cell::new(false),
        }
    }

    pub fn sender(&self) -> &S {
        &self.sender
    }

    /// `QueueWebConsoleLine`: an empty line, or any line while
    /// [`feed::QUEUE_LIMIT`] wait, is dropped; a long one is cut
    /// (`JobServerQueue.cs:237-253`).
    pub fn queue_line(&self, step_id: &str, line: &str, number: i64) {
        let mut lines = self.lines.borrow_mut();
        if lines.len() >= feed::QUEUE_LIMIT {
            return;
        }
        if let Some(line) = feed::kept(line) {
            lines.push_back(ConsoleLine {
                step_id: step_id.to_owned(),
                line,
                number,
            });
        }
    }

    /// `QueueResultsUpload`.
    pub fn queue_upload(&self, upload: Upload) {
        self.uploads.borrow_mut().push_back(upload);
    }

    /// `QueueTimelineRecordUpdate` on the job timeline.
    pub fn queue_record(&self, record: Record) {
        self.records.borrow_mut().push_back(record);
    }

    /// Runs the three loops until `stop`: each takes a batch, sends it and
    /// waits its delay, and looks at `stop` only before the next batch.
    pub async fn run(&self) {
        tokio::join!(self.feed_loop(), self.upload_loop(), self.record_loop());
    }

    /// The queues of a job from `Start` to `ShutdownQueue`: the loops run
    /// while `work` runs, stop once it is done, and the queues are drained
    /// (`JobRunner.cs:83-84`, `:290-295`).
    pub async fn serve<T>(&self, work: impl Future<Output = T>) -> T {
        let ((), value) = tokio::join!(self.run(), async {
            let value = work.await;
            self.stop();
            value
        });
        self.drain().await;
        value
    }

    /// `_jobCompletionSource.TrySetResult`: the loops end after their delay.
    pub fn stop(&self) {
        self.stopping.set(true);
    }

    /// The drain of `ShutdownAsync` once `run` has ended
    /// (`JobServerQueue.cs:201-226`): the live lines, every log block, every
    /// record, and last the close of the live feed.
    pub async fn drain(&self) {
        self.feed_pass(true).await;
        self.upload_pass(None).await;
        self.record_pass(None).await;
        if let Some(error) = self.sender.close_feed() {
            self.sender.failed(&error);
        }
    }

    async fn feed_loop(&self) {
        for error in self.sender.start_feed().await {
            self.sender.failed(&error);
        }
        let mut passes: u32 = 0;
        while !self.stopping.get() {
            self.feed_pass(false).await;
            passes = passes.saturating_add(1);
            tokio::time::sleep(feed_delay(passes)).await;
        }
    }

    async fn upload_loop(&self) {
        while !self.stopping.get() {
            self.upload_pass(Some(UPLOAD_BATCH)).await;
            tokio::time::sleep(UPLOAD_DELAY).await;
        }
    }

    async fn record_loop(&self) {
        while !self.stopping.get() {
            self.record_pass(Some(RECORD_BATCH)).await;
            tokio::time::sleep(RECORD_DELAY).await;
        }
    }

    /// One pass of `ProcessWebConsoleLinesQueueAsync`: [`FEED_LINES`] lines,
    /// or all of them on the drain, grouped by step in the order each step
    /// first appears, each step's lines in batches of [`FEED_BATCH`]; the
    /// drain sends only the last [`FEED_DRAIN_BATCHES`] of each step.
    async fn feed_pass(&self, drain: bool) {
        let limit = (!drain).then_some(FEED_LINES);
        for (step_id, lines) in by_step(take(&self.lines, limit)) {
            let batches: Vec<&[ConsoleLine]> = lines.chunks(FEED_BATCH).collect();
            let skip = if drain {
                batches.len().saturating_sub(FEED_DRAIN_BATCHES)
            } else {
                0
            };
            for batch in &batches[skip..] {
                self.feed_batch(&step_id, batch).await;
            }
        }
    }

    /// One message, cut off after [`FEED_TIMEOUT`].
    async fn feed_batch(&self, step_id: &str, batch: &[ConsoleLine]) {
        let lines: Vec<&str> = batch.iter().map(|line| line.line.as_str()).collect();
        let start_line = batch.first().map_or(0, |line| line.number);
        let sent = self.sender.feed(step_id, &lines, start_line);
        match tokio::time::timeout(FEED_TIMEOUT, sent).await {
            Ok(errors) => {
                for error in errors {
                    self.sender.failed(&error);
                }
            }
            Err(_) => self.sender.failed(&QueueError::FeedTimeout(FEED_TIMEOUT)),
        }
    }

    /// One pass of `ProcessResultsUploadQueueAsync`: `limit` blocks, or all
    /// of them on the drain, each sent even when one before it failed.
    async fn upload_pass(&self, limit: Option<usize>) {
        for upload in take(&self.uploads, limit) {
            if let Err(error) = self.sender.upload(&upload).await {
                self.sender.failed(&error);
            }
        }
    }

    /// One pass of `ProcessTimelinesUpdateQueueAsync`: a failed update is
    /// reported and dropped, as `UpdateResultsWorkflowStepsAsync` failures are
    /// caught apart from the buffered retry (`JobServerQueue.cs:701-719`).
    async fn record_pass(&self, limit: Option<usize>) {
        let records = merge(take(&self.records, limit));
        for (parent_id, steps) in step_updates(&records) {
            if let Err(error) = self.sender.update(parent_id, &steps).await {
                self.sender.failed(&error);
            }
        }
    }
}

/// The wait after pass `passes` of the line loop.
fn feed_delay(passes: u32) -> Duration {
    if passes > FEED_FAST_PASSES {
        FEED_DELAY
    } else {
        FEED_FAST_DELAY
    }
}

/// The lines of each step, in the order each step first appears.
fn by_step(lines: Vec<ConsoleLine>) -> Vec<(String, Vec<ConsoleLine>)> {
    let mut steps: Vec<(String, Vec<ConsoleLine>)> = Vec::new();
    for line in lines {
        match steps
            .iter_mut()
            .find(|(step_id, _)| *step_id == line.step_id)
        {
            Some((_, kept)) => kept.push(line),
            None => steps.push((line.step_id.clone(), vec![line])),
        }
    }
    steps
}

/// Takes `limit` items from the front, or all of them.
fn take<T>(queue: &RefCell<VecDeque<T>>, limit: Option<usize>) -> Vec<T> {
    let mut queue = queue.borrow_mut();
    let count = limit.map_or(queue.len(), |limit| limit.min(queue.len()));
    queue.drain(..count).collect()
}

/// `MergeTimelineRecords` (`JobServerQueue.cs:779-882`): the records of one
/// id become the first of them, where each later value that is set replaces
/// the earlier one. `Order` and `ParentId` are not merged, so the first
/// record keeps its own.
#[must_use]
pub fn merge(records: Vec<Record>) -> Vec<Record> {
    let mut merged: Vec<Record> = Vec::with_capacity(records.len());
    for record in records {
        match merged.iter_mut().find(|earlier| earlier.id == record.id) {
            Some(earlier) => {
                earlier.name = record.name;
                earlier.record_type = record.record_type;
                earlier.state = record.state;
                earlier.start_time = record.start_time.or(earlier.start_time);
                earlier.finish_time = record.finish_time.or(earlier.finish_time);
                earlier.result = record.result.or(earlier.result);
            }
            None => merged.push(record),
        }
    }
    merged
}

/// `UpdateWorkflowStepsAsync` (`ResultsHttpClient.cs:584-601`): the `Task`
/// records grouped by their parent, in the order each parent first appears.
/// A batch without a `Task` record gives no update.
#[must_use]
pub fn step_updates(records: &[Record]) -> Vec<(&str, Vec<Step<'_>>)> {
    let mut updates: Vec<(&str, Vec<Step<'_>>)> = Vec::new();
    for record in records
        .iter()
        .filter(|record| record.record_type == RecordType::Task)
    {
        let step = step_of(record);
        match updates
            .iter_mut()
            .find(|(parent_id, _)| *parent_id == record.parent_id)
        {
            Some((_, steps)) => steps.push(step),
            None => updates.push((&record.parent_id, vec![step])),
        }
    }
    updates
}

/// `ConvertTimelineRecordToStep` (`ResultsHttpClient.cs:515-544`).
fn step_of(record: &Record) -> Step<'_> {
    Step {
        external_id: &record.id,
        number: record.order,
        name: &record.name,
        status: status_of(record.state),
        started_at: record.start_time,
        completed_at: record.finish_time,
        conclusion: record.result.map_or(StepConclusion::Unknown, conclusion_of),
    }
}

/// `ConvertStateToStatus` (`ResultsHttpClient.cs:546-559`).
fn status_of(state: RecordState) -> StepStatus {
    match state {
        RecordState::Pending => StepStatus::Pending,
        RecordState::InProgress => StepStatus::InProgress,
        RecordState::Completed => StepStatus::Completed,
    }
}

/// `ConvertResultToConclusion` (`ResultsHttpClient.cs:561-582`).
fn conclusion_of(result: TaskResult) -> StepConclusion {
    match result {
        TaskResult::Succeeded | TaskResult::SucceededWithIssues => StepConclusion::Success,
        TaskResult::Failed => StepConclusion::Failure,
        TaskResult::Canceled => StepConclusion::Cancelled,
        TaskResult::Skipped => StepConclusion::Skipped,
        TaskResult::Abandoned => StepConclusion::Unknown,
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
