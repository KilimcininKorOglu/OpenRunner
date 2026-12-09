//! The OAuth access token: the client credentials grant with a signed JWT
//! assertion (`VssOAuthTokenHttpClient`, `VssOAuthTokenProvider`). Section 2
//! of `docs/protocol.md`.

use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;

use crate::github::Secret;
use crate::http::{self, HttpError};
use crate::vss;

/// `VssOAuthGrantType.ClientCredentials`.
const GRANT_TYPE: &str = "client_credentials";

/// `VssOAuthConstants.JwtBearerClientAssertionType`.
const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// The text the token service puts in the error description when the
/// assertion's clock is off (`BrokerMessageListener.cs:497`).
const CLOCK_SKEW: &str = "Current server time is";

const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json";

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("the token URL {0} is not an https URL")]
    NotHttps(String),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("the answer from {url} is not the expected JSON: {source}")]
    Json {
        url: String,
        #[source]
        source: serde_json::Error,
    },
    /// The token service answered with an OAuth error
    /// (`VssOAuthTokenRequestException`).
    #[error("the token service refused the request: {error}: {description}")]
    Refused { error: String, description: String },
    #[error("the answer from {url} has no access token")]
    NoToken { url: String },
}

impl TokenError {
    /// The registration is gone from the server (`invalid_client`,
    /// `BrokerMessageListener.cs:193-198`).
    #[must_use]
    pub fn is_invalid_client(&self) -> bool {
        matches!(self, Self::Refused { error, .. } if error.eq_ignore_ascii_case("invalid_client"))
    }

    /// The local clock differs from the server's
    /// (`BrokerMessageListener.cs:497-518`).
    #[must_use]
    pub fn is_clock_skew(&self) -> bool {
        matches!(self, Self::Refused { description, .. } if description.contains(CLOCK_SKEW))
    }
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Exchanges the signed `assertion` for an access token at `token_url`.
///
/// The request is retried like the official token client: 429, 500, 502,
/// 503, 504 and transient network errors, up to six attempts. `pause` turns
/// each wait into the time actually slept.
///
/// # Errors
///
/// Fails when the URL is not https, on a transport error, on an answer other
/// than 200 or a 400 with a JSON body, on an OAuth error in the answer, and
/// when the answer has no access token.
pub async fn access_token<P>(
    client: &Client,
    token_url: &str,
    assertion: &Secret,
    pause: P,
) -> Result<Secret, TokenError>
where
    P: FnMut(Duration) -> Duration,
{
    let url = Url::parse(token_url)
        .ok()
        .filter(|url| url.scheme() == "https")
        .ok_or_else(|| TokenError::NotHttps(token_url.to_owned()))?;
    let body = form(&[
        ("grant_type", GRANT_TYPE),
        ("client_assertion_type", ASSERTION_TYPE),
        ("client_assertion", assertion.expose()),
    ]);
    let response = vss::send_with(
        vss::TOKEN,
        url.as_str(),
        || {
            client
                .post(url.clone())
                .header(ACCEPT, JSON)
                .header(CONTENT_TYPE, FORM)
                .body(body.clone())
                // A plain HttpClient with its default timeout
                // (VssOAuthTokenHttpClient.cs:58), not the variable's.
                .timeout(http::REQUEST_TIMEOUT)
        },
        pause,
    )
    .await?;
    read_answer(url.as_str(), response).await
}

/// `IsValidTokenResponse`: a 200, or a 400 with a JSON body, carries the
/// token answer; any other status is an error.
async fn read_answer(url: &str, response: Response) -> Result<Secret, TokenError> {
    let status = response.status();
    let readable = status == StatusCode::OK
        || (status == StatusCode::BAD_REQUEST && is_json(response.headers().get(CONTENT_TYPE)));
    let body = http::capped_body(response, url).await?;
    if !readable {
        let body = String::from_utf8_lossy(&body).into_owned();
        return Err(HttpError::Status {
            url: url.to_owned(),
            status,
            body,
        }
        .into());
    }
    let answer: TokenAnswer = serde_json::from_slice(&body).map_err(|source| TokenError::Json {
        url: url.to_owned(),
        source,
    })?;
    token_from(url, answer)
}

/// The token when the answer has one; else the OAuth error it names.
fn token_from(url: &str, answer: TokenAnswer) -> Result<Secret, TokenError> {
    if let Some(token) = answer.access_token.filter(|token| !token.is_empty()) {
        return Ok(Secret::new(token));
    }
    match answer.error.filter(|error| !error.is_empty()) {
        Some(error) => Err(TokenError::Refused {
            error,
            description: answer.error_description.unwrap_or_default(),
        }),
        None => Err(TokenError::NoToken {
            url: url.to_owned(),
        }),
    }
}

pub(crate) fn is_json(value: Option<&HeaderValue>) -> bool {
    value
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(JSON))
}

/// `FormUrlEncodedContent`: each name and value as `Uri.EscapeDataString`
/// writes it (RFC 3986 unreserved characters stay, every other byte becomes
/// `%XX`), a space as `+`, pairs joined with `&`.
fn form(pairs: &[(&str, &str)]) -> String {
    let mut text = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            text.push('&');
        }
        escape(name, &mut text);
        text.push('=');
        escape(value, &mut text);
    }
    text
}

fn escape(value: &str, text: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                text.push(char::from(byte));
            }
            b' ' => text.push('+'),
            _ => {
                text.push('%');
                text.push(char::from(HEX[usize::from(byte >> 4)]));
                text.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
}

#[cfg(test)]
#[path = "oauth_tests.rs"]
mod tests;
