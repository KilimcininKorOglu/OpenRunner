//! The HTTP client every protocol call goes through, with the policy of the
//! official runner: no redirects and a 100-second timeout per request
//! (`VssHttpRequestSettings`), plus a cap on response bodies.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Response, StatusCode, redirect};

/// The official runner's request timeout (`VssHttpRequestSettings.s_defaultTimeout`).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(100);

/// The largest response body read during registration.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("the HTTP client could not be built: {0}")]
    Build(#[source] reqwest::Error),
    #[error("the request to {url} failed: {source}")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{url} answered {status}")]
    Status { url: String, status: StatusCode },
    #[error("the answer from {url} is larger than {MAX_BODY_BYTES} bytes")]
    TooLarge { url: String },
}

/// The builder for the client, with the request policy applied. Tests add
/// their own root certificate before building.
pub fn client_builder() -> ClientBuilder {
    Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("OpenRunner/", env!("CARGO_PKG_VERSION")))
}

/// The client for production use: the policy and the system certificate store.
///
/// # Errors
///
/// Fails when reqwest cannot build the client, for example when the TLS
/// backend cannot load the system certificate store.
pub fn client() -> Result<Client, HttpError> {
    client_builder().build().map_err(HttpError::Build)
}

/// The body of `response`, refused when the status is not a success or the
/// body is larger than [`MAX_BODY_BYTES`].
///
/// # Errors
///
/// Fails on a non-success status, on a transport error and on a body over the
/// limit.
pub async fn success_body(mut response: Response) -> Result<Vec<u8>, HttpError> {
    let url = response.url().to_string();
    let status = response.status();
    if !status.is_success() {
        return Err(HttpError::Status { url, status });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| HttpError::Transport {
            url: url.clone(),
            source,
        })?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(HttpError::TooLarge { url });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
