use std::cell::RefCell;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const SESSION: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-session-201.json");
const DELETE: &str =
    include_str!("../../../tests/fixtures/protocol/official/delete-session-204.json");
const JOB_REQUEST: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json");
const NO_MESSAGE: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-202.json");
const ACKNOWLEDGE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-acknowledge-200.json");
const SESSION_INVALID: &str = include_str!(
    "../../../tests/fixtures/protocol/github-act-runner/get-message-400-RunnerSessionInvalid.json"
);
const RUNNER_NOT_FOUND: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-error-RunnerNotFound.json");
const VERSION_TOO_OLD: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-error-RunnerVersionTooOld.json"
);
const DEPROVISIONED: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json"
);
const JOB_NOT_FOUND: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-acknowledge-error-AcknowledgeJobNotFound.json"
);

/// The session id of the recorded polls (a scrubbed value).
const RECORDED_SESSION: &str = "example-dbd223510821";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn recorded_query(text: &str) -> String {
    let url = Url::parse(fixture(text)["request"]["url"].as_str().unwrap()).unwrap();
    url.query().unwrap().to_owned()
}

fn json_answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

fn token() -> Secret {
    Secret::new("access-token".to_owned())
}

fn report(session_id: &str, status: Status) -> Report<'_> {
    Report {
        session_id,
        status,
        runner_version: "2.338.2",
        os: "Linux",
        architecture: "ARM64",
    }
}

fn broker(tls: &TlsMock) -> Broker {
    Broker::new(&tls.url("/"), vss::CONNECTION).unwrap()
}

fn agent() -> Agent {
    Agent {
        id: 1,
        name: "runner".to_owned(),
        version: "2.338.2".to_owned(),
        os_description: "Linux".to_owned(),
    }
}

/// Answers the first `verb` call with 503 and each later one with `then`.
async fn busy_once(tls: &TlsMock, verb: &str, then: ResponseTemplate) {
    Mock::given(method(verb))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .expect(1)
        .mount(tls.server())
        .await;
    answering(tls, verb, then, 1).await;
}

async fn sent_queries(tls: &TlsMock) -> Vec<String> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| request.url.query().unwrap_or_default().to_owned())
        .collect()
}

async fn poll_with(
    tls: &TlsMock,
    waits: &RefCell<Vec<Duration>>,
) -> Result<Option<Message>, BrokerError> {
    broker(tls)
        .poll(
            &tls.trusting_client(),
            &token(),
            &report(RECORDED_SESSION, Status::Online),
            false,
            |wait| {
                waits.borrow_mut().push(wait);
                Duration::ZERO
            },
        )
        .await
}

async fn answering(tls: &TlsMock, verb: &str, template: ResponseTemplate, times: u64) {
    Mock::given(method(verb))
        .respond_with(template)
        .expect(times)
        .mount(tls.server())
        .await;
}

// Session (recorded post-session-201).

#[tokio::test(flavor = "current_thread")]
async fn the_session_request_matches_the_recorded_one() {
    let recorded = fixture(SESSION);
    let sent = &recorded["request"]["body"];
    let agent = Agent {
        id: sent["agent"]["id"].as_u64().unwrap(),
        name: sent["agent"]["name"].as_str().unwrap().to_owned(),
        version: sent["agent"]["version"].as_str().unwrap().to_owned(),
        os_description: sent["agent"]["osDescription"].as_str().unwrap().to_owned(),
    };
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/session"))
        .and(header("Authorization", "Bearer access-token"))
        .and(header("Accept", "application/json"))
        .and(header("Content-Type", "application/json; charset=utf-8"))
        .and(body_json(sent))
        .respond_with(json_answer(201, &recorded["response"]["body"]))
        .expect(1)
        .mount(tls.server())
        .await;
    let session = broker(&tls)
        .create_session(
            &tls.trusting_client(),
            &token(),
            sent["ownerName"].as_str().unwrap(),
            &agent,
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(
        session,
        recorded["response"]["body"]["sessionId"].as_str().unwrap()
    );
}

async fn session_error(status: u16, body: &Value) -> BrokerError {
    let tls = TlsMock::start().await;
    answering(&tls, "POST", json_answer(status, body), 1).await;
    open_session(&tls).await.unwrap_err()
}

async fn open_session(tls: &TlsMock) -> Result<String, BrokerError> {
    broker(tls)
        .create_session(
            &tls.trusting_client(),
            &token(),
            "host (PID: 1)",
            &agent(),
            |_| Duration::ZERO,
        )
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn a_busy_broker_is_asked_for_the_session_again() {
    let session = "dbd22351-0821-4840-8573-9afc5693f75d";
    let tls = TlsMock::start().await;
    busy_once(
        &tls,
        "POST",
        json_answer(201, &json!({ "sessionId": session })),
    )
    .await;
    assert_eq!(open_session(&tls).await.unwrap(), session);
}

#[tokio::test(flavor = "current_thread")]
async fn session_statuses_map_to_the_source_exceptions() {
    let error = session_error(403, &json!({})).await;
    assert!(
        matches!(error, BrokerError::AccessDenied { .. }),
        "{error:?}"
    );
    let error = session_error(409, &json!({})).await;
    assert!(matches!(error, BrokerError::SessionConflict), "{error:?}");
    let error = session_error(401, &json!({})).await;
    assert!(
        matches!(error, BrokerError::Unauthorized { .. }),
        "{error:?}"
    );
    let error = session_error(500, &json!({})).await;
    assert!(
        matches!(error, BrokerError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_answer_without_a_valid_session_id_is_refused() {
    for body in [
        json!({}),
        json!({ "sessionId": "not-a-guid" }),
        json!({ "sessionId": "00000000-0000-0000-0000-000000000000" }),
        json!({ "sessionId": 7 }),
    ] {
        let error = session_error(201, &body).await;
        assert!(
            matches!(
                error,
                BrokerError::Invalid { .. } | BrokerError::Json { .. }
            ),
            "{body}: {error:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_id_is_written_in_the_lower_case_d_form() {
    let body = json!({ "sessionId": "{DBD22351-0821-4840-8573-9AFC5693F75D}" });
    let tls = TlsMock::start().await;
    answering(&tls, "POST", json_answer(201, &body), 1).await;
    let session = open_session(&tls).await.unwrap();
    assert_eq!(session, "dbd22351-0821-4840-8573-9afc5693f75d");
}

// Delete (recorded delete-session-204).

#[tokio::test(flavor = "current_thread")]
async fn the_delete_request_matches_the_recorded_one() {
    let tls = TlsMock::start().await;
    Mock::given(method("DELETE"))
        .and(path("/session"))
        .and(header("Authorization", "Bearer access-token"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(tls.server())
        .await;
    delete_recorded(&tls, |_| Duration::ZERO).await.unwrap();
    assert_eq!(sent_queries(&tls).await, [recorded_query(DELETE)]);
}

async fn delete_recorded(
    tls: &TlsMock,
    pause: impl FnMut(Duration) -> Duration,
) -> Result<(), BrokerError> {
    broker(tls)
        .delete_session(&tls.trusting_client(), &token(), RECORDED_SESSION, pause)
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn a_busy_broker_is_asked_to_delete_the_session_again() {
    let tls = TlsMock::start().await;
    busy_once(&tls, "DELETE", ResponseTemplate::new(204)).await;
    delete_recorded(&tls, |_| Duration::ZERO).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn the_delete_gives_up_after_thirty_seconds() {
    // The thirty seconds cover every attempt and the waits between them. The
    // clock stands still from the first wait on, so the test does not wait.
    let tls = TlsMock::start().await;
    let busy = ResponseTemplate::new(503).insert_header("Retry-After", "42");
    answering(&tls, "DELETE", busy, 1).await;
    let mut started = None;
    let error = delete_recorded(&tls, |wait| {
        tokio::time::pause();
        started = Some(tokio::time::Instant::now());
        wait
    })
    .await
    .unwrap_err();
    assert!(
        matches!(error, BrokerError::DeleteTimedOut { .. }),
        "{error:?}"
    );
    assert!(started.unwrap().elapsed() <= Duration::from_secs(30));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_delete_is_an_error() {
    let tls = TlsMock::start().await;
    answering(&tls, "DELETE", ResponseTemplate::new(404), 1).await;
    let error = delete_recorded(&tls, |_| Duration::ZERO).await.unwrap_err();
    assert!(
        matches!(error, BrokerError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
}

// Poll, with its retry.

#[tokio::test(flavor = "current_thread")]
async fn a_job_request_is_returned_with_the_recorded_query() {
    let recorded = fixture(JOB_REQUEST);
    let answer = &recorded["response"]["body"];
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/message"))
        .and(header("Authorization", "Bearer access-token"))
        .respond_with(json_answer(200, answer))
        .expect(1)
        .mount(tls.server())
        .await;
    let waits = RefCell::new(Vec::new());
    let message = poll_with(&tls, &waits).await.unwrap().unwrap();
    assert_eq!(message.message_id, answer["messageId"].as_i64().unwrap());
    assert_eq!(message.message_type, "RunnerJobRequest");
    assert_eq!(message.body, answer["body"].as_str().unwrap());
    assert_eq!(sent_queries(&tls).await, [recorded_query(JOB_REQUEST)]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_202_is_no_message() {
    let tls = TlsMock::start().await;
    answering(&tls, "GET", ResponseTemplate::new(202), 1).await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(poll_with(&tls, &waits).await.unwrap(), None);
    assert_eq!(sent_queries(&tls).await, [recorded_query(NO_MESSAGE)]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_success_without_json_is_no_message() {
    let tls = TlsMock::start().await;
    let template = ResponseTemplate::new(200).set_body_raw(r#"{"messageType":"x"}"#, "text/plain");
    answering(&tls, "GET", template, 1).await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(poll_with(&tls, &waits).await.unwrap(), None);
}

#[tokio::test(flavor = "current_thread")]
async fn the_busy_status_and_disable_update_reach_the_query() {
    let tls = TlsMock::start().await;
    answering(&tls, "GET", ResponseTemplate::new(202), 1).await;
    broker(&tls)
        .poll(
            &tls.trusting_client(),
            &token(),
            &report("s", Status::Busy),
            true,
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(
        sent_queries(&tls).await,
        [
            "sessionId=s&status=Busy&runnerVersion=2.338.2&os=Linux&architecture=ARM64&disableUpdate=true"
        ]
    );
}

async fn poll_error(status: u16, body: &Value, attempts: u64) -> (BrokerError, Vec<Duration>) {
    let tls = TlsMock::start().await;
    answering(&tls, "GET", json_answer(status, body), attempts).await;
    let waits = RefCell::new(Vec::new());
    let error = poll_with(&tls, &waits).await.unwrap_err();
    (error, waits.into_inner())
}

#[tokio::test(flavor = "current_thread")]
async fn the_broker_kinds_of_a_poll_end_it_at_once() {
    let cases = [
        (SESSION_INVALID, 400, ErrorKind::RunnerSessionInvalid),
        (RUNNER_NOT_FOUND, 404, ErrorKind::RunnerNotFound),
        (VERSION_TOO_OLD, 403, ErrorKind::RunnerVersionTooOld),
        (DEPROVISIONED, 400, ErrorKind::HostedRunnerDeprovisioned),
    ];
    for (text, status, expected) in cases {
        let body = &fixture(text)["response"]["body"];
        let (error, waits) = poll_error(status, body, 1).await;
        match &error {
            BrokerError::Broker { kind, .. } => assert_eq!(kind, &expected),
            other => panic!("{expected:?}: {other:?}"),
        }
        assert!(!error.is_retryable());
        assert_eq!(waits.len(), 0);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_kind_from_another_source_is_a_plain_error_and_retried_five_times() {
    // Only the broker listener's errors carry a kind that is read.
    let mut body = fixture(SESSION_INVALID)["response"]["body"].clone();
    body["source"] = json!("actions-run-service");
    let (error, waits) = poll_error(400, &body, 5).await;
    assert!(
        matches!(error, BrokerError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
    assert_eq!(waits.len(), 4);
    for wait in waits {
        assert!(
            (Duration::from_secs(5)..Duration::from_secs(15)).contains(&wait),
            "{wait:?}"
        );
    }
}

#[test]
fn the_poll_wait_never_reaches_fifteen_seconds() {
    // A random wait from 5 s to 15 s in milliseconds is drawn; the
    // upper bound is never returned.
    assert_eq!(POLL_WAIT_MS, 5_000..15_000);
}

#[tokio::test(flavor = "current_thread")]
async fn an_acknowledge_kind_on_a_poll_is_a_plain_error() {
    let body = &fixture(JOB_NOT_FOUND)["response"]["body"];
    let (error, _) = poll_error(404, body, 5).await;
    assert!(error.is_retryable(), "{error:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_401_ends_the_poll_whatever_the_body() {
    let body = &fixture(SESSION_INVALID)["response"]["body"];
    let (error, waits) = poll_error(401, body, 1).await;
    assert!(
        matches!(error, BrokerError::Unauthorized { .. }),
        "{error:?}"
    );
    assert_eq!(waits.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_poll_is_tried_again_until_it_succeeds() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(2)
        .expect(2)
        .mount(tls.server())
        .await;
    answering(&tls, "GET", ResponseTemplate::new(202), 1).await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(poll_with(&tls, &waits).await.unwrap(), None);
    assert_eq!(waits.borrow().len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn each_poll_attempt_asks_a_busy_broker_four_times() {
    // The connection sends a request four times, with waits from ten seconds
    // on; five attempts with waits below fifteen seconds go around it.
    let (error, waits) = poll_error(503, &json!({}), 20).await;
    assert!(error.is_retryable(), "{error:?}");
    assert_eq!(waits.len(), 19);
    for (index, wait) in waits.iter().enumerate() {
        let least = if index % 4 == 3 { 5 } else { 10 };
        assert!(*wait >= Duration::from_secs(least), "{index}: {wait:?}");
    }
}

async fn poll_answer(template: ResponseTemplate) -> (Option<Message>, usize) {
    let tls = TlsMock::start().await;
    answering(&tls, "GET", template, 1).await;
    let waits = RefCell::new(Vec::new());
    let message = poll_with(&tls, &waits).await.unwrap();
    (message, waits.into_inner().len())
}

#[tokio::test(flavor = "current_thread")]
async fn a_json_body_that_does_not_parse_is_no_message() {
    // The error of a body that is not JSON is dropped.
    for text in [
        "{\"messageId\":",
        "not json",
        "{\"messageType\":\"x\"} trailing",
    ] {
        let template = ResponseTemplate::new(200).set_body_raw(text, "application/json");
        assert_eq!(poll_answer(template).await, (None, 0), "{text}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_and_null_members_keep_their_defaults() {
    // A missing or null member keeps its default value.
    let answer = json!({ "messageId": null, "messageType": null });
    let (message, waits) = poll_answer(json_answer(200, &answer)).await;
    let message = message.unwrap();
    assert_eq!(message.message_id, 0);
    assert_eq!(message.message_type, "");
    assert_eq!(message.body, "");
    assert_eq!(waits, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_member_of_the_wrong_type_is_an_error_and_retried() {
    // A value of the wrong type raises a conversion error, which the
    // retry treats like any other failure.
    let (error, waits) = poll_error(200, &json!({ "messageId": "x" }), 5).await;
    assert!(matches!(error, BrokerError::Json { .. }), "{error:?}");
    assert_eq!(waits.len(), 4);
}

// Acknowledge.

#[tokio::test(flavor = "current_thread")]
async fn the_acknowledge_request_matches_the_recorded_one() {
    let recorded = fixture(ACKNOWLEDGE);
    let sent = &recorded["request"]["body"];
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/acknowledge"))
        .and(header("Authorization", "Bearer access-token"))
        .and(header("Content-Type", "application/json; charset=utf-8"))
        .and(body_json(sent))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(tls.server())
        .await;
    broker(&tls)
        .acknowledge(
            &tls.trusting_client(),
            &token(),
            sent["runnerRequestId"].as_str().unwrap(),
            &report(RECORDED_SESSION, Status::Online),
        )
        .await
        .unwrap();
    assert_eq!(sent_queries(&tls).await, [recorded_query(ACKNOWLEDGE)]);
}

async fn acknowledge_error(status: u16, body: &Value) -> BrokerError {
    let tls = TlsMock::start().await;
    answering(&tls, "POST", json_answer(status, body), 1).await;
    broker(&tls)
        .acknowledge(
            &tls.trusting_client(),
            &token(),
            "request",
            &report("s", Status::Online),
        )
        .await
        .unwrap_err()
}

#[tokio::test(flavor = "current_thread")]
async fn acknowledge_reads_its_two_kinds_only() {
    let body = &fixture(JOB_NOT_FOUND)["response"]["body"];
    let error = acknowledge_error(404, body).await;
    assert!(
        matches!(
            error,
            BrokerError::Broker {
                kind: ErrorKind::AcknowledgeJobNotFound,
                ..
            }
        ),
        "{error:?}"
    );
    let body = &fixture(RUNNER_NOT_FOUND)["response"]["body"];
    let error = acknowledge_error(404, body).await;
    assert!(
        matches!(
            error,
            BrokerError::Broker {
                kind: ErrorKind::RunnerNotFound,
                ..
            }
        ),
        "{error:?}"
    );
    let body = &fixture(SESSION_INVALID)["response"]["body"];
    let error = acknowledge_error(400, body).await;
    assert!(
        matches!(error, BrokerError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn acknowledge_gives_up_after_five_seconds() {
    // The call is cancelled after five seconds.
    let limit = Duration::from_secs(5);
    let tls = TlsMock::start().await;
    let slow = ResponseTemplate::new(200).set_delay(limit + Duration::from_secs(2));
    answering(&tls, "POST", slow, 1).await;
    let started = std::time::Instant::now();
    let error = broker(&tls)
        .acknowledge(
            &tls.trusting_client(),
            &token(),
            "request",
            &report("s", Status::Online),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, BrokerError::Http(HttpError::Transport { .. })),
        "{error:?}"
    );
    assert!(started.elapsed() < limit + Duration::from_secs(1));
}

// The broker URL.

#[test]
fn a_broker_url_that_is_not_https_is_refused() {
    for url in ["http://broker.example.com/", "not a url", ""] {
        assert!(
            matches!(
                Broker::new(url, vss::CONNECTION),
                Err(BrokerError::NotHttps(_))
            ),
            "{url}"
        );
    }
}

#[test]
fn paths_resolve_against_the_base_like_new_uri() {
    // RFC 3986 section 5.2.3: the last segment of a base without a trailing
    // slash is replaced.
    let broker = Broker::new("https://broker.example.com/a/b", vss::CONNECTION).unwrap();
    assert_eq!(
        broker.endpoint("session").unwrap().as_str(),
        "https://broker.example.com/a/session"
    );
    let broker = Broker::new("https://broker.example.com/", vss::CONNECTION).unwrap();
    assert_eq!(
        broker.endpoint("message").unwrap().as_str(),
        "https://broker.example.com/message"
    );
}
