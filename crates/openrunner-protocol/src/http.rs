//! The HTTP client every protocol call goes through: no redirects and a
//! 100-second timeout per request, plus a cap on response bodies.

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, ClientBuilder, Response, StatusCode, redirect};
use rustls::client::Resumption;
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;

use crate::proxy::Proxies;

/// The request timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(100);

/// The variable that sets how often the pipelines retry sends a request
/// again.
pub const RETRY_VARIABLE: &str = "GITHUB_ACTIONS_RUNNER_HTTP_RETRY";

/// The variable that sets the request timeout in seconds.
pub const TIMEOUT_VARIABLE: &str = "GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT";

/// The retries without the variable, and its range.
const DEFAULT_RETRIES: i32 = 3;
const MAX_RETRIES: i32 = 10;

/// The range of the timeout the variable sets, in seconds.
const MIN_TIMEOUT_SECS: i32 = 100;
const MAX_TIMEOUT_SECS: i32 = 1_200;

/// The request settings read from the environment for every connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The timeout of one request.
    pub timeout: Duration,
    /// The retries after the first attempt.
    pub max_retries: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_env(&|_| None)
    }
}

impl Settings {
    /// The settings `lookup` gives: a value `int32` cannot read is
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

/// A signed 32-bit integer read with white space before and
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
    #[error("the TLS settings could not be built: {0}")]
    Tls(#[source] rustls::Error),
    #[error("the request to {url} failed: {}", causes(source))]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    /// The error body of the answer is printed.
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

/// The protocols the client offers through ALPN: HTTP/2 first, as reqwest
/// offers them when it builds the TLS settings itself.
pub const ALPN: &[&[u8]] = &[b"h2", b"http/1.1"];

/// The protocols the upgrade client offers: HTTP/1.1 only, so the server
/// cannot pick HTTP/2, which has no upgrade.
pub const UPGRADE_ALPN: &[&[u8]] = &[b"http/1.1"];

/// The TLS settings of a production client: those reqwest builds itself
/// (`verifier`, TLS 1.2 and 1.3, no client certificate, `alpn`) with
/// session resumption off. With resumption on, rustls keeps the tickets of
/// up to 32 server names and their certificate chains for the life of the
/// process, and every job adds to them.
///
/// # Errors
///
/// Fails when `provider` supports none of the protocol versions.
pub fn tls_config(
    provider: Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
    alpn: &[&[u8]],
) -> Result<rustls::ClientConfig, HttpError> {
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(HttpError::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    config.resumption = Resumption::disabled();
    Ok(config)
}

/// [`tls_config`] with the system certificate store, through the verifier
/// reqwest uses.
fn system_tls(alpn: &[&[u8]]) -> Result<rustls::ClientConfig, HttpError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier =
        rustls_platform_verifier::Verifier::new(Arc::clone(&provider)).map_err(HttpError::Tls)?;
    tls_config(provider, Arc::new(verifier), alpn)
}

/// The client for production use: the policy with the timeout of
/// `settings`, `proxies` and the system certificate store.
///
/// # Errors
///
/// Fails when the TLS settings or the client cannot be built, for example
/// when the system certificate store cannot be loaded.
pub fn client(proxies: &Proxies, settings: &Settings) -> Result<Client, HttpError> {
    proxies
        .apply(client_builder())
        .tls_backend_preconfigured(system_tls(ALPN)?)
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
/// certificate store. The process builds one and every job shares it.
///
/// # Errors
///
/// Fails when the TLS settings or the client cannot be built.
pub fn upgrade_client(proxies: &Proxies) -> Result<Client, HttpError> {
    proxies
        .apply(upgrade_builder())
        .tls_backend_preconfigured(system_tls(UPGRADE_ALPN)?)
        .build()
        .map_err(HttpError::Build)
}

/// The builder for a client that downloads release files: follows redirects up
/// to `max_redirects` while keeping `https_only` and no automatic proxies.
pub fn download_builder(max_redirects: usize) -> ClientBuilder {
    client_builder().redirect(redirect::Policy::limited(max_redirects))
}

/// The download client for production use, with `proxies`, `settings`
/// timeout, redirect limit `max_redirects` and the system certificate store.
///
/// # Errors
///
/// Fails when the TLS settings or the client cannot be built.
pub fn download_client(
    proxies: &Proxies,
    settings: &Settings,
    max_redirects: usize,
) -> Result<Client, HttpError> {
    proxies
        .apply(download_builder(max_redirects))
        .tls_backend_preconfigured(system_tls(ALPN)?)
        .timeout(settings.timeout)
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
    success_body_within(response, MAX_BODY_BYTES).await
}

/// The body of `response`, refused when the status is not a success or the
/// body is larger than `limit` bytes.
///
/// # Errors
///
/// Fails on a non-success status (with the body of the answer), on a
/// transport error and on a body over `limit`.
pub async fn success_body_within(response: Response, limit: usize) -> Result<Vec<u8>, HttpError> {
    let url = response.url().to_string();
    let status = response.status();
    let body = body_within(response, &url, limit).await?;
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
