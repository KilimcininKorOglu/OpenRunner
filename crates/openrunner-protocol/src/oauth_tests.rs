use std::cell::RefCell;

use openrunner_testkit::{SilentServer, TlsMock, time_to_fail};
use serde_json::Value;
use wiremock::matchers::{body_string, header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const RECORDED: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-apis-oauth2-token-200.json");
const REFUSED: &str =
    include_str!("../../../tests/fixtures/protocol/source/post-apis-oauth2-token-400.json");

const TOKEN_PATH: &str = "/_apis/oauth2/token/00000000-0000-4000-8000-000000000001";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn json_answer(status: u16, body: &Value) -> ResponseTemplate {
    // The Content-Type of the recorded answer.
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json; charset=utf-8")
}

/// Requests a token from the mock with a fixed assertion; the waits between
/// attempts are recorded and not slept.
async fn request(tls: &TlsMock, waits: &RefCell<Vec<Duration>>) -> Result<Secret, TokenError> {
    let client = tls.trusting_client();
    access_token(
        &client,
        &tls.url(TOKEN_PATH),
        &Secret::new("header.claims.signature".to_owned()),
        |wait| {
            waits.borrow_mut().push(wait);
            Duration::ZERO
        },
    )
    .await
}

async fn answering(tls: &TlsMock, template: ResponseTemplate, times: u64) {
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(template)
        .expect(times)
        .mount(tls.server())
        .await;
}

// The request: the recorded headers and the three form fields of the
// recorded body, encoded as FormUrlEncodedContent does.

#[tokio::test(flavor = "current_thread")]
async fn the_request_carries_the_recorded_fields_and_returns_the_token() {
    let recorded = fixture(RECORDED);
    let fields = &recorded["request"]["body"];
    let expected_body = format!(
        "grant_type={}&client_assertion_type={}&client_assertion=header.claims.signature",
        fields["grant_type"].as_str().unwrap(),
        "urn%3Aietf%3Aparams%3Aoauth%3Aclient-assertion-type%3Ajwt-bearer",
    );
    assert_eq!(
        fields["client_assertion_type"],
        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
    );
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(header("Accept", "application/json"))
        .and(header("Content-Type", "application/x-www-form-urlencoded"))
        .and(body_string(expected_body))
        .respond_with(json_answer(200, &recorded["response"]["body"]))
        .expect(1)
        .mount(tls.server())
        .await;
    let waits = RefCell::new(Vec::new());
    let token = request(&tls, &waits).await.unwrap();
    assert_eq!(
        token.expose(),
        recorded["response"]["body"]["access_token"]
            .as_str()
            .unwrap()
    );
}

#[test]
fn the_form_escapes_like_uri_escape_data_string() {
    // RFC 3986 unreserved characters stay; a space becomes '+'; every other
    // byte becomes %XX in upper case.
    assert_eq!(
        form(&[("a b", "é~-._"), ("c", "x:/=&")]),
        "a+b=%C3%A9~-._&c=x%3A%2F%3D%26"
    );
}

// Answers the token client reads (IsValidTokenResponse, OnGetTokenAsync).

#[tokio::test(flavor = "current_thread")]
async fn an_oauth_error_names_the_error_and_marks_a_deleted_registration() {
    let tls = TlsMock::start().await;
    answering(
        &tls,
        json_answer(400, &fixture(REFUSED)["response"]["body"]),
        1,
    )
    .await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    match &error {
        TokenError::Refused { error, description } => {
            assert_eq!(error, "invalid_client");
            assert_eq!(description, "example description");
        }
        other => panic!("{other:?}"),
    }
    assert!(error.is_invalid_client());
    assert!(!error.is_clock_skew());
    assert!(waits.borrow().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_clock_error_is_recognised_by_its_description() {
    let tls = TlsMock::start().await;
    let body = serde_json::json!({
        "error": "invalid_client_assertion",
        "error_description": "The bearer token expired. Current server time is 2026-01-01T00:00:00Z."
    });
    answering(&tls, json_answer(400, &body), 1).await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(error.is_clock_skew(), "{error:?}");
    assert!(!error.is_invalid_client());
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_token_or_error_is_refused() {
    let tls = TlsMock::start().await;
    answering(
        &tls,
        json_answer(200, &serde_json::json!({"token_type": "JWT"})),
        1,
    )
    .await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(matches!(error, TokenError::NoToken { .. }), "{error:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn an_empty_token_is_refused() {
    let tls = TlsMock::start().await;
    answering(
        &tls,
        json_answer(200, &serde_json::json!({"access_token": ""})),
        1,
    )
    .await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(matches!(error, TokenError::NoToken { .. }), "{error:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_that_is_not_json_is_refused() {
    let tls = TlsMock::start().await;
    answering(
        &tls,
        ResponseTemplate::new(200).set_body_string("<html>"),
        1,
    )
    .await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(matches!(error, TokenError::Json { .. }), "{error:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_400_without_json_is_a_status_error() {
    let tls = TlsMock::start().await;
    let template =
        ResponseTemplate::new(400).set_body_raw(r#"{"error": "invalid_client"}"#, "text/plain");
    answering(&tls, template, 1).await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(
        matches!(&error, TokenError::Http(HttpError::Status { status, .. }) if *status == StatusCode::BAD_REQUEST),
        "{error:?}"
    );
    assert!(!error.is_invalid_client());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unauthorized_answer_is_a_status_error_and_not_retried() {
    let tls = TlsMock::start().await;
    answering(&tls, ResponseTemplate::new(401), 1).await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(
        matches!(&error, TokenError::Http(HttpError::Status { status, .. }) if *status == StatusCode::UNAUTHORIZED),
        "{error:?}"
    );
    assert!(waits.borrow().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_over_the_limit_is_refused() {
    let tls = TlsMock::start().await;
    let template = ResponseTemplate::new(200)
        .set_body_raw("x".repeat(http::MAX_BODY_BYTES + 1), "application/json");
    answering(&tls, template, 1).await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(
        matches!(error, TokenError::Http(HttpError::TooLarge { .. })),
        "{error:?}"
    );
}

// Retries: the token client's VssHttpRetryOptions (MaxRetries 5) plus 500.

#[tokio::test(flavor = "current_thread")]
async fn a_server_error_is_tried_again() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .expect(1)
        .mount(tls.server())
        .await;
    answering(
        &tls,
        json_answer(200, &serde_json::json!({"access_token": "fresh"})),
        1,
    )
    .await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(request(&tls, &waits).await.unwrap().expose(), "fresh");
    assert_eq!(waits.borrow().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn six_attempts_end_with_the_last_answer() {
    let tls = TlsMock::start().await;
    answering(&tls, ResponseTemplate::new(503), 6).await;
    let waits = RefCell::new(Vec::new());
    let error = request(&tls, &waits).await.unwrap_err();
    assert!(
        matches!(&error, TokenError::Http(HttpError::Status { status, .. }) if *status == StatusCode::SERVICE_UNAVAILABLE),
        "{error:?}"
    );
    assert_eq!(waits.borrow().len(), 5);
}

// Timeout: VssOAuthTokenHttpClient builds a plain HttpClient, whose timeout
// stays at its default of 100 s (VssOAuthTokenHttpClient.cs:58), even when
// GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT gives the other connections 1200 s.
// A client timeout is not retried (`vss`), so the call makes one attempt.

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_token_request_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let settings = http::Settings {
        // 1200 s, the top of the variable's range.
        timeout: Duration::from_mins(20),
        max_retries: 3,
    };
    let client = http::client(&crate::proxy::Proxies::default(), &settings).unwrap();
    let assertion = Secret::new("header.claims.signature".to_owned());
    let url = silent.url(TOKEN_PATH);
    let call = access_token(&client, &url, &assertion, |_| Duration::ZERO);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100));
}

// Hostile token URLs: the assertion is never sent off https.

#[tokio::test(flavor = "current_thread")]
async fn a_token_url_that_is_not_https_is_refused_before_any_request() {
    let tls = TlsMock::start().await;
    answering(&tls, ResponseTemplate::new(200), 0).await;
    let client = tls.trusting_client();
    let plain = tls.url(TOKEN_PATH).replacen("https://", "http://", 1);
    for url in [plain.as_str(), "not a url", ""] {
        let error = access_token(
            &client,
            url,
            &Secret::new("header.claims.signature".to_owned()),
            |_| Duration::ZERO,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, TokenError::NotHttps(_)), "{url}: {error:?}");
    }
}

#[test]
fn errors_never_print_the_assertion() {
    let error = TokenError::Refused {
        error: "invalid_client".to_owned(),
        description: "example".to_owned(),
    };
    assert!(!format!("{error} {error:?}").contains("signature"));
}
