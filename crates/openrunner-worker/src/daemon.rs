//! The Docker engine client: HTTP/1.1 over the engine's Unix socket, with
//! the texts for a refused request and an unreachable socket (see
//! [`crate::api`]).
//!
//! One `Daemon` serves one job and pings once; the version of that ping
//! holds for the whole job.

use std::error::Error as _;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use reqwest::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, UPGRADE};
use reqwest::{Client, Method, Response, StatusCode, Upgraded, Url};

use crate::api::{self, ApiVersion, BODY_LIMIT, Refusal, Unreachable};
use crate::container::DOCKER_SOCKET;

/// The scheme of a socket address in `DOCKER_HOST`.
const UNIX_SCHEME: &str = "unix://";

/// A `DOCKER_HOST` that names no Unix socket. The engine is reached only
/// over a Unix socket. The value is not repeated, as an address may carry
/// a user name or a password.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "DOCKER_HOST does not name a unix:// socket; OpenRunner reaches the Docker engine only over a unix socket"
)]
pub struct HostError;

/// The engine socket `DOCKER_HOST` names: surrounding white space is
/// dropped; no value, an empty one
/// and a bare `unix://` name the default socket; `unix://` followed by a
/// path names that path, a relative one included. The scheme compares
/// with case, and a second `://` after it is refused.
///
/// # Errors
///
/// [`HostError`] for any other value.
pub fn socket_path(host: Option<&str>) -> Result<PathBuf, HostError> {
    let host = host.map_or("", str::trim);
    if host.is_empty() {
        return Ok(PathBuf::from(DOCKER_SOCKET));
    }
    let path = host.strip_prefix(UNIX_SCHEME).ok_or(HostError)?;
    if path.contains("://") {
        return Err(HostError);
    }
    Ok(PathBuf::from(if path.is_empty() {
        DOCKER_SOCKET
    } else {
        path
    }))
}

/// The host name of every request over the socket.
const HOST: &str = "api.moby.localhost";

/// The largest success body that is read; it bounds the memory a hostile
/// engine can take.
pub const ANSWER_LIMIT: usize = 8 * 1024 * 1024;

/// A failed engine request.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The engine answered with a status outside 200-399. `text` is the
    /// printed text for it, without its line break; the commands branch on
    /// `code` (a 404 is a missing object).
    #[error("{}", String::from_utf8_lossy(.text))]
    Refused { code: u16, text: Vec<u8> },
    /// The socket could not be reached: the printed text for it, without
    /// its line break.
    #[error("{}", String::from_utf8_lossy(.0))]
    Unreachable(Vec<u8>),
    /// The connection failed after the connect; the text is the HTTP
    /// client's error.
    #[error("docker engine request failed: {0}")]
    Transport(#[source] reqwest::Error),
    /// A success body went past [`ANSWER_LIMIT`].
    #[error("the docker engine answer is larger than {ANSWER_LIMIT} bytes")]
    TooLarge,
    #[error("cannot build the docker engine client: {0}")]
    Client(#[source] reqwest::Error),
    /// URL parsing would send another path than the one built, as it
    /// does for `.` and `..` segments.
    #[error("the engine request target {0:?} does not survive URL parsing")]
    Target(String),
    /// The engine answered a switch request with another status than 101.
    /// The text names the status alone; the body is not read.
    #[error("unable to upgrade to tcp, received {0}")]
    NotSwitched(u16),
}

/// A client of the engine on one socket, with the API version the ping
/// settled.
pub struct Daemon {
    client: Client,
    socket: Vec<u8>,
    version: ApiVersion,
}

impl Daemon {
    /// Builds the client and pings the engine. A failed ping leaves
    /// [`ApiVersion::MAX`]; the next request then reports the failure.
    ///
    /// # Errors
    ///
    /// [`DaemonError::Client`] when the HTTP client cannot be built.
    pub async fn connect(socket: &Path) -> Result<Self, DaemonError> {
        let client = Client::builder()
            .unix_socket(socket)
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            // A new connection for each request; a kept one may be stale
            // after an engine restart.
            .pool_max_idle_per_host(0)
            // The socket carries no TLS: an empty trust store keeps the
            // client from loading the system certificates for every job,
            // and from failing where they cannot be read.
            .tls_certs_only([])
            .build()
            .map_err(DaemonError::Client)?;
        let header = ping(&client).await;
        Ok(Self {
            client,
            socket: socket.as_os_str().as_bytes().to_vec(),
            version: ApiVersion::negotiate(header.as_deref()),
        })
    }

    /// The API version requests use.
    #[must_use]
    pub fn version(&self) -> ApiVersion {
        self.version
    }

    /// Sends `method` to `/v{version}{path}` with `query` and, when given,
    /// a JSON body. A status from 200 to 399 returns the response with its
    /// body unread.
    ///
    /// # Errors
    ///
    /// [`DaemonError::Refused`] for a refused request,
    /// [`DaemonError::Unreachable`] for an unreachable socket,
    /// [`DaemonError::Target`] for a path URL parsing would
    /// change, [`DaemonError::Transport`] for a failure after the
    /// connect.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        json: Option<Vec<u8>>,
    ) -> Result<Response, DaemonError> {
        self.send_with(method, path, query, &[], json).await
    }

    /// Sends the request as [`Daemon::send`] does, with `headers` added.
    ///
    /// # Errors
    ///
    /// As [`Daemon::send`].
    pub async fn send_with(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&'static str, &str)],
        json: Option<Vec<u8>>,
    ) -> Result<Response, DaemonError> {
        let target = api::request_target(&format!("/v{}{path}", self.version), query);
        // These methods carry a zero length when they have no body.
        let zero_length = [Method::POST, Method::PUT, Method::PATCH].contains(&method);
        let mut request = self.client.request(method, url(&target)?);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(body) = json {
            request = request.header(CONTENT_TYPE, "application/json").body(body);
        } else if zero_length {
            request = request.header(CONTENT_LENGTH, "0");
        }
        let response = request.send().await.map_err(|error| self.failure(error))?;
        if (200..400).contains(&response.status().as_u16()) {
            return Ok(response);
        }
        Err(self.refusal(response, &target).await)
    }

    /// Sends `GET` as [`Daemon::send`] does and reads the whole answer body.
    ///
    /// # Errors
    ///
    /// As [`Daemon::read`].
    pub async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<u8>, DaemonError> {
        self.read(Method::GET, path, query, None).await
    }

    /// Sends the request as [`Daemon::send`] does and reads the whole answer
    /// body.
    ///
    /// # Errors
    ///
    /// As [`Daemon::send`]; [`DaemonError::TooLarge`] for a body past
    /// [`ANSWER_LIMIT`], [`DaemonError::Transport`] for a body cut by the
    /// connection.
    pub async fn read(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        json: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, DaemonError> {
        let mut response = self.send(method, path, query, json).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(DaemonError::Transport)? {
            if body.len() + chunk.len() > ANSWER_LIMIT {
                return Err(DaemonError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Sends `POST /v{version}{path}` with a JSON body and the switch
    /// headers `Connection: Upgrade` and `Upgrade: tcp`, and returns the
    /// switched connection, with the bytes the engine sent after the switch
    /// head still to read. A socket that cannot be reached gives the same
    /// text as for every other request.
    ///
    /// # Errors
    ///
    /// [`DaemonError::NotSwitched`] for another status than 101; else as
    /// [`Daemon::send`].
    pub async fn switch(&self, path: &str, json: Vec<u8>) -> Result<Upgraded, DaemonError> {
        let target = api::request_target(&format!("/v{}{path}", self.version), &[]);
        let response = self
            .client
            .post(url(&target)?)
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "tcp")
            .header(CONTENT_TYPE, "application/json")
            .body(json)
            .send()
            .await
            .map_err(|error| self.failure(error))?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(DaemonError::NotSwitched(response.status().as_u16()));
        }
        response.upgrade().await.map_err(DaemonError::Transport)
    }

    /// A connect failure with its printed text; any other failure as it is.
    fn failure(&self, error: reqwest::Error) -> DaemonError {
        if !error.is_connect() {
            return DaemonError::Transport(error);
        }
        let why = match io_kind(&error) {
            Some(io::ErrorKind::PermissionDenied) => Unreachable::Permission,
            Some(io::ErrorKind::NotFound) => Unreachable::Missing,
            _ => Unreachable::Other,
        };
        DaemonError::Unreachable(api::unreachable_text(why, &self.socket))
    }

    /// The printed text for a status outside 200-399.
    async fn refusal(&self, mut response: Response, target: &[u8]) -> DaemonError {
        let status = status_line(&response);
        let code = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .map(|value| value.as_bytes().to_vec());
        let body = match capped_body(&mut response).await {
            Ok(body) => body,
            Err(error) => return DaemonError::Transport(error),
        };
        let refusal = Refusal {
            status: &status,
            code,
            content_type: content_type.as_deref(),
            body: &body,
        };
        DaemonError::Refused {
            code,
            text: api::refusal_text(&refusal, &api::request_url(&self.socket, target)),
        }
    }
}

/// The URL for a request target, refused when parsing changes it.
fn url(target: &[u8]) -> Result<Url, DaemonError> {
    let text = String::from_utf8_lossy(target);
    let refused = || DaemonError::Target(text.clone().into_owned());
    let url = Url::parse(&format!("http://{HOST}{text}")).map_err(|_| refused())?;
    let kept = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    if kept != text {
        return Err(refused());
    }
    Ok(url)
}

/// `HEAD /_ping`, and `GET /_ping` when the HEAD fails or does not answer
/// 200. The `Api-Version` of an accepted answer: a 200 to the HEAD, or a
/// GET answer from 200 to 399.
async fn ping(client: &Client) -> Option<Vec<u8>> {
    let target = format!("http://{HOST}/_ping");
    if let Ok(answer) = client.head(&target).send().await
        && answer.status() == reqwest::StatusCode::OK
    {
        return api_version(&answer);
    }
    let answer = client.get(&target).send().await.ok()?;
    if (200..400).contains(&answer.status().as_u16()) {
        api_version(&answer)
    } else {
        None
    }
}

fn api_version(answer: &Response) -> Option<Vec<u8>> {
    answer
        .headers()
        .get("api-version")
        .map(|value| value.as_bytes().to_vec())
}

/// The status line: the code, a space and the reason phrase as the engine
/// sent it. hyper keeps the phrase only when it differs from the
/// `http` crate's own text for the code.
fn status_line(response: &Response) -> Vec<u8> {
    let status = response.status();
    let mut line = format!("{} ", status.as_u16()).into_bytes();
    match response.extensions().get::<hyper::ext::ReasonPhrase>() {
        Some(reason) => line.extend_from_slice(reason.as_bytes()),
        None => line.extend_from_slice(status.canonical_reason().unwrap_or_default().as_bytes()),
    }
    line
}

/// At most [`BODY_LIMIT`] bytes of the body; the rest is never read.
async fn capped_body(response: &mut Response) -> Result<Vec<u8>, reqwest::Error> {
    let mut body = Vec::new();
    while body.len() < BODY_LIMIT {
        match response.chunk().await? {
            Some(chunk) => body.extend_from_slice(&chunk),
            None => break,
        }
    }
    body.truncate(BODY_LIMIT);
    Ok(body)
}

/// The kind of the I/O error under a reqwest error.
fn io_kind(error: &reqwest::Error) -> Option<io::ErrorKind> {
    let mut source = error.source();
    while let Some(error) = source {
        if let Some(io) = error.downcast_ref::<io::Error>() {
            return Some(io.kind());
        }
        source = error.source();
    }
    None
}

#[cfg(test)]
#[path = "daemon_tests.rs"]
pub(crate) mod tests;
