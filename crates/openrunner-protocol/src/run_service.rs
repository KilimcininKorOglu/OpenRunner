//! The run service calls of a job: acquire the job message, renew the job
//! lock and complete the job (`RunServer`, `RunServiceHttpClient`). Section 5
//! of `docs/protocol.md`.
//!
//! The job is acquired at the `run_service_url` of the broker message with
//! the runner's access token. Renew and complete go to the URL and token of
//! the job's `SystemVssConnection` endpoint (`JobDispatcher.GetRunServerAsync`).

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, SystemTime};

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::github::Secret;
use crate::guid::Guid;
use crate::http::{self, HttpError};
use crate::job_message::{self, JobBody, JobMessageError};
use crate::json_tree::{Fields, Node};
use crate::{retry, timestamp};

/// The run service answers only errors from itself
/// (`RunServiceHttpClient.TryParseErrorBody`).
const RUN_SERVICE_SOURCE: &str = "actions-run-service";

/// The endpoint of the job message that carries the run service URL and the
/// job token (`WellKnownServiceEndpointNames.SystemVssConnection`).
const SYSTEM_CONNECTION: &str = "SystemVssConnection";

const JSON: &str = "application/json";
const JSON_UTF8: &str = "application/json; charset=utf-8";

/// The largest job message read. The official runner sets no limit. A job
/// message carries the event payload, which GitHub caps at 25 MB for
/// webhooks, so the cap leaves room above that.
pub const MAX_JOB_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum RunServiceError {
    #[error("the run service URL {0} is not an https URL")]
    NotHttps(String),
    #[error(transparent)]
    Http(#[from] HttpError),
    /// 401: the token is refused (`VssUnauthorizedException`).
    #[error("{url} refused the access token")]
    Unauthorized { url: String },
    /// `statusCode` 404 (`TaskOrchestrationJobNotFoundException`).
    #[error("the job is not found: {message}")]
    JobNotFound { message: String },
    /// `statusCode` 409 on acquire
    /// (`TaskOrchestrationJobAlreadyAcquiredException`).
    #[error("the job is already acquired: {message}")]
    JobAlreadyAcquired { message: String },
    /// `statusCode` 422 on acquire (`TaskOrchestrationJobUnprocessableException`).
    #[error("the job cannot be processed: {message}")]
    JobUnprocessable { message: String },
    /// The job message is not the expected JSON. Only the place is kept:
    /// the message carries secrets, and a parser error can quote a value.
    #[error("the job message from {url} is not the expected JSON (line {line}, column {column})")]
    JobMessage {
        url: String,
        line: usize,
        column: usize,
    },
    #[error("the answer from {url} is refused: {reason}")]
    Invalid { url: String, reason: &'static str },
    /// A renew answer Json.NET cannot read into `RenewJobResponse`; the
    /// call is tried again like any other failure but 404. The reason
    /// never quotes a value.
    #[error("the renew answer from {url} cannot be read: {reason}")]
    RenewAnswer { url: String, reason: &'static str },
}

impl RunServiceError {
    /// `RunServer.GetJobMessageAsync`: everything but 404, 409 and 422 is
    /// tried again. A refused token is not: the caller renews it.
    fn acquire_is_retryable(&self) -> bool {
        !matches!(
            self,
            Self::JobNotFound { .. }
                | Self::JobAlreadyAcquired { .. }
                | Self::JobUnprocessable { .. }
                | Self::Unauthorized { .. }
        ) && self.is_answer_retryable()
    }

    /// `RunServer.RenewJobAsync`: everything but 404 is tried again.
    fn renew_is_retryable(&self) -> bool {
        !matches!(self, Self::JobNotFound { .. }) && self.is_answer_retryable()
    }

    /// `RunServer.CompleteJobAsync`: everything but 401 and 404 is tried
    /// again.
    fn complete_is_retryable(&self) -> bool {
        !matches!(self, Self::Unauthorized { .. } | Self::JobNotFound { .. })
            && self.is_answer_retryable()
    }

    /// A refused URL and a refused answer stay refused.
    fn is_answer_retryable(&self) -> bool {
        !matches!(
            self,
            Self::NotHttps(_) | Self::Invalid { .. } | Self::JobMessage { .. }
        )
    }
}

/// `TaskResult`, as the run service names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Conclusion {
    Succeeded,
    SucceededWithIssues,
    Failed,
    Canceled,
    Skipped,
    Abandoned,
}

/// `AnnotationLevel`; Json.NET writes the enum names in camel case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AnnotationLevel {
    Notice,
    Warning,
    Failure,
}

/// An `Annotation` from `Issue.ToAnnotation` for an issue with a message
/// and no file, line or column: every other member has its default value
/// and is left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Annotation<'a> {
    pub level: AnnotationLevel,
    pub message: &'a str,
}

/// The job a broker message points at (`RunnerJobRequestRef`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRequest<'a> {
    pub runner_request_id: &'a str,
    /// `VarUtil.OS`, for example `Linux`.
    pub runner_os: &'a str,
    pub billing_owner_id: Option<&'a str>,
}

/// The run service of a job: its URL and the job token.
pub struct JobConnection {
    pub service: RunService,
    pub token: Secret,
}

impl fmt::Debug for JobConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobConnection")
            .field("service", &self.service)
            .field("token", &self.token)
            .finish()
    }
}

/// An acquired job message. The envelope (ids, name, billing owner and the
/// job connection) is read on its own: with it the job can be renewed and
/// completed even when the body cannot be read, as `ForceFailJob` completes
/// a job it cannot run (`JobDispatcher.cs:1208-1226`).
#[derive(Debug)]
pub struct AcquiredJob {
    /// `Plan.PlanId`, in the lower-case `D` form.
    pub plan_id: String,
    /// `JobId`, in the lower-case `D` form.
    pub job_id: String,
    pub display_name: String,
    pub billing_owner_id: Option<String>,
    pub connection: JobConnection,
    /// The steps and data of the job, or why they cannot be read.
    pub body: Result<JobBody, JobMessageError>,
}

/// A finished job (`CompleteJobRequest`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion<'a> {
    pub plan_id: &'a str,
    pub job_id: &'a str,
    pub conclusion: Conclusion,
    pub annotations: &'a [Annotation<'a>],
    pub billing_owner_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AcquireBody<'a> {
    job_message_id: &'a str,
    #[serde(rename = "runnerOS")]
    runner_os: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing_owner_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobIds<'a> {
    plan_id: &'a str,
    job_id: &'a str,
}

/// `CompleteJobRequest` as `ForceFailJob` fills it: outputs, step results,
/// environment URL, telemetry and failure category are null and left out.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompleteBody<'a> {
    plan_id: &'a str,
    job_id: &'a str,
    conclusion: Conclusion,
    annotations: &'a [Annotation<'a>],
    #[serde(skip_serializing_if = "Option::is_none")]
    billing_owner_id: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobMessage {
    plan: Option<Plan>,
    job_id: Option<String>,
    job_display_name: Option<String>,
    billing_owner_id: Option<String>,
    resources: Option<Resources>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    plan_id: Option<String>,
}

#[derive(Deserialize)]
struct Resources {
    endpoints: Option<Vec<Endpoint>>,
}

#[derive(Deserialize)]
struct Endpoint {
    name: Option<String>,
    url: Option<String>,
    authorization: Option<Authorization>,
}

#[derive(Deserialize)]
struct Authorization {
    scheme: Option<String>,
    parameters: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    source: Option<String>,
    status_code: Option<u16>,
    error_message: Option<String>,
}

/// A run service at a base URL that ends with a slash.
#[derive(Clone, Debug)]
pub struct RunService {
    base: Url,
}

impl RunService {
    /// # Errors
    ///
    /// Fails when `url` is not an https URL.
    pub fn new(url: &str) -> Result<Self, RunServiceError> {
        Url::parse(url)
            .ok()
            .filter(|url| url.scheme() == "https")
            .map(|base| Self { base })
            .ok_or_else(|| RunServiceError::NotHttps(url.to_owned()))
    }

    /// Acquires the job message of `job`, with `RetryRequest`.
    ///
    /// # Errors
    ///
    /// 401, 404, 409 and 422 end the call at once; a job message without a
    /// plan id, a job id or a usable `SystemVssConnection` is refused.
    pub async fn acquire_job<P>(
        &self,
        client: &Client,
        token: &Secret,
        job: &JobRequest<'_>,
        pause: P,
    ) -> Result<AcquiredJob, RunServiceError>
    where
        P: FnMut(Duration) -> Duration,
    {
        let url = self.endpoint("acquirejob")?;
        let body = AcquireBody {
            job_message_id: job.runner_request_id,
            runner_os: job.runner_os,
            billing_owner_id: job.billing_owner_id,
        };
        retry::retry_request(RunServiceError::acquire_is_retryable, pause, || async {
            let text = post(client, token, &url, &body, MAX_JOB_MESSAGE_BYTES).await?;
            acquired_from(&url, &text)
        })
        .await
    }

    /// Renews the lock of the job, with `RetryRequest`, and returns
    /// `RenewJobResponse.LockedUntil`. `None` when the answer leaves it out:
    /// Json.NET then keeps `DateTime.MinValue`, a lock already over.
    ///
    /// # Errors
    ///
    /// 404 ends the call at once.
    pub async fn renew_job<P>(
        &self,
        client: &Client,
        token: &Secret,
        plan_id: &str,
        job_id: &str,
        pause: P,
    ) -> Result<Option<SystemTime>, RunServiceError>
    where
        P: FnMut(Duration) -> Duration,
    {
        let url = self.endpoint("renewjob")?;
        let body = JobIds { plan_id, job_id };
        retry::retry_request(RunServiceError::renew_is_retryable, pause, || async {
            let text = post(client, token, &url, &body, http::MAX_BODY_BYTES).await?;
            locked_until(&url, &text)
        })
        .await
    }

    /// Completes the job, with `RetryRequest`.
    ///
    /// # Errors
    ///
    /// 401 and 404 end the call at once.
    pub async fn complete_job<P>(
        &self,
        client: &Client,
        token: &Secret,
        completion: &Completion<'_>,
        pause: P,
    ) -> Result<(), RunServiceError>
    where
        P: FnMut(Duration) -> Duration,
    {
        let url = self.endpoint("completejob")?;
        let body = CompleteBody {
            plan_id: completion.plan_id,
            job_id: completion.job_id,
            conclusion: completion.conclusion,
            annotations: completion.annotations,
            billing_owner_id: completion.billing_owner_id,
        };
        retry::retry_request(RunServiceError::complete_is_retryable, pause, || async {
            post(client, token, &url, &body, http::MAX_BODY_BYTES)
                .await
                .map(drop)
        })
        .await
    }

    /// `new Uri(requestUri, path)`: RFC 3986 reference resolution.
    fn endpoint(&self, path: &str) -> Result<Url, RunServiceError> {
        self.base.join(path).map_err(|_| RunServiceError::Invalid {
            url: self.base.to_string(),
            reason: "the run service URL cannot carry a path",
        })
    }
}

/// `lockedUntil` of a renew answer, found in any case as Json.NET finds a
/// member. An answer that is not an object or holds anything but a readable
/// time fails as Json.NET does. A repeated member is refused, where Json.NET
/// keeps the last value.
fn locked_until(url: &Url, text: &str) -> Result<Option<SystemTime>, RunServiceError> {
    let refused = |reason| RunServiceError::RenewAnswer {
        url: url.to_string(),
        reason,
    };
    let Ok(Node::Object(members)) = serde_json::from_str::<Node>(text) else {
        return Err(refused("it is not a JSON object"));
    };
    let mut fields = Fields::new(members).map_err(|_| refused("a member appears twice"))?;
    match fields.take("lockedUntil") {
        None => Ok(None),
        Some(Node::String(value)) => timestamp::parse_utc(&value)
            .map(Some)
            .ok_or_else(|| refused("lockedUntil is not a time")),
        Some(_) => Err(refused("lockedUntil is not a string")),
    }
}

/// Sends `body` and returns the text of a successful answer.
async fn post<T: Serialize>(
    client: &Client,
    token: &Secret,
    url: &Url,
    body: &T,
    limit: usize,
) -> Result<String, RunServiceError> {
    let request = json_body(authorized(client.post(url.clone()), token, url)?, body, url)?;
    let response = send(request, url).await?;
    let status = response.status();
    let bytes = http::body_within(response, url.as_str(), limit).await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if status.is_success() {
        return Ok(text);
    }
    Err(failure(url, status, text))
}

/// `Bearer {token}`, marked sensitive so reqwest never prints it.
fn authorized(
    request: RequestBuilder,
    token: &Secret,
    url: &Url,
) -> Result<RequestBuilder, RunServiceError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| {
        RunServiceError::Invalid {
            url: url.to_string(),
            reason: "the token holds characters a header cannot carry",
        }
    })?;
    value.set_sensitive(true);
    Ok(request.header(AUTHORIZATION, value).header(ACCEPT, JSON))
}

fn json_body<T: Serialize>(
    request: RequestBuilder,
    body: &T,
    url: &Url,
) -> Result<RequestBuilder, RunServiceError> {
    let text = serde_json::to_string(body).map_err(|_| RunServiceError::Invalid {
        url: url.to_string(),
        reason: "the request body cannot be written as JSON",
    })?;
    Ok(request.header(CONTENT_TYPE, JSON_UTF8).body(text))
}

async fn send(request: RequestBuilder, url: &Url) -> Result<Response, RunServiceError> {
    request.send().await.map_err(|source| {
        RunServiceError::Http(HttpError::Transport {
            url: url.to_string(),
            source: source.without_url(),
        })
    })
}

/// A failed status. A 401 never reaches the body
/// (`RawHttpMessageHandler.cs:202-214`); a body the run service wrote names
/// its error by `statusCode`; anything else is a plain failure.
fn failure(url: &Url, status: StatusCode, text: String) -> RunServiceError {
    if status == StatusCode::UNAUTHORIZED {
        return RunServiceError::Unauthorized {
            url: url.to_string(),
        };
    }
    service_error(&text).unwrap_or_else(|| {
        RunServiceError::Http(HttpError::Status {
            url: url.to_string(),
            status,
            body: text,
        })
    })
}

fn service_error(text: &str) -> Option<RunServiceError> {
    let body: ErrorBody = serde_json::from_str(text).ok()?;
    if body.source.as_deref() != Some(RUN_SERVICE_SOURCE) {
        return None;
    }
    let message = body.error_message.unwrap_or_default();
    match body.status_code? {
        404 => Some(RunServiceError::JobNotFound { message }),
        409 => Some(RunServiceError::JobAlreadyAcquired { message }),
        422 => Some(RunServiceError::JobUnprocessable { message }),
        _ => None,
    }
}

fn acquired_from(url: &Url, text: &str) -> Result<AcquiredJob, RunServiceError> {
    let message: JobMessage =
        serde_json::from_str(text).map_err(|error| RunServiceError::JobMessage {
            url: url.to_string(),
            line: error.line(),
            column: error.column(),
        })?;
    let invalid = |reason| RunServiceError::Invalid {
        url: url.to_string(),
        reason,
    };
    let plan_id = message
        .plan
        .and_then(|plan| plan.plan_id)
        .and_then(|id| valid_guid(&id))
        .ok_or_else(|| invalid("the job message has no valid plan id"))?;
    let job_id = message
        .job_id
        .and_then(|id| valid_guid(&id))
        .ok_or_else(|| invalid("the job message has no valid job id"))?;
    let connection = message
        .resources
        .and_then(|resources| resources.endpoints)
        .and_then(system_connection)
        .ok_or_else(|| invalid("the job message has no usable SystemVssConnection"))?;
    Ok(AcquiredJob {
        plan_id,
        job_id,
        display_name: message.job_display_name.unwrap_or_default(),
        billing_owner_id: message.billing_owner_id,
        connection,
        body: job_message::parse(text),
    })
}

fn valid_guid(text: &str) -> Option<String> {
    Guid::parse(text)
        .filter(|guid| !guid.is_empty())
        .map(|guid| guid.to_string())
}

/// The `SystemVssConnection` endpoint (name compared without case), with an
/// https URL and an `OAuth` access token (`VssUtil.GetVssCredential`).
fn system_connection(endpoints: Vec<Endpoint>) -> Option<JobConnection> {
    let endpoint = endpoints.into_iter().find(|endpoint| {
        endpoint
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SYSTEM_CONNECTION))
    })?;
    let service = RunService::new(endpoint.url.as_deref()?).ok()?;
    let authorization = endpoint.authorization?;
    if authorization.scheme.as_deref() != Some("OAuth") {
        return None;
    }
    let token = authorization.parameters?.remove("AccessToken")?;
    Some(JobConnection {
        service,
        token: Secret::new(token),
    })
}

#[cfg(test)]
#[path = "run_service_tests.rs"]
mod tests;
