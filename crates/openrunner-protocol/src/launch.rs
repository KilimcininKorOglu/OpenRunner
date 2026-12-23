//! Client for resolving and downloading GitHub Actions tarballs.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, LOCATION, RETRY_AFTER,
};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::github::Secret;
use crate::http::{self, HttpError};
use crate::retry::{marked, random_millis};
use crate::vss;

/// Largest JSON body accepted from the launch resolve endpoint (16 MiB).
pub const MAX_LAUNCH_BODY_BYTES: usize = 16 * 1024 * 1024;

const JSON: &str = "application/json";
const JSON_UTF8: &str = "application/json; charset=utf-8";
const RESOLVE_ATTEMPTS: u32 = 3;
const DOWNLOAD_ATTEMPTS: u32 = 3;
const MAX_REDIRECTS: usize = 5;
const BACKOFF_MS: Range<u64> = 10_000..30_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(20);
const RATE_LIMIT_SUFFIX: &str =
    " (GitHub has reached an internal rate limit, please try again later)";

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("the launch URL {0} is not an https URL")]
    NotHttps(String),
    #[error("the action download URL {0} is not an https URL")]
    DownloadNotHttps(String),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("the launch answer from {url} is refused: {reason}")]
    Invalid { url: String, reason: &'static str },
    #[error("the launch answer from {url} is not JSON (line {line}, column {column})")]
    Body {
        url: String,
        line: usize,
        column: usize,
    },
    #[error("{0}")]
    Unresolvable(String),
    #[error("{0}")]
    RateLimited(String),
    #[error("the action archive at {url} was not found ({request_id})")]
    NotFound { url: String, request_id: String },
    #[error("Access denied to '{url}' ({request_id})")]
    AccessDenied { url: String, request_id: String },
    #[error("Failed to download archive '{url}' after {attempts} attempts: {reason}")]
    DownloadFailed {
        url: String,
        attempts: u32,
        reason: String,
    },
    #[error("the downloaded archive from {url} exceeds {limit} bytes")]
    TooLarge { url: String, limit: u64 },
    #[error("too many redirects while downloading {url}")]
    TooManyRedirects { url: String },
    #[error("failed to write archive to {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// An action repository reference sent to the launch resolve endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionReference {
    pub name_with_owner: String,
    pub git_ref: String,
    pub path: Option<String>,
}

/// Immutable package metadata returned alongside resolved tarball details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPackageDetails {
    pub version: Option<String>,
    pub manifest_digest: Option<String>,
}

/// Resolved download locations and metadata for a repository action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionDownloadInfo {
    pub name_with_owner: String,
    pub resolved_name_with_owner: String,
    pub resolved_sha: String,
    pub version: String,
    pub tar_url: String,
    pub zip_url: Option<String>,
    pub token: Option<Secret>,
    pub package_details: Option<ActionPackageDetails>,
}

/// Authorization parameters applied when fetching an action tarball.
#[derive(Clone, Copy)]
pub struct DownloadAuth<'a> {
    pub token: Option<&'a Secret>,
    pub use_bearer_for_codeload: bool,
}

/// Client for the launch action resolution endpoint.
#[derive(Debug)]
pub struct LaunchService {
    base: Url,
    token: Secret,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
}

#[derive(Serialize)]
struct ResolveRequestList<'a> {
    actions: Vec<ResolveRequest<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actions_dependencies: Option<&'a [String]>,
}

#[derive(Serialize)]
struct ResolveRequest<'a> {
    action: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
}

#[derive(Deserialize)]
struct ResolveResponseCollection {
    actions: Option<BTreeMap<String, ResolveEntry>>,
}

#[derive(Deserialize)]
struct ResolveEntry {
    name: Option<String>,
    resolved_name: Option<String>,
    resolved_sha: Option<String>,
    version: Option<String>,
    tar_url: Option<String>,
    zip_url: Option<String>,
    authentication: Option<ResolveAuth>,
    package_details: Option<ResolvePackage>,
}

#[derive(Deserialize)]
struct ResolveAuth {
    token: Option<String>,
}

#[derive(Deserialize)]
struct ResolvePackage {
    version: Option<String>,
    manifest_digest: Option<String>,
}

enum StepFailure {
    Fatal(LaunchError),
    Retryable {
        reason: String,
        retry_after: Option<Duration>,
    },
}

impl LaunchService {
    /// Creates a launch client for `endpoint` using bearer `token`; each
    /// request is retried as `policy` says.
    ///
    /// # Errors
    ///
    /// Returns [`LaunchError::NotHttps`] when `endpoint` is not an `https` URL.
    pub fn new(
        endpoint: &str,
        token: Secret,
        policy: vss::Policy,
        pause: fn(Duration) -> Duration,
    ) -> Result<Self, LaunchError> {
        let base =
            parse_https(endpoint).ok_or_else(|| LaunchError::NotHttps(endpoint.to_owned()))?;
        Ok(Self {
            base,
            token,
            policy,
            pause,
        })
    }

    /// Resolves download URLs and resolved SHAs for `actions`.
    ///
    /// # Errors
    ///
    /// Fails on a 422 answer, a 429 that outlasts the retries of the
    /// connection, invalid payloads, or exhausted retries.
    pub async fn resolve_actions(
        &self,
        client: &Client,
        plan_id: &str,
        job_id: &str,
        actions: &[ActionReference],
        dependencies: Option<&[String]>,
    ) -> Result<BTreeMap<String, ActionDownloadInfo>, LaunchError> {
        let url = resolve_url(&self.base, plan_id, job_id)?;
        let auth = bearer_header(&self.token, url.as_str())?;
        let payload = serialize_request(&url, actions, dependencies)?;
        for attempt in 1..=RESOLVE_ATTEMPTS {
            match self.send_resolve_once(client, &url, &auth, &payload).await {
                Ok(resolved) => return Ok(resolved),
                Err(StepFailure::Fatal(error)) => return Err(error),
                Err(StepFailure::Retryable { .. }) => {
                    if attempt == RESOLVE_ATTEMPTS {
                        return Err(LaunchError::Invalid {
                            url: url.to_string(),
                            reason: "failed to resolve action download info",
                        });
                    }
                    let wait = Duration::from_millis(random_millis(BACKOFF_MS));
                    tokio::time::sleep((self.pause)(wait)).await;
                }
            }
        }
        Err(LaunchError::Invalid {
            url: url.to_string(),
            reason: "failed to resolve action download info",
        })
    }

    async fn send_resolve_once(
        &self,
        client: &Client,
        url: &Url,
        auth: &HeaderValue,
        payload: &str,
    ) -> Result<BTreeMap<String, ActionDownloadInfo>, StepFailure> {
        let build = || {
            client
                .post(url.clone())
                .header(AUTHORIZATION, auth.clone())
                .header(ACCEPT, JSON)
                .header(CONTENT_TYPE, JSON_UTF8)
                .body(payload.to_owned())
        };
        let response = vss::send_with(self.policy, url.as_str(), build, self.pause)
            .await
            .map_err(|source| StepFailure::Retryable {
                reason: source.to_string(),
                retry_after: None,
            })?;
        handle_resolve_response(url, response).await
    }
}

fn parse_https(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| url.scheme() == "https")
}

fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\', '?', '#']) && id != "." && id != ".."
}

fn resolve_url(base: &Url, plan_id: &str, job_id: &str) -> Result<Url, LaunchError> {
    if !is_plain_id(plan_id) || !is_plain_id(job_id) {
        return Err(LaunchError::Invalid {
            url: base.to_string(),
            reason: "plan_id or job_id is not a valid path segment",
        });
    }
    base.join(&format!(
        "actions/build/{plan_id}/jobs/{job_id}/runnerresolve/actions"
    ))
    .map_err(|_| LaunchError::Invalid {
        url: base.to_string(),
        reason: "the launch URL cannot carry a path",
    })
}

fn bearer_header(token: &Secret, url: &str) -> Result<HeaderValue, LaunchError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| {
        LaunchError::Invalid {
            url: url.to_owned(),
            reason: "the token holds characters a header cannot carry",
        }
    })?;
    value.set_sensitive(true);
    Ok(value)
}

fn serialize_request(
    url: &Url,
    actions: &[ActionReference],
    dependencies: Option<&[String]>,
) -> Result<String, LaunchError> {
    let list = ResolveRequestList {
        actions: actions
            .iter()
            .map(|item| ResolveRequest {
                action: &item.name_with_owner,
                version: &item.git_ref,
                path: item.path.as_deref().filter(|p| !p.is_empty()),
            })
            .collect(),
        actions_dependencies: dependencies.filter(|deps| !deps.is_empty()),
    };
    serde_json::to_string(&list).map_err(|_| LaunchError::Invalid {
        url: url.to_string(),
        reason: "the request cannot be formatted as JSON",
    })
}

async fn handle_resolve_response(
    url: &Url,
    response: Response,
) -> Result<BTreeMap<String, ActionDownloadInfo>, StepFailure> {
    let status = response.status();
    let bytes = http::body_within(response, url.as_str(), MAX_LAUNCH_BODY_BYTES)
        .await
        .map_err(|err| StepFailure::Fatal(LaunchError::Http(err)))?;
    if status.is_success() {
        return parse_resolve_body(url, &bytes).map_err(StepFailure::Fatal);
    }
    match status {
        StatusCode::UNPROCESSABLE_ENTITY => Err(StepFailure::Fatal(LaunchError::Unresolvable(
            parse_422_errors(&bytes, status),
        ))),
        StatusCode::TOO_MANY_REQUESTS => {
            let reason = status.canonical_reason().unwrap_or("Too Many Requests");
            Err(StepFailure::Fatal(LaunchError::RateLimited(format!(
                "{reason}{RATE_LIMIT_SUFFIX}"
            ))))
        }
        _ => Err(StepFailure::Retryable {
            reason: format!("HTTP {status}"),
            retry_after: None,
        }),
    }
}

struct OrderedErrorMessages;

impl<'de> Visitor<'de> for OrderedErrorMessages {
    type Value = Vec<String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map of action resolution error entries")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        #[derive(Deserialize)]
        struct Entry {
            message: Option<String>,
        }
        let mut out = Vec::new();
        while let Some((_, entry)) = map.next_entry::<String, Entry>()? {
            if let Some(message) = entry.message.filter(|m| !m.is_empty()) {
                out.push(message);
            }
        }
        Ok(out)
    }
}

fn deserialize_errors<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    deserializer.deserialize_map(OrderedErrorMessages)
}

fn parse_422_errors(bytes: &[u8], status: StatusCode) -> String {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default, deserialize_with = "deserialize_errors")]
        errors: Vec<String>,
    }
    if let Ok(parsed) = serde_json::from_slice::<Wrapper>(bytes)
        && !parsed.errors.is_empty()
    {
        return parsed.errors.join(". ");
    }
    status
        .canonical_reason()
        .unwrap_or("Unprocessable Entity")
        .to_owned()
}

fn parse_resolve_body(
    url: &Url,
    bytes: &[u8],
) -> Result<BTreeMap<String, ActionDownloadInfo>, LaunchError> {
    let collection: ResolveResponseCollection =
        serde_json::from_slice(bytes).map_err(|err| LaunchError::Body {
            url: url.to_string(),
            line: err.line(),
            column: err.column(),
        })?;
    let actions = collection.actions.ok_or_else(|| LaunchError::Invalid {
        url: url.to_string(),
        reason: "the answer carries no actions map",
    })?;
    let mut out = BTreeMap::new();
    for (key, entry) in actions {
        out.insert(key, validate_entry(url, entry)?);
    }
    Ok(out)
}

fn non_empty(
    url: &Url,
    value: Option<String>,
    reason: &'static str,
) -> Result<String, LaunchError> {
    value
        .filter(|text| !text.is_empty())
        .ok_or_else(|| LaunchError::Invalid {
            url: url.to_string(),
            reason,
        })
}

fn validate_entry(url: &Url, entry: ResolveEntry) -> Result<ActionDownloadInfo, LaunchError> {
    let name_with_owner = non_empty(url, entry.name, "an action entry has no name")?;
    let version = non_empty(url, entry.version, "an action entry has no version")?;
    let resolved_sha = non_empty(
        url,
        entry.resolved_sha,
        "an action entry has no resolved_sha",
    )?;
    let tar_url = non_empty(url, entry.tar_url, "an action entry has no tar_url")?;
    if parse_https(&tar_url).is_none() {
        return Err(LaunchError::DownloadNotHttps(tar_url));
    }
    let resolved_name_with_owner = entry
        .resolved_name
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name_with_owner.clone());
    let token = entry
        .authentication
        .and_then(|auth| auth.token)
        .filter(|t| !t.is_empty())
        .map(Secret::new);
    let package_details = entry.package_details.map(|details| ActionPackageDetails {
        version: details.version,
        manifest_digest: details.manifest_digest,
    });
    Ok(ActionDownloadInfo {
        name_with_owner,
        resolved_name_with_owner,
        resolved_sha,
        version,
        tar_url,
        zip_url: entry.zip_url,
        token,
        package_details,
    })
}

/// Streams a tarball from `url` to `dest` following up to five HTTPS redirects.
///
/// # Errors
///
/// Fails on non-HTTPS URLs, cross-scheme downgrades, 403/404, size overflows, or retries exhausted.
pub async fn download_tarball(
    client: &Client,
    url: &str,
    auth: DownloadAuth<'_>,
    dest: &Path,
    max_bytes: u64,
    pause: fn(Duration) -> Duration,
) -> Result<u64, LaunchError> {
    let start_url =
        parse_https(url).ok_or_else(|| LaunchError::DownloadNotHttps(url.to_owned()))?;
    let initial_auth = codeload_auth_header(&start_url, auth)?;
    for attempt in 1..=DOWNLOAD_ATTEMPTS {
        let request = |url: &Url| marked(client.get(url.clone()), attempt);
        match download_attempt(request, &start_url, initial_auth.as_ref(), dest, max_bytes).await {
            Ok(written) => return Ok(written),
            Err(StepFailure::Fatal(error)) => return Err(error),
            Err(StepFailure::Retryable {
                reason,
                retry_after,
            }) => {
                if attempt == DOWNLOAD_ATTEMPTS {
                    return Err(LaunchError::DownloadFailed {
                        url: url.to_owned(),
                        attempts: DOWNLOAD_ATTEMPTS,
                        reason,
                    });
                }
                let wait =
                    retry_after.unwrap_or_else(|| Duration::from_millis(random_millis(BACKOFF_MS)));
                tokio::time::sleep(pause(wait)).await;
            }
        }
    }
    Err(LaunchError::DownloadFailed {
        url: url.to_owned(),
        attempts: DOWNLOAD_ATTEMPTS,
        reason: "unexpected retry loop exit".to_owned(),
    })
}

/// The Base64 credentials that a download sends for `token`.
#[must_use]
pub fn basic_credentials(token: &Secret) -> String {
    BASE64.encode(format!("x-access-token:{}", token.expose()))
}

fn codeload_auth_header(
    url: &Url,
    auth: DownloadAuth<'_>,
) -> Result<Option<HeaderValue>, LaunchError> {
    let Some(token) = auth.token.filter(|t| !t.expose().is_empty()) else {
        return Ok(None);
    };
    let use_bearer = auth.use_bearer_for_codeload && is_codeload_url(url);
    let raw = if use_bearer {
        format!("Bearer {}", token.expose())
    } else {
        format!("Basic {}", basic_credentials(token))
    };
    let mut header = HeaderValue::from_str(&raw).map_err(|_| LaunchError::Invalid {
        url: url.to_string(),
        reason: "the download token holds characters a header cannot carry",
    })?;
    header.set_sensitive(true);
    Ok(Some(header))
}

fn is_codeload_url(url: &Url) -> bool {
    let host_codeload = url
        .host_str()
        .is_some_and(|host| starts_with_ignore_ascii_case(host, "codeload."));
    let path_codeload = starts_with_ignore_ascii_case(url.path(), "/_codeload/");
    host_codeload || path_codeload
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// One attempt of a download; `get` makes the request of each hop.
async fn download_attempt(
    get: impl Fn(&Url) -> RequestBuilder,
    start_url: &Url,
    initial_auth: Option<&HeaderValue>,
    dest: &Path,
    max_bytes: u64,
) -> Result<u64, StepFailure> {
    let mut current_url = start_url.clone();
    let mut current_auth = initial_auth.cloned();
    for _hop in 0..=MAX_REDIRECTS {
        let mut request = get(&current_url).timeout(DOWNLOAD_TIMEOUT);
        if let Some(header) = &current_auth {
            request = request.header(AUTHORIZATION, header.clone());
        }
        let response = request.send().await.map_err(|err| StepFailure::Retryable {
            reason: err.without_url().to_string(),
            retry_after: None,
        })?;
        if is_redirect(response.status()) {
            let next_url = next_redirect_url(&current_url, response.headers())?;
            if origin_changed(&current_url, &next_url) {
                current_auth = None;
            }
            current_url = next_url;
            continue;
        }
        return finish_download(response, &current_url, dest, max_bytes).await;
    }
    Err(StepFailure::Fatal(LaunchError::TooManyRedirects {
        url: start_url.to_string(),
    }))
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn next_redirect_url(current: &Url, headers: &HeaderMap) -> Result<Url, StepFailure> {
    let location = headers
        .get(LOCATION)
        .and_then(|val| val.to_str().ok())
        .ok_or_else(|| StepFailure::Retryable {
            reason: "redirect response missing Location header".to_owned(),
            retry_after: None,
        })?;
    let next = current.join(location).map_err(|_| {
        StepFailure::Fatal(LaunchError::Invalid {
            url: current.to_string(),
            reason: "redirect Location header is not a valid URL",
        })
    })?;
    if next.scheme() != "https" {
        return Err(StepFailure::Fatal(LaunchError::DownloadNotHttps(
            next.to_string(),
        )));
    }
    Ok(next)
}

fn origin_changed(previous: &Url, next: &Url) -> bool {
    previous.scheme() != next.scheme()
        || previous.host_str() != next.host_str()
        || previous.port_or_known_default() != next.port_or_known_default()
}

fn request_id(headers: &HeaderMap) -> String {
    headers
        .get("x-github-request-id")
        .and_then(|val| val.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

async fn finish_download(
    response: Response,
    url: &Url,
    dest: &Path,
    max_bytes: u64,
) -> Result<u64, StepFailure> {
    let status = response.status();
    if status.is_success() {
        return stream_to_file(response, url, dest, max_bytes).await;
    }
    let req_id = request_id(response.headers());
    match status {
        StatusCode::NOT_FOUND => Err(StepFailure::Fatal(LaunchError::NotFound {
            url: url.to_string(),
            request_id: req_id,
        })),
        StatusCode::FORBIDDEN => Err(StepFailure::Fatal(LaunchError::AccessDenied {
            url: url.to_string(),
            request_id: req_id,
        })),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|val| val.to_str().ok())
                .and_then(|val| vss::retry_after(val, SystemTime::now()));
            Err(StepFailure::Retryable {
                reason: format!("HTTP {status}"),
                retry_after,
            })
        }
        _ => Err(StepFailure::Retryable {
            reason: format!("HTTP {status}"),
            retry_after: None,
        }),
    }
}

async fn stream_to_file(
    mut response: Response,
    url: &Url,
    dest: &Path,
    max_bytes: u64,
) -> Result<u64, StepFailure> {
    let file = File::create(dest).map_err(|source| {
        StepFailure::Fatal(LaunchError::Write {
            path: dest.to_path_buf(),
            source,
        })
    })?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut total: u64 = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                if total > max_bytes {
                    drop(writer);
                    let _ = fs::remove_file(dest);
                    return Err(StepFailure::Fatal(LaunchError::TooLarge {
                        url: url.to_string(),
                        limit: max_bytes,
                    }));
                }
                if let Err(source) = writer.write_all(&chunk) {
                    drop(writer);
                    let _ = fs::remove_file(dest);
                    return Err(StepFailure::Fatal(LaunchError::Write {
                        path: dest.to_path_buf(),
                        source,
                    }));
                }
            }
            Ok(None) => break,
            Err(err) => {
                drop(writer);
                let _ = fs::remove_file(dest);
                return Err(StepFailure::Retryable {
                    reason: err.without_url().to_string(),
                    retry_after: None,
                });
            }
        }
    }
    writer.flush().map_err(|source| {
        let _ = fs::remove_file(dest);
        StepFailure::Fatal(LaunchError::Write {
            path: dest.to_path_buf(),
            source,
        })
    })?;
    Ok(total)
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
