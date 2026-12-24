//! The sender of the results queues: a log block goes up as a step log or
//! a job log, a step update as a steps update call, and a batch of live
//! lines over the feed socket.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use openrunner_protocol::blob::{self, ContentType, Place};
use openrunner_protocol::feed::{CONNECT_ATTEMPTS, Feed, FeedError, Wss};
use openrunner_protocol::results::{JobIds, LogUpload, Results, Step};
use openrunner_protocol::vss;
use reqwest::Client;

use crate::feed;
use crate::queue::{QueueError, Sender, Upload, UploadKind};

/// The results service of one job and what its uploads need.
pub struct ResultsSender {
    pub client: Client,
    pub results: Results,
    /// The plan id in the lower-case `D` form.
    pub plan_id: String,
    /// The job id: a block of this record is the job log.
    pub job_id: String,
    /// The job variable `system.github.results_upload_with_sdk`.
    pub use_sdk: bool,
    /// The retry policy and pause of the results client.
    pub policy: vss::Policy,
    pub pause: fn(Duration) -> Duration,
    /// The time each metadata call reports as `uploaded_at`.
    pub clock: fn() -> SystemTime,
    /// The live feed, when the job message gives a `FeedStreamUrl`.
    pub feed: Option<Feed<Wss>>,
    /// Whether the block files of the step logs stay after their upload.
    pub keep_step_logs: bool,
    /// Where a failure goes.
    pub report: Box<dyn Fn(&QueueError)>,
}

impl ResultsSender {
    fn job(&self) -> JobIds<'_> {
        JobIds {
            plan_id: &self.plan_id,
            job_id: &self.job_id,
        }
    }

    fn is_job_log(&self, upload: &Upload) -> bool {
        upload.record_id == self.job_id
    }

    async fn log_url(&self, upload: &Upload) -> Result<LogUpload, QueueError> {
        let target = if self.is_job_log(upload) {
            self.results.job_log_url(&self.client, self.job()).await?
        } else {
            self.results
                .step_log_url(&self.client, self.job(), &upload.record_id)
                .await?
        };
        Ok(target)
    }

    /// The step or job log metadata with the lines of the whole log.
    async fn complete(&self, upload: &Upload) -> Result<(), QueueError> {
        let lines = i64::try_from(upload.block.total_lines).unwrap_or(i64::MAX);
        let now = (self.clock)();
        if self.is_job_log(upload) {
            self.results
                .job_log_complete(&self.client, self.job(), lines, now)
                .await?;
        } else {
            self.results
                .step_log_complete(&self.client, self.job(), &upload.record_id, lines, now)
                .await?;
        }
        Ok(())
    }

    async fn upload_log(&self, upload: &Upload) -> Result<(), QueueError> {
        let target = self.log_url(upload).await?;
        let content = read(upload.block.path.clone()).await?;
        let block = blob::Block {
            content: &content,
            content_type: Some(ContentType::TextPlain),
        };
        let place = place_of(upload.block.first, upload.block.last);
        blob::upload_log_block(
            &self.client,
            &target,
            self.use_sdk,
            block,
            place,
            self.policy,
            self.pause,
        )
        .await?;
        if upload.block.last {
            self.complete(upload).await?;
        }
        if self.is_job_log(upload) || !self.keep_step_logs {
            self.remove_block(upload).await;
        }
        Ok(())
    }

    async fn upload_summary(&self, upload: &Upload) -> Result<(), QueueError> {
        let target = self
            .results
            .step_summary_url(&self.client, self.job(), &upload.record_id)
            .await?;
        let content = read(upload.block.path.clone()).await?;
        if let Some(limit) = target.soft_size_limit
            && let Ok(limit_usize) = usize::try_from(limit)
            && content.len() > limit_usize
        {
            return Err(QueueError::SummaryTooLarge {
                size: content.len(),
                limit,
            });
        }
        let block = blob::Block {
            content: &content,
            content_type: None,
        };
        blob::upload_block(
            &self.client,
            &target,
            self.use_sdk,
            block,
            self.policy,
            self.pause,
        )
        .await?;
        let size = i64::try_from(content.len()).unwrap_or(i64::MAX);
        self.results
            .step_summary_complete(
                &self.client,
                self.job(),
                &upload.record_id,
                size,
                (self.clock)(),
            )
            .await?;
        self.remove_block(upload).await;
        Ok(())
    }

    async fn upload_diag(&self, upload: &Upload) -> Result<(), QueueError> {
        let target = self
            .results
            .job_diag_log_url(&self.client, self.job())
            .await?;
        let content = read(upload.block.path.clone()).await?;
        let block = blob::Block {
            content: &content,
            content_type: None,
        };
        blob::upload_block(
            &self.client,
            &target,
            self.use_sdk,
            block,
            self.policy,
            self.pause,
        )
        .await?;
        self.remove_block(upload).await;
        Ok(())
    }

    async fn remove_block(&self, upload: &Upload) {
        if let Err(error) = remove(upload.block.path.clone()).await {
            self.failed(&error);
        }
    }
}

impl Sender for ResultsSender {
    /// Uploads a log block, step summary, or diagnostic log archive through the
    /// results service and removes its file on success, a kept step log
    /// excepted.
    async fn upload(&self, upload: &Upload) -> Result<(), QueueError> {
        match upload.kind {
            UploadKind::Log => self.upload_log(upload).await,
            UploadKind::Summary => self.upload_summary(upload).await,
            UploadKind::DiagLog => self.upload_diag(upload).await,
        }
    }

    async fn update(&self, parent_id: &str, steps: &[Step<'_>]) -> Result<(), QueueError> {
        let job = JobIds {
            plan_id: &self.plan_id,
            job_id: parent_id,
        };
        self.results.update_steps(&self.client, job, steps).await?;
        Ok(())
    }

    async fn start_feed(&self) -> Vec<QueueError> {
        let Some(live) = &self.feed else {
            return Vec::new();
        };
        let errors = live.start().await;
        let connected = errors.len() < CONNECT_ATTEMPTS;
        feed_errors(errors, connected)
    }

    /// A batch that is not delivered without an error is the state of a
    /// lost feed before it may connect again, and is not reported.
    async fn feed(&self, step_id: &str, lines: &[&str], start_line: i64) -> Vec<QueueError> {
        let Some(live) = &self.feed else {
            return Vec::new();
        };
        let message = feed::message(step_id, lines, start_line);
        let outcome = live.append(message.as_bytes()).await;
        feed_errors(outcome.errors, outcome.delivered)
    }

    fn close_feed(&self) -> Option<QueueError> {
        self.feed.as_ref()?.close().map(QueueError::from)
    }

    fn failed(&self, error: &QueueError) {
        (self.report)(error);
    }
}

/// The failures of one call of the live feed, `made_good` when a later try
/// of the same call worked.
fn feed_errors(errors: Vec<FeedError>, made_good: bool) -> Vec<QueueError> {
    let kind = if made_good {
        QueueError::FeedRetried
    } else {
        QueueError::Feed
    };
    errors.into_iter().map(kind).collect()
}

/// The only block is a block blob, every other block goes to one append
/// blob.
fn place_of(first: bool, last: bool) -> Place {
    match (first, last) {
        (true, true) => Place::Only,
        (true, false) => Place::First,
        (false, false) => Place::Middle,
        (false, true) => Place::Last,
    }
}

/// Reads a block file off the runtime thread.
async fn read(path: PathBuf) -> Result<Vec<u8>, QueueError> {
    tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .map_err(|_| QueueError::Blocking)?
        .map_err(QueueError::Read)
}

async fn remove(path: PathBuf) -> Result<(), QueueError> {
    tokio::task::spawn_blocking(move || std::fs::remove_file(path))
        .await
        .map_err(|_| QueueError::Blocking)?
        .map_err(QueueError::Remove)
}

#[cfg(test)]
#[path = "upload_tests.rs"]
mod tests;
