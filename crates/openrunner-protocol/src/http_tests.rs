use openrunner_testkit::TlsMock;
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
    // The official runner prints the error body (ConfigurationManager.cs:806-808).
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
    // VssHttpRequestSettings sets AllowAutoRedirect to false.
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
    // VssHttpRequestSettings.s_defaultTimeout is 100 seconds. The test clock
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
    // VssUtilL0.VerifyOverwriteVssConnectionSetting: 10 and 360.
    assert_eq!(settings_of("10", "360"), expected(10, 360));
}

#[test]
fn values_over_the_range_are_cut_to_its_top() {
    // VssUtilL0: 100 and 3600 give 10 and 1200.
    assert_eq!(settings_of("100", "3600"), expected(10, 1_200));
}

#[test]
fn values_under_the_range_are_raised_to_its_bottom() {
    // VssUtil.GetHttpRequestSettings: Math.Max(x, 3) and Math.Max(x, 100).
    assert_eq!(settings_of("1", "99"), expected(3, 100));
    assert_eq!(settings_of("-5", "-2147483648"), expected(3, 100));
}

#[test]
fn without_the_variables_the_defaults_hold() {
    assert_eq!(Settings::from_env(&|_| None), expected(3, 100));
    assert_eq!(Settings::default(), expected(3, 100));
    // VssUtilL0 clears both variables with empty values.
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
    // NumberStyles.Integer: leading and trailing white space (U+0009 to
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
