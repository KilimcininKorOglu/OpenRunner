//! The live console feed: the websocket of the runner's `ResultServer`
//! (`ResultsServer.cs:44-310`) that carries the lines of a running step.
//!
//! reqwest sends the upgrade request, so the feed goes through the proxy and
//! TLS rules of every other call; tokio-tungstenite frames the upgraded
//! stream. The feed is best effort: a failure costs lines, never the job.
//!
//! The runner retries a failed send on a new client it does not wait for
//! (`:241-268`), which cannot succeed. [`Feed`] keeps the intent: wait a
//! random 100 to 500 ms, connect again and send the whole message again, three
//! tries in all; then go on without a socket and connect once more when ten
//! minutes have passed since the socket was lost (`:271-282`).

use std::cell::{Cell, RefCell};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{FutureExt as _, SinkExt as _, StreamExt as _};
use reqwest::header::{
    AUTHORIZATION, CONNECTION, HeaderMap, HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_VERSION, UPGRADE,
};
use reqwest::{Client, Response, StatusCode, Upgraded};
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::protocol::frame::{CloseFrame, Frame};
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use url::Url;

use crate::github::Secret;

/// The bytes of one websocket frame (`ResultsServer.cs:246-251`).
pub const FRAGMENT_BYTES: usize = 1024;

/// Connection attempts when the feed starts (`ResultsServer.cs:219`).
pub const CONNECT_ATTEMPTS: usize = 3;

/// The limit of one connection attempt (`ResultsServer.cs:199`).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends of one message before it is given up (`ResultsServer.cs:248`).
pub const SEND_TRIES: usize = 3;

/// The range of the wait before a new connection, lower bound included and
/// upper bound left out (`ResultsServer.cs:49-50`, `Random.Next` in
/// `BackoffTimerHelper.GetRandomBackoff`).
pub const BACKOFF_MIN: Duration = Duration::from_millis(100);
pub const BACKOFF_MAX: Duration = Duration::from_millis(500);

/// The time after a lost socket before one new attempt
/// (`ResultsServer.cs:277-281`).
pub const RECONNECT_AFTER: Duration = Duration::from_mins(10);

/// The GUID RFC 6455 section 1.3 appends to the key.
const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The largest frame and message taken from the server. The runner never
/// reads its socket, so the server has nothing to send but control frames,
/// whose payload RFC 6455 section 5.5 caps at 125 bytes. A larger one ends
/// the socket instead of filling memory.
const PEER_PAYLOAD: usize = 125;

/// No error holds the feed URL or the token.
#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    #[error("the live feed URL is not a wss:// URL")]
    NotWss,
    #[error("the token holds characters a header cannot carry")]
    Token,
    #[error("the live feed upgrade request failed")]
    Request(#[source] reqwest::Error),
    #[error("the live feed answered {0} instead of 101")]
    Status(StatusCode),
    #[error("the live feed answer does not upgrade the connection to a websocket")]
    NotUpgraded,
    #[error("the live feed answer does not accept the websocket key")]
    Accept,
    #[error("the live feed connection could not be upgraded")]
    Upgrade(#[source] reqwest::Error),
    #[error("the live feed connection took longer than {0:?}")]
    ConnectTimeout(Duration),
    #[error("the live feed socket failed")]
    Socket(#[source] tungstenite::Error),
    #[error("the live feed server closed the socket")]
    Closed,
    #[error("the live feed close frame did not go out at once")]
    CloseHeld,
    #[error("the system gave no random bytes")]
    Random,
}

/// The URL to send the upgrade request to: `FeedStreamUrl` with `wss`
/// turned into `https`, as .NET's `ClientWebSocket` does. Any other scheme
/// is refused before a request is made. A `wss` URL that parses always has a
/// host: the URL standard refuses an empty one for this scheme.
///
/// # Errors
///
/// Fails when `text` is not a `wss://` URL.
pub fn feed_url(text: &str) -> Result<Url, FeedError> {
    let mut url = Url::parse(text).map_err(|_| FeedError::NotWss)?;
    if url.scheme() != "wss" {
        return Err(FeedError::NotWss);
    }
    url.set_scheme("https").map_err(|()| FeedError::NotWss)?;
    Ok(url)
}

/// Opens a feed socket.
pub trait Connect {
    type Link: Link;

    fn connect(&self) -> impl Future<Output = Result<Self::Link, FeedError>>;
}

/// An open feed socket.
pub trait Link {
    /// Sends `message` as one text message.
    fn send(&mut self, message: &[u8]) -> impl Future<Output = Result<(), FeedError>>;

    /// Sends a close frame without waiting for the answer.
    fn close(self) -> impl Future<Output = Result<(), FeedError>>;
}

/// The feed at `url` with the job's `token`.
pub struct Wss {
    client: Client,
    url: Url,
    token: Secret,
}

impl Wss {
    /// `client` must speak HTTP/1.1 only, as [`crate::http::upgrade_client`]
    /// does: an upgrade does not exist in HTTP/2.
    #[must_use]
    pub fn new(client: Client, url: Url, token: Secret) -> Self {
        Self { client, url, token }
    }
}

impl Connect for Wss {
    type Link = Socket;

    async fn connect(&self) -> Result<Socket, FeedError> {
        connect(&self.client, &self.url, &self.token).await
    }
}

/// An upgraded feed connection.
pub struct Socket {
    ws: WebSocketStream<Upgraded>,
}

/// The upgrade request of RFC 6455 section 4.1 with the bearer token of
/// `CreateWebSocketClient` (`ResultsServer.cs:287-296`).
///
/// # Errors
///
/// Fails on a transport error and on an answer a client must refuse
/// (RFC 6455 section 4.1): a status other than `101`, no `Upgrade:
/// websocket`, no `Connection: Upgrade`, or a `Sec-WebSocket-Accept` that
/// does not match the key.
pub async fn connect(client: &Client, url: &Url, token: &Secret) -> Result<Socket, FeedError> {
    let key = STANDARD.encode(random::<16>()?);
    let response = client
        .get(url.clone())
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header(SEC_WEBSOCKET_VERSION, "13")
        .header(SEC_WEBSOCKET_KEY, &key)
        .header(AUTHORIZATION, bearer(token)?)
        .send()
        .await
        .map_err(|error| FeedError::Request(error.without_url()))?;
    check_answer(&response, &key)?;
    // An upgrade error carries no URL.
    let upgraded = response.upgrade().await.map_err(FeedError::Upgrade)?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(PEER_PAYLOAD))
        .max_message_size(Some(PEER_PAYLOAD));
    let ws = WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await;
    Ok(Socket { ws })
}

fn check_answer(response: &Response, key: &str) -> Result<(), FeedError> {
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(FeedError::Status(response.status()));
    }
    let headers = response.headers();
    if !upgrades(headers) {
        return Err(FeedError::NotUpgraded);
    }
    let accept = headers
        .get(SEC_WEBSOCKET_ACCEPT)
        .and_then(|value| value.to_str().ok());
    if accept != Some(accept_of(key).as_str()) {
        return Err(FeedError::Accept);
    }
    Ok(())
}

/// `Upgrade: websocket` and an `upgrade` token in `Connection`, both
/// without regard to case.
fn upgrades(headers: &HeaderMap) -> bool {
    let websocket = headers
        .get(UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let connection = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    websocket && connection
}

/// `base64(SHA-1(key + GUID))`, RFC 6455 section 4.2.2.
fn accept_of(key: &str) -> String {
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{ACCEPT_GUID}").as_bytes(),
    );
    STANDARD.encode(digest.as_ref())
}

/// `Bearer {token}`, marked sensitive so reqwest never prints it.
fn bearer(token: &Secret) -> Result<HeaderValue, FeedError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| FeedError::Token)?;
    value.set_sensitive(true);
    Ok(value)
}

fn random<const N: usize>() -> Result<[u8; N], FeedError> {
    let mut bytes = [0; N];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| FeedError::Random)?;
    Ok(bytes)
}

impl Socket {
    /// The runner never reads its feed socket. Reading what has already
    /// arrived shows a close from the server before a message is written into
    /// a dead connection, and answers a ping. The loop stops at the first
    /// message that has not arrived, and each message is at most
    /// [`PEER_PAYLOAD`] bytes.
    fn check_open(&mut self) -> Result<(), FeedError> {
        while let Some(next) = self.ws.next().now_or_never() {
            match next {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(FeedError::Closed),
                Some(Ok(_)) => {}
            }
        }
        Ok(())
    }
}

impl Link for Socket {
    /// `message` in frames of [`FRAGMENT_BYTES`]: a text frame, then
    /// continuation frames, the last one final (`ResultsServer.cs:244-258`).
    async fn send(&mut self, message: &[u8]) -> Result<(), FeedError> {
        self.check_open()?;
        let last = message.len().div_ceil(FRAGMENT_BYTES).saturating_sub(1);
        for (index, chunk) in message.chunks(FRAGMENT_BYTES).enumerate() {
            let opcode = if index == 0 {
                Data::Text
            } else {
                Data::Continue
            };
            let frame = Frame::message(chunk.to_vec(), OpCode::Data(opcode), index == last);
            self.ws
                .feed(Message::Frame(frame))
                .await
                .map_err(FeedError::Socket)?;
        }
        self.ws.flush().await.map_err(FeedError::Socket)
    }

    /// `CloseOutputAsync(NormalClosure, "Closing websocket")`
    /// (`ResultsServer.cs:298-309`).
    async fn close(mut self) -> Result<(), FeedError> {
        let frame = CloseFrame {
            code: CloseCode::Normal,
            reason: "Closing websocket".into(),
        };
        self.ws.close(Some(frame)).await.map_err(FeedError::Socket)
    }
}

/// What one call of [`Feed::append`] did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub delivered: bool,
    /// The failures it went past, for the job's trace.
    pub errors: Vec<FeedError>,
}

/// The feed of one job. One caller at a time: the socket is taken out for a
/// call and put back after it.
pub struct Feed<C: Connect> {
    connector: C,
    link: RefCell<Option<C::Link>>,
    started: Cell<bool>,
    lost_at: Cell<Option<Instant>>,
}

impl<C: Connect> Feed<C> {
    #[must_use]
    pub fn new(connector: C) -> Self {
        Self {
            connector,
            link: RefCell::new(None),
            started: Cell::new(false),
            lost_at: Cell::new(None),
        }
    }

    /// `InitializeWebsocketClient` with `retryConnection`: up to
    /// [`CONNECT_ATTEMPTS`] attempts of at most [`CONNECT_TIMEOUT`] each
    /// (`ResultsServer.cs:173-220`). Later calls do nothing.
    pub async fn start(&self) -> Vec<FeedError> {
        let mut errors = Vec::new();
        if self.started.replace(true) {
            return errors;
        }
        // A start dropped before its first answer leaves no socket.
        let mut loss = Loss {
            at: &self.lost_at,
            armed: true,
        };
        for _ in 0..CONNECT_ATTEMPTS {
            if self.connect_once(&mut errors).await {
                break;
            }
        }
        loss.armed = false;
        errors
    }

    /// `AppendLiveConsoleFeedAsync` (`ResultsServer.cs:223-285`) for one
    /// message, as the module documentation describes. A feed not started
    /// yet is started first.
    pub async fn append(&self, message: &[u8]) -> Outcome {
        let mut errors = self.start().await;
        let delivered = self.deliver(message, &mut errors).await;
        if !delivered {
            self.reconnect_if_due(&mut errors).await;
        }
        Outcome { delivered, errors }
    }

    /// Sends a close frame on the open socket, if there is one, as far as it
    /// goes without waiting: the runner does not await `CloseOutputAsync`
    /// either (`ResultsServer.cs:298-309`), so a stalled server cannot hold
    /// the end of the job.
    ///
    /// The close ends the feed: the queue closes it last
    /// (`JobServerQueue.cs:201-232`), so a later call neither starts it nor
    /// connects again, even after a loss ten minutes old.
    pub fn close(&self) -> Option<FeedError> {
        self.started.set(true);
        self.lost_at.set(None);
        let link = self.link.take()?;
        match link.close().now_or_never() {
            Some(result) => result.err(),
            None => Some(FeedError::CloseHeld),
        }
    }

    async fn deliver(&self, message: &[u8], errors: &mut Vec<FeedError>) -> bool {
        let Some(mut link) = self.link.take() else {
            return false;
        };
        // Until the message is delivered the socket is out: dropping this
        // call, or ending it without a socket, marks the socket lost.
        let mut loss = Loss {
            at: &self.lost_at,
            armed: true,
        };
        for attempt in 1..=SEND_TRIES {
            match link.send(message).await {
                Ok(()) => {
                    self.link.replace(Some(link));
                    loss.armed = false;
                    return true;
                }
                Err(error) => errors.push(error),
            }
            if attempt == SEND_TRIES {
                break;
            }
            match self.reconnect(errors).await {
                Some(next) => link = next,
                None => break,
            }
        }
        false
    }

    /// The wait and the new connection after a failed send.
    async fn reconnect(&self, errors: &mut Vec<FeedError>) -> Option<C::Link> {
        let wait = backoff().map_err(|error| errors.push(error)).ok()?;
        tokio::time::sleep(wait).await;
        self.bounded_connect()
            .await
            .map_err(|error| errors.push(error))
            .ok()
    }

    /// After an undelivered message there is no socket.
    async fn reconnect_if_due(&self, errors: &mut Vec<FeedError>) {
        let due = self
            .lost_at
            .get()
            .is_some_and(|at| at.elapsed() > RECONNECT_AFTER);
        if due {
            self.connect_once(errors).await;
        }
    }

    /// One attempt; a failure marks the time of the loss.
    async fn connect_once(&self, errors: &mut Vec<FeedError>) -> bool {
        match self.bounded_connect().await {
            Ok(link) => {
                self.link.replace(Some(link));
                true
            }
            Err(error) => {
                errors.push(error);
                self.lost_at.set(Some(Instant::now()));
                false
            }
        }
    }

    async fn bounded_connect(&self) -> Result<C::Link, FeedError> {
        tokio::time::timeout(CONNECT_TIMEOUT, self.connector.connect())
            .await
            .map_err(|_| FeedError::ConnectTimeout(CONNECT_TIMEOUT))?
    }
}

/// Marks the time a socket was lost when it is dropped armed.
struct Loss<'a> {
    at: &'a Cell<Option<Instant>>,
    armed: bool,
}

impl Drop for Loss<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.at.set(Some(Instant::now()));
        }
    }
}

/// A random wait in [`BACKOFF_MIN`, `BACKOFF_MAX`).
fn backoff() -> Result<Duration, FeedError> {
    Ok(wait_for(u64::from_le_bytes(random::<8>()?)))
}

/// The wait a random `draw` picks: whole milliseconds from [`BACKOFF_MIN`]
/// up to [`BACKOFF_MAX`] left out, as `Random.Next(100, 500)` gives.
fn wait_for(draw: u64) -> Duration {
    let min = BACKOFF_MIN.as_secs() * 1000 + u64::from(BACKOFF_MIN.subsec_millis());
    let max = BACKOFF_MAX.as_secs() * 1000 + u64::from(BACKOFF_MAX.subsec_millis());
    Duration::from_millis(min + draw % (max - min))
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
