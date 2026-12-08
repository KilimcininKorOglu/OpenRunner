//! The HTTP client every protocol call goes through, with the policy of the
//! official runner: no redirects and a 100-second timeout per request
//! (`VssHttpRequestSettings`), plus a cap on response bodies.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Response, StatusCode, redirect};

use crate::proxy::Proxies;

/// The official runner's request timeout (`VssHttpRequestSettings.s_defaultTimeout`).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(100);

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

/// The client for production use: the policy, `proxies` and the system
/// certificate store.
///
/// # Errors
///
/// Fails when reqwest cannot build the client, for example when the TLS
/// backend cannot load the system certificate store.
pub fn client(proxies: &Proxies) -> Result<Client, HttpError> {
    proxies
        .apply(client_builder())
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
