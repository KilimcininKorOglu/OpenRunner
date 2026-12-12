use openrunner_testkit::{HOST, TlsMock, tls_server};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, Connection, HandshakeKind, RootCertStore, ServerConfig,
    ServerConnection,
};
use wiremock::matchers::{header_regex, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

async fn mock(status: u16, body: Vec<u8>) -> TlsMock {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/item"))
        .respond_with(ResponseTemplate::new(status).set_body_bytes(body))
        .mount(tls.server())
        .await;
    tls
}

async fn fetch(tls: &TlsMock) -> Result<Vec<u8>, HttpError> {
    let client = tls.trusting(client_builder()).build().unwrap();
    let response = client.get(tls.url("/item")).send().await.unwrap();
    success_body(response).await
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_of_exactly_the_limit_is_read() {
    let tls = mock(200, vec![b'a'; MAX_BODY_BYTES]).await;
    assert_eq!(fetch(&tls).await.unwrap().len(), MAX_BODY_BYTES);
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_one_byte_over_the_limit_is_refused() {
    let tls = mock(200, vec![b'a'; MAX_BODY_BYTES + 1]).await;
    assert!(matches!(fetch(&tls).await, Err(HttpError::TooLarge { .. })));
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_status_is_refused_with_the_status_and_the_body() {
    // The error body is printed.
    let answer = r#"{"message":"Not Found"}"#;
    let tls = mock(404, answer.as_bytes().to_vec()).await;
    match fetch(&tls).await {
        Err(HttpError::Status { status, body, .. }) => {
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body, answer);
        }
        other => panic!("expected a status error, got {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_body_over_the_limit_is_refused() {
    let tls = mock(500, vec![b'a'; MAX_BODY_BYTES + 1]).await;
    assert!(matches!(fetch(&tls).await, Err(HttpError::TooLarge { .. })));
}

#[tokio::test(flavor = "current_thread")]
async fn a_plain_http_url_is_refused_before_any_request() {
    let server = wiremock::MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let client = client_builder().build().unwrap();
    let result = client.get(format!("{}/item", server.uri())).send().await;
    assert!(result.is_err(), "{result:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_certificate_is_named_in_the_error() {
    // The client does not trust the test certificate, like a proxy whose CA
    // is not in the system store.
    let tls = mock(200, b"ok".to_vec()).await;
    let client = client_builder().build().unwrap();
    let url = tls.url("/item");
    let source = client.get(&url).send().await.unwrap_err();
    let text = HttpError::Transport { url, source }.to_string();
    // rustls writes "invalid peer certificate: {err}" (error.rs).
    assert!(text.contains("invalid peer certificate"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_redirect_is_not_followed() {
    // Redirects are off.
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/item"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/elsewhere"))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(tls.server())
        .await;
    assert!(matches!(
        fetch(&tls).await,
        Err(HttpError::Status {
            status: StatusCode::FOUND,
            ..
        })
    ));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_request_times_out_after_100_seconds() {
    // The default request timeout is 100 seconds. The test clock
    // is paused, so it jumps to the timeout while the server waits.
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/item"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3600)))
        .mount(tls.server())
        .await;
    let client = tls.trusting(client_builder()).build().unwrap();
    let started = tokio::time::Instant::now();
    let error = client.get(tls.url("/item")).send().await.unwrap_err();
    assert!(error.is_timeout(), "{error:?}");
    assert_eq!(started.elapsed(), Duration::from_secs(100));
}

/// The settings of an environment with `retry` and `timeout` set.
fn settings_of(retry: &str, timeout: &str) -> Settings {
    Settings::from_env(&|name| match name {
        RETRY_VARIABLE => Some(retry.to_owned()),
        TIMEOUT_VARIABLE => Some(timeout.to_owned()),
        _ => None,
    })
}

fn expected(max_retries: u32, timeout_secs: u64) -> Settings {
    Settings {
        timeout: Duration::from_secs(timeout_secs),
        max_retries,
    }
}

#[test]
fn values_in_range_are_kept() {
    // 10 retries and 360 seconds are inside the range.
    assert_eq!(settings_of("10", "360"), expected(10, 360));
}

#[test]
fn values_over_the_range_are_cut_to_its_top() {
    // 100 and 3600 give 10 and 1200.
    assert_eq!(settings_of("100", "3600"), expected(10, 1_200));
}

#[test]
fn values_under_the_range_are_raised_to_its_bottom() {
    // The retries rise to at least 3 and the timeout to at least 100.
    assert_eq!(settings_of("1", "99"), expected(3, 100));
    assert_eq!(settings_of("-5", "-2147483648"), expected(3, 100));
}

#[test]
fn without_the_variables_the_defaults_hold() {
    assert_eq!(Settings::from_env(&|_| None), expected(3, 100));
    assert_eq!(Settings::default(), expected(3, 100));
    // Both variables set to empty values.
    assert_eq!(settings_of("", ""), expected(3, 100));
}

#[test]
fn a_value_int32_try_parse_refuses_gives_the_default() {
    for refused in ["abc", "2147483648", "7.0", "0x10", "1e3", "7 7", "\u{0661}"] {
        assert_eq!(
            settings_of(refused, refused),
            expected(3, 100),
            "{refused:?}"
        );
    }
}

#[test]
fn white_space_around_and_a_sign_are_read_like_int32_try_parse() {
    // The integer style: leading and trailing white space (U+0009 to
    // U+000D, U+0020) and a leading sign.
    assert_eq!(settings_of(" \t7\n", "+500\r"), expected(7, 500));
    assert_eq!(settings_of("\u{00a0}7", "\u{2003}500"), expected(3, 100));
}

/// The time a request from the production client with `settings` takes
/// against a server that accepts the connection and never answers.
async fn time_to_give_up(settings: &Settings) -> Duration {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/item", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    });
    let client = client(&Proxies::default(), settings).unwrap();
    let started = tokio::time::Instant::now();
    let error = client.get(&url).send().await.unwrap_err();
    assert!(error.is_timeout(), "{error:?}");
    silent.abort();
    started.elapsed()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_production_client_waits_the_timeout_of_the_settings() {
    assert_eq!(
        time_to_give_up(&settings_of("3", "360")).await,
        Duration::from_secs(360)
    );
    assert_eq!(time_to_give_up(&Settings::default()).await, REQUEST_TIMEOUT);
}

#[tokio::test(flavor = "current_thread")]
async fn requests_name_openrunner_in_the_user_agent() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(header_regex(
            "user-agent",
            "^OpenRunner/[0-9]+\\.[0-9]+\\.[0-9]+$",
        ))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(tls.server())
        .await;
    fetch(&tls).await.unwrap();
}

// The TLS settings of the production clients, run over memory against a
// rustls server with its defaults, which sends session tickets after the
// handshake (rustls `ServerConfig::send_tls13_tickets`, 2).

/// [`tls_config`] with a verifier that trusts only `cert`.
fn trusting(cert: CertificateDer<'static>, alpn: &[&[u8]]) -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let verifier =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()
            .unwrap();
    Arc::new(tls_config(provider, verifier, alpn).unwrap())
}

/// Moves the waiting records of `from` into `to`; returns how many bytes.
fn transfer(from: &mut Connection, to: &mut Connection) -> usize {
    let mut bytes = Vec::new();
    while from.wants_write() {
        from.write_tls(&mut bytes).unwrap();
    }
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        to.read_tls(&mut rest).unwrap();
        to.process_new_packets().unwrap();
    }
    bytes.len()
}

/// A connection of `client` to `server` over memory. Records move until
/// neither side has one left, so the tickets the server sends after the
/// handshake reach the client too.
fn connect(client: &Arc<ClientConfig>, server: &Arc<ServerConfig>) -> Connection {
    let name = ServerName::try_from(HOST).unwrap();
    let mut client = Connection::Client(ClientConnection::new(Arc::clone(client), name).unwrap());
    let mut server = Connection::Server(ServerConnection::new(Arc::clone(server)).unwrap());
    for _ in 0..16 {
        if transfer(&mut client, &mut server) + transfer(&mut server, &mut client) == 0 {
            assert!(!client.is_handshaking());
            return client;
        }
    }
    panic!("the connection still had records to move");
}

#[test]
fn a_second_connection_to_the_same_server_does_a_full_handshake() {
    // Resumption::disabled() keeps no ticket (rustls client_conn.rs), so
    // nothing builds up per server name; each connection starts over.
    let (server, cert) = tls_server(Vec::new());
    let client = trusting(cert, ALPN);
    let first = connect(&client, &server);
    let second = connect(&client, &server);
    assert_eq!(first.handshake_kind(), Some(HandshakeKind::Full));
    assert_eq!(second.handshake_kind(), Some(HandshakeKind::Full));
}

fn both_protocols() -> Vec<Vec<u8>> {
    vec![b"h2".to_vec(), b"http/1.1".to_vec()]
}

#[test]
fn the_client_gets_http2_from_a_server_that_offers_both() {
    // reqwest offers h2 then http/1.1 when it builds the settings itself;
    // the server picks one the client offered (RFC 7301 section 3.2).
    let (server, cert) = tls_server(both_protocols());
    let connection = connect(&trusting(cert, ALPN), &server);
    assert_eq!(connection.alpn_protocol(), Some(&b"h2"[..]));
}

#[test]
fn the_upgrade_client_gets_http1_from_a_server_that_offers_both() {
    // HTTP/2 has no upgrade, so the upgrade client offers HTTP/1.1 only.
    let (server, cert) = tls_server(both_protocols());
    let connection = connect(&trusting(cert, UPGRADE_ALPN), &server);
    assert_eq!(connection.alpn_protocol(), Some(&b"http/1.1"[..]));
}

// Hostile endpoints: a certificate the system store does not trust.

async fn untrusted_call(client: &Client) {
    let tls = mock(200, b"answer".to_vec()).await;
    let result = client.get(tls.url("/item")).send().await;
    assert!(result.is_err(), "{result:?}");
    assert!(tls.server().received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn the_production_client_refuses_a_self_signed_certificate() {
    let client = client(&Proxies::default(), &Settings::default()).unwrap();
    untrusted_call(&client).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_upgrade_client_refuses_a_self_signed_certificate() {
    let Ok(client) = upgrade_client(&Proxies::default()) else {
        panic!("upgrade client");
    };
    untrusted_call(&client).await;
}

#[tokio::test(flavor = "current_thread")]
async fn download_client_follows_https_redirects_and_enforces_limit_and_https() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/release"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", tls.url("/binary")))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/binary"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok-bin".to_vec()))
        .mount(tls.server())
        .await;
    let Ok(client) = tls.trusting(download_builder(5)).build() else {
        panic!("build download client");
    };
    let Ok(resp) = client.get(tls.url("/release")).send().await else {
        panic!("redirect request");
    };
    let Ok(body) = success_body_within(resp, 16).await else {
        panic!("body");
    };
    assert_eq!(body, b"ok-bin");

    // Plain HTTP redirect target is refused.
    let http_server = wiremock::MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/downgrade"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/bin", http_server.uri())),
        )
        .mount(tls.server())
        .await;
    assert!(client.get(tls.url("/downgrade")).send().await.is_err());
    assert!(download_client(&Proxies::default(), &Settings::default(), 5).is_ok());
}
