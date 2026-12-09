use std::cell::Cell;

use openrunner_protocol::vss;
use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::*;
use crate::config_store::ConfigStore;
use crate::listener::migration_tests::{both_tokens, migrating, queued};
use crate::listener::tests::{
    Run, SESSION_A, TEST_LIMIT, fixture_body, hosting, json_answer, mount, no_files, no_results,
    query, registration, requests, session_answer, token_answer, with_host, with_listener,
    with_listener_for,
};
use crate::slots::{Slot, Slots};

const JOB_REQUEST: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json");
const ACKNOWLEDGE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-acknowledge-200.json");
const ACQUIRE: &str =
    include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-basic.json");
const ACQUIRE_409: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-acquirejob-409.json");
const RENEW_404: &str =
    include_str!("../../../tests/fixtures/protocol/github-act-runner/post-renewjob-404.json");
const SHUTDOWN: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-200-RunnerShutdown.json");
const FORCE_TOKEN_REFRESH: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-200-ForceTokenRefresh.json");
const BROKER_MIGRATION: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-200-BrokerMigration.json");
const REFRESH_CONFIG: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-200-RunnerRefreshConfig.json"
);

/// The token the job message hands out for renew and complete.
const JOB_TOKEN: &str = "job-token";

fn recorded(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn message(body: Value) -> Message {
    serde_json::from_value(body).unwrap()
}

/// The recorded job request, sent to the run service of `tls`.
pub(crate) fn job_request(tls: &TlsMock) -> Message {
    let mut body = fixture_body(JOB_REQUEST);
    let mut job: Value = serde_json::from_str(body["body"].as_str().unwrap()).unwrap();
    job["run_service_url"] = json!(tls.url("/run/"));
    body["body"] = json!(job.to_string());
    message(body)
}

/// A job request with `job` as its body.
fn job_request_with(job: &Value) -> Message {
    message(json!({ "messageId": 1, "messageType": "RunnerJobRequest", "body": job.to_string() }))
}

/// The recorded job message with its `SystemVssConnection` on `tls`. It
/// names no results service, so its job is closed without logs; the tests of
/// `setup` name one.
pub(crate) fn job_message(tls: &TlsMock, display_name: &str) -> Value {
    let mut body = fixture_body(ACQUIRE);
    body["jobDisplayName"] = json!(display_name);
    body["resources"]["endpoints"] = json!([{
        "name": "SystemVssConnection",
        "url": tls.url("/job/"),
        "authorization": { "scheme": "OAuth", "parameters": { "AccessToken": JOB_TOKEN } }
    }]);
    let variables = body["variables"].as_object_mut().unwrap();
    variables.remove(RESULTS_ENDPOINT).unwrap();
    body
}

/// The job variable that names the results service.
pub(crate) const RESULTS_ENDPOINT: &str = "system.github.results_endpoint";

/// A run service that hands out the job, renews it and completes it.
async fn run_service(tls: &TlsMock, display_name: &str) {
    let job = json_answer(200, &job_message(tls, display_name));
    mount(tls, "POST", "/run/acquirejob", job, 100).await;
    mount(tls, "POST", "/job/renewjob", renewed(), 100).await;
    mount(
        tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        100,
    )
    .await;
}

pub(crate) fn renewed() -> ResponseTemplate {
    json_answer(200, &json!({ "lockedUntil": "2026-01-01T00:00:00Z" }))
}

/// A renew answer whose `lockedUntil` is far in the future.
fn renewed_for_long() -> ResponseTemplate {
    json_answer(200, &json!({ "lockedUntil": "2099-01-01T00:00:00Z" }))
}

/// The recorded renew answer for a job the run service no longer knows.
pub(crate) fn renew_gone() -> ResponseTemplate {
    let gone = recorded(RENEW_404);
    let status = u16::try_from(gone["response"]["status"].as_u64().unwrap()).unwrap();
    json_answer(status, &gone["response"]["body"])
}

async fn session_and_token(tls: &TlsMock) {
    mount(tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(tls, "POST", "/session", session_answer(SESSION_A), 1).await;
}

/// Opens a session and handles `messages` in order.
async fn handle_all(tls: &TlsMock, messages: &[Message]) -> (Vec<Next>, Run) {
    with_listener(tls, false, async |listener| {
        listener.open().await.unwrap();
        let mut throttle = AcquireThrottle::default();
        let mut nexts = Vec::new();
        for message in messages {
            nexts.push(
                handle_and_run(listener, message, &mut throttle)
                    .await
                    .unwrap(),
            );
        }
        nexts
    })
    .await
}

/// Handles `message` and runs the job it acquired to its end, here rather
/// than in a task of its own, never cancelled.
pub(crate) async fn handle_and_run<O, P>(
    listener: &mut Listener<O, P>,
    message: &Message,
    throttle: &mut AcquireThrottle,
) -> Result<Next, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let mut dispatcher = Dispatcher::new(listener.busy());
    let next = handle(listener, message, throttle, &mut dispatcher).await?;
    if let Some(job) = dispatcher.take_acquired() {
        let (_cancel, cancelled) = watch::channel(false);
        run(listener.job_inputs(), job, cancelled)
            .await
            .map_err(Ended::Job)?;
    }
    Ok(next)
}

fn bearer(request: &wiremock::Request) -> &str {
    request.headers["authorization"].to_str().unwrap()
}

fn sent(request: &wiremock::Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_request_is_acknowledged_acquired_renewed_and_completed_as_failed() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    run_service(&tls, "basic").await;
    let (nexts, run) = handle_all(&tls, &[job_request(&tls)]).await;
    assert_eq!(nexts, [Next::Listen]);
    // Runner.cs:692-697 and the recorded acknowledge.
    let acknowledge = recorded(ACKNOWLEDGE);
    let acks = requests(&tls, "POST", "/acknowledge").await;
    assert_eq!(acks.len(), 1);
    assert_eq!(sent(&acks[0]), acknowledge["request"]["body"]);
    assert_eq!(query(&acks[0], "status"), "Online");
    assert_eq!(query(&acks[0], "sessionId"), SESSION_A);
    // RunServer.GetJobMessageAsync: the request id, VarUtil.OS and the
    // billing owner of the message, with the runner's token.
    let acquired = requests(&tls, "POST", "/run/acquirejob").await;
    assert_eq!(acquired.len(), 1);
    let request = &recorded(ACQUIRE)["request"]["body"];
    let expected = json!({
        "jobMessageId": request["jobMessageId"],
        "runnerOS": "Linux",
        "billingOwnerId": request["billingOwnerId"],
    });
    assert_eq!(sent(&acquired[0]), expected);
    assert_eq!(bearer(&acquired[0]), "Bearer token-1");
    // JobDispatcher.cs:1244-1250: renew and complete use the job's token.
    let renews = requests(&tls, "POST", "/job/renewjob").await;
    assert_eq!(renews.len(), 1);
    assert_eq!(bearer(&renews[0]), format!("Bearer {JOB_TOKEN}"));
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    assert_eq!(bearer(&completes[0]), format!("Bearer {JOB_TOKEN}"));
    // ForceFailJob: Failed with one annotation and no outputs or steps.
    let message = &fixture_body(ACQUIRE);
    let expected = json!({
        "planId": message["plan"]["planId"],
        "jobId": message["jobId"],
        "conclusion": "failed",
        "annotations": [{ "level": "failure", "message": CANNOT_RUN }],
        "billingOwnerId": message["billingOwnerId"],
    });
    assert_eq!(sent(&completes[0]), expected);
    // JobDispatcher.cs:378, :591.
    assert!(run.lines.has("Running job: basic"));
    assert!(run.lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_steps_cannot_be_read_is_completed_as_failed_with_the_reason() {
    // ForceFailJob (JobDispatcher.cs:1208-1226): a job the runner cannot run
    // is completed as failed with one annotation. The acquire itself
    // succeeded, so the migration is not deferred (Runner.cs:747-756).
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let mut job = job_message(&tls, "basic");
    job["steps"] = json!([]);
    mount(&tls, "POST", "/run/acquirejob", json_answer(200, &job), 1).await;
    mount(&tls, "POST", "/job/renewjob", renewed(), 1).await;
    mount(
        &tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        1,
    )
    .await;
    let message = job_request(&tls);
    let (allowed, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        let next = handle_and_run(listener, &message, &mut AcquireThrottle::default()).await;
        assert_eq!(next.unwrap(), Next::Listen);
        listener.migration().allowed(Instant::now())
    })
    .await;
    assert!(allowed);
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let reason = "the job message member steps is refused: the job has no steps";
    let expected = json!([{ "level": "failure", "message": format!("{UNREADABLE} {reason}.") }]);
    assert_eq!(sent(&completes[0])["annotations"], expected);
    assert_eq!(sent(&completes[0])["conclusion"], "failed");
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_acknowledge_does_not_stop_the_acquire() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(500),
        100,
    )
    .await;
    run_service(&tls, "basic").await;
    let (_, run) = handle_all(&tls, &[job_request(&tls)]).await;
    // AcknowledgeMessageAsync calls once, without RetryRequest.
    assert_eq!(requests(&tls, "POST", "/acknowledge").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert!(run.lines.has("error: Best-effort acknowledge failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_request_without_should_acknowledge_is_not_acknowledged() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    run_service(&tls, "basic").await;
    let mut job: Value = serde_json::from_str(&job_request(&tls).body).unwrap();
    job["should_acknowledge"] = json!(false);
    handle_all(&tls, &[job_request_with(&job)]).await;
    assert_eq!(requests(&tls, "POST", "/acknowledge").await.len(), 0);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_acquire_skips_the_job_and_waits_from_the_second_refusal() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let refusal = recorded(ACQUIRE_409);
    let status = u16::try_from(refusal["response"]["status"].as_u64().unwrap()).unwrap();
    let refused = json_answer(status, &refusal["response"]["body"]);
    mount(&tls, "POST", "/run/acquirejob", refused, 100).await;
    let job = job_request(&tls);
    let (nexts, run) = handle_all(&tls, &[job.clone(), job.clone(), job]).await;
    // Runner.cs:735-740: the loop goes on with the next message.
    assert_eq!(nexts, [Next::Listen, Next::Listen, Next::Listen]);
    // 409 is not retried (RunServer.GetJobMessageAsync).
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 3);
    assert_eq!(requests(&tls, "POST", "/job/renewjob").await.len(), 0);
    assert_eq!(run.lines.count("Skipping message Job."), 3);
    // ErrorThrottler: no wait for the first refusal, then
    // GetExponentialBackoff(attempt 0) = 1 s and (attempt 1) = 1 s plus
    // 0.8 to 1.2 s.
    assert_eq!(run.waits.len(), 2);
    assert_eq!(run.waits[0], Duration::from_secs(1));
    let second = run.waits[1];
    assert!(second >= Duration::from_millis(1_800) && second < Duration::from_millis(2_200));
}

#[tokio::test(flavor = "current_thread")]
async fn a_first_renew_that_finds_no_job_abandons_it_without_completing() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let job = json_answer(200, &job_message(&tls, "basic"));
    mount(&tls, "POST", "/run/acquirejob", job, 100).await;
    mount(&tls, "POST", "/job/renewjob", renew_gone(), 100).await;
    mount(
        &tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        100,
    )
    .await;
    let (_, run) = handle_all(&tls, &[job_request(&tls)]).await;
    // RenewJobRequestAsync stops at once on 404; RunAsync returns
    // Abandoned without starting a worker or completing the job.
    assert_eq!(requests(&tls, "POST", "/job/renewjob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 0);
    assert!(
        run.lines
            .has("error: Unable to renew job request for job basic")
    );
    assert!(!run.lines.has("completed with result"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_first_renew_is_tried_six_times_then_the_job_is_abandoned() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let job = json_answer(200, &job_message(&tls, "basic"));
    mount(&tls, "POST", "/run/acquirejob", job, 100).await;
    mount(
        &tls,
        "POST",
        "/job/renewjob",
        ResponseTemplate::new(500),
        100,
    )
    .await;
    mount(
        &tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        100,
    )
    .await;
    handle_all(&tls, &[job_request(&tls)]).await;
    // firstRenewRetryLimit = 5 tries after the first, each RenewJobAsync
    // with RetryRequest's five attempts (RunnerService.cs:85-88).
    assert_eq!(requests(&tls, "POST", "/job/renewjob").await.len(), 6 * 5);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_completion_asks_for_no_new_token() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let job = json_answer(200, &job_message(&tls, "basic"));
    mount(&tls, "POST", "/run/acquirejob", job, 100).await;
    mount(&tls, "POST", "/job/renewjob", renewed(), 100).await;
    mount(
        &tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(401),
        100,
    )
    .await;
    let (_, run) = handle_all(&tls, &[job_request(&tls)]).await;
    // The job token is not the runner's: no token request follows the
    // session's and the acquire's, and CompleteJobAsync does not retry 401.
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 2);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert!(
        run.lines
            .has("error: Fail to raise job completion back to service")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_acquire_token_is_renewed_once() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    mount(
        &tls,
        "POST",
        "/run/acquirejob",
        ResponseTemplate::new(401),
        1,
    )
    .await;
    run_service(&tls, "basic").await;
    handle_all(&tls, &[job_request(&tls)]).await;
    // The session token, the acquire's, then a new one after the 401
    // (RawHttpMessageHandler).
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 3);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 2);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

/// The paths of the token, session, acknowledge and acquire requests, in
/// the order they came.
async fn token_order(tls: &TlsMock) -> Vec<String> {
    let kept = ["/token", "/session", "/acknowledge", "/run/acquirejob"];
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.url.path().to_owned())
        .filter(|path| kept.contains(&path.as_str()))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn each_acquire_asks_for_a_new_token() {
    // Runner.cs:726-731 loads the credentials for each acquire; the
    // recorded official runner sent a token request before each of its
    // eleven acquirejob calls.
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    run_service(&tls, "basic").await;
    let (nexts, _) = handle_all(&tls, &[job_request(&tls), job_request(&tls)]).await;
    assert_eq!(nexts, [Next::Listen, Next::Listen]);
    let job = ["/acknowledge", "/token", "/run/acquirejob"];
    let expected: Vec<&str> = ["/token", "/session"]
        .into_iter()
        .chain(job)
        .chain(job)
        .collect();
    assert_eq!(token_order(&tls).await, expected);
}

/// Whether the migration is still allowed after a job whose acquire got
/// `answer`, and the token the acquire carried.
async fn migration_after_acquire(answer: ResponseTemplate) -> (bool, String, Vec<String>) {
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    mount(&tls, "POST", "/run/acquirejob", answer, 100).await;
    let message = job_request(&tls);
    let ((allowed, traces), _) =
        with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
            listener.open().await.unwrap();
            let next = handle_and_run(listener, &message, &mut AcquireThrottle::default()).await;
            assert_eq!(next.unwrap(), Next::Listen);
            let allowed = listener.migration().allowed(Instant::now());
            (allowed, queued(listener.migration()))
        })
        .await;
    let acquired = requests(&tls, "POST", "/run/acquirejob").await;
    (allowed, bearer(&acquired[0]).to_owned(), traces)
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_acquire_defers_the_migration_but_a_refused_job_does_not() {
    // Runner.cs:726-756: the acquire takes the V2 credentials; 404, 409
    // and 422 skip the job, any other failure defers the migration.
    let refusal = recorded(ACQUIRE_409);
    let refused = json_answer(409, &refusal["response"]["body"]);
    let token = "Bearer token-2";
    let (allowed, bearer, traces) = migration_after_acquire(refused).await;
    assert_eq!((allowed, bearer.as_str()), (true, token));
    assert_eq!(traces, ["EnableAuthMigrationByDefault"]);
    let failed = ResponseTemplate::new(400);
    let (allowed, bearer, traces) = migration_after_acquire(failed).await;
    assert_eq!((allowed, bearer.as_str()), (false, token));
    // Runner.cs:754 names the failure in the trace.
    assert_eq!(traces.len(), 2, "{traces:?}");
    let trace = "Acquire job failed with exception: ";
    assert!(traces[1].starts_with(trace), "{traces:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn credentials_that_cannot_be_read_at_the_acquire_stop_the_loop() {
    // LoadCredentials at Runner.cs:726-728 throws outside the acquire's
    // catch, out of the message loop.
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    run_service(&tls, "basic").await;
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::Dir(dir.path().to_path_buf());
    let message = job_request(&tls);
    let (handled, _) =
        with_listener_for(&tls, &registration(&tls, false), store, async |listener| {
            listener.open().await.unwrap();
            let file = dir.path().join(".credentials_migrated");
            std::fs::write(&file, "{").unwrap();
            let private = std::os::unix::fs::PermissionsExt::from_mode(0o600);
            std::fs::set_permissions(&file, private).unwrap();
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        })
        .await;
    assert!(matches!(handled, Err(Ended::Files(_))), "{handled:?}");
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_name_cannot_write_a_line_of_its_own() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let forged = "basic\n[other] Job other completed with result: Succeeded\u{1b}[2K";
    run_service(&tls, forged).await;
    let (_, run) = handle_all(&tls, &[job_request(&tls)]).await;
    assert_eq!(run.lines.count("\n"), 0);
    assert_eq!(run.lines.count("\u{1b}"), 0);
    assert!(run.lines.has("Running job: basic\\n[other]"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_hostile_job_request_is_refused_before_any_call() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    run_service(&tls, "basic").await;
    let good: Value = serde_json::from_str(&job_request(&tls).body).unwrap();
    let mut no_id = good.clone();
    no_id["runner_request_id"] = Value::Null;
    let mut no_url = good.clone();
    no_url["run_service_url"] = json!("");
    let mut plain = good.clone();
    plain["run_service_url"] = json!("http://run.example.com/");
    let not_json = message(json!({ "messageType": "RunnerJobRequest", "body": "{\"runner" }));
    let messages = [
        not_json,
        job_request_with(&no_id),
        job_request_with(&no_url),
        job_request_with(&plain),
    ];
    let (nexts, run) = handle_all(&tls, &messages).await;
    assert_eq!(
        nexts,
        [Next::Listen, Next::Listen, Next::Listen, Next::Listen]
    );
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 0);
    assert_eq!(run.lines.count("error: Cannot read the job request"), 3);
    assert!(
        run.lines
            .has("error: Caught exception from acquiring job message")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_request_stops_the_loop() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let (nexts, _) = handle_all(&tls, &[message(fixture_body(SHUTDOWN))]).await;
    assert_eq!(nexts, [Next::Shutdown]);
}

#[tokio::test(flavor = "current_thread")]
async fn message_types_compare_without_case_but_the_two_newest() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let typed = |kind: &str| message(json!({ "messageId": 2, "messageType": kind, "body": "" }));
    let messages = [typed("forcetokenrefresh"), typed("RUNNERSHUTDOWN")];
    let (nexts, run) = handle_all(&tls, &messages).await;
    // Runner.cs:783 uses OrdinalIgnoreCase, :791 compares exactly.
    assert_eq!(nexts, [Next::Listen, Next::Shutdown]);
    assert!(run.lines.has("unsupported message type forcetokenrefresh."));
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_refresh_request_gets_a_new_token_for_the_next_call() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(
        &tls,
        "POST",
        "/acknowledge",
        ResponseTemplate::new(200),
        100,
    )
    .await;
    let refresh = message(fixture_body(FORCE_TOKEN_REFRESH));
    let ((), _) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap();
        let mut throttle = AcquireThrottle::default();
        handle_and_run(listener, &refresh, &mut throttle)
            .await
            .unwrap();
        listener.acknowledge("request").await.unwrap();
    })
    .await;
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_runner_config_refresh_restarts_the_session() {
    // Runner.cs:808-816: restartSessionPending for the "runner" type.
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let refresh = |config_type: &str| {
        let body = json!({ "configType": config_type, "runnerQualifiedId": "x" });
        message(json!({ "messageType": "RunnerRefreshConfig", "body": body.to_string() }))
    };
    let (nexts, _) = handle_all(&tls, &[refresh("Runner"), refresh("credentials")]).await;
    assert_eq!(nexts, [Next::RestartSession, Next::Listen]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_config_refresh_request_goes_to_the_config_updater() {
    // Runner.cs:796-800: the type compares with case, the message goes to
    // the updater and the loop listens on. The updater has its own tests.
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let fixture = message(fixture_body(REFRESH_CONFIG));
    let not_json = message(json!({ "messageType": "RunnerRefreshConfig", "body": "[1]" }));
    let other_case =
        message(json!({ "messageId": 4, "messageType": "runnerRefreshConfig", "body": "{}" }));
    let (nexts, run) = handle_all(&tls, &[fixture, not_json, other_case]).await;
    assert_eq!(nexts, [Next::Listen, Next::Listen, Next::Listen]);
    assert!(
        run.lines
            .has("Received RunnerRefreshConfigMessage for 'example-config' config file")
    );
    assert!(
        run.lines.has(
            "error: Cannot read the RunnerRefreshConfig message: its body is not a JSON object."
        )
    );
    assert!(
        run.lines
            .has("error: Received message 4 with unsupported message type runnerRefreshConfig.")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_unknown_message_type_is_reported_and_skipped() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let unknown = message(json!({ "messageId": 9, "messageType": "Made\nUp", "body": "" }));
    let migration = message(fixture_body(BROKER_MIGRATION));
    let (nexts, run) = handle_all(&tls, &[unknown, migration]).await;
    assert_eq!(nexts, [Next::Listen, Next::Listen]);
    // Runner.cs:820.
    assert!(
        run.lines
            .has("error: Received message 9 with unsupported message type Made\\nUp.")
    );
    assert!(run.lines.has("unsupported message type BrokerMigration."));
}

/// A run service whose renews answer `renews` in order, each the number of
/// times beside it, and whose completion answers after `held`.
async fn held_job(tls: &TlsMock, renews: Vec<(ResponseTemplate, u64)>, held: Duration) {
    session_and_token(tls).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let job = json_answer(200, &job_message(tls, "basic"));
    mount(tls, "POST", "/run/acquirejob", job, 1).await;
    for (answer, times) in renews {
        mount(tls, "POST", "/job/renewjob", answer, times).await;
    }
    let completed = ResponseTemplate::new(204).set_delay(held);
    mount(tls, "POST", "/job/completejob", completed, 1).await;
}

/// Handles the job request with jobs that renew their lock every 100 ms.
async fn run_renewing(tls: &TlsMock) -> Run {
    let settings = JobSettings {
        renew_interval: Duration::from_millis(100),
        ..no_results()
    };
    let message = job_request(tls);
    let registration = registration(tls, false);
    let host = hosting(settings);
    let (next, run) = with_host(
        tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    assert_eq!(next.unwrap(), Next::Listen);
    run
}

async fn renews(tls: &TlsMock) -> usize {
    requests(tls, "POST", "/job/renewjob").await.len()
}

#[tokio::test(flavor = "current_thread")]
async fn the_lock_is_renewed_while_the_job_runs_and_not_after_it() {
    // JobDispatcher.cs:756-775: renew, then again after each interval, until
    // the job ends and lockRenewalTokenSource is cancelled (:592-597).
    let tls = TlsMock::start().await;
    held_job(&tls, vec![(renewed(), 100)], Duration::from_millis(600)).await;
    let run = run_renewing(&tls).await;
    let renewed = renews(&tls).await;
    assert!(renewed >= 3, "{renewed}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(renews(&tls).await, renewed);
    assert!(run.lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_the_run_service_loses_while_it_runs_ends_as_abandoned() {
    // JobDispatcher.cs:778-783: a 404 stops the renew at once; :612-615 and
    // :700-702: the job then ends with result Abandoned.
    let tls = TlsMock::start().await;
    let answers = vec![(renewed_for_long(), 1), (renew_gone(), 100)];
    held_job(&tls, answers, Duration::from_millis(600)).await;
    let run = run_renewing(&tls).await;
    assert_eq!(renews(&tls).await, 2);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert!(run.lines.has("Job basic completed with result: Abandoned"));
    assert!(!run.lines.has("completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_renew_that_fails_after_the_lock_and_its_grace_ends_the_job_as_abandoned() {
    // renewed() answers a lockedUntil more than five minutes ago, so the
    // first failed renew, RetryRequest's five calls, is not tried again.
    let tls = TlsMock::start().await;
    let answers = vec![(renewed(), 1), (ResponseTemplate::new(500), 100)];
    held_job(&tls, answers, Duration::from_millis(600)).await;
    let run = run_renewing(&tls).await;
    assert_eq!(renews(&tls).await, 1 + 5);
    assert!(run.lines.has("Job basic completed with result: Abandoned"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_renew_within_the_lock_is_tried_again_and_the_job_goes_on() {
    let tls = TlsMock::start().await;
    let answers = vec![
        (renewed_for_long(), 1),
        (ResponseTemplate::new(500), 5),
        (renewed(), 100),
    ];
    held_job(&tls, answers, Duration::from_millis(600)).await;
    let run = run_renewing(&tls).await;
    // The first renew, one failed RenewJobAsync, and a renew that succeeded.
    assert!(renews(&tls).await > 1 + 5, "{}", renews(&tls).await);
    assert!(run.lines.has("Job basic completed with result: Failed"));
}

/// Handles the job request with one job slot, which `beside` gets taken,
/// and runs the job beside `beside`, which also gets the job's cancel. The
/// job's end drops `beside`; an end of `beside` leaves the job running.
async fn run_beside(tls: &TlsMock, beside: impl AsyncFnOnce(Slot<'_>, watch::Sender<bool>)) -> Run {
    let settings = JobSettings {
        renew_interval: Duration::from_millis(100),
        slots: Slots::new(1),
        ..no_results()
    };
    let message = job_request(tls);
    let registration = registration(tls, false);
    let host = hosting(settings);
    let (next, run) = with_host(
        tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            let inputs = listener.job_inputs();
            let taken = inputs.settings.slots.take().await.unwrap();
            let mut dispatcher = Dispatcher::new(listener.busy());
            let mut throttle = AcquireThrottle::default();
            let next = handle(listener, &message, &mut throttle, &mut dispatcher).await;
            let job = dispatcher.take_acquired().unwrap();
            let (cancel, cancelled) = watch::channel(false);
            let mut running = Box::pin(run(listener.job_inputs(), job, cancelled));
            let both = async {
                tokio::select! {
                    ran = &mut running => ran,
                    () = beside(taken, cancel) => running.await,
                }
            };
            let ran = tokio::time::timeout(TEST_LIMIT, both).await;
            ran.expect("the job did not end").unwrap();
            next
        },
    )
    .await;
    assert_eq!(next.unwrap(), Next::Listen);
    run
}

async fn completions(tls: &TlsMock) -> usize {
    requests(tls, "POST", "/job/completejob").await.len()
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_beyond_the_limit_renews_its_lock_while_it_waits_for_a_slot() {
    // plan.md 2.7-4: a job acquired beyond max_concurrent_jobs keeps its
    // lock renewed and starts no work until a slot is free.
    let tls = TlsMock::start().await;
    held_job(&tls, vec![(renewed(), 100)], Duration::ZERO).await;
    let during = Cell::new((0, 0));
    let run = run_beside(&tls, async |taken, _cancel| {
        tokio::time::sleep(Duration::from_millis(450)).await;
        during.set((renews(&tls).await, completions(&tls).await));
        drop(taken);
    })
    .await;
    let (renewed, completed) = during.get();
    assert!(renewed >= 3, "{renewed}");
    assert_eq!(completed, 0);
    assert_eq!(completions(&tls).await, 1);
    assert!(run.lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_cancelled_while_it_waits_for_a_slot_ends_without_a_completion() {
    // plan.md 2.7-4: no worker has started, so the cancel ends the job as
    // the cancel during the first renew does (JobDispatcher.cs:407-417).
    let tls = TlsMock::start().await;
    held_job(&tls, vec![(renewed(), 100)], Duration::ZERO).await;
    let run = run_beside(&tls, async |_taken, cancel| {
        tokio::time::sleep(Duration::from_millis(250)).await;
        cancel.send_replace(true);
        std::future::pending::<()>().await;
    })
    .await;
    assert!(renews(&tls).await >= 2, "{}", renews(&tls).await);
    assert_eq!(completions(&tls).await, 0);
    assert!(!run.lines.has("completed with result"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_lock_is_lost_while_it_waits_for_a_slot_ends_as_abandoned() {
    // plan.md 2.7-4: the lost lock ends the job with result Abandoned
    // (JobDispatcher.cs:612-615, :700-702); no worker ran, so nothing is
    // completed.
    let tls = TlsMock::start().await;
    let answers = vec![(renewed_for_long(), 1), (renew_gone(), 100)];
    held_job(&tls, answers, Duration::ZERO).await;
    let run = run_beside(&tls, async |_taken, _cancel| {
        std::future::pending::<()>().await;
    })
    .await;
    assert_eq!(renews(&tls).await, 2);
    assert_eq!(completions(&tls).await, 0);
    assert!(run.lines.has("Job basic completed with result: Abandoned"));
}

#[test]
fn a_failed_renew_waits_longer_after_its_fifth_error_in_a_row() {
    // JobDispatcher.cs:793, :822-830: encounteringError counts up first.
    for errors in 1..=5 {
        assert_eq!(renew_wait_ms(errors), 5_000..15_000, "{errors}");
    }
    for errors in [6, 7, u32::MAX] {
        assert_eq!(renew_wait_ms(errors), 15_000..30_000, "{errors}");
    }
}

#[test]
fn a_failed_renew_is_tried_again_until_five_minutes_after_the_lock() {
    // JobDispatcher.cs:806-812: remainingTime = lockedUntil + 5 min - now,
    // tried again only while it is above zero.
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let at = |seconds_ago: u64| Locked(Some(now - Duration::from_secs(seconds_ago)));
    assert!(may_retry(&at(299), now));
    assert!(!may_retry(&at(300), now));
    assert!(!may_retry(&at(301), now));
    let later = Locked(Some(now + Duration::from_secs(3_600)));
    assert!(may_retry(&later, now));
    // A missing lockedUntil is DateTime.MinValue: the lock is long over.
    assert!(!may_retry(&Locked(None), now));
}
