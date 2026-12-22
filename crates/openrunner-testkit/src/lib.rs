//! Test support: a wiremock server reached over TLS.
//!
//! wiremock serves plain HTTP. [`TlsMock`] puts a local TLS endpoint with a
//! self-signed certificate for `localhost` in front of it and forwards each
//! connection, so code that refuses non-https URLs can be tested unchanged.
//! Only a client built with [`TlsMock::trusting_client`] (or that adds
//! [`TlsMock::root`] itself) trusts the certificate.
//!
//! This crate is a dev-dependency only and never part of a release binary.

#![expect(
    clippy::missing_panics_doc,
    clippy::expect_used,
    reason = "test support: a setup failure ends the test that called it"
)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use wiremock::MockServer;

mod ws;

pub use ws::{WsAnswer, WsFrame, WsServer, header as ws_header};

/// The host name the certificate is issued for.
pub const HOST: &str = "localhost";

/// A second name on the certificate. It is not a loopback name, so a proxy
/// is not bypassed for it, and it never resolves (RFC 2606): only a proxy
/// that tunnels to this endpoint reaches it.
pub const PROXIED_HOST: &str = "broker.example";

/// A wiremock server behind a TLS endpoint on `localhost`.
pub struct TlsMock {
    server: MockServer,
    port: u16,
    root: reqwest::Certificate,
}

impl TlsMock {
    /// Starts wiremock and the TLS endpoint in front of it.
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let (cert, key, root) = certified();
        let acceptor = acceptor(cert, key, Vec::new());
        let listener = TcpListener::bind((HOST, 0))
            .await
            .expect("bind the TLS endpoint");
        let port = listener.local_addr().expect("TLS endpoint address").port();
        tokio::spawn(forward(listener, acceptor, *server.address()));
        Self { server, port, root }
    }

    /// The wiremock server, to mount mocks and read received requests.
    #[must_use]
    pub fn server(&self) -> &MockServer {
        &self.server
    }

    /// The `X-Is-Retry` value of each received request in order, `-` for a
    /// request without one: `-11` for a request that was repeated twice.
    pub async fn retry_marks(&self) -> String {
        let requests = self.server.received_requests().await;
        requests
            .expect("wiremock records the requests")
            .iter()
            .map(|request| match request.headers.get("x-is-retry") {
                Some(value) => value.to_str().expect("a readable X-Is-Retry"),
                None => "-",
            })
            .collect()
    }

    /// `https://localhost:<port>` followed by `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("https://{HOST}:{}{path}", self.port)
    }

    /// The port of the TLS endpoint.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The certificate a client must trust to reach this endpoint.
    #[must_use]
    pub fn root(&self) -> reqwest::Certificate {
        self.root.clone()
    }

    /// `builder` changed to trust only this endpoint's certificate.
    pub fn trusting(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        builder.tls_certs_only([self.root()])
    }

    /// A default client that trusts only this endpoint's certificate.
    #[must_use]
    pub fn trusting_client(&self) -> reqwest::Client {
        self.trusting(reqwest::Client::builder())
            .build()
            .expect("build the test client")
    }
}

/// A TLS endpoint for `cert` that offers `alpn` to clients, in that order.
fn acceptor(cert: CertificateDer<'static>, key: Vec<u8>, alpn: Vec<Vec<u8>>) -> TlsAcceptor {
    TlsAcceptor::from(Arc::new(server_config(cert, key, alpn)))
}

/// rustls server settings for `cert` that offer `alpn`, with rustls's
/// defaults otherwise: TLS 1.2 and 1.3, and session tickets a client can
/// resume with.
fn server_config(
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    alpn: Vec<Vec<u8>>,
) -> rustls::ServerConfig {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("TLS server certificate");
    config.alpn_protocols = alpn;
    config
}

/// rustls server settings for a new certificate for [`HOST`] that offer
/// `alpn`, with the certificate a client must trust, for handshakes run in
/// memory without a socket.
#[must_use]
pub fn tls_server(alpn: Vec<Vec<u8>>) -> (Arc<rustls::ServerConfig>, CertificateDer<'static>) {
    let (cert, key, _) = certified();
    let config = server_config(cert.clone(), key, alpn);
    (Arc::new(config), cert)
}

/// A certificate for [`HOST`] and [`PROXIED_HOST`], with the root a client
/// must trust for it.
fn certified() -> (CertificateDer<'static>, Vec<u8>, reqwest::Certificate) {
    let names = vec![HOST.to_owned(), PROXIED_HOST.to_owned()];
    let certified =
        rcgen::generate_simple_self_signed(names).expect("generate the test certificate");
    let root = reqwest::Certificate::from_pem(certified.cert.pem().as_bytes())
        .expect("read the test certificate");
    (
        certified.cert.der().clone(),
        certified.signing_key.serialize_der(),
        root,
    )
}

async fn forward(listener: TcpListener, acceptor: TlsAcceptor, upstream: SocketAddr) {
    loop {
        match listener.accept().await {
            Ok((socket, _)) => {
                tokio::spawn(forward_one(acceptor.clone(), socket, upstream));
            }
            Err(error) => eprintln!("testkit: TLS endpoint accept failed: {error}"),
        }
    }
}

async fn forward_one(acceptor: TlsAcceptor, socket: TcpStream, upstream: SocketAddr) {
    let mut tls = match acceptor.accept(socket).await {
        Ok(tls) => tls,
        // A client that refuses the certificate ends the handshake; tests
        // that expect the refusal see it on the client side.
        Err(error) => return eprintln!("testkit: TLS handshake ended: {error}"),
    };
    let mut plain = match TcpStream::connect(upstream).await {
        Ok(plain) => plain,
        Err(error) => return eprintln!("testkit: wiremock connect failed: {error}"),
    };
    if let Err(error) = tokio::io::copy_bidirectional(&mut tls, &mut plain).await {
        eprintln!("testkit: forwarding ended: {error}");
    }
}

/// An HTTP proxy that takes `CONNECT` requests, keeps each request head and
/// tunnels every one to the same local port, whatever host it names.
pub struct ConnectProxy {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
}

impl ConnectProxy {
    /// Starts the proxy; every tunnel goes to `localhost:target`.
    pub async fn start(target: u16) -> Self {
        let listener = TcpListener::bind((HOST, 0)).await.expect("bind the proxy");
        let port = listener.local_addr().expect("proxy address").port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(tunnel(listener, Arc::clone(&heads), target));
        Self { port, heads }
    }

    /// `http://localhost:<port>`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{HOST}:{}", self.port)
    }

    /// The request heads received so far, each up to its blank line.
    #[must_use]
    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("proxy heads").clone()
    }
}

async fn tunnel(listener: TcpListener, heads: Arc<Mutex<Vec<String>>>, target: u16) {
    loop {
        match listener.accept().await {
            Ok((socket, _)) => {
                tokio::spawn(tunnel_one(socket, Arc::clone(&heads), target));
            }
            Err(error) => eprintln!("testkit: proxy accept failed: {error}"),
        }
    }
}

async fn tunnel_one(mut socket: TcpStream, heads: Arc<Mutex<Vec<String>>>, target: u16) {
    let head = match read_head(&mut socket).await {
        Ok(head) => head,
        Err(error) => return eprintln!("testkit: proxy read failed: {error}"),
    };
    heads.lock().expect("proxy heads").push(head);
    let mut upstream = match TcpStream::connect((HOST, target)).await {
        Ok(upstream) => upstream,
        Err(error) => return eprintln!("testkit: proxy connect failed: {error}"),
    };
    let established = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    if let Err(error) = socket.write_all(established).await {
        return eprintln!("testkit: proxy answer failed: {error}");
    }
    if let Err(error) = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await {
        eprintln!("testkit: proxy tunnel ended: {error}");
    }
}

/// A TCP endpoint on `localhost` that takes every connection, keeps it open
/// and never answers, not even the TLS handshake, so a client gives up only
/// at its own timeout.
///
/// Under a paused tokio clock the timeout can fire before the connection is
/// taken, so the endpoint does not count connections; a test compares the
/// whole time of a call with the attempts its source makes.
pub struct SilentServer {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl SilentServer {
    /// Starts taking connections.
    pub async fn start() -> Self {
        let listener = TcpListener::bind((HOST, 0))
            .await
            .expect("bind the silent endpoint");
        let port = listener
            .local_addr()
            .expect("silent endpoint address")
            .port();
        let task = tokio::spawn(hold(listener));
        Self { port, task }
    }

    /// `https://localhost:<port>` followed by `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("https://{HOST}:{}{path}", self.port)
    }
}

impl Drop for SilentServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn hold(listener: TcpListener) {
    let mut open = Vec::new();
    loop {
        match listener.accept().await {
            Ok((socket, _)) => open.push(socket),
            Err(error) => eprintln!("testkit: silent endpoint accept failed: {error}"),
        }
    }
}

/// Runs `call`, which must fail, and returns the time it took on the tokio
/// clock.
pub async fn time_to_fail<T, E>(call: impl Future<Output = Result<T, E>>) -> Duration {
    let started = tokio::time::Instant::now();
    let failed = call.await.is_err();
    let elapsed = started.elapsed();
    assert!(failed, "a call to the silent endpoint succeeded");
    elapsed
}

/// The bytes up to and including the first blank line, read one at a time
/// so nothing of the tunnelled stream is taken.
async fn read_head<S: AsyncRead + Unpin>(socket: &mut S) -> std::io::Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await?);
    }
    Ok(String::from_utf8_lossy(&head).into_owned())
}
