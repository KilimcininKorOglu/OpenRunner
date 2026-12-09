//! The retry policy of the VSS HTTP client, which the official runner uses
//! for every pipelines call (`VssHttpRetryMessageHandler`): 429, 502, 503 and
//! 504 answers and the transient network errors of `VssNetworkHelper` are
//! retried, up to `GITHUB_ACTIONS_RUNNER_HTTP_RETRY` retries plus the first
//! attempt (four attempts by default), with an exponential wait or the server's
//! `Retry-After`. Any other status, an answer marked host offline, a refused
//! connection, a TLS failure and a client timeout end the call at once.

use std::error::Error as StdError;
use std::io::ErrorKind;
use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderValue, RETRY_AFTER};
use reqwest::{RequestBuilder, Response, StatusCode};

use crate::http::HttpError;
use crate::retry::random_millis;

/// Which answers a VSS retry handler sends again, and how often.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// The most times a request is sent.
    pub max_attempts: u32,
    /// 500 is retried as well.
    pub server_error: bool,
}

impl Policy {
    /// The policy of a connection with `MaxRetryRequest` retries
    /// (`VssConnection.cs:62-64`, `ResultsServer.cs:73-78`): the first
    /// attempt and the retries.
    #[must_use]
    pub const fn connection(max_retries: u32) -> Self {
        Self {
            max_attempts: max_retries.saturating_add(1),
            server_error: false,
        }
    }
}

/// The policy of a connection without `GITHUB_ACTIONS_RUNNER_HTTP_RETRY`:
/// `MaxRetryRequest` is 3, so a request is sent at most four times.
pub const CONNECTION: Policy = Policy::connection(3);

/// The policy of the OAuth token request: `new VssHttpRetryOptions()` has
/// `MaxRetries` 5, so six attempts, and the token client adds 500
/// (`VssOAuthTokenHttpClient.cs:104-135`, `VssHttpRetryOptions.cs:27`).
pub const TOKEN: Policy = Policy {
    max_attempts: 6,
    server_error: true,
};

/// `VssHttpRetryOptions`: the shortest and longest wait.
pub const MIN_BACKOFF: Duration = Duration::from_secs(10);
pub const MAX_BACKOFF: Duration = Duration::from_secs(600);

/// `BackoffCoefficient` is one second; each step takes 80 to 120 percent of it
/// (`BackoffTimerHelper.GetExponentialBackoff`).
const DELTA_LOW_MS: u64 = 800;
const DELTA_HIGH_MS: u64 = 1_200;

/// A `Retry-After` outside the wait range is replaced by a random wait in the
/// 30 seconds above the range edge (`VssNetworkHelper.ConvertRetryAfterToTimeSpan`).
const SPREAD_MS: u64 = 30_000;

/// `X-VSS-HostOfflineError`: an answer with this header is not retried
/// (`VssHttpRetryOptions.s_hostShutdownFilter`).
const HOST_OFFLINE: &str = "x-vss-hostofflineerror";

/// The text of the connector error for a failed name lookup. The official
/// runner retries `HostNotFound` and `TryAgain`, so every lookup failure is
/// transient.
const DNS_ERROR: &str = "dns error";

/// `ENETRESET` and `EHOSTDOWN`, which the official runner retries and the
/// standard library maps to no `ErrorKind` (Linux `asm-generic/errno.h`,
/// macOS `sys/errno.h`).
#[cfg(target_os = "linux")]
const UNMAPPED_TRANSIENT: &[i32] = &[102, 112];
#[cfg(target_os = "macos")]
const UNMAPPED_TRANSIENT: &[i32] = &[52, 64];
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const UNMAPPED_TRANSIENT: &[i32] = &[];

/// The wait before attempt `attempt + 1`: ten seconds plus
/// `(2^attempt - 1) * delta`, at most ten minutes. `delta_ms` is the random
/// step in milliseconds.
#[must_use]
pub fn exponential_backoff(attempt: u32, delta_ms: u64) -> Duration {
    let factor = 2_u64.saturating_pow(attempt).saturating_sub(1);
    let extra = Duration::from_millis(factor.saturating_mul(delta_ms));
    MIN_BACKOFF.saturating_add(extra).min(MAX_BACKOFF)
}

/// The wait a `Retry-After` value asks for: seconds or an HTTP date. `None`
/// when the value is not readable or the date is not in the future; the
/// exponential wait is used then.
#[must_use]
pub fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let asked = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .ok()
            .filter(|delta| !delta.is_zero())?,
    };
    Some(clamp(asked))
}

fn clamp(asked: Duration) -> Duration {
    if asked < MIN_BACKOFF {
        return spread_above(MIN_BACKOFF);
    }
    if asked > MAX_BACKOFF {
        return spread_above(MAX_BACKOFF);
    }
    asked
}

fn spread_above(edge: Duration) -> Duration {
    edge + Duration::from_millis(random_millis(0..SPREAD_MS))
}

fn is_retryable(policy: Policy, response: &Response) -> bool {
    let status = match response.status() {
        StatusCode::TOO_MANY_REQUESTS
        | StatusCode::BAD_GATEWAY
        | StatusCode::SERVICE_UNAVAILABLE
        | StatusCode::GATEWAY_TIMEOUT => true,
        StatusCode::INTERNAL_SERVER_ERROR => policy.server_error,
        _ => false,
    };
    status && !response.headers().contains_key(HOST_OFFLINE)
}

/// `VssNetworkHelper.IsTransientNetworkException`: any cause in the chain
/// is one of the transient socket or lookup errors.
fn is_transient(error: &reqwest::Error) -> bool {
    let mut cause: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(current) = cause {
        if is_transient_cause(current) {
            return true;
        }
        cause = next_cause(current);
    }
    false
}

/// The next error in the chain. A wrapping `io::Error` reports the source of
/// its inner error as its own source, so the inner error comes from
/// `get_ref`.
fn next_cause<'a>(error: &'a (dyn StdError + 'static)) -> Option<&'a (dyn StdError + 'static)> {
    match error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref)
    {
        Some(inner) => Some(inner),
        None => error.source(),
    }
}

fn is_transient_cause(cause: &(dyn StdError + 'static)) -> bool {
    match cause.downcast_ref::<std::io::Error>() {
        Some(io) => is_transient_io(io),
        None => cause.to_string() == DNS_ERROR,
    }
}

/// The `SocketError` list of `IsTransientNetworkExceptionHelper`.
fn is_transient_io(io: &std::io::Error) -> bool {
    let mapped = matches!(
        io.kind(),
        ErrorKind::Interrupted
            | ErrorKind::NetworkDown
            | ErrorKind::NetworkUnreachable
            | ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::TimedOut
            | ErrorKind::HostUnreachable
    );
    mapped
        || io
            .raw_os_error()
            .is_some_and(|code| UNMAPPED_TRANSIENT.contains(&code))
}

/// The wait before the next attempt, or `None` when the outcome is final.
fn next_wait(
    policy: Policy,
    attempt: u32,
    outcome: &Result<Response, reqwest::Error>,
) -> Option<Duration> {
    if attempt >= policy.max_attempts {
        return None;
    }
    let header = match outcome {
        Ok(response) if is_retryable(policy, response) => response.headers().get(RETRY_AFTER),
        Err(error) if is_transient(error) => None,
        Ok(_) | Err(_) => return None,
    };
    let asked = header
        .and_then(|value: &HeaderValue| value.to_str().ok())
        .and_then(|value| retry_after(value, SystemTime::now()));
    Some(asked.unwrap_or_else(|| {
        exponential_backoff(attempt, random_millis(DELTA_LOW_MS..DELTA_HIGH_MS))
    }))
}

/// Sends the request `build` makes, again after each outcome `policy`
/// retries. The last answer is returned whatever its status; `pause` turns
/// each wait into the time actually slept (tests sleep zero).
///
/// # Errors
///
/// Returns the transport error of the last attempt.
pub async fn send_with<B, P>(
    policy: Policy,
    url: &str,
    mut build: B,
    mut pause: P,
) -> Result<Response, HttpError>
where
    B: FnMut() -> RequestBuilder,
    P: FnMut(Duration) -> Duration,
{
    let mut attempt = 1;
    loop {
        let outcome = build().send().await;
        match next_wait(policy, attempt, &outcome) {
            Some(wait) => {
                tokio::time::sleep(pause(wait)).await;
                attempt += 1;
            }
            None => {
                return outcome.map_err(|source| HttpError::Transport {
                    url: url.to_owned(),
                    source: source.without_url(),
                });
            }
        }
    }
}

#[cfg(test)]
#[path = "vss_tests.rs"]
mod tests;
