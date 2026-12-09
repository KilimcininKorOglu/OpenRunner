//! The github.com API calls that start a registration: a registration token
//! from a personal access token, and the runner-registration exchange that
//! returns the tenant URL and its token (`ConfigurationManager.cs:738-886`).

use std::fmt;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, Url};
use serde::Deserialize;

use crate::http::{self, HttpError};
use crate::retry::{self, Retryable};

/// The API host for github.com (`UrlUtil.IsHostedServer`).
pub const API_BASE: &str = "https://api.github.com/";

/// Attempts for the token and runner-registration calls
/// (`ConfigurationManager.cs:777`, `:839`).
///
/// These calls and those of `RunnerDotcomServer` go through a plain
/// `HttpClient` (`ConfigurationManager.cs:781-782`, `:841-842`,
/// `RunnerDotcomServer.cs:118-119`), whose timeout stays at its default
/// of 100 seconds whatever `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` says; each
/// request sets [`http::REQUEST_TIMEOUT`].
pub(crate) const ATTEMPTS: u32 = 3;

/// The Content-Type of the recorded runner-registration request
/// (`official/post-actions-runner-registration-200.json`).
pub(crate) const JSON_UTF8: &str = "application/json; charset=utf-8";

/// A value that must never reach a log line or an error message: a personal
/// access token, a registration token or a tenant token.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UrlError {
    #[error("{0} is not a URL")]
    NotUrl(String),
    #[error("{0} is not an https://github.com address")]
    NotGitHub(String),
    #[error("{0} does not name a repository, an organization or an enterprise")]
    NotScope(String),
}

/// Where a runner is registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Repository { owner: String, repo: String },
    Organization { org: String },
    Enterprise { enterprise: String },
}

/// The `--url` of a registration: an `https://github.com` address of a
/// repository, an organization or an enterprise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubUrl {
    text: String,
    scope: Scope,
}

impl GitHubUrl {
    /// Parses `text`. Only github.com over https is accepted; the path must be
    /// `{owner}/{repo}`, `{org}` or `enterprises/{enterprise}`, and each part
    /// may hold only letters, digits, `-`, `_` and `.`.
    ///
    /// # Errors
    ///
    /// Refuses anything else, including a query, a fragment, a port or user
    /// information.
    pub fn parse(text: &str) -> Result<Self, UrlError> {
        // The URL parser strips whitespace and control characters, but the
        // text itself is sent to runner-registration.
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(UrlError::NotUrl(text.to_owned()));
        }
        let url = Url::parse(text).map_err(|_| UrlError::NotUrl(text.to_owned()))?;
        if !is_plain_github(&url) {
            return Err(UrlError::NotGitHub(text.to_owned()));
        }
        // The parts come from the text as typed: the URL parser drops `.`,
        // `..` and `%2e` segments, which would change the scope silently.
        let parts: Vec<&str> = raw_path(text)
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let scope = scope(&parts).ok_or_else(|| UrlError::NotScope(text.to_owned()))?;
        Ok(Self {
            text: text.to_owned(),
            scope,
        })
    }

    /// The address as the user gave it; the official runner sends it unchanged.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// The API path of the scope: `repos/{owner}/{repo}`, `orgs/{org}` or
    /// `enterprises/{enterprise}`.
    #[must_use]
    pub fn api_path(&self) -> String {
        match &self.scope {
            Scope::Repository { owner, repo } => format!("repos/{owner}/{repo}"),
            Scope::Organization { org } => format!("orgs/{org}"),
            Scope::Enterprise { enterprise } => format!("enterprises/{enterprise}"),
        }
    }
}

fn is_plain_github(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// The path of `text` after the host, unparsed.
fn raw_path(text: &str) -> &str {
    text.split_once("://").map_or("", |(_, rest)| {
        rest.find('/').map_or("", |start| &rest[start..])
    })
}

fn scope(parts: &[&str]) -> Option<Scope> {
    if !parts.iter().all(|part| is_name(part)) {
        return None;
    }
    match parts {
        [org] => Some(Scope::Organization {
            org: (*org).to_owned(),
        }),
        [first, enterprise] if first.eq_ignore_ascii_case("enterprises") => {
            Some(Scope::Enterprise {
                enterprise: (*enterprise).to_owned(),
            })
        }
        [owner, repo] => Some(Scope::Repository {
            owner: (*owner).to_owned(),
            repo: (*repo).to_owned(),
        }),
        _ => None,
    }
}

fn is_name(part: &str) -> bool {
    part.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && part != "."
        && part != ".."
}

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("the answer from {url} is not the expected JSON: {source}")]
    Json {
        url: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("the answer from {url} is refused: {reason}")]
    Invalid { url: String, reason: &'static str },
}

impl Retryable for RequestError {
    fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Http(HttpError::Status { status, .. }) if *status == reqwest::StatusCode::NOT_FOUND
        )
    }
}

/// Which token a personal access token is exchanged for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Registration,
    Remove,
}

impl TokenKind {
    fn path(self) -> &'static str {
        match self {
            Self::Registration => "registration-token",
            Self::Remove => "remove-token",
        }
    }
}

/// The `runner_event` of the runner-registration call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerEvent {
    Register,
    Remove,
}

impl RunnerEvent {
    fn name(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Remove => "remove",
        }
    }
}

/// The answer of runner-registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tenant {
    /// The tenant (pipelines) URL, https.
    pub url: Url,
    pub token: Secret,
    /// `use_v2_flow`: true selects the runner-admin path.
    pub use_runner_admin_flow: bool,
}

#[derive(Deserialize)]
struct TokenAnswer {
    token: Option<String>,
}

#[derive(Deserialize)]
struct TenantAnswer {
    url: Option<String>,
    token: Option<String>,
    #[serde(default)]
    use_v2_flow: bool,
}

/// The github.com API.
#[derive(Clone, Debug)]
pub struct Api {
    /// Ends with `/`.
    base: String,
    /// The pause before a retry.
    pub(crate) wait: fn() -> Duration,
}

impl Api {
    /// The API of github.com, with the official runner's random retry wait.
    #[must_use]
    pub fn github() -> Self {
        Self::with_base(API_BASE.to_owned(), retry::random_wait)
    }

    /// An API at another base URL, for tests. `base` ends with `/`.
    #[must_use]
    pub fn with_base(base: String, wait: fn() -> Duration) -> Self {
        Self { base, wait }
    }

    pub(crate) fn endpoint(&self, path: &str) -> Result<Url, RequestError> {
        let text = format!("{}{path}", self.base);
        Url::parse(&text).map_err(|_| RequestError::Invalid {
            url: text,
            reason: "the endpoint path does not form a URL",
        })
    }

    /// A registration or remove token from a personal access token, sent as
    /// HTTP basic auth with the user name `github`.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, and when the answer
    /// has no token.
    pub async fn runner_token(
        &self,
        client: &Client,
        url: &GitHubUrl,
        pat: &Secret,
        kind: TokenKind,
    ) -> Result<Secret, RequestError> {
        let endpoint = self.endpoint(&format!(
            "{}/actions/runners/{}",
            url.api_path(),
            kind.path()
        ))?;
        retry::with_retries(ATTEMPTS, self.wait, || async {
            let response = client
                .post(endpoint.clone())
                .basic_auth("github", Some(pat.expose()))
                .header(ACCEPT, "application/vnd.github.v3+json")
                .timeout(http::REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|source| transport(&endpoint, source))?;
            let answer: TokenAnswer = json(&endpoint, response).await?;
            non_empty(&endpoint, answer.token, "the answer has no token")
        })
        .await
    }

    /// Exchanges a registration token for the tenant URL and its token.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, when the answer has no
    /// token and when the tenant URL is not https.
    pub async fn tenant(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        event: RunnerEvent,
    ) -> Result<Tenant, RequestError> {
        let endpoint = self.endpoint("actions/runner-registration")?;
        let body = serde_json::json!({ "url": url.as_str(), "runner_event": event.name() });
        let authorization = remote_auth(&endpoint, token)?;
        retry::with_retries(ATTEMPTS, self.wait, || async {
            let response = client
                .post(endpoint.clone())
                .header(AUTHORIZATION, authorization.clone())
                .header(CONTENT_TYPE, JSON_UTF8)
                .body(body.to_string())
                .timeout(http::REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|source| transport(&endpoint, source))?;
            tenant_from(&endpoint, json(&endpoint, response).await?)
        })
        .await
    }
}

/// `RemoteAuth {token}`, marked sensitive so reqwest never prints it.
pub(crate) fn remote_auth(endpoint: &Url, token: &Secret) -> Result<HeaderValue, RequestError> {
    let mut value = HeaderValue::from_str(&format!("RemoteAuth {}", token.expose()))
        .map_err(|_| invalid(endpoint, "the token holds characters a header cannot carry"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn tenant_from(endpoint: &Url, answer: TenantAnswer) -> Result<Tenant, RequestError> {
    let token = non_empty(endpoint, answer.token, "the answer has no token")?;
    let url = answer
        .url
        .and_then(|text| Url::parse(&text).ok())
        .filter(|url| url.scheme() == "https")
        .ok_or_else(|| invalid(endpoint, "the tenant URL is not an https URL"))?;
    Ok(Tenant {
        url,
        token,
        use_runner_admin_flow: answer.use_v2_flow,
    })
}

fn non_empty(
    endpoint: &Url,
    value: Option<String>,
    reason: &'static str,
) -> Result<Secret, RequestError> {
    value
        .filter(|value| !value.is_empty())
        .map(Secret::new)
        .ok_or_else(|| invalid(endpoint, reason))
}

pub(crate) fn invalid(endpoint: &Url, reason: &'static str) -> RequestError {
    RequestError::Invalid {
        url: endpoint.to_string(),
        reason,
    }
}

pub(crate) fn transport(endpoint: &Url, source: reqwest::Error) -> RequestError {
    RequestError::Http(HttpError::Transport {
        url: endpoint.to_string(),
        source: source.without_url(),
    })
}

pub(crate) async fn json<T: for<'de> Deserialize<'de>>(
    endpoint: &Url,
    response: reqwest::Response,
) -> Result<T, RequestError> {
    let body = http::success_body(response).await?;
    serde_json::from_slice(&body).map_err(|source| RequestError::Json {
        url: endpoint.to_string(),
        source,
    })
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
