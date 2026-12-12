//! A websocket endpoint over TLS that keeps each upgrade request head and
//! every frame a client sends, parsed by hand so the frames a websocket
//! library writes are checked by code that is not that library.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::{HOST, acceptor, certified, read_head};

/// The GUID RFC 6455 section 1.3 appends to the key.
const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// How long [`WsServer::wait`] waits for frames before the test fails.
const WAIT_LIMIT: Duration = Duration::from_secs(5);

/// What the endpoint answers to an upgrade request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsAnswer {
    /// `101` with the `Sec-WebSocket-Accept` of the request's key.
    Upgrade,
    /// `101` with the accept value of another key.
    WrongAccept,
    /// `101` with the right accept value and no `Upgrade` header.
    NoUpgradeHeader,
    /// `101` with the right accept value and no `Connection` header.
    NoConnectionHeader,
    /// `200` without an upgrade.
    NoUpgrade,
}

/// One frame a client sent, with its payload unmasked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsFrame {
    pub fin: bool,
    pub opcode: u8,
    pub masked: bool,
    pub payload: Vec<u8>,
}

#[derive(Default)]
struct Seen {
    heads: Vec<String>,
    connections: Vec<Vec<WsFrame>>,
}

/// A websocket endpoint on `localhost` that offers `h2` and `http/1.1`
/// through ALPN, as a public server does, so a client that may speak
/// HTTP/2 gets HTTP/2 and cannot upgrade.
pub struct WsServer {
    port: u16,
    root: reqwest::Certificate,
    seen: Arc<Mutex<Seen>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Clone)]
struct Behaviour {
    answer: WsAnswer,
    close_after: Option<usize>,
    first: Arc<[u8]>,
}

impl WsServer {
    /// Starts the endpoint. With `close_after`, each connection sends a
    /// close frame and ends after that many complete messages.
    pub async fn start(answer: WsAnswer, close_after: Option<usize>) -> Self {
        Self::start_sending(answer, close_after, &[]).await
    }

    /// [`WsServer::start`], and each connection writes the raw bytes
    /// `first` right after the answer.
    pub async fn start_sending(answer: WsAnswer, close_after: Option<usize>, first: &[u8]) -> Self {
        let (cert, key, root) = certified();
        let alpn = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = acceptor(cert, key, alpn);
        let listener = TcpListener::bind((HOST, 0))
            .await
            .expect("bind the websocket endpoint");
        let port = listener.local_addr().expect("websocket address").port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let behaviour = Behaviour {
            answer,
            close_after,
            first: Arc::from(first),
        };
        let task = tokio::spawn(serve(listener, acceptor, Arc::clone(&seen), behaviour));
        Self {
            port,
            root,
            seen,
            task,
        }
    }

    /// `wss://localhost:<port>` followed by `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("wss://{HOST}:{}{path}", self.port)
    }

    /// The port of the endpoint.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `builder` changed to trust only this endpoint's certificate.
    pub fn trusting(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        builder.tls_certs_only([self.root.clone()])
    }

    /// The request heads received so far.
    #[must_use]
    pub fn heads(&self) -> Vec<String> {
        self.seen.lock().expect("websocket state").heads.clone()
    }

    /// The frames of each upgraded connection, in the order they came.
    #[must_use]
    pub fn connections(&self) -> Vec<Vec<WsFrame>> {
        self.seen
            .lock()
            .expect("websocket state")
            .connections
            .clone()
    }

    /// Waits until connection `index` holds `count` frames and returns them;
    /// the test fails after five seconds.
    pub async fn wait(&self, index: usize, count: usize) -> Vec<WsFrame> {
        let started = tokio::time::Instant::now();
        loop {
            let frames = self.connections().get(index).cloned().unwrap_or_default();
            if frames.len() >= count {
                return frames;
            }
            assert!(
                started.elapsed() < WAIT_LIMIT,
                "connection {index} holds {} frames, not {count}",
                frames.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for WsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    seen: Arc<Mutex<Seen>>,
    behaviour: Behaviour,
) {
    loop {
        match listener.accept().await {
            Ok((socket, _)) => {
                tokio::spawn(serve_one(
                    acceptor.clone(),
                    socket,
                    Arc::clone(&seen),
                    behaviour.clone(),
                ));
            }
            Err(error) => eprintln!("testkit: websocket accept failed: {error}"),
        }
    }
}

async fn serve_one(
    acceptor: TlsAcceptor,
    socket: TcpStream,
    seen: Arc<Mutex<Seen>>,
    behaviour: Behaviour,
) {
    let mut tls = match acceptor.accept(socket).await {
        Ok(tls) => tls,
        Err(error) => return eprintln!("testkit: websocket TLS handshake ended: {error}"),
    };
    let head = match read_head(&mut tls).await {
        Ok(head) => head,
        Err(error) => return eprintln!("testkit: websocket head read failed: {error}"),
    };
    seen.lock()
        .expect("websocket state")
        .heads
        .push(head.clone());
    let mut answer = answer_to(&head, behaviour.answer).into_bytes();
    answer.extend_from_slice(&behaviour.first);
    if let Err(error) = tls.write_all(&answer).await {
        return eprintln!("testkit: websocket answer failed: {error}");
    }
    if behaviour.answer == WsAnswer::NoUpgrade {
        if let Err(error) = tls.shutdown().await {
            eprintln!("testkit: websocket shutdown ended: {error}");
        }
        return;
    }
    let index = {
        let mut seen = seen.lock().expect("websocket state");
        seen.connections.push(Vec::new());
        seen.connections.len() - 1
    };
    if let Err(error) = read_frames(&mut tls, &seen, index, behaviour.close_after).await {
        eprintln!("testkit: websocket connection ended: {error}");
    }
}

/// Reads frames until a close frame or the end of the stream. After
/// `close_after` complete messages it sends a close frame first.
async fn read_frames(
    tls: &mut TlsStream<TcpStream>,
    seen: &Mutex<Seen>,
    index: usize,
    mut close_after: Option<usize>,
) -> std::io::Result<()> {
    let mut messages = 0;
    loop {
        let frame = read_frame(tls).await?;
        let (opcode, fin) = (frame.opcode, frame.fin);
        seen.lock().expect("websocket state").connections[index].push(frame);
        if opcode == 8 {
            return Ok(());
        }
        if fin && opcode < 8 {
            messages += 1;
        }
        if close_after == Some(messages) {
            // A close frame with status 1000 (RFC 6455 section 7.4.1); the
            // loop then waits for the client's close frame (section 5.5.1).
            tls.write_all(&[0x88, 2, 0x03, 0xe8]).await?;
            tls.flush().await?;
            close_after = None;
        }
    }
}

async fn read_frame<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<WsFrame> {
    let first = stream.read_u8().await?;
    let second = stream.read_u8().await?;
    let length = match second & 0x7f {
        126 => u64::from(stream.read_u16().await?),
        127 => stream.read_u64().await?,
        short => u64::from(short),
    };
    let masked = second & 0x80 != 0;
    let mut mask = [0; 4];
    if masked {
        stream.read_exact(&mut mask).await?;
    }
    let mut payload = vec![0; usize::try_from(length).expect("frame length")];
    stream.read_exact(&mut payload).await?;
    for (at, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[at % 4];
    }
    Ok(WsFrame {
        fin: first & 0x80 != 0,
        opcode: first & 0x0f,
        masked,
        payload,
    })
}

fn answer_to(head: &str, answer: WsAnswer) -> String {
    let key = header(head, "sec-websocket-key").unwrap_or_default();
    let accept = accept_of(&key);
    match answer {
        WsAnswer::Upgrade => switching(&accept, true, true),
        WsAnswer::WrongAccept => switching(&accept_of("another key"), true, true),
        WsAnswer::NoUpgradeHeader => switching(&accept, false, true),
        WsAnswer::NoConnectionHeader => switching(&accept, true, false),
        WsAnswer::NoUpgrade => {
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".to_owned()
        }
    }
}

fn switching(accept: &str, upgrade: bool, connection: bool) -> String {
    let mut head = "HTTP/1.1 101 Switching Protocols\r\n".to_owned();
    if upgrade {
        head.push_str("Upgrade: websocket\r\n");
    }
    if connection {
        head.push_str("Connection: Upgrade\r\n");
    }
    head + "Sec-WebSocket-Accept: " + accept + "\r\n\r\n"
}

/// The value of header `name` in `head`, matched without regard to case.
#[must_use]
pub fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// `base64(SHA-1(key + GUID))`, RFC 6455 section 4.2.2.
fn accept_of(key: &str) -> String {
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{ACCEPT_GUID}").as_bytes(),
    );
    STANDARD.encode(digest.as_ref())
}

#[cfg(test)]
mod tests {
    use super::{WsAnswer, accept_of, answer_to};

    // The sample key and accept value of RFC 6455 section 1.3.
    #[test]
    fn the_accept_value_is_the_one_rfc_6455_gives_for_its_sample_key() {
        assert_eq!(
            accept_of("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn no_upgrade_answer_closes_the_http11_connection() {
        let reply = answer_to("", WsAnswer::NoUpgrade);
        assert!(reply.contains("Connection: close\r\n"), "{reply}");
        assert!(reply.contains("Content-Length: 0\r\n\r\n"), "{reply}");
    }
}
