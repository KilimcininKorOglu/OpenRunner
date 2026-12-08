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
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use wiremock::MockServer;

/// The host name the certificate is issued for.
pub const HOST: &str = "localhost";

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
        let certified = rcgen::generate_simple_self_signed(vec![HOST.to_owned()])
            .expect("generate the test certificate");
        let root = reqwest::Certificate::from_pem(certified.cert.pem().as_bytes())
            .expect("read the test certificate");
        let acceptor = acceptor(
            certified.cert.der().clone(),
            certified.signing_key.serialize_der(),
        );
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

    /// `https://localhost:<port>` followed by `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("https://{HOST}:{}{path}", self.port)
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

fn acceptor(cert: CertificateDer<'static>, key: Vec<u8>) -> TlsAcceptor {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("TLS server certificate");
    TlsAcceptor::from(Arc::new(config))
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
