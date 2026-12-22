use std::cell::RefCell;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const ACQUIRE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-basic.json");
const ACQUIRE_404: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-acquirejob-404.json");
const ACQUIRE_409: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-acquirejob-409.json");
const RENEW: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-renewjob-200.json");
const RENEW_404: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-renewjob-404.json");
const COMPLETE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-completejob-204.json");
const COMPLETE_404: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-completejob-404.json");

/// A value planted in the job message; no error or `Debug` text may hold it.
const PLANTED: &str = "planted-secret-value";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn recorded_status(recorded: &Value) -> u16 {
    u16::try_from(recorded["response"]["status"].as_u64().unwrap()).unwrap()
}

fn token() -> Secret {
    Secret::new("access-token".to_owned())
}

fn answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

/// The recorded job message, with the `SystemVssConnection` endpoint the
/// scrubber renamed restored and pointed at `job_url`.
fn job_message(job_url: &str) -> Value {
    let mut body = fixture(ACQUIRE)["response"]["body"].clone();
    body["variables"]["planted"] = json!({ "value": PLANTED, "isSecret": true });
    body["resources"]["endpoints"] = json!([{
        "name": "SystemVssConnection",
        "url": job_url,
        "authorization": { "scheme": "OAuth", "parameters": { "AccessToken": "job-token" } }
    }]);
    body
}

fn recorded_job(recorded: &Value) -> JobRequest<'_> {
    let sent = &recorded["request"]["body"];
    JobRequest {
        runner_request_id: sent["jobMessageId"].as_str().unwrap(),
        runner_os: sent["runnerOS"].as_str().unwrap(),
        billing_owner_id: sent["billingOwnerId"].as_str(),
    }
}

async fn acquire_answering(
    template: ResponseTemplate,
    times: u64,
) -> (Result<AcquiredJob, RunServiceError>, Vec<Duration>) {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/acquirejob"))
        .respond_with(template)
        .expect(times)
        .mount(tls.server())
        .await;
    let recorded = fixture(ACQUIRE);
    let waits = RefCell::new(Vec::new());
    let result = RunService::new(&tls.url("/"), vss::CONNECTION)
        .unwrap()
        .acquire_job(
            &tls.trusting_client(),
            &token(),
            &recorded_job(&recorded),
            |wait| {
                waits.borrow_mut().push(wait);
                Duration::ZERO
            },
        )
        .await;
    (result, waits.into_inner())
}

async fn job_call(
    tls: &TlsMock,
    call: &str,
    template: ResponseTemplate,
    times: u64,
) -> Result<(), RunServiceError> {
    Mock::given(method("POST"))
        .and(path(format!("/{call}")))
        .respond_with(template)
        .expect(times)
        .mount(tls.server())
        .await;
    call_job(tls, call).await
}

/// Renews (`renewjob`) or completes the recorded job with job-token.
async fn call_job(tls: &TlsMock, call: &str) -> Result<(), RunServiceError> {
    let service = RunService::new(&tls.url("/"), vss::CONNECTION).unwrap();
    let client = tls.trusting_client();
    let job = Secret::new("job-token".to_owned());
    let plan_id = "dfb3bb70-1eec-48d7-8383-703a7f5bdd9b";
    let job_id = "9ef793fd-734d-4aff-87a3-ece64bf952a5";
    let no_wait = |_| Duration::ZERO;
    if call == "renewjob" {
        return service
            .renew_job(&client, &job, plan_id, job_id, no_wait)
            .await
            .map(drop);
    }
    let annotations = [Annotation::plain(AnnotationLevel::Failure, "message")];
    let completion = Completion {
        plan_id,
        job_id,
        conclusion: Conclusion::Failed,
        outputs: None,
        step_results: None,
        annotations: &annotations,
        telemetry: None,
        billing_owner_id: None,
    };
    service
        .complete_job(&client, &job, &completion, no_wait)
        .await
}

// Acquire (recorded post-acquirejob-200).

#[tokio::test(flavor = "current_thread")]
async fn the_acquire_request_matches_the_recorded_one() {
    let recorded = fixture(ACQUIRE);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/acquirejob"))
        .and(header("Authorization", "Bearer access-token"))
        .and(header("Content-Type", "application/json; charset=utf-8"))
        .and(body_json(&recorded["request"]["body"]))
        .respond_with(answer(200, &job_message("https://job.example.com/986/")))
        .expect(1)
        .mount(tls.server())
        .await;
    let job = RunService::new(&tls.url("/"), vss::CONNECTION)
        .unwrap()
        .acquire_job(
            &tls.trusting_client(),
            &token(),
            &recorded_job(&recorded),
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
    let sent = &recorded["response"]["body"];
    assert_eq!(job.plan_id, sent["plan"]["planId"].as_str().unwrap());
    assert_eq!(job.job_id, sent["jobId"].as_str().unwrap());
    assert_eq!(job.display_name, sent["jobDisplayName"].as_str().unwrap());
    assert_eq!(
        job.billing_owner_id.as_deref(),
        sent["billingOwnerId"].as_str()
    );
    assert_eq!(job.connection.token.expose(), "job-token");
    assert_eq!(
        job.connection.service.base.as_str(),
        "https://job.example.com/986/"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn acquire_404_409_and_422_from_the_run_service_are_sent_once() {
    let unprocessable =
        json!({ "source": "actions-run-service", "statusCode": 422, "errorMessage": "x" });
    for (status, body) in [
        (404, fixture(ACQUIRE_404)["response"]["body"].clone()),
        (409, fixture(ACQUIRE_409)["response"]["body"].clone()),
        (422, unprocessable),
    ] {
        let (result, waits) = acquire_answering(answer(status, &body), 1).await;
        let error = result.unwrap_err();
        let expected = match status {
            404 => matches!(error, RunServiceError::JobNotFound { .. }),
            409 => matches!(error, RunServiceError::JobAlreadyAcquired { .. }),
            _ => matches!(error, RunServiceError::JobUnprocessable { .. }),
        };
        assert!(expected, "{status}: {error:?}");
        assert_eq!(waits.len(), 0);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_same_status_from_another_source_is_sent_five_times() {
    let body = json!({ "source": "another-service", "statusCode": 404, "errorMessage": "x" });
    let (result, waits) = acquire_answering(answer(404, &body), 5).await;
    assert!(matches!(
        result,
        Err(RunServiceError::Http(HttpError::Status { .. }))
    ));
    assert_eq!(waits.len(), 4);
    assert!(
        waits
            .iter()
            .all(|wait| (Duration::from_secs(5)..Duration::from_secs(15)).contains(wait))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn each_attempt_of_a_call_asks_a_busy_service_four_times() {
    // The connection sends a request four times, and each call makes five
    // attempts.
    let (result, waits) = acquire_answering(ResponseTemplate::new(503), 20).await;
    assert!(matches!(
        result,
        Err(RunServiceError::Http(HttpError::Status { .. }))
    ));
    assert_eq!(waits.len(), 19);
    for call in ["renewjob", "completejob"] {
        let tls = TlsMock::start().await;
        let error = job_call(&tls, call, ResponseTemplate::new(503), 20)
            .await
            .unwrap_err();
        assert!(
            matches!(error, RunServiceError::Http(HttpError::Status { .. })),
            "{call}: {error:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_connection_of_the_job_retries_like_the_one_that_acquired_it() {
    let policy = vss::Policy::connection(10);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(answer(200, &job_message("https://job.example.com/")))
        .mount(tls.server())
        .await;
    let job = RunService::new(&tls.url("/"), policy)
        .unwrap()
        .acquire_job(
            &tls.trusting_client(),
            &token(),
            &recorded_job(&fixture(ACQUIRE)),
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(job.connection.service.policy, policy);
}

#[tokio::test(flavor = "current_thread")]
async fn a_401_on_acquire_is_left_to_the_caller() {
    let body = fixture(ACQUIRE_404)["response"]["body"].clone();
    let (result, _) = acquire_answering(answer(401, &body), 1).await;
    assert!(matches!(result, Err(RunServiceError::Unauthorized { .. })));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_message_without_valid_ids_or_connection_is_refused_once() {
    let mut cases = Vec::new();
    for (pointer, value) in [
        ("/plan/planId", json!("not-a-guid")),
        (
            "/plan/planId",
            json!("00000000-0000-0000-0000-000000000000"),
        ),
        ("/jobId", Value::Null),
        ("/resources/endpoints/0/name", json!("OtherConnection")),
        (
            "/resources/endpoints/0/url",
            json!("http://job.example.com/"),
        ),
        (
            "/resources/endpoints/0/authorization/scheme",
            json!("Token"),
        ),
        ("/resources/endpoints/0/authorization/parameters", json!({})),
    ] {
        let mut body = job_message("https://job.example.com/");
        *body.pointer_mut(pointer).unwrap() = value;
        cases.push(body);
    }
    for body in cases {
        let (result, waits) = acquire_answering(answer(200, &body), 1).await;
        let error = result.unwrap_err();
        assert!(
            matches!(error, RunServiceError::Invalid { .. }),
            "{error:?}"
        );
        assert_eq!(waits.len(), 0);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn no_error_or_debug_text_holds_a_value_of_the_job_message() {
    let mut wrong_type = job_message("https://job.example.com/");
    wrong_type["resources"]["endpoints"][0]["authorization"]["parameters"] = json!(PLANTED);
    let mut no_plan = job_message("https://job.example.com/");
    no_plan["plan"]["planId"] = json!(PLANTED);
    for body in [wrong_type, no_plan] {
        let (result, _) = acquire_answering(answer(200, &body), 1).await;
        let error = result.unwrap_err();
        assert!(!error.to_string().contains(PLANTED), "{error}");
        assert!(!format!("{error:?}").contains(PLANTED), "{error:?}");
    }
    let (result, _) =
        acquire_answering(answer(200, &job_message("https://job.example.com/")), 1).await;
    let job = result.unwrap();
    assert!(job.body.is_ok(), "{:?}", job.body.err());
    assert!(!format!("{job:?}").contains("job-token"));
    // The body keeps the planted secret variable; its Debug text hides it.
    assert!(!format!("{job:?}").contains(PLANTED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_message_larger_than_other_answers_is_read() {
    let mut body = job_message("https://job.example.com/");
    body["variables"]["large"] = json!({ "value": "a".repeat(http::MAX_BODY_BYTES) });
    let (result, _) = acquire_answering(answer(200, &body), 1).await;
    assert!(result.is_ok());
}

// Renew (recorded post-renewjob-200).

/// A renew answer in the recorded form: the recorded body, whose scrubbed
/// `lockedUntil` gets a time with nine fraction digits and `Z`.
const LOCKED_UNTIL: &str = "2000-02-29T12:34:56.789123456Z";

/// Renews once against an answer of `status` with `body` and returns the
/// outcome; the call is expected `times` times.
async fn renew_answering(
    status: u16,
    body: &str,
    times: u64,
) -> Result<Option<SystemTime>, RunServiceError> {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/renewjob"))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
        .expect(times)
        .mount(tls.server())
        .await;
    RunService::new(&tls.url("/"), vss::CONNECTION)
        .unwrap()
        .renew_job(
            &tls.trusting_client(),
            &Secret::new("job-token".to_owned()),
            "plan",
            "job",
            |_| Duration::ZERO,
        )
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn the_renew_request_matches_the_recorded_one_and_returns_the_lock_end() {
    let recorded = fixture(RENEW);
    let mut body = recorded["response"]["body"].clone();
    assert!(body["lockedUntil"].is_string());
    body["lockedUntil"] = json!(LOCKED_UNTIL);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/renewjob"))
        .and(header("Authorization", "Bearer job-token"))
        .and(body_json(&recorded["request"]["body"]))
        .respond_with(answer(200, &body))
        .expect(1)
        .mount(tls.server())
        .await;
    let sent = &recorded["request"]["body"];
    let locked = RunService::new(&tls.url("/"), vss::CONNECTION)
        .unwrap()
        .renew_job(
            &tls.trusting_client(),
            &Secret::new("job-token".to_owned()),
            sent["planId"].as_str().unwrap(),
            sent["jobId"].as_str().unwrap(),
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(locked, timestamp::parse_utc(LOCKED_UNTIL));
    assert!(locked.is_some());
}

// A member is found in any case, and a missing time stays at the smallest
// time value: a lock that is already over.
#[tokio::test(flavor = "current_thread")]
async fn a_renew_answer_without_the_member_has_no_lock_end_and_any_case_is_read() {
    assert_eq!(renew_answering(200, "{}", 1).await.unwrap(), None);
    let upper = format!(r#"{{"LOCKEDUNTIL":"{LOCKED_UNTIL}"}}"#);
    let locked = renew_answering(200, &upper, 1).await.unwrap();
    assert_eq!(locked, timestamp::parse_utc(LOCKED_UNTIL));
}

// A renew answer that cannot be read fails the call, which the retry
// tries five times; the error never quotes the value.
#[tokio::test(flavor = "current_thread")]
async fn a_renew_answer_that_cannot_be_read_is_tried_five_times_and_not_quoted() {
    let planted = "planted-renew-value";
    let answers = [
        format!(r#"{{"lockedUntil":"{planted}"}}"#),
        r#"{"lockedUntil":null}"#.to_owned(),
        r#"{"lockedUntil":20000229}"#.to_owned(),
        format!(r#"{{"lockedUntil":"{LOCKED_UNTIL}","LockedUntil":"{LOCKED_UNTIL}"}}"#),
        format!(r#"["{planted}"]"#),
        planted.to_owned(),
        String::new(),
    ];
    for body in answers {
        let error = renew_answering(200, &body, 5).await.unwrap_err();
        assert!(
            matches!(error, RunServiceError::RenewAnswer { .. }),
            "{body}: {error:?}"
        );
        assert!(!error.to_string().contains(planted), "{error}");
        assert!(!format!("{error:?}").contains(planted), "{error:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn renew_404_from_the_run_service_is_sent_once_and_a_500_five_times() {
    let tls = TlsMock::start().await;
    let body = fixture(RENEW_404)["response"]["body"].clone();
    let error = job_call(&tls, "renewjob", answer(404, &body), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::JobNotFound { .. }),
        "{error:?}"
    );
    let tls = TlsMock::start().await;
    let error = job_call(&tls, "renewjob", ResponseTemplate::new(500), 5)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
    let tls = TlsMock::start().await;
    let error = job_call(&tls, "renewjob", ResponseTemplate::new(401), 5)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::Unauthorized { .. }),
        "{error:?}"
    );
}

// Complete, filled for a job failed by force.

#[tokio::test(flavor = "current_thread")]
async fn a_failed_job_is_completed_with_one_annotation_and_no_null_members() {
    let recorded = fixture(COMPLETE);
    let tls = TlsMock::start().await;
    // Null members of the complete job body are left out;
    // the conclusion is written like the recorded "succeeded".
    let expected = json!({
        "planId": "dfb3bb70-1eec-48d7-8383-703a7f5bdd9b",
        "jobId": "9ef793fd-734d-4aff-87a3-ece64bf952a5",
        "conclusion": "failed",
        "annotations": [{ "level": "failure", "message": "message" }]
    });
    assert_eq!(recorded["request"]["body"]["conclusion"], "succeeded");
    Mock::given(method("POST"))
        .and(path("/completejob"))
        .and(header("Authorization", "Bearer job-token"))
        .and(body_json(&expected))
        .respond_with(ResponseTemplate::new(recorded_status(&recorded)))
        .expect(1)
        .mount(tls.server())
        .await;
    call_job(&tls, "completejob").await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn complete_401_and_404_are_sent_once_and_a_404_without_body_five_times() {
    let tls = TlsMock::start().await;
    let error = job_call(&tls, "completejob", ResponseTemplate::new(401), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::Unauthorized { .. }),
        "{error:?}"
    );
    let tls = TlsMock::start().await;
    let body = fixture(RENEW_404)["response"]["body"].clone();
    let error = job_call(&tls, "completejob", answer(404, &body), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::JobNotFound { .. }),
        "{error:?}"
    );
    let tls = TlsMock::start().await;
    let status = recorded_status(&fixture(COMPLETE_404));
    let error = job_call(&tls, "completejob", ResponseTemplate::new(status), 5)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunServiceError::Http(HttpError::Status { .. })),
        "{error:?}"
    );
}

#[test]
fn a_run_service_url_that_is_not_https_is_refused() {
    assert!(matches!(
        RunService::new("http://run.example.com/", vss::CONNECTION),
        Err(RunServiceError::NotHttps(_))
    ));
    assert!(matches!(
        RunService::new("not a url", vss::CONNECTION),
        Err(RunServiceError::NotHttps(_))
    ));
}

fn sample_step_results() -> Vec<StepResult> {
    use std::time::{Duration, UNIX_EPOCH};

    let t0 = UNIX_EPOCH + Duration::new(1_735_689_600, 123_450_000);
    let t1 = UNIX_EPOCH + Duration::new(1_735_689_601, 0);
    let mut step_annotation = Annotation::plain(AnnotationLevel::Warning, "sample warning message");
    step_annotation.title = Some("Sample title".to_owned());
    step_annotation.start_line = 12;
    step_annotation.end_line = 12;
    step_annotation.step_number = 7;

    vec![
        StepResult {
            external_id: "00000000-0000-0000-0000-000000000001".to_owned(),
            number: 1,
            name: "Complete job".to_owned(),
            action_name: Some("complete_job".to_owned()),
            git_ref: None,
            step_type: Some("runner".to_owned()),
            status: StepResultStatus::Completed,
            conclusion: Conclusion::Succeeded,
            started_at: Some(t0),
            completed_at: Some(t1),
            annotations: Vec::new(),
        },
        StepResult {
            external_id: "00000000-0000-0000-0000-000000000002".to_owned(),
            number: 7,
            name: "Sample step".to_owned(),
            action_name: Some("sh".to_owned()),
            git_ref: None,
            step_type: Some("run".to_owned()),
            status: StepResultStatus::Completed,
            conclusion: Conclusion::Succeeded,
            started_at: Some(t0),
            completed_at: Some(t1),
            annotations: vec![step_annotation],
        },
        StepResult {
            external_id: "00000000-0000-0000-0000-000000000003".to_owned(),
            number: 9,
            name: "Skipped sample".to_owned(),
            action_name: None,
            git_ref: None,
            step_type: None,
            status: StepResultStatus::Completed,
            conclusion: Conclusion::Skipped,
            started_at: Some(t0),
            completed_at: Some(t1),
            annotations: Vec::new(),
        },
    ]
}

fn expected_full_completion(schema: &Value) -> Value {
    json!({
        "planId": schema["planId"],
        "jobId": schema["jobId"],
        "conclusion": "succeeded",
        "outputs": {},
        "stepResults": [
            {
                "external_id": "00000000-0000-0000-0000-000000000001",
                "number": 1,
                "name": "Complete job",
                "action_name": "complete_job",
                "type": "runner",
                "status": "completed",
                "conclusion": "succeeded",
                "started_at": "2025-01-01T00:00:00.12345Z",
                "completed_at": "2025-01-01T00:00:01Z",
                "annotations": []
            },
            {
                "external_id": "00000000-0000-0000-0000-000000000002",
                "number": 7,
                "name": "Sample step",
                "action_name": "sh",
                "type": "run",
                "status": "completed",
                "conclusion": "succeeded",
                "started_at": "2025-01-01T00:00:00.12345Z",
                "completed_at": "2025-01-01T00:00:01Z",
                "annotations": [{
                    "level": "warning",
                    "message": "sample warning message",
                    "title": "Sample title",
                    "startLine": 12,
                    "endLine": 12,
                    "stepNumber": 7
                }]
            },
            {
                "external_id": "00000000-0000-0000-0000-000000000003",
                "number": 9,
                "name": "Skipped sample",
                "status": "completed",
                "conclusion": "skipped",
                "started_at": "2025-01-01T00:00:00.12345Z",
                "completed_at": "2025-01-01T00:00:01Z",
                "annotations": []
            }
        ],
        "annotations": [],
        "billingOwnerId": schema["billingOwnerId"]
    })
}

#[tokio::test(flavor = "current_thread")]
async fn a_full_completion_writes_outputs_step_results_and_annotations_matching_fixture() {
    use std::collections::BTreeMap;

    let recorded = fixture(COMPLETE);
    let schema = &recorded["request"]["body"];
    let step_results = sample_step_results();
    let expected = expected_full_completion(schema);
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/completejob"))
        .and(body_json(&expected))
        .respond_with(ResponseTemplate::new(recorded_status(&recorded)))
        .mount(tls.server())
        .await;
    let Some(plan_id) = schema["planId"].as_str() else {
        panic!("planId string");
    };
    let Some(job_id) = schema["jobId"].as_str() else {
        panic!("jobId string");
    };
    let outputs = BTreeMap::new();
    let completion = Completion {
        plan_id,
        job_id,
        conclusion: Conclusion::Succeeded,
        outputs: Some(&outputs),
        step_results: Some(&step_results),
        annotations: &[],
        telemetry: Some(&[]),
        billing_owner_id: schema["billingOwnerId"].as_str(),
    };
    let Ok(service) = RunService::new(&tls.url("/"), vss::CONNECTION) else {
        panic!("valid service url");
    };
    let sent = service
        .complete_job(
            &tls.trusting_client(),
            &Secret::new("job-token".to_owned()),
            &completion,
            |_| Duration::ZERO,
        )
        .await;
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(
        tls.server()
            .received_requests()
            .await
            .as_ref()
            .map(Vec::len),
        Some(1)
    );
}
