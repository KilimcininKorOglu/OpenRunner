//! The results service calls of a job:
//! the signed upload URL of a step log and of the job log, the metadata that
//! marks such an upload complete, and the step updates. Section 6 of
//! `docs/protocol.md`.
//!
//! The base URL is the job variable `system.github.results_endpoint` and the
//! token the access token of `SystemVssConnection`. Every call goes through
//! the VSS retry and keeps the timeout
//! `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` sets, which is the client's.
//!
//! Any answer that is not a success is an error at once, and its body is never kept: it
//! can carry a signed URL.

use std::cell::Cell;
use std::fmt;
use std::time::{Duration, SystemTime};

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::github::Secret;
use crate::http::{self, HttpError};
use crate::timestamp::millisecond_utc;
use crate::vss;

const JSON: &str = "application/json";
const JSON_UTF8: &str = "application/json; charset=utf-8";

const STEP_LOGS_URL: &str = "twirp/results.services.receiver.Receiver/GetStepLogsSignedBlobURL";
const STEP_LOGS_METADATA: &str = "twirp/results.services.receiver.Receiver/CreateStepLogsMetadata";
const STEP_SUMMARY_URL: &str =
    "twirp/results.services.receiver.Receiver/GetStepSummarySignedBlobURL";
const STEP_SUMMARY_METADATA: &str =
    "twirp/results.services.receiver.Receiver/CreateStepSummaryMetadata";
const JOB_LOGS_URL: &str = "twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL";
const JOB_LOGS_METADATA: &str = "twirp/results.services.receiver.Receiver/CreateJobLogsMetadata";
const JOB_DIAG_LOGS_URL: &str =
    "twirp/results.services.receiver.Receiver/GetJobDiagLogsSignedBlobURL";
const STEPS_UPDATE: &str =
    "twirp/github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate";

#[derive(Debug, thiserror::Error)]
pub enum ResultsError {
    #[error("the results URL {0} is not an https URL")]
    NotHttps(String),
    #[error(transparent)]
    Http(#[from] HttpError),
    /// The body is left out: it can carry a signed URL.
    #[error("{url} answered {status}")]
    Status { url: String, status: StatusCode },
    /// Only the place is kept: a parser error can quote a value.
    #[error("the answer from {url} is not the expected JSON (line {line}, column {column})")]
    Body {
        url: String,
        line: usize,
        column: usize,
    },
    #[error("the answer from {url} is refused: {reason}")]
    Invalid { url: String, reason: &'static str },
}

/// A signed blob URL. Its query is the credential of the upload, so `Debug`
/// shows the URL without its query, fragment and user part.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedUrl(Url);

impl SignedUrl {
    /// An https URL with a query. The SDK path takes the credential from the
    /// query and fails on a URL without one; `OpenRunner` refuses it on
    /// every path.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Url::parse(text)
            .ok()
            .filter(|url| {
                url.scheme() == "https" && url.query().is_some_and(|query| !query.is_empty())
            })
            .map(Self)
    }

    /// The whole URL, credential included, for the upload request alone.
    #[must_use]
    pub fn expose(&self) -> &Url {
        &self.0
    }

    /// The URL without its query, fragment and user part.
    #[must_use]
    pub fn redacted(&self) -> String {
        format!("{}{}", self.0.origin().ascii_serialization(), self.0.path())
    }
}

impl fmt::Debug for SignedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SignedUrl({})", self.redacted())
    }
}

/// Where a log goes: the answer of a signed step or job log URL call.
#[derive(Debug, PartialEq, Eq)]
pub struct LogUpload {
    pub url: SignedUrl,
    /// `soft_size_limit`; only a step summary is compared with it.
    pub soft_size_limit: Option<i64>,
    /// `blob_storage_type`, such as `BLOB_STORAGE_TYPE_AZURE`.
    pub blob_storage_type: Option<String>,
}

/// The plan and job a call belongs to, in the lower-case `D` form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobIds<'a> {
    pub plan_id: &'a str,
    pub job_id: &'a str,
}

/// The status of a step, as the results service names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Unknown = 0,
    InProgress = 3,
    Pending = 5,
    Completed = 6,
}

/// The conclusion of a step, as the results service names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepConclusion {
    Unknown = 0,
    Success = 2,
    Failure = 3,
    Cancelled = 4,
    Skipped = 7,
}

/// One step of a step update, made from a timeline record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step<'a> {
    /// The id of the timeline record.
    pub external_id: &'a str,
    pub number: i32,
    pub name: &'a str,
    pub status: StepStatus,
    pub started_at: Option<SystemTime>,
    pub completed_at: Option<SystemTime>,
    pub conclusion: StepConclusion,
}

/// The results service of a job.
#[derive(Debug)]
pub struct Results {
    /// RFC 3986 base of every call, which each path is resolved against.
    base: Url,
    token: Secret,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
    /// The change counter: starts at 1 and is taken by each step update
    /// before it is sent. A `Cell`, so the step update and the log uploads
    /// of a job share one client.
    next_change: Cell<i64>,
}

impl Results {
    /// A client for `endpoint` with `token`. `policy` is the retry policy of
    /// the connection; `pause` turns each retry wait into the time slept.
    ///
    /// # Errors
    ///
    /// Fails when `endpoint` is not an https URL.
    pub fn new(
        endpoint: &str,
        token: Secret,
        policy: vss::Policy,
        pause: fn(Duration) -> Duration,
    ) -> Result<Self, ResultsError> {
        let base = Url::parse(endpoint)
            .ok()
            .filter(|url| url.scheme() == "https")
            .ok_or_else(|| ResultsError::NotHttps(endpoint.to_owned()))?;
        Ok(Self {
            base,
            token,
            policy,
            pause,
            next_change: Cell::new(1),
        })
    }

    /// `GetStepLogsSignedBlobURL`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer without an https upload URL.
    pub async fn step_log_url(
        &self,
        client: &Client,
        job: JobIds<'_>,
        step_id: &str,
    ) -> Result<LogUpload, ResultsError> {
        let body = StepRequest {
            job: job.job_id,
            plan: job.plan_id,
            step: step_id,
        };
        let (url, bytes) = self.post(client, STEP_LOGS_URL, &body).await?;
        upload_from(&url, &bytes, UploadUrlField::Logs)
    }

    /// `GetStepSummarySignedBlobURL`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer without an https upload URL.
    pub async fn step_summary_url(
        &self,
        client: &Client,
        job: JobIds<'_>,
        step_id: &str,
    ) -> Result<LogUpload, ResultsError> {
        let body = StepRequest {
            job: job.job_id,
            plan: job.plan_id,
            step: step_id,
        };
        let (url, bytes) = self.post(client, STEP_SUMMARY_URL, &body).await?;
        upload_from(&url, &bytes, UploadUrlField::Summary)
    }

    /// `GetJobLogsSignedBlobURL`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer without an https upload URL.
    pub async fn job_log_url(
        &self,
        client: &Client,
        job: JobIds<'_>,
    ) -> Result<LogUpload, ResultsError> {
        let body = JobRequest {
            workflow_job_run_backend_id: job.job_id,
            workflow_run_backend_id: job.plan_id,
        };
        let (url, bytes) = self.post(client, JOB_LOGS_URL, &body).await?;
        upload_from(&url, &bytes, UploadUrlField::Logs)
    }

    /// `GetJobDiagLogsSignedBlobURL`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer without an https upload URL.
    pub async fn job_diag_log_url(
        &self,
        client: &Client,
        job: JobIds<'_>,
    ) -> Result<LogUpload, ResultsError> {
        let body = JobRequest {
            workflow_job_run_backend_id: job.job_id,
            workflow_run_backend_id: job.plan_id,
        };
        let (url, bytes) = self.post(client, JOB_DIAG_LOGS_URL, &body).await?;
        upload_from(&url, &bytes, UploadUrlField::DiagLogs)
    }

    /// `CreateStepLogsMetadata`: the step log is uploaded, `line_count`
    /// lines, at `now`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer that is not `ok`.
    pub async fn step_log_complete(
        &self,
        client: &Client,
        job: JobIds<'_>,
        step_id: &str,
        line_count: i64,
        now: SystemTime,
    ) -> Result<(), ResultsError> {
        let body = StepLogsMetadata {
            workflow_run_backend_id: job.plan_id,
            workflow_job_run_backend_id: job.job_id,
            step_backend_id: step_id,
            uploaded_at: millisecond_utc(now),
            line_count,
        };
        let (url, bytes) = self.post(client, STEP_LOGS_METADATA, &body).await?;
        created(&url, &bytes)
    }

    /// `CreateStepSummaryMetadata`: the step summary is uploaded with `size`
    /// bytes at `now`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer that is not `ok`.
    pub async fn step_summary_complete(
        &self,
        client: &Client,
        job: JobIds<'_>,
        step_id: &str,
        size: i64,
        now: SystemTime,
    ) -> Result<(), ResultsError> {
        let body = StepSummaryMetadata {
            step_backend_id: step_id,
            workflow_run_backend_id: job.plan_id,
            workflow_job_run_backend_id: job.job_id,
            size,
            uploaded_at: millisecond_utc(now),
        };
        let (url, bytes) = self.post(client, STEP_SUMMARY_METADATA, &body).await?;
        created(&url, &bytes)
    }

    /// `CreateJobLogsMetadata`: the job log is uploaded, `line_count` lines,
    /// at `now`.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer that is not `ok`.
    pub async fn job_log_complete(
        &self,
        client: &Client,
        job: JobIds<'_>,
        line_count: i64,
        now: SystemTime,
    ) -> Result<(), ResultsError> {
        let body = JobLogsMetadata {
            workflow_run_backend_id: job.plan_id,
            workflow_job_run_backend_id: job.job_id,
            uploaded_at: millisecond_utc(now),
            line_count,
        };
        let (url, bytes) = self.post(client, JOB_LOGS_METADATA, &body).await?;
        created(&url, &bytes)
    }

    /// `WorkflowStepsUpdate` for the steps of one job. The update takes the
    /// next change order before it is sent, so a failed update uses its
    /// number up and its retries send the same one.
    ///
    /// # Errors
    ///
    /// Fails on a failed call and on an answer that is not `ok`.
    pub async fn update_steps(
        &self,
        client: &Client,
        job: JobIds<'_>,
        steps: &[Step<'_>],
    ) -> Result<(), ResultsError> {
        let change_order = self.next_change.get();
        self.next_change.set(change_order.saturating_add(1));
        let body = StepsUpdate {
            steps: steps.iter().map(StepBody::from).collect(),
            change_order,
            workflow_job_run_backend_id: job.job_id,
            workflow_run_backend_id: job.plan_id,
        };
        let (url, bytes) = self.post(client, STEPS_UPDATE, &body).await?;
        created(&url, &bytes)
    }

    /// Sends `body` to `path` and returns the URL and the body of a
    /// successful answer.
    async fn post<T: Serialize>(
        &self,
        client: &Client,
        path: &str,
        body: &T,
    ) -> Result<(Url, Vec<u8>), ResultsError> {
        let url = self.base.join(path).map_err(|_| ResultsError::Invalid {
            url: self.base.to_string(),
            reason: "the results URL cannot carry a path",
        })?;
        let text =
            serde_json::to_string(body).map_err(|_| invalid(&url, "the body is not JSON"))?;
        let bearer = bearer(&self.token, &url)?;
        let build = || {
            client
                .post(url.clone())
                .header(AUTHORIZATION, bearer.clone())
                .header(ACCEPT, JSON)
                .header(CONTENT_TYPE, JSON_UTF8)
                .body(text.clone())
        };
        let response = vss::send_with(self.policy, url.as_str(), build, self.pause).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ResultsError::Status {
                url: url.to_string(),
                status,
            });
        }
        let bytes = http::capped_body(response, url.as_str()).await?;
        Ok((url, bytes))
    }
}

/// `Bearer {token}`, marked sensitive so reqwest never prints it.
fn bearer(token: &Secret, url: &Url) -> Result<HeaderValue, ResultsError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| invalid(url, "the token holds characters a header cannot carry"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn invalid(url: &Url, reason: &'static str) -> ResultsError {
    ResultsError::Invalid {
        url: url.to_string(),
        reason,
    }
}

fn parse<T: DeserializeOwned>(url: &Url, bytes: &[u8]) -> Result<T, ResultsError> {
    serde_json::from_slice(bytes).map_err(|error| ResultsError::Body {
        url: url.to_string(),
        line: error.line(),
        column: error.column(),
    })
}

#[derive(Clone, Copy)]
enum UploadUrlField {
    Logs,
    Summary,
    DiagLogs,
}

/// The upload URL an answer gives; an answer without one fails.
fn upload_from(url: &Url, bytes: &[u8], field: UploadUrlField) -> Result<LogUpload, ResultsError> {
    let answer: UrlAnswer = parse(url, bytes)?;
    let selected = match field {
        UploadUrlField::Logs => answer.logs_url,
        UploadUrlField::Summary => answer.summary_url,
        UploadUrlField::DiagLogs => answer.diag_logs_url,
    };
    let logs_url = selected.ok_or_else(|| invalid(url, "the answer carries no upload URL"))?;
    let signed = SignedUrl::parse(&logs_url)
        .ok_or_else(|| invalid(url, "the upload URL is not a signed https URL"))?;
    let soft_size_limit = match answer.soft_size_limit {
        None => None,
        Some(SizeLimit::Number(limit)) => Some(limit),
        Some(SizeLimit::Text(text)) => Some(
            int64(&text)
                .ok_or_else(|| invalid(url, "the soft size limit is not a whole number"))?,
        ),
    };
    Ok(LogUpload {
        url: signed,
        soft_size_limit,
        blob_storage_type: answer.blob_storage_type,
    })
}

/// The answer to a metadata create: anything but `ok` true fails.
fn created(url: &Url, bytes: &[u8]) -> Result<(), ResultsError> {
    let answer: Created = parse(url, bytes)?;
    if answer.ok == Some(true) {
        Ok(())
    } else {
        Err(invalid(url, "the answer is not ok"))
    }
}

/// A string read into a 64-bit integer: white
/// space before and after, an optional sign, digits.
fn int64(text: &str) -> Option<i64> {
    text.trim_matches(|c| matches!(c, '\t'..='\r' | ' '))
        .parse()
        .ok()
}

#[derive(Serialize)]
struct StepRequest<'a> {
    #[serde(rename = "workflow_job_run_backend_id")]
    job: &'a str,
    #[serde(rename = "workflow_run_backend_id")]
    plan: &'a str,
    #[serde(rename = "step_backend_id")]
    step: &'a str,
}

#[derive(Serialize)]
struct JobRequest<'a> {
    workflow_job_run_backend_id: &'a str,
    workflow_run_backend_id: &'a str,
}

#[derive(Serialize)]
struct StepLogsMetadata<'a> {
    workflow_run_backend_id: &'a str,
    workflow_job_run_backend_id: &'a str,
    step_backend_id: &'a str,
    uploaded_at: String,
    line_count: i64,
}

#[derive(Serialize)]
struct StepSummaryMetadata<'a> {
    step_backend_id: &'a str,
    workflow_run_backend_id: &'a str,
    workflow_job_run_backend_id: &'a str,
    size: i64,
    uploaded_at: String,
}

#[derive(Serialize)]
struct JobLogsMetadata<'a> {
    workflow_run_backend_id: &'a str,
    workflow_job_run_backend_id: &'a str,
    uploaded_at: String,
    line_count: i64,
}

#[derive(Serialize)]
struct StepsUpdate<'a> {
    steps: Vec<StepBody<'a>>,
    change_order: i64,
    workflow_job_run_backend_id: &'a str,
    workflow_run_backend_id: &'a str,
}

/// A step as it is written: the times are null when unset,
/// the background fields are left out at their defaults.
#[derive(Serialize)]
struct StepBody<'a> {
    external_id: &'a str,
    number: i32,
    name: &'a str,
    status: u8,
    started_at: Option<String>,
    completed_at: Option<String>,
    conclusion: u8,
}

impl<'a> From<&Step<'a>> for StepBody<'a> {
    fn from(step: &Step<'a>) -> Self {
        Self {
            external_id: step.external_id,
            number: step.number,
            name: step.name,
            status: step.status as u8,
            started_at: step.started_at.map(millisecond_utc),
            completed_at: step.completed_at.map(millisecond_utc),
            conclusion: step.conclusion as u8,
        }
    }
}

#[derive(Deserialize)]
struct UrlAnswer {
    logs_url: Option<String>,
    summary_url: Option<String>,
    diag_logs_url: Option<String>,
    soft_size_limit: Option<SizeLimit>,
    blob_storage_type: Option<String>,
}

/// An int64 comes as a string; a number is read too.
#[derive(Deserialize)]
#[serde(untagged)]
enum SizeLimit {
    Number(i64),
    Text(String),
}

#[derive(Deserialize)]
struct Created {
    ok: Option<bool>,
}

#[cfg(test)]
#[path = "results_tests.rs"]
mod tests;
