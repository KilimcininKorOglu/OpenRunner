//! The broker calls of a listening runner: create and delete the session,
//! poll for a message and acknowledge a job request (`BrokerHttpClient`,
//! `BrokerServer`). Sections 3 and 4 of `docs/protocol.md`.
//!
//! The calls hold no state; the caller keeps the access token, renews it
//! after [`BrokerError::Unauthorized`] and decides what each error means for
//! the session (`BrokerMessageListener`).

use std::ops::Range;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::github::Secret;
use crate::guid::Guid;
use crate::http::{self, HttpError};
use crate::retry::random_millis;

/// The broker answers only errors from its listener
/// (`BrokerHttpClient.TryParseErrorBody`).
const LISTENER_SOURCE: &str = "actions-broker-listener";

/// A new session carries `Guid.Empty`: the runner never sets
/// `TaskAgentSession.SessionId` (`BrokerMessageListener.cs:107-110`).
const EMPTY_SESSION: &str = "00000000-0000-0000-0000-000000000000";

const JSON: &str = "application/json";
const JSON_UTF8: &str = "application/json; charset=utf-8";

/// The acknowledge call gives up after five seconds
/// (`BrokerMessageListener.cs:435`).
pub const ACKNOWLEDGE_TIMEOUT: Duration = Duration::from_secs(5);

/// The session is deleted within thirty seconds
/// (`BrokerMessageListener.cs:252`).
pub const DELETE_TIMEOUT: Duration = Duration::from_secs(30);

/// `RetryRequest` sends a poll at most five times, waiting five to fifteen
/// seconds between attempts (`RunnerService.cs:85-110`).
pub const POLL_ATTEMPTS: u32 = 5;
/// The wait in milliseconds: `BackoffTimerHelper.GetRandomBackoff` calls
/// `Random.Next(min, max)`, which never returns `max`.
const POLL_WAIT_MS: Range<u64> = 5_000..15_000;

/// `TaskAgentStatus` as the poll and acknowledge queries name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Online,
    Busy,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Online => "Online",
            Self::Busy => "Busy",
        }
    }
}

/// `BrokerErrorKind` values the runner acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    RunnerNotFound,
    /// The reported `runnerVersion` is refused (`AccessDeniedException`
    /// with error code 1).
    RunnerVersionTooOld,
    HostedRunnerDeprovisioned,
    /// The session is gone; the runner opens a new one.
    RunnerSessionInvalid,
    /// Acknowledge only: the job request is gone.
    AcknowledgeJobNotFound,
}

impl ErrorKind {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "RunnerNotFound" => Some(Self::RunnerNotFound),
            "RunnerVersionTooOld" => Some(Self::RunnerVersionTooOld),
            "HostedRunnerDeprovisioned" => Some(Self::HostedRunnerDeprovisioned),
            "RunnerSessionInvalid" => Some(Self::RunnerSessionInvalid),
            "AcknowledgeJobNotFound" => Some(Self::AcknowledgeJobNotFound),
            _ => None,
        }
    }
}

/// The poll reads these kinds (`BrokerHttpClient.cs:116-134`).
const POLL_KINDS: &[ErrorKind] = &[
    ErrorKind::RunnerNotFound,
    ErrorKind::RunnerVersionTooOld,
    ErrorKind::HostedRunnerDeprovisioned,
    ErrorKind::RunnerSessionInvalid,
];

/// The acknowledge call reads these kinds (`BrokerHttpClient.cs:271-280`).
const ACKNOWLEDGE_KINDS: &[ErrorKind] =
    &[ErrorKind::AcknowledgeJobNotFound, ErrorKind::RunnerNotFound];

#[derive(Debug, thiserror::Error)]
pub enum BrokerError {
    #[error("the broker URL {0} is not an https URL")]
    NotHttps(String),
    #[error(transparent)]
    Http(#[from] HttpError),
    /// 401: the access token is refused (`VssUnauthorizedException`).
    #[error("{url} refused the access token")]
    Unauthorized { url: String },
    /// 403 on session creation (`AccessDeniedException`).
    #[error("{url} denied access: {body}")]
    AccessDenied { url: String, body: String },
    /// 409 on session creation (`TaskAgentSessionConflictException`).
    #[error("a session for this runner already exists")]
    SessionConflict,
    #[error("the broker answered {kind:?}: {message}")]
    Broker { kind: ErrorKind, message: String },
    #[error("the answer from {url} is not the expected JSON: {source}")]
    Json {
        url: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("the answer from {url} is refused: {reason}")]
    Invalid { url: String, reason: &'static str },
}

impl BrokerError {
    /// `BrokerServer.ShouldRetryException`: everything but a refused token,
    /// a denied access and the kinds that end the listener is tried again.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        !matches!(
            self,
            Self::NotHttps(_)
                | Self::Unauthorized { .. }
                | Self::AccessDenied { .. }
                | Self::Broker { .. }
        )
    }
}

/// The runner a session is opened for (`TaskAgentReference`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub id: u64,
    pub name: String,
    pub version: String,
    pub os_description: String,
}

/// The query of a poll and an acknowledge call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report<'a> {
    pub session_id: &'a str,
    pub status: Status,
    pub runner_version: &'a str,
    /// `VarUtil.OS`, for example `Linux`.
    pub os: &'a str,
    /// `VarUtil.OSArchitecture`, for example `X64` or `ARM64`.
    pub architecture: &'a str,
}

/// A broker message (`TaskAgentMessage`). `body` is JSON text. Json.NET
/// leaves a missing or null member at its default, so these do too.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    #[serde(default, deserialize_with = "null_as_default")]
    pub message_id: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub message_type: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub body: String,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionRequest<'a> {
    session_id: &'a str,
    owner_name: &'a str,
    agent: AgentReference<'a>,
    use_fips_encryption: bool,
    broker_session: bool,
}

/// `TaskAgentReference` as the session request serializes it: the runner
/// sets only id, name, version and OS description, so `ephemeral` and
/// `provisioningState` are null and `status` is 0.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentReference<'a> {
    id: u64,
    name: &'a str,
    version: &'a str,
    os_description: &'a str,
    ephemeral: Option<bool>,
    status: u8,
    provisioning_state: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionAnswer {
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    source: Option<String>,
    error_kind: Option<String>,
    error_message: Option<String>,
}

/// The broker at `ServerUrlV2`.
#[derive(Clone, Debug)]
pub struct Broker {
    base: Url,
}

impl Broker {
    /// # Errors
    ///
    /// Fails when `server_url_v2` is not an https URL.
    pub fn new(server_url_v2: &str) -> Result<Self, BrokerError> {
        Url::parse(server_url_v2)
            .ok()
            .filter(|url| url.scheme() == "https")
            .map(|base| Self { base })
            .ok_or_else(|| BrokerError::NotHttps(server_url_v2.to_owned()))
    }

    /// Opens a session for `agent`; returns the session id the broker
    /// assigned, in the lower-case `D` form.
    ///
    /// # Errors
    ///
    /// 401, 403 and 409 have their own errors; any other failure, an answer
    /// that is not JSON and an answer without a valid session id are errors.
    pub async fn create_session(
        &self,
        client: &Client,
        token: &Secret,
        owner_name: &str,
        agent: &Agent,
    ) -> Result<String, BrokerError> {
        let url = self.endpoint("session")?;
        let body = SessionRequest {
            session_id: EMPTY_SESSION,
            owner_name,
            agent: AgentReference {
                id: agent.id,
                name: &agent.name,
                version: &agent.version,
                os_description: &agent.os_description,
                ephemeral: None,
                status: 0,
                provisioning_state: None,
            },
            use_fips_encryption: false,
            broker_session: true,
        };
        let request = json_body(
            authorized(client.post(url.clone()), token, &url)?,
            &body,
            &url,
        )?;
        let response = send(request, &url).await?;
        let status = response.status();
        let text = read(response, &url).await?;
        session_from(&url, status, &text)
    }

    /// Deletes the session.
    ///
    /// # Errors
    ///
    /// Fails on a transport error and on any status but a success.
    pub async fn delete_session(
        &self,
        client: &Client,
        token: &Secret,
        session_id: &str,
    ) -> Result<(), BrokerError> {
        let (request, url) = self.delete_request(client, token, session_id)?;
        let response = send(request, &url).await?;
        let status = response.status();
        let text = read(response, &url).await?;
        plain_failure(&url, status, &text).map_or(Ok(()), Err)
    }

    fn delete_request(
        &self,
        client: &Client,
        token: &Secret,
        session_id: &str,
    ) -> Result<(RequestBuilder, Url), BrokerError> {
        let mut url = self.endpoint("session")?;
        url.query_pairs_mut().append_pair("sessionId", session_id);
        let request = authorized(client.delete(url.clone()), token, &url)?.timeout(DELETE_TIMEOUT);
        Ok((request, url))
    }

    /// Long-polls for the next message, with `RetryRequest`: up to
    /// [`POLL_ATTEMPTS`] attempts while the error is retryable. `pause`
    /// turns each wait into the time actually slept. `None` means the broker
    /// had no message.
    ///
    /// # Errors
    ///
    /// Returns the last error, or the first one that is not retryable.
    pub async fn poll<P>(
        &self,
        client: &Client,
        token: &Secret,
        report: &Report<'_>,
        disable_update: bool,
        mut pause: P,
    ) -> Result<Option<Message>, BrokerError>
    where
        P: FnMut(Duration) -> Duration,
    {
        let mut attempt = 1;
        loop {
            match self.poll_once(client, token, report, disable_update).await {
                Err(error) if error.is_retryable() && attempt < POLL_ATTEMPTS => {
                    let wait =
                        Duration::from_millis(random_millis(POLL_WAIT_MS.start, POLL_WAIT_MS.end));
                    tokio::time::sleep(pause(wait)).await;
                    attempt += 1;
                }
                outcome => return outcome,
            }
        }
    }

    async fn poll_once(
        &self,
        client: &Client,
        token: &Secret,
        report: &Report<'_>,
        disable_update: bool,
    ) -> Result<Option<Message>, BrokerError> {
        let mut url = self.endpoint("message")?;
        append_report(&mut url, report);
        url.query_pairs_mut().append_pair(
            "disableUpdate",
            if disable_update { "true" } else { "false" },
        );
        let response = send(authorized(client.get(url.clone()), token, &url)?, &url).await?;
        let status = response.status();
        let is_json = is_json(response.headers().get(CONTENT_TYPE));
        let text = read(response, &url).await?;
        if !status.is_success() {
            return Err(failure(&url, status, &text, POLL_KINDS));
        }
        message_from(&url, is_json, &text)
    }

    /// Acknowledges the job request `runner_request_id`; no retry.
    ///
    /// # Errors
    ///
    /// Fails on a transport error, after [`ACKNOWLEDGE_TIMEOUT`] and on any
    /// status but a success.
    pub async fn acknowledge(
        &self,
        client: &Client,
        token: &Secret,
        runner_request_id: &str,
        report: &Report<'_>,
    ) -> Result<(), BrokerError> {
        let mut url = self.endpoint("acknowledge")?;
        append_report(&mut url, report);
        let body = serde_json::json!({ "runnerRequestId": runner_request_id });
        let request = json_body(
            authorized(client.post(url.clone()), token, &url)?,
            &body,
            &url,
        )?
        .timeout(ACKNOWLEDGE_TIMEOUT);
        let response = send(request, &url).await?;
        let status = response.status();
        let text = read(response, &url).await?;
        if status.is_success() {
            return Ok(());
        }
        Err(failure(&url, status, &text, ACKNOWLEDGE_KINDS))
    }

    /// `new Uri(BaseAddress, path)`: RFC 3986 reference resolution.
    fn endpoint(&self, path: &str) -> Result<Url, BrokerError> {
        self.base.join(path).map_err(|_| BrokerError::Invalid {
            url: self.base.to_string(),
            reason: "the broker URL cannot carry a path",
        })
    }
}

fn append_report(url: &mut Url, report: &Report<'_>) {
    url.query_pairs_mut()
        .append_pair("sessionId", report.session_id)
        .append_pair("status", report.status.name())
        .append_pair("runnerVersion", report.runner_version)
        .append_pair("os", report.os)
        .append_pair("architecture", report.architecture);
}

/// `Bearer {token}`, marked sensitive so reqwest never prints it.
fn authorized(
    request: RequestBuilder,
    token: &Secret,
    url: &Url,
) -> Result<RequestBuilder, BrokerError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| {
        BrokerError::Invalid {
            url: url.to_string(),
            reason: "the access token holds characters a header cannot carry",
        }
    })?;
    value.set_sensitive(true);
    Ok(request.header(AUTHORIZATION, value).header(ACCEPT, JSON))
}

fn json_body<T: Serialize>(
    request: RequestBuilder,
    body: &T,
    url: &Url,
) -> Result<RequestBuilder, BrokerError> {
    let text = serde_json::to_string(body).map_err(|source| BrokerError::Json {
        url: url.to_string(),
        source,
    })?;
    Ok(request.header(CONTENT_TYPE, JSON_UTF8).body(text))
}

async fn send(request: RequestBuilder, url: &Url) -> Result<Response, BrokerError> {
    request.send().await.map_err(|source| {
        BrokerError::Http(HttpError::Transport {
            url: url.to_string(),
            source: source.without_url(),
        })
    })
}

async fn read(response: Response, url: &Url) -> Result<String, BrokerError> {
    let body = http::capped_body(response, url.as_str()).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The error of a session answer, or the session id it assigns.
fn session_from(url: &Url, status: StatusCode, text: &str) -> Result<String, BrokerError> {
    match status {
        StatusCode::FORBIDDEN => {
            return Err(BrokerError::AccessDenied {
                url: url.to_string(),
                body: text.to_owned(),
            });
        }
        StatusCode::CONFLICT => return Err(BrokerError::SessionConflict),
        _ => {}
    }
    if let Some(error) = plain_failure(url, status, text) {
        return Err(error);
    }
    let answer: SessionAnswer = serde_json::from_str(text).map_err(|source| BrokerError::Json {
        url: url.to_string(),
        source,
    })?;
    answer
        .session_id
        .as_deref()
        .and_then(Guid::parse)
        .filter(|guid| !guid.is_empty())
        .map(|guid| guid.to_string())
        .ok_or_else(|| BrokerError::Invalid {
            url: url.to_string(),
            reason: "the answer has no session id",
        })
}

/// `ReadContentAsAsync` (`RawHttpClientBase.cs:261-288`): a success with a
/// JSON body is a message; a success without one (202, no content) means no
/// message. A body that is not JSON at all is no message either, because
/// the runner swallows `JsonReaderException`; a value of the wrong type
/// raises `JsonSerializationException` (`JsonSerializerInternalReader`
/// `EnsureType`), which reaches the caller and is retried.
fn message_from(url: &Url, is_json: bool, text: &str) -> Result<Option<Message>, BrokerError> {
    if !is_json || text.is_empty() {
        return Ok(None);
    }
    match serde_json::from_str(text) {
        Ok(message) => Ok(Some(message)),
        Err(source) if source.is_syntax() || source.is_eof() => Ok(None),
        Err(source) => Err(BrokerError::Json {
            url: url.to_string(),
            source,
        }),
    }
}

/// The error of a failed status that has no broker kind; `None` on success.
fn plain_failure(url: &Url, status: StatusCode, text: &str) -> Option<BrokerError> {
    if status.is_success() {
        return None;
    }
    if status == StatusCode::UNAUTHORIZED {
        return Some(BrokerError::Unauthorized {
            url: url.to_string(),
        });
    }
    Some(BrokerError::Http(HttpError::Status {
        url: url.to_string(),
        status,
        body: text.to_owned(),
    }))
}

/// A failed status: a broker error of one of `kinds` when the listener
/// wrote the body, else a plain failure. A 401 never reaches the body: the
/// message handler turns it into `VssUnauthorizedException` first
/// (`RawHttpMessageHandler.cs:202-214`).
fn failure(url: &Url, status: StatusCode, text: &str, kinds: &[ErrorKind]) -> BrokerError {
    let kind = if status == StatusCode::UNAUTHORIZED {
        None
    } else {
        broker_kind(text, kinds)
    };
    kind.or_else(|| plain_failure(url, status, text))
        .unwrap_or_else(|| BrokerError::Invalid {
            url: url.to_string(),
            reason: "the answer is a success and a failure at once",
        })
}

fn broker_kind(text: &str, kinds: &[ErrorKind]) -> Option<BrokerError> {
    let body: ErrorBody = serde_json::from_str(text).ok()?;
    if body.source.as_deref() != Some(LISTENER_SOURCE) {
        return None;
    }
    let kind = ErrorKind::parse(body.error_kind.as_deref()?)?;
    kinds.contains(&kind).then(|| BrokerError::Broker {
        kind,
        message: body.error_message.unwrap_or_default(),
    })
}

fn is_json(value: Option<&HeaderValue>) -> bool {
    value
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(JSON))
}

#[cfg(test)]
#[path = "broker_tests.rs"]
mod tests;
