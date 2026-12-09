use std::time::UNIX_EPOCH;

use openrunner_testkit::{SilentServer, TlsMock, time_to_fail};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const STEP_URL: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetStepLogsSignedBlobURL-200.json"
);
const STEP_METADATA: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateStepLogsMetadata-200.json"
);
const JOB_URL: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetJobLogsSignedBlobURL-200.json"
);
const JOB_METADATA: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateJobLogsMetadata-200.json"
);
const STEPS: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-twirp-github-actions-results-api-v1-WorkflowStepUpdateService-WorkflowStepsUpdate-200.json"
);

/// A value planted in an answer; no error or `Debug` text may hold it.
const PLANTED: &str = "sig=planted-credential";

/// 2000-02-29T12:34:56.789 UTC, with digits after the milliseconds.
fn moment() -> SystemTime {
    UNIX_EPOCH + Duration::new(951_827_696, 789_999_900)
}

const MOMENT: &str = "2000-02-29T12:34:56.789Z";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

fn token() -> Secret {
    Secret::new("access-token".to_owned())
}

fn results_at(endpoint: &str) -> Results {
    Results::new(endpoint, token(), vss::CONNECTION, no_pause).unwrap()
}

fn answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

/// The path of the recorded request.
fn route(recorded: &Value) -> String {
    Url::parse(recorded["request"]["url"].as_str().unwrap())
        .unwrap()
        .path()
        .to_owned()
}

fn job_ids(sent: &Value) -> JobIds<'_> {
    JobIds {
        plan_id: sent["workflow_run_backend_id"].as_str().unwrap(),
        job_id: sent["workflow_job_run_backend_id"].as_str().unwrap(),
    }
}

async fn mount(tls: &TlsMock, at: &str, template: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(at))
        .respond_with(template)
        .mount(tls.server())
        .await;
}

/// Answers the recorded call with the recorded answer.
async fn mount_recorded(tls: &TlsMock, recorded: &Value) {
    let template = answer(200, &recorded["response"]["body"]);
    mount(tls, &route(recorded), template).await;
}

async fn received(tls: &TlsMock) -> Vec<wiremock::Request> {
    tls.server().received_requests().await.unwrap()
}

/// The one request sent carries the recorded headers and `body`.
async fn assert_sent(tls: &TlsMock, recorded: &Value, body: &Value) {
    let requests = received(tls).await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.url.path(), route(recorded));
    assert_eq!(request.body_json::<Value>().unwrap(), *body);
    let headers = &recorded["request"]["headers"];
    for name in ["Accept", "Content-Type"] {
        assert_eq!(request.headers[name], headers[name].as_str().unwrap());
    }
    assert_eq!(request.headers["Authorization"], "Bearer access-token");
}

#[tokio::test(flavor = "current_thread")]
async fn the_step_log_url_call_sends_what_the_runner_sends() {
    let recorded = fixture(STEP_URL);
    let tls = TlsMock::start().await;
    mount_recorded(&tls, &recorded).await;
    let sent = &recorded["request"]["body"];
    let step = sent["step_backend_id"].as_str().unwrap();
    let upload = results_at(&tls.url("/"))
        .step_log_url(&tls.trusting_client(), job_ids(sent), step)
        .await
        .unwrap();
    assert_sent(&tls, &recorded, sent).await;
    let given = &recorded["response"]["body"];
    assert_eq!(upload.url.expose().as_str(), given["logs_url"]);
    let limit = given["soft_size_limit"].as_str().unwrap().parse().unwrap();
    assert_eq!(upload.soft_size_limit, Some(limit));
    assert_eq!(
        upload.blob_storage_type.as_deref(),
        given["blob_storage_type"].as_str()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_job_log_url_call_sends_what_the_runner_sends() {
    let recorded = fixture(JOB_URL);
    let tls = TlsMock::start().await;
    mount_recorded(&tls, &recorded).await;
    let sent = &recorded["request"]["body"];
    let upload = results_at(&tls.url("/"))
        .job_log_url(&tls.trusting_client(), job_ids(sent))
        .await
        .unwrap();
    assert_sent(&tls, &recorded, sent).await;
    let given = &recorded["response"]["body"];
    assert_eq!(upload.url.expose().as_str(), given["logs_url"]);
    // The recorded answer has no limit.
    assert_eq!(upload.soft_size_limit, None);
    assert_eq!(
        upload.blob_storage_type.as_deref(),
        given["blob_storage_type"].as_str()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_step_log_metadata_carries_the_line_count_and_the_upload_time() {
    let recorded = fixture(STEP_METADATA);
    let tls = TlsMock::start().await;
    mount_recorded(&tls, &recorded).await;
    let mut sent = recorded["request"]["body"].clone();
    let step = sent["step_backend_id"].as_str().unwrap().to_owned();
    let lines = sent["line_count"].as_i64().unwrap();
    results_at(&tls.url("/"))
        .step_log_complete(
            &tls.trusting_client(),
            job_ids(&sent),
            &step,
            lines,
            moment(),
        )
        .await
        .unwrap();
    // The scrubber replaced the recorded time.
    sent["uploaded_at"] = json!(MOMENT);
    assert_sent(&tls, &recorded, &sent).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_job_log_metadata_carries_the_line_count_and_the_upload_time() {
    let recorded = fixture(JOB_METADATA);
    let tls = TlsMock::start().await;
    mount_recorded(&tls, &recorded).await;
    let mut sent = recorded["request"]["body"].clone();
    let lines = sent["line_count"].as_i64().unwrap();
    results_at(&tls.url("/"))
        .job_log_complete(&tls.trusting_client(), job_ids(&sent), lines, moment())
        .await
        .unwrap();
    sent["uploaded_at"] = json!(MOMENT);
    assert_sent(&tls, &recorded, &sent).await;
}

fn status_of(value: &Value) -> StepStatus {
    match value.as_u64().unwrap() {
        0 => StepStatus::Unknown,
        3 => StepStatus::InProgress,
        5 => StepStatus::Pending,
        6 => StepStatus::Completed,
        other => panic!("status {other}"),
    }
}

fn conclusion_of(value: &Value) -> StepConclusion {
    match value.as_u64().unwrap() {
        0 => StepConclusion::Unknown,
        2 => StepConclusion::Success,
        3 => StepConclusion::Failure,
        4 => StepConclusion::Cancelled,
        7 => StepConclusion::Skipped,
        other => panic!("conclusion {other}"),
    }
}

/// The recorded step; a recorded time becomes [`moment`].
fn step_of(recorded: &Value) -> Step<'_> {
    let time = |value: &Value| (!value.is_null()).then(moment);
    Step {
        external_id: recorded["external_id"].as_str().unwrap(),
        number: i32::try_from(recorded["number"].as_i64().unwrap()).unwrap(),
        name: recorded["name"].as_str().unwrap(),
        status: status_of(&recorded["status"]),
        started_at: time(&recorded["started_at"]),
        completed_at: time(&recorded["completed_at"]),
        conclusion: conclusion_of(&recorded["conclusion"]),
    }
}

/// The recorded body with each recorded time replaced by [`MOMENT`].
fn with_moment(mut body: Value) -> Value {
    for step in body["steps"].as_array_mut().unwrap() {
        for key in ["started_at", "completed_at"] {
            if !step[key].is_null() {
                step[key] = json!(MOMENT);
            }
        }
    }
    body
}

#[tokio::test(flavor = "current_thread")]
async fn a_step_update_sends_what_the_runner_sends() {
    let recorded = fixture(STEPS);
    let tls = TlsMock::start().await;
    mount_recorded(&tls, &recorded).await;
    let sent = &recorded["request"]["body"];
    let steps: Vec<Step<'_>> = sent["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(step_of)
        .collect();
    results_at(&tls.url("/"))
        .update_steps(&tls.trusting_client(), job_ids(sent), &steps)
        .await
        .unwrap();
    // The first update of a job is change 1.
    assert_sent(&tls, &recorded, &with_moment(sent.clone())).await;
}

/// The `status` and `conclusion` numbers a step update writes.
fn numbers(status: StepStatus, conclusion: StepConclusion) -> (Value, Value) {
    let step = Step {
        external_id: "id",
        number: 1,
        name: "name",
        status,
        started_at: None,
        completed_at: None,
        conclusion,
    };
    let body = serde_json::to_value(StepBody::from(&step)).unwrap();
    (body["status"].clone(), body["conclusion"].clone())
}

#[test]
fn step_states_are_written_as_the_runner_numbers_them() {
    // Contracts.cs:192-207; the recorded update holds only some of them.
    let statuses = [
        (StepStatus::Unknown, 0),
        (StepStatus::InProgress, 3),
        (StepStatus::Pending, 5),
        (StepStatus::Completed, 6),
    ];
    for (status, number) in statuses {
        assert_eq!(numbers(status, StepConclusion::Unknown).0, number);
    }
    let conclusions = [
        (StepConclusion::Unknown, 0),
        (StepConclusion::Success, 2),
        (StepConclusion::Failure, 3),
        (StepConclusion::Cancelled, 4),
        (StepConclusion::Skipped, 7),
    ];
    for (conclusion, number) in conclusions {
        assert_eq!(numbers(StepStatus::Unknown, conclusion).1, number);
    }
}

async fn change_orders(tls: &TlsMock) -> Vec<i64> {
    received(tls)
        .await
        .iter()
        .map(|request| {
            request.body_json::<Value>().unwrap()["change_order"]
                .as_i64()
                .unwrap()
        })
        .collect()
}

fn ok() -> ResponseTemplate {
    answer(200, &json!({ "ok": true }))
}

#[tokio::test(flavor = "current_thread")]
async fn a_retried_update_keeps_its_change_order_and_the_next_takes_the_next() {
    // ResultsHttpClient.cs:592: m_changeIdCounter++ before the send; the
    // retry handler sends the same request again.
    let recorded = fixture(STEPS);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(tls.server())
        .await;
    mount(&tls, &route(&recorded), ok()).await;
    let mut results = results_at(&tls.url("/"));
    let client = tls.trusting_client();
    let job = job_ids(&recorded["request"]["body"]);
    results.update_steps(&client, job, &[]).await.unwrap();
    results.update_steps(&client, job, &[]).await.unwrap();
    assert_eq!(change_orders(&tls).await, [1, 1, 2]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_update_uses_its_change_order_up() {
    let recorded = fixture(STEPS);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .up_to_n_times(1)
        .mount(tls.server())
        .await;
    mount(&tls, &route(&recorded), ok()).await;
    let mut results = results_at(&tls.url("/"));
    let client = tls.trusting_client();
    let job = job_ids(&recorded["request"]["body"]);
    assert!(results.update_steps(&client, job, &[]).await.is_err());
    results.update_steps(&client, job, &[]).await.unwrap();
    assert_eq!(change_orders(&tls).await, [1, 2]);
}

/// The path a job log URL call reaches from `base`.
async fn path_from(base: &str) -> String {
    let recorded = fixture(JOB_URL);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(answer(200, &recorded["response"]["body"]))
        .mount(tls.server())
        .await;
    results_at(&tls.url(base))
        .job_log_url(
            &tls.trusting_client(),
            job_ids(&recorded["request"]["body"]),
        )
        .await
        .unwrap();
    received(&tls).await[0].url.path().to_owned()
}

#[tokio::test(flavor = "current_thread")]
async fn the_call_paths_resolve_against_the_base_url_as_a_uri_does() {
    // new Uri(baseUrl, path), RFC 3986 section 5.2: the last segment of a
    // base without a closing slash is replaced.
    let call = "twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL";
    assert_eq!(path_from("/").await, format!("/{call}"));
    assert_eq!(path_from("/prefix/").await, format!("/prefix/{call}"));
    assert_eq!(path_from("/prefix").await, format!("/{call}"));
}

#[test]
fn a_results_url_that_is_not_https_is_refused() {
    for endpoint in ["http://results.example.com/", "results.example.com", ""] {
        let refused = Results::new(endpoint, token(), vss::CONNECTION, no_pause);
        assert!(
            matches!(refused, Err(ResultsError::NotHttps(_))),
            "{endpoint}"
        );
    }
}

#[test]
fn the_token_never_shows_in_debug() {
    let results = results_at("https://results.example.com/");
    assert!(!format!("{results:?}").contains("access-token"));
}

#[test]
fn the_authorization_header_is_marked_sensitive() {
    let url = Url::parse("https://results.example.com/").unwrap();
    let value = bearer(&token(), &url).unwrap();
    assert_eq!(value, "Bearer access-token");
    assert!(value.is_sensitive());
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_a_header_cannot_carry_is_refused_before_sending() {
    let tls = TlsMock::start().await;
    let results = Results::new(
        &tls.url("/"),
        Secret::new("token\nInjected: yes".to_owned()),
        vss::CONNECTION,
        no_pause,
    )
    .unwrap();
    let recorded = fixture(JOB_URL);
    let job = job_ids(&recorded["request"]["body"]);
    let refused = results.job_log_url(&tls.trusting_client(), job).await;
    assert!(matches!(refused, Err(ResultsError::Invalid { .. })));
    assert!(received(&tls).await.is_empty());
}

/// A job log URL call answered with `template` every time.
async fn job_log_url_answered(
    template: ResponseTemplate,
) -> (Result<LogUpload, ResultsError>, usize) {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(tls.server())
        .await;
    let recorded = fixture(JOB_URL);
    let job = job_ids(&recorded["request"]["body"]);
    let result = results_at(&tls.url("/"))
        .job_log_url(&tls.trusting_client(), job)
        .await;
    (result, received(&tls).await.len())
}

fn assert_hides_planted(error: &ResultsError) {
    let text = format!("{error} {error:?}");
    assert!(!text.contains("planted"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_status_is_an_error_without_the_body() {
    let body = json!({ "logs_url": format!("https://blob.example.com/b?{PLANTED}") });
    // 503 is retried: the first attempt and MaxRetryRequest 3.
    let (result, sent) = job_log_url_answered(answer(503, &body)).await;
    let error = result.unwrap_err();
    assert!(matches!(error, ResultsError::Status { status, .. } if status == 503));
    assert_eq!(sent, 4);
    assert_hides_planted(&error);
    // 400 is not retried.
    let (result, sent) = job_log_url_answered(answer(400, &body)).await;
    assert!(matches!(result, Err(ResultsError::Status { .. })));
    assert_eq!(sent, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_a_signed_https_upload_url_is_refused() {
    let insecure = json!({ "logs_url": format!("http://blob.example.com/b?{PLANTED}") });
    // ParseSasToken (ResultsHttpClient.cs:181-192) fails without a query.
    let unsigned = json!({ "logs_url": "https://blob.example.com/b" });
    let empty = json!({ "logs_url": format!("https://blob.example.com/b?#{PLANTED}") });
    for body in [
        insecure,
        unsigned,
        empty,
        json!({ "logs_url": null }),
        json!({}),
    ] {
        let (result, _) = job_log_url_answered(answer(200, &body)).await;
        let error = result.unwrap_err();
        assert!(matches!(error, ResultsError::Invalid { .. }), "{body}");
        assert_hides_planted(&error);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_that_is_not_the_expected_json_names_only_the_place() {
    let quoted = json!({ "logs_url": [format!("https://blob.example.com/b?{PLANTED}")] });
    for template in [
        answer(200, &quoted),
        ResponseTemplate::new(200).set_body_string(format!("not json {PLANTED}")),
    ] {
        let (result, _) = job_log_url_answered(template).await;
        let error = result.unwrap_err();
        assert!(matches!(error, ResultsError::Body { .. }), "{error}");
        assert_hides_planted(&error);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_error_does_not_quote_the_value_it_refuses() {
    // serde_json quotes a string found where another type was expected.
    let recorded = fixture(JOB_METADATA);
    let tls = TlsMock::start().await;
    mount(
        &tls,
        &route(&recorded),
        answer(200, &json!({ "ok": PLANTED })),
    )
    .await;
    let error = results_at(&tls.url("/"))
        .job_log_complete(
            &tls.trusting_client(),
            job_ids(&recorded["request"]["body"]),
            1,
            moment(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ResultsError::Body { .. }), "{error}");
    assert_hides_planted(&error);
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_larger_than_the_cap_is_refused() {
    let large = "x".repeat(http::MAX_BODY_BYTES + 1);
    let template = ResponseTemplate::new(200).set_body_string(large);
    let (result, _) = job_log_url_answered(template).await;
    assert!(matches!(
        result,
        Err(ResultsError::Http(HttpError::TooLarge { .. }))
    ));
}

/// The soft size limit read from an answer whose limit is `limit`.
async fn limit_from(limit: &Value) -> Result<Option<i64>, ResultsError> {
    let body = json!({ "logs_url": "https://blob.example.com/b?sv=1", "soft_size_limit": limit });
    let (result, _) = job_log_url_answered(answer(200, &body)).await;
    result.map(|upload| upload.soft_size_limit)
}

#[tokio::test(flavor = "current_thread")]
async fn the_soft_size_limit_is_read_as_json_net_reads_a_long() {
    // protojson writes int64 as a string. Json.NET reads a string into a
    // long through Convert.ChangeType, which is Int64.Parse with
    // NumberStyles.Integer, and takes a whole number as it is
    // (JsonSerializerInternalReader.cs:941-1010).
    assert_eq!(
        limit_from(&json!("1048576")).await.unwrap(),
        Some(1_048_576)
    );
    assert_eq!(
        limit_from(&json!(1_048_576)).await.unwrap(),
        Some(1_048_576)
    );
    assert_eq!(limit_from(&json!(" -5 ")).await.unwrap(), Some(-5));
    // NumberStyles.AllowLeadingWhite and AllowTrailingWhite: U+0009 to
    // U+000D and U+0020; a leading sign may be +.
    assert_eq!(limit_from(&json!("\t\n+7\u{b}\r")).await.unwrap(), Some(7));
    assert_eq!(limit_from(&Value::Null).await.unwrap(), None);
    for refused in [
        json!("12abc"),
        json!(""),
        json!("9223372036854775808"),
        json!("\u{a0}5"),
        json!("1 2"),
    ] {
        let error = limit_from(&refused).await.unwrap_err();
        assert!(matches!(error, ResultsError::Invalid { .. }), "{refused}");
    }
    // Json.NET refuses a whole number beyond long (FromBigInteger) and
    // converts a fraction or a bool through Convert.ChangeType. OpenRunner
    // refuses both, a deviation recorded in plan.md, as protojson never
    // writes them.
    for refused in [
        json!(1.5),
        json!(9_223_372_036_854_775_808_u64),
        json!(true),
    ] {
        let error = limit_from(&refused).await.unwrap_err();
        assert!(matches!(error, ResultsError::Body { .. }), "{refused}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_metadata_answer_that_is_not_ok_fails() {
    // ResultsHttpClient.cs:124-128 throws on !Ok; a missing ok is false.
    let recorded = fixture(JOB_METADATA);
    let job = job_ids(&recorded["request"]["body"]);
    for body in [json!({ "ok": false }), json!({})] {
        let tls = TlsMock::start().await;
        mount(&tls, &route(&recorded), answer(200, &body)).await;
        let failed = results_at(&tls.url("/"))
            .job_log_complete(&tls.trusting_client(), job, 1, moment())
            .await;
        assert!(
            matches!(failed, Err(ResultsError::Invalid { .. })),
            "{body}"
        );
    }
}

#[test]
fn a_signed_url_shows_no_credential_in_debug() {
    let url = format!("https://user:pass@blob.example.com/c/b?{PLANTED}#part");
    let signed = SignedUrl::parse(&url).unwrap();
    assert_eq!(
        format!("{signed:?}"),
        "SignedUrl(https://blob.example.com/c/b)"
    );
    assert_eq!(signed.expose().as_str(), url);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_call_keeps_the_timeout_of_the_client() {
    // ResultsServer.cs:69-70 takes VssUtil.GetHttpRequestSettings, whose
    // SendTimeout follows GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT; a timeout is
    // not retried.
    let silent = SilentServer::start().await;
    let settings = http::Settings {
        timeout: Duration::from_mins(20),
        max_retries: 3,
    };
    let client = http::client(&crate::proxy::Proxies::default(), &settings).unwrap();
    let results = results_at(&silent.url("/"));
    let recorded = fixture(JOB_URL);
    let job = job_ids(&recorded["request"]["body"]);
    let elapsed = time_to_fail(results.job_log_url(&client, job)).await;
    assert_eq!(elapsed, Duration::from_mins(20));
}
