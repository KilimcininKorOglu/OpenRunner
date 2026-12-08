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
async fn an_error_status_is_refused_with_the_status() {
    let tls = mock(404, b"{}".to_vec()).await;
    assert!(matches!(
        fetch(&tls).await,
        Err(HttpError::Status {
            status: StatusCode::NOT_FOUND,
            ..
        })
    ));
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
