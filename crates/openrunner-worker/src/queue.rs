//! The results half of the runner's `JobServerQueue` as a run service job
//! starts it (`resultsServiceOnly: true`, `JobRunner.cs:85`): one FIFO of log
//! blocks for every record and one queue of timeline records, each emptied by
//! its own loop (`JobServerQueue.cs:522-612`, `:627-777`).
//!
//! In that mode no timeline goes to the pipelines service, no detail timeline
//! is ever created (`:674`), so only the job timeline is read, and the results
//! client is never switched off after failures (`:585`, `:714`). Both queues
//! are best effort: a failure is reported and the next item goes on.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, SystemTime};

use openrunner_protocol::results::{ResultsError, Step, StepConclusion, StepStatus};

use crate::log::Block;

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

    /// A failure the queue went past (`Trace.Error`).
    fn failed(&self, error: &QueueError);
}

/// The log block queue and the timeline record queue of one job.
pub struct Queues<S> {
    sender: S,
    uploads: RefCell<VecDeque<Upload>>,
    records: RefCell<VecDeque<Record>>,
    stopping: Cell<bool>,
}

impl<S: Sender> Queues<S> {
    pub fn new(sender: S) -> Self {
        Self {
            sender,
            uploads: RefCell::new(VecDeque::new()),
            records: RefCell::new(VecDeque::new()),
            stopping: Cell::new(false),
        }
    }

    pub fn sender(&self) -> &S {
        &self.sender
    }

    /// `QueueResultsUpload`.
    pub fn queue_upload(&self, upload: Upload) {
        self.uploads.borrow_mut().push_back(upload);
    }

    /// `QueueTimelineRecordUpdate` on the job timeline.
    pub fn queue_record(&self, record: Record) {
        self.records.borrow_mut().push_back(record);
    }

    /// Runs both loops until `stop`: each takes a batch, sends it and waits
    /// its delay, and looks at `stop` only before the next batch.
    pub async fn run(&self) {
        tokio::join!(self.upload_loop(), self.record_loop());
    }

    /// `_jobCompletionSource.TrySetResult`: the loops end after their delay.
    pub fn stop(&self) {
        self.stopping.set(true);
    }

    /// The drain of `ShutdownAsync` once `run` has ended
    /// (`JobServerQueue.cs:212-220`): every log block, then every record.
    /// The live feed, when it exists, is drained before this.
    pub async fn drain(&self) {
        self.upload_pass(None).await;
        self.record_pass(None).await;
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
