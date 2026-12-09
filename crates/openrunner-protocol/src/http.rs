//! The HTTP client every protocol call goes through, with the policy of the
//! official runner: no redirects and a 100-second timeout per request
//! (`VssHttpRequestSettings`), plus a cap on response bodies.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Response, StatusCode, redirect};

use crate::proxy::Proxies;

/// The official runner's request timeout (`VssHttpRequestSettings.s_defaultTimeout`).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(100);

/// The variable that sets how often a VSS retry handler sends a request
/// again (`VssUtil.GetHttpRequestSettings`, `VssUtil.CreateConnection`).
pub const RETRY_VARIABLE: &str = "GITHUB_ACTIONS_RUNNER_HTTP_RETRY";

/// The variable that sets the request timeout in seconds.
pub const TIMEOUT_VARIABLE: &str = "GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT";

/// `MaxRetryRequest` without the variable, and its range.
const DEFAULT_RETRIES: i32 = 3;
const MAX_RETRIES: i32 = 10;

/// The range of the timeout the variable sets, in seconds.
const MIN_TIMEOUT_SECS: i32 = 100;
const MAX_TIMEOUT_SECS: i32 = 1_200;

/// The request settings the official runner reads from its environment for
/// every connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `SendTimeout`.
    pub timeout: Duration,
    /// `MaxRetryRequest`: the retries after the first attempt.
    pub max_retries: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_env(&|_| None)
    }
}

impl Settings {
    /// The settings `lookup` gives: a value `Int32.TryParse` cannot read is
    /// left out; the retries are kept between 3 and 10 and the timeout
    /// between 100 and 1200 seconds.
    #[must_use]
    pub fn from_env(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let retries = lookup(RETRY_VARIABLE)
            .as_deref()
            .and_then(int32)
            .unwrap_or(DEFAULT_RETRIES)
            .clamp(DEFAULT_RETRIES, MAX_RETRIES);
        let timeout = lookup(TIMEOUT_VARIABLE).as_deref().and_then(int32).map_or(
            REQUEST_TIMEOUT,
            |seconds| {
                let seconds = seconds.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
                Duration::from_secs(u64::from(seconds.unsigned_abs()))
            },
        );
        Self {
            timeout,
            max_retries: retries.unsigned_abs(),
        }
    }
}

/// `Int32.TryParse` with `NumberStyles.Integer`: white space before and
/// after, an optional sign, digits.
pub(crate) fn int32(text: &str) -> Option<i32> {
    text.trim_matches(|c| matches!(c, '\t'..='\r' | ' '))
        .parse()
        .ok()
}

/// The largest response body read during registration.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("the HTTP client could not be built: {0}")]
    Build(#[source] reqwest::Error),
    #[error("the request to {url} failed: {}", causes(source))]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    /// The official runner prints the error body of the answer
    /// (`ConfigurationManager.cs:806-808`).
    #[error("{url} answered {status}: {body}")]
    Status {
        url: String,
        status: StatusCode,
        body: String,
    },
    #[error("the answer from {url} is larger than {limit} bytes")]
    TooLarge { url: String, limit: usize },
}

/// `error` and each error under it. reqwest's own text is only "error
/// sending request"; the reason, such as a refused certificate or proxy, is
/// in the errors under it.
fn causes(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut next = std::error::Error::source(error);
    while let Some(cause) = next {
        let part = cause.to_string();
        if !text.ends_with(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        next = cause.source();
    }
    text
}

/// The builder for the client, with the request policy applied. Tests add
/// their own root certificate before building. Plain `http://` URLs are
/// refused, so a token never travels unencrypted.
/// No proxy is used: reqwest does not read the environment itself.
pub fn client_builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("OpenRunner/", env!("CARGO_PKG_VERSION")))
        .no_proxy()
}

/// The client for production use: the policy with the timeout of
/// `settings`, `proxies` and the system certificate store.
///
/// # Errors
///
/// Fails when reqwest cannot build the client, for example when the TLS
/// backend cannot load the system certificate store.
pub fn client(proxies: &Proxies, settings: &Settings) -> Result<Client, HttpError> {
    proxies
        .apply(client_builder())
        .timeout(settings.timeout)
        .build()
        .map_err(HttpError::Build)
}

/// The builder for a client that upgrades a connection to a websocket: the
/// policy of [`client_builder`] on HTTP/1.1 only, since a server that may
/// speak HTTP/2 picks it through ALPN and HTTP/2 has no upgrade. The request
/// timeout ends at the `101` answer; the upgraded stream has none.
pub fn upgrade_builder() -> ClientBuilder {
    client_builder().http1_only()
}

/// The upgrade client for production use, with `proxies` and the system
/// certificate store. A job builds its own, so an idle runner holds none.
///
/// # Errors
///
/// Fails when reqwest cannot build the client.
pub fn upgrade_client(proxies: &Proxies) -> Result<Client, HttpError> {
    proxies
        .apply(upgrade_builder())
        .build()
        .map_err(HttpError::Build)
}

/// The body of `response`, refused when the status is not a success or the
/// body is larger than [`MAX_BODY_BYTES`].
///
/// # Errors
///
/// Fails on a non-success status (with the body of the answer), on a
/// transport error and on a body over the limit.
pub async fn success_body(response: Response) -> Result<Vec<u8>, HttpError> {
    let url = response.url().to_string();
    let status = response.status();
    let body = capped_body(response, &url).await?;
    if !status.is_success() {
        let body = String::from_utf8_lossy(&body).into_owned();
        return Err(HttpError::Status { url, status, body });
    }
    Ok(body)
}

/// The body of `response` whatever its status, refused when it is larger
/// than [`MAX_BODY_BYTES`].
pub(crate) async fn capped_body(response: Response, url: &str) -> Result<Vec<u8>, HttpError> {
    body_within(response, url, MAX_BODY_BYTES).await
}

/// The body of `response` whatever its status, refused when it is larger
/// than `limit` bytes.
pub(crate) async fn body_within(
    mut response: Response,
    url: &str,
    limit: usize,
) -> Result<Vec<u8>, HttpError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| HttpError::Transport {
            url: url.to_owned(),
            source,
        })?
    {
        if body.len() + chunk.len() > limit {
            return Err(HttpError::TooLarge {
                url: url.to_owned(),
                limit,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
