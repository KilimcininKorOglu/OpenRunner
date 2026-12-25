// The test of a container job is left out on Windows, so its helpers have no
// user there.
#![cfg_attr(windows, allow(dead_code))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use openrunner_protocol::broker::Message;
use openrunner_protocol::vss;
use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tokio::task::LocalSet;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::gate::Gate;
use crate::gate::tests::limited_to;
use crate::history::{History, Limits, Verdict};
use crate::job::tests::{RESULTS_ENDPOINT, job_message, job_request, renew_gone, renewed};
use crate::listener::Host;
use crate::listener::tests::{
    Lines, RUNNER_NOT_FOUND, SESSION_A, TEST_LIMIT, bearer, fixture_body, host, hosting,
    json_answer, mount, no_files, no_results, query, registration, requests, session_answer,
    token_answer,
};
use crate::live::Link;
use crate::registration::{
    CREDENTIALS_FILE, RSA_PARAMS_FILE, RUNNER_FILE, Registration, RegistrationDir, invalid,
};
use crate::roster::{Service, serve_all};
use crate::setup::JobSettings;

const SHUTDOWN: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-200-RunnerShutdown.json");
const DEPROVISIONED: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json"
);

pub(crate) fn no_wait(_: Duration) -> Duration {
    Duration::ZERO
}

/// Serves the registration of `tls` with `ephemeral` and no directory;
/// `stop` gets the shutdown sender once the listener runs.
async fn serve_one(
    tls: &TlsMock,
    ephemeral: bool,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> (u8, Lines) {
    serve_from(tls, ephemeral, None, stop).await
}

/// [`serve_one`] for a registration whose files are in `dir`.
async fn serve_from(
    tls: &TlsMock,
    ephemeral: bool,
    dir: Option<&Path>,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> (u8, Lines) {
    let lines = Lines::default();
    let mut registration = registration(tls, false);
    registration.settings.options.ephemeral = ephemeral;
    let store = dir.map_or_else(no_files, |dir| ConfigStore::Dir(dir.to_path_buf()));
    let code = serve_with(tls, &registration, store, lines.clone(), stop).await;
    (code, lines)
}

/// Serves `registration` with its files in `store`, writing to `output`.
async fn serve_with<O: Output + Clone + 'static>(
    tls: &TlsMock,
    registration: &Registration,
    store: ConfigStore,
    output: O,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> u8 {
    serve_hosting(tls, (registration, store), host(), output, stop).await
}

/// [`serve_with`] whose jobs run with `jobs`.
async fn serve_hosting<O: Output + Clone + 'static>(
    tls: &TlsMock,
    registered: (&Registration, ConfigStore),
    jobs: Host,
    output: O,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> u8 {
    let exit = serve_signalled(tls, registered, jobs, output, async |shutdown, _drain| {
        stop(shutdown).await;
    })
    .await;
    assert!(!exit.drained, "no drain came");
    exit.code
}

/// Serves the registration of `tls` with no directory; `signal` gets the
/// shutdown and the drain sender once the listener runs.
async fn serve_draining(
    tls: &TlsMock,
    ephemeral: bool,
    signal: impl AsyncFnOnce(watch::Sender<bool>, watch::Sender<bool>),
) -> (Exit, Lines) {
    let lines = Lines::default();
    let mut registration = registration(tls, false);
    registration.settings.options.ephemeral = ephemeral;
    let registered = (&registration, no_files());
    let exit = serve_signalled(tls, registered, host(), lines.clone(), signal).await;
    (exit, lines)
}

/// [`serve_hosting`] whose `signal` gets the drain sender too.
async fn serve_signalled<O: Output + Clone + 'static>(
    tls: &TlsMock,
    (registration, store): (&Registration, ConfigStore),
    jobs: Host,
    output: O,
    signal: impl AsyncFnOnce(watch::Sender<bool>, watch::Sender<bool>),
) -> Exit {
    let listener = Listener::new(
        tls.trusting_client(),
        vss::CONNECTION,
        registration,
        store,
        jobs,
        output,
        no_wait as fn(Duration) -> Duration,
    )
    .unwrap();
    let (stop, shutdown) = watch::channel(false);
    let (start_drain, drain) = watch::channel(false);
    let both = async {
        // On the heap, as `spawn_local` puts it under `serve_all`.
        let mut serving = Box::pin(serve(listener, Signals::new(shutdown, drain)));
        tokio::select! {
            exit = &mut serving => exit,
            () = signal(stop, start_drain) => serving.await,
        }
    };
    // The job runs in a task of its own, as under `serve_all`.
    LocalSet::new()
        .run_until(tokio::time::timeout(TEST_LIMIT, both))
        .await
        .expect("serve did not stop")
}

/// Sends the stop once the first poll has reached the broker.
async fn stop_while_polling(tls: &TlsMock, sender: watch::Sender<bool>) {
    while requests(tls, "GET", "/message").await.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sender.send_replace(true);
}

/// Keeps the sender, so no stop comes.
async fn never_stop(sender: watch::Sender<bool>) {
    let _keep = sender;
    std::future::pending::<()>().await;
}

async fn session_and_token(tls: &TlsMock) {
    mount(tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(tls, "POST", "/session", session_answer(SESSION_A), 1).await;
}

async fn delete_answer(tls: &TlsMock, status: u16) {
    Mock::given(method("DELETE"))
        .and(path("/session"))
        .respond_with(ResponseTemplate::new(status))
        .mount(tls.server())
        .await;
}

pub(crate) fn held_poll() -> ResponseTemplate {
    // Longer than the test may run, like the broker's 65 s long poll.
    ResponseTemplate::new(202).set_delay(Duration::from_secs(60))
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_during_a_held_poll_deletes_the_session_once() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let deletes = requests(&tls, "DELETE", "/session").await;
    assert_eq!(deletes.len(), 1);
    assert_eq!(query(&deletes[0], "sessionId"), SESSION_A);
    assert!(lines.has("Current runner version: '3.0.0'"));
    assert!(lines.has("Listening for Jobs"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_runner_ends_with_success_and_keeps_its_session() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_deprovisioned_runner_deletes_its_session_and_ends_with_success() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(400, &fixture_body(DEPROVISIONED));
    mount(&tls, "GET", "/message", gone, 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_delete_fails_the_runner() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 500).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: Failed to delete the session"));
}

#[tokio::test(flavor = "current_thread")]
async fn an_ephemeral_runner_ignores_a_failed_delete() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 500).await;
    let (code, lines) = serve_one(&tls, true, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    assert!(!lines.has("error:"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_conflict_ends_with_its_own_code() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(409), 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SESSION_CONFLICT);
    // No session was opened, so none is deleted.
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_request_ends_with_success_and_keeps_the_session() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let shutdown = json_answer(200, &fixture_body(SHUTDOWN));
    mount(&tls, "GET", "/message", shutdown, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    // The session stays and the process ends with success.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 0);
}

/// The paths of the received requests, in the order they came.
const SESSION_C: &str = "2b3c4d5e-6f7a-4b8c-9d0e-1f2a3b4c5d6e";

/// A `RunnerRefreshConfig` message for `config_type`.
fn refresh_message(config_type: &str) -> ResponseTemplate {
    let body = json!({
        "runnerQualifiedId": "/example-org/example-repo/runners/7",
        "configType": config_type,
        "serviceType": "pipelines",
        "configRefreshURL": "https://example.com/config"
    });
    let message = json!({
        "messageId": 1,
        "messageType": "RunnerRefreshConfig",
        "body": body.to_string()
    });
    json_answer(200, &message)
}

/// The broker calls in the order they came, without the token requests.
async fn broker_calls(tls: &TlsMock) -> Vec<String> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() != "/token")
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

/// Sends the stop once `count` polls have reached the broker.
async fn stop_after_polls(tls: &TlsMock, count: usize, sender: watch::Sender<bool>) {
    while requests(tls, "GET", "/message").await.len() < count {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sender.send_replace(true);
}

#[tokio::test(flavor = "current_thread")]
async fn a_runner_refresh_deletes_the_session_and_opens_a_new_one() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_C), 1).await;
    mount(&tls, "GET", "/message", refresh_message("Runner"), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        stop_after_polls(&tls, 2, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let calls = [
        "POST /session",
        "GET /message",
        "DELETE /session",
        "POST /session",
        "GET /message",
        "DELETE /session",
    ];
    assert_eq!(broker_calls(&tls).await, calls);
    let deleted: Vec<String> = requests(&tls, "DELETE", "/session")
        .await
        .iter()
        .map(|request| query(request, "sessionId"))
        .collect();
    assert_eq!(deleted, [SESSION_A, SESSION_C]);
    assert_eq!(
        query(&requests(&tls, "GET", "/message").await[1], "sessionId"),
        SESSION_C
    );
    // A new run writes its lines again.
    assert_eq!(lines.count("Listening for Jobs"), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_credentials_refresh_keeps_the_session() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", refresh_message("credentials"), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| {
        stop_after_polls(&tls, 2, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let calls = [
        "POST /session",
        "GET /message",
        "GET /message",
        "DELETE /session",
    ];
    assert_eq!(broker_calls(&tls).await, calls);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_delete_before_the_restart_fails_the_runner() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", refresh_message("runner"), 1).await;
    delete_answer(&tls, 500).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: Failed to delete the session: "));
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_during_the_restart_opens_no_session_and_deletes_none_twice() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", refresh_message("runner"), 1).await;
    let slow = ResponseTemplate::new(204).set_delay(Duration::from_millis(300));
    Mock::given(method("DELETE"))
        .and(path("/session"))
        .respond_with(slow)
        .mount(tls.server())
        .await;
    let (code, _) = serve_one(&tls, false, async |sender| {
        while requests(&tls, "DELETE", "/session").await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
    let calls = ["POST /session", "GET /message", "DELETE /session"];
    assert_eq!(broker_calls(&tls).await, calls);
}

#[tokio::test(flavor = "current_thread")]
async fn unreadable_migrated_credentials_fail_the_runner_with_a_line() {
    // Loading the credentials fails and ends the run.
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let (_data, dir) = registration_dir(&tls);
    let file = dir.join(".credentials_migrated");
    std::fs::write(&file, "{").unwrap();
    let private = crate::test_files::PermissionsExt::from_mode(0o600);
    std::fs::set_permissions(&file, private).unwrap();
    let (code, lines) = serve_from(&tls, false, Some(&dir), async |sender| {
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: cannot read the credentials: "));
    assert!(tls.server().received_requests().await.unwrap().is_empty());
}

pub(crate) async fn arrivals(tls: &TlsMock) -> Vec<String> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

/// Waits until `count` requests `verb route` have reached `tls`.
pub(crate) async fn until_received(tls: &TlsMock, verb: &str, route: &str, count: usize) {
    while requests(tls, verb, route).await.len() < count {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The `status` query of each `verb route` request, in order.
pub(crate) async fn statuses(tls: &TlsMock, verb: &str, route: &str) -> Vec<String> {
    let received = requests(tls, verb, route).await;
    received
        .iter()
        .map(|request| query(request, "status"))
        .collect()
}

/// A broker that hands out the recorded job request once, then holds the
/// polls; the run service hands out, renews and completes the job. The
/// test mounts the acknowledge.
async fn one_job(tls: &TlsMock) {
    job_without_acknowledge(tls, renewed(), ResponseTemplate::new(204)).await;
    delete_answer(tls, 204).await;
}

/// A job request, its acknowledge and acquire, and a run service whose
/// renew answers as `renew` and whose complete answers as `complete`.
async fn job_with(tls: &TlsMock, renew: ResponseTemplate, complete: ResponseTemplate) {
    job_without_acknowledge(tls, renew, complete).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 100).await;
}

/// [`job_with`] whose acknowledge the test mounts.
async fn job_without_acknowledge(
    tls: &TlsMock,
    renew: ResponseTemplate,
    complete: ResponseTemplate,
) {
    session_and_token(tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(tls)));
    mount(tls, "GET", "/message", job, 1).await;
    mount(tls, "GET", "/message", held_poll(), 100).await;
    run_service_with(tls, renew, complete).await;
}

/// A run service that hands out the job, renews it as `renew` and
/// completes it as `complete`.
pub(crate) async fn run_service_with(
    tls: &TlsMock,
    renew: ResponseTemplate,
    complete: ResponseTemplate,
) {
    let acquired = json_answer(200, &job_message(tls, "basic"));
    mount(tls, "POST", "/run/acquirejob", acquired, 100).await;
    mount(tls, "POST", "/job/renewjob", renew, 100).await;
    mount(tls, "POST", "/job/completejob", complete, 100).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_during_the_first_renew_cancels_the_job_without_completing_it() {
    let tls = TlsMock::start().await;
    let held_renew = renewed().set_delay(Duration::from_secs(60));
    job_with(&tls, held_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        sender.send_replace(true);
    })
    .await;
    // The cancel ends the wait for the first renew; a run service job is
    // not completed by the listener. The shutdown waits for it, then the
    // session goes.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 0);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
    assert!(lines.has("Running job: basic"));
    assert!(!lines.has("completed with result"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_while_the_job_completes_waits_for_it_before_the_session_is_deleted() {
    let tls = TlsMock::start().await;
    let late = Duration::from_millis(500);
    let slow_complete = ResponseTemplate::new(204).set_delay(late);
    job_with(&tls, renewed(), slow_complete).await;
    // The delete answers late too, so the stop below sees it arrive.
    let slow_delete = ResponseTemplate::new(204).set_delay(Duration::from_millis(300));
    mount(&tls, "DELETE", "/session", slow_delete, 1).await;
    let waited = std::cell::Cell::new(Duration::ZERO);
    let (code, lines) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "POST", "/job/completejob", 1).await;
        let stopped = std::time::Instant::now();
        sender.send_replace(true);
        until_received(&tls, "DELETE", "/session", 1).await;
        waited.set(stopped.elapsed());
    })
    .await;
    // The shutdown waits for the job without a limit; the session goes
    // after it.
    assert_eq!(code, SUCCESS);
    // Without the wait, the delete would come within milliseconds.
    assert!(waited.get() >= Duration::from_millis(400), "{waited:?}");
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    // The stop came after the completion was sent.
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "failed");
    assert!(lines.has("Job basic completed with result: Failed"));
}

const STEPS_UPDATE: &str =
    "/results/twirp/github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate";

/// A job request and its acknowledge, and a run service whose job names a
/// results service on `tls`; the steps update answers after `held`, so the
/// job runs that long. The test mounts the polls after the job request.
async fn job_with_results(tls: &TlsMock, held: Duration) {
    job_with_renews(tls, held, vec![(renewed(), 100)]).await;
}

/// [`job_with_results`] whose renews answer `renews` in order, each the
/// number of times beside it.
async fn job_with_renews(tls: &TlsMock, held: Duration, renews: Vec<(ResponseTemplate, u64)>) {
    session_and_token(tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(tls)));
    mount(tls, "GET", "/message", job, 1).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 100).await;
    let mut body = job_message(tls, "basic");
    body["variables"][RESULTS_ENDPOINT] = json!({ "value": tls.url("/results/") });
    mount(tls, "POST", "/run/acquirejob", json_answer(200, &body), 100).await;
    for (answer, times) in renews {
        mount(tls, "POST", "/job/renewjob", answer, times).await;
    }
    let completed = ResponseTemplate::new(204);
    mount(tls, "POST", "/job/completejob", completed, 100).await;
    let update = json_answer(200, &json!({ "ok": true })).set_delay(held);
    mount(tls, "POST", STEPS_UPDATE, update, 100).await;
    delete_answer(tls, 204).await;
}

/// Serves the registration of `tls` with job block files under `root` and
/// jobs that renew their lock every 100 ms.
async fn serve_jobs(
    tls: &TlsMock,
    root: &Path,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> (u8, Lines) {
    let lines = Lines::default();
    let jobs = hosting(JobSettings {
        pages: root.join("pages"),
        renew_interval: Duration::from_millis(100),
        ..no_results()
    });
    let registration = registration(tls, false);
    let code = serve_hosting(tls, (&registration, no_files()), jobs, lines.clone(), stop).await;
    (code, lines)
}

/// The body of the one `completejob` request.
async fn completion(tls: &TlsMock) -> Value {
    let completes = requests(tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    serde_json::from_slice(&completes[0].body).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_signal_while_the_job_runs_fails_it_without_an_annotation() {
    let tls = TlsMock::start().await;
    job_with_results(&tls, Duration::from_millis(500)).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    let root = tempfile::TempDir::new().unwrap();
    let (code, lines) = serve_jobs(&tls, root.path(), async |sender| {
        until_received(&tls, "POST", STEPS_UPDATE, 1).await;
        sender.send_replace(true);
    })
    .await;
    // A shutdown of the process sends the worker RunnerShutdown, which
    // fails the job. The shutdown issue goes to the job log; job
    // annotations are sent only with `actions_send_job_level_annotations`.
    assert_eq!(code, SUCCESS);
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_signal_after_the_lock_is_lost_leaves_the_job_canceled() {
    let tls = TlsMock::start().await;
    let renews = vec![(renewed(), 1), (renew_gone(), 100)];
    job_with_renews(&tls, Duration::from_millis(1500), renews).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    let root = tempfile::TempDir::new().unwrap();
    let (code, lines) = serve_jobs(&tls, root.path(), async |sender| {
        until_received(&tls, "POST", "/job/renewjob", 2).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        sender.send_replace(true);
    })
    .await;
    // The lost lock sends the worker a cancel first; the later shutdown
    // sends nothing more.
    assert_eq!(code, SUCCESS);
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "canceled");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Abandoned"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_lost_after_a_stop_signal_leaves_the_job_failed() {
    let tls = TlsMock::start().await;
    let gone_later = renew_gone().set_delay(Duration::from_millis(600));
    let renews = vec![(renewed(), 1), (gone_later, 100)];
    job_with_renews(&tls, Duration::from_millis(1500), renews).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    let root = tempfile::TempDir::new().unwrap();
    let (code, lines) = serve_jobs(&tls, root.path(), async |sender| {
        // The renew that finds no job is on its way.
        until_received(&tls, "POST", "/job/renewjob", 2).await;
        sender.send_replace(true);
    })
    .await;
    // The shutdown sends the worker RunnerShutdown first; the lock lost
    // after it sends nothing more.
    assert_eq!(code, SUCCESS);
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_message_while_the_job_runs_cancels_it() {
    let tls = TlsMock::start().await;
    job_with_results(&tls, Duration::from_millis(900)).await;
    // The message comes while the steps update is held.
    let late = json_answer(200, &fixture_body(SHUTDOWN)).set_delay(Duration::from_millis(300));
    mount(&tls, "GET", "/message", late, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    let root = tempfile::TempDir::new().unwrap();
    let (code, lines) =
        serve_jobs(&tls, root.path(), async |sender| never_stop(sender).await).await;
    // The run ends without a shutdown of the process, so the job shutdown
    // sends the worker a cancel.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", STEPS_UPDATE).await.len(), 1);
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "canceled");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_polls_busy_during_its_job_and_stops_after_it() {
    let tls = TlsMock::start().await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    job_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, true, async |sender| never_stop(sender).await).await;
    // The poll goes on while the job runs, with the Busy status; the end of
    // the job ends the process with success.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(statuses(&tls, "GET", "/message").await, ["Online", "Busy"]);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_takes_no_second_job_while_its_first_runs() {
    let tls = TlsMock::start().await;
    // With the one of `job_with`, the broker hands out the job twice.
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    job_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, true, async |sender| never_stop(sender).await).await;
    // Once a one-time registration has its job, the next job request is
    // skipped.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/acknowledge").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_whose_job_is_gone_stops_before_the_acquire() {
    let tls = TlsMock::start().await;
    one_job(&tls).await;
    let gone = json_answer(
        404,
        &json!({
            "source": "actions-broker-listener",
            "errorKind": "AcknowledgeJobNotFound",
            "statusCode": 404,
            "errorMessage": "Assigned job no longer exists",
        }),
    );
    mount(&tls, "POST", "/acknowledge", gone, 1).await;
    let (code, _) = serve_one(&tls, true, async |sender| never_stop(sender).await).await;
    // Success, no acquire.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 0);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_listens_on_after_a_skipped_job() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    mount(
        &tls,
        "POST",
        "/run/acquirejob",
        ResponseTemplate::new(409),
        1,
    )
    .await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, true, async |sender| {
        while requests(&tls, "GET", "/message").await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sender.send_replace(true);
    })
    .await;
    // A skipped job is no dispatched job.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "GET", "/message").await.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn the_poll_held_while_a_job_runs_is_sent_again_as_online_when_it_ends() {
    let tls = TlsMock::start().await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    job_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| {
        stop_after_polls(&tls, 3, sender).await;
    })
    .await;
    // The job status event cancels the poll in flight, and the next one
    // carries the new status.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    let expected = ["Online", "Busy", "Online"];
    assert_eq!(statuses(&tls, "GET", "/message").await, expected);
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_job_is_acknowledged_as_busy_and_cancels_the_first() {
    let tls = TlsMock::start().await;
    // With the one of `job_with`, the broker hands out the job twice.
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    job_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "POST", "/job/completejob", 1).await;
        stop_after_polls(&tls, 4, sender).await;
    })
    .await;
    // The acknowledge reports the status. The second job cancels the
    // first, still in its first renew, and waits for it; only the second
    // completes.
    assert_eq!(code, SUCCESS);
    let acknowledged = statuses(&tls, "POST", "/acknowledge").await;
    assert_eq!(acknowledged, ["Online", "Busy"]);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(lines.count("Running job: basic"), 2);
    assert_eq!(lines.count("completed with result"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_runner_refresh_during_a_job_restarts_the_session_after_it() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_C), 1).await;
    // The job, the refresh, a poll held while the job runs, then a message
    // the loop reads after the job.
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    mount(&tls, "GET", "/message", refresh_message("Runner"), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    let other = json!({ "messageId": 2, "messageType": "Other", "body": "" });
    mount(&tls, "GET", "/message", json_answer(200, &other), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    run_service_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "DELETE", "/session", 1).await;
        stop_after_polls(&tls, 5, sender).await;
    })
    .await;
    // The pending restart waits until no job runs.
    assert_eq!(code, SUCCESS);
    let order = arrivals(&tls).await;
    let at = |call: &str| order.iter().position(|seen| seen == call);
    let (completed, deleted) = (at("POST /job/completejob"), at("DELETE /session"));
    assert!(completed.is_some() && completed < deleted, "{order:?}");
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_ends_while_a_message_is_handled_lets_the_pending_restart_go_at_once() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_C), 1).await;
    // The job, the refresh, then a second job request whose acquire answers
    // after the first job has ended.
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job.clone(), 1).await;
    mount(&tls, "GET", "/message", refresh_message("Runner"), 1).await;
    mount(&tls, "GET", "/message", job, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 2).await;
    let acquired = json_answer(200, &job_message(&tls, "basic"));
    mount(&tls, "POST", "/run/acquirejob", acquired, 1).await;
    let late_refusal = ResponseTemplate::new(409).set_delay(Duration::from_millis(600));
    mount(&tls, "POST", "/run/acquirejob", late_refusal, 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    mount(&tls, "POST", "/job/renewjob", slow_renew, 1).await;
    mount(
        &tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        1,
    )
    .await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "DELETE", "/session", 1).await;
        stop_after_polls(&tls, 4, sender).await;
    })
    .await;
    // At the top of the loop no job runs, so the session restarts before
    // the next read.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 2);
    let polls = requests(&tls, "GET", "/message").await;
    assert_eq!(polls.len(), 4);
    assert_eq!(query(&polls[3], "sessionId"), SESSION_C);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_whose_job_ends_while_a_message_is_handled_stops() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    mount(&tls, "GET", "/message", refresh_message("credentials"), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(300));
    run_service_with(&tls, slow_renew, ResponseTemplate::new(204)).await;
    // The service has no new file, and it
    // answers after the job has ended.
    let unchanged =
        json_answer(200, &json!({ "count": 0, "value": "" })).set_delay(Duration::from_millis(900));
    let refresh = "/pipelines/_apis/distributedtask/agents/7/runnerconfigrefresh/credentials";
    mount(&tls, "POST", refresh, unchanged, 1).await;
    delete_answer(&tls, 204).await;
    let mut registration = registration(&tls, false);
    registration.settings.server_url = Some(tls.url("/pipelines/"));
    registration.settings.options.ephemeral = true;
    let (_data, dir) = saved(&registration);
    let store = ConfigStore::Dir(dir.clone());
    let code = serve_with(
        &tls,
        &registration,
        store,
        Lines::default(),
        async |sender| {
            // A registration that went on would poll again.
            stop_after_polls(&tls, 3, sender).await;
        },
    )
    .await;
    // The end of its job stops a one-time registration, which then deletes
    // its local configuration.
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "POST", refresh).await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(has_files(&dir), [false; 3]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_job_runs_only_once_the_first_has_ended() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 2).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 2).await;
    // The second job is acquired while the first is being completed.
    let acquired = json_answer(200, &job_message(&tls, "basic"));
    mount(&tls, "POST", "/run/acquirejob", acquired.clone(), 1).await;
    let late = acquired.set_delay(Duration::from_millis(300));
    mount(&tls, "POST", "/run/acquirejob", late, 1).await;
    mount(&tls, "POST", "/job/renewjob", renewed(), 2).await;
    let slow = ResponseTemplate::new(204).set_delay(Duration::from_millis(900));
    mount(&tls, "POST", "/job/completejob", slow, 1).await;
    let completed = ResponseTemplate::new(204);
    mount(&tls, "POST", "/job/completejob", completed, 1).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        until_received(&tls, "POST", "/job/completejob", 2).await;
        sender.send_replace(true);
    })
    .await;
    // A new job waits for the job before it, so the second starts after
    // the first has ended.
    assert_eq!(code, SUCCESS);
    let started = lines.positions("Running job: basic");
    let ended = lines.positions("completed with result");
    assert_eq!((started.len(), ended.len()), (2, 2));
    assert!(ended[0] < started[1], "{started:?} {ended:?}");
}

/// [`Lines`] that refuse every line containing `refused`.
#[derive(Clone)]
struct Refusing {
    lines: Lines,
    refused: &'static str,
}

impl Output for Refusing {
    fn line(&mut self, text: &str) -> std::io::Result<()> {
        if text.contains(self.refused) {
            return Err(std::io::Error::other("the output is closed"));
        }
        self.lines.line(text)
    }

    fn error(&mut self, text: &str) -> std::io::Result<()> {
        self.lines.error(text)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_cannot_write_its_lines_fails_the_runner_and_the_session_goes() {
    let tls = TlsMock::start().await;
    job_with(&tls, renewed(), ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let lines = Lines::default();
    let output = Refusing {
        lines: lines.clone(),
        refused: "Running job:",
    };
    let code = serve_with(
        &tls,
        &registration(&tls, false),
        no_files(),
        output,
        async |sender| {
            // A registration that went on would poll Online again after the
            // job.
            while !statuses(&tls, "GET", "/message")
                .await
                .iter()
                .skip(1)
                .any(|status| status == "Online")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            sender.send_replace(true);
        },
    )
    .await;
    // An error out of the message loop fails the process, and the session
    // is deleted after it.
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: the job could not finish: the output is closed"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_fails_after_a_stop_fails_the_runner_and_the_session_goes() {
    let tls = TlsMock::start().await;
    let slow_complete = ResponseTemplate::new(204).set_delay(Duration::from_millis(300));
    job_with(&tls, renewed(), slow_complete).await;
    delete_answer(&tls, 204).await;
    let lines = Lines::default();
    let output = Refusing {
        lines: lines.clone(),
        refused: "completed with result",
    };
    let code = serve_with(
        &tls,
        &registration(&tls, false),
        no_files(),
        output,
        async |sender| {
            until_received(&tls, "POST", "/job/completejob", 1).await;
            sender.send_replace(true);
        },
    )
    .await;
    // The shutdown waits for the job; its failure fails the process, and
    // the session is deleted after it.
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: the job could not finish: the output is closed"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

const CANCELLATION: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-200-JobCancellation.json");

/// The body of the recorded cancellation; it names another job than the
/// recorded `basic` job.
fn recorded_cancellation() -> Value {
    serde_json::from_str(fixture_body(CANCELLATION)["body"].as_str().unwrap()).unwrap()
}

/// The recorded cancellation body with a valid `timeout` value for tests
/// whose fixture replaced the timeout with a placeholder.
fn valid_cancellation() -> Value {
    let mut body = recorded_cancellation();
    body["timeout"] = json!("00:05:00");
    body
}

/// The recorded cancellation message with `body` as its body.
fn cancellation(body: &str) -> ResponseTemplate {
    let mut message = fixture_body(CANCELLATION);
    message["body"] = json!(body);
    json_answer(200, &message)
}

/// The id of the job the run service of `tls` hands out.
fn basic_job_id(tls: &TlsMock) -> String {
    job_message(tls, "basic")["jobId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The recorded job request, then `cancellation`, then held polls. The
/// first renew answers after 500 ms, so a job the cancellation misses is
/// completed before the poll goes back to `Online`.
async fn job_then(tls: &TlsMock, cancellation: ResponseTemplate) {
    session_and_token(tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(tls)));
    mount(tls, "GET", "/message", job, 1).await;
    mount(tls, "GET", "/message", cancellation, 1).await;
    mount(tls, "GET", "/message", held_poll(), 100).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let slow_renew = renewed().set_delay(Duration::from_millis(500));
    run_service_with(tls, slow_renew, ResponseTemplate::new(204)).await;
    delete_answer(tls, 204).await;
}

/// Sends the stop once a poll after the cancellation reports `Online`, that
/// is once the job has ended.
async fn stop_once_online_again(tls: &TlsMock, sender: watch::Sender<bool>) {
    while !statuses(tls, "GET", "/message")
        .await
        .iter()
        .skip(2)
        .any(|status| status == "Online")
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sender.send_replace(true);
}

/// Serves [`job_then`] with a cancellation of `body` until the job has
/// ended; returns the lines and the bodies of the completejob calls.
async fn served_with_cancellation(tls: &TlsMock, body: &str) -> (Lines, Vec<Value>) {
    job_then(tls, cancellation(body)).await;
    let (code, lines) = serve_one(tls, false, async |sender| {
        stop_once_online_again(tls, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let completes = requests(tls, "POST", "/job/completejob").await;
    let sent = completes
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    (lines, sent)
}

/// The job went on to its end: completed once as failed.
fn assert_completed_as_failed(sent: &[Value], lines: &Lines) {
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["conclusion"], "failed");
    assert!(lines.has("Job basic completed with result: Failed"));
}

const NOT_APPLIED: &str = "A job cancellation was not applied";

#[tokio::test(flavor = "current_thread")]
async fn a_cancellation_of_the_running_job_ends_it_without_completing_it() {
    let tls = TlsMock::start().await;
    // Ids are compared as values, so another form of the id
    // names the same job.
    let mut body = valid_cancellation();
    body["jobId"] = json!(format!("{{{}}}", basic_job_id(&tls).to_uppercase()));
    let (lines, sent) = served_with_cancellation(&tls, &body.to_string()).await;
    // The cancellation came on a Busy poll and ended the wait for the
    // first renew; the listener completes no run service job.
    assert_eq!(statuses(&tls, "GET", "/message").await[1], "Busy");
    assert_eq!(sent.len(), 0);
    assert!(lines.has("Running job: basic"));
    assert!(!lines.has("completed with result"));
    assert!(!lines.has(NOT_APPLIED));
    // The session stays until the stop, which came after the job ended.
    let order = arrivals(&tls).await;
    assert_eq!(order.last().map(String::as_str), Some("DELETE /session"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancellation_of_another_job_leaves_the_running_one() {
    let tls = TlsMock::start().await;
    let body = valid_cancellation();
    assert_ne!(body["jobId"].as_str(), Some(basic_job_id(&tls).as_str()));
    let (lines, sent) = served_with_cancellation(&tls, &body.to_string()).await;
    // An unknown job id is ignored.
    assert_completed_as_failed(&sent, &lines);
    assert!(!lines.has(NOT_APPLIED));
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancellation_without_a_job_id_leaves_the_running_job() {
    let tls = TlsMock::start().await;
    let mut body = valid_cancellation();
    body.as_object_mut().unwrap().remove("jobId").unwrap();
    let (lines, sent) = served_with_cancellation(&tls, &body.to_string()).await;
    // The id reads as the empty id, which names no running job.
    assert_completed_as_failed(&sent, &lines);
    assert!(!lines.has(NOT_APPLIED));
}

#[tokio::test(flavor = "current_thread")]
async fn an_unreadable_cancellation_is_reported_and_leaves_the_running_job() {
    let tls = TlsMock::start().await;
    let mut body = valid_cancellation();
    body["jobId"] = json!(7);
    let (lines, sent) = served_with_cancellation(&tls, &body.to_string()).await;
    // The message is reported once and the job goes on.
    assert_completed_as_failed(&sent, &lines);
    assert_eq!(lines.count(NOT_APPLIED), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_scrubbed_recorded_cancellation_is_reported_and_leaves_the_running_job() {
    let tls = TlsMock::start().await;
    let body = recorded_cancellation();
    let (lines, sent) = served_with_cancellation(&tls, &body.to_string()).await;
    assert_completed_as_failed(&sent, &lines);
    assert_eq!(lines.count(NOT_APPLIED), 1);
}

/// `answer` to the polls that come while `when` holds, at most `times` times.
async fn mount_poll_when(
    tls: &TlsMock,
    when: impl Fn() -> bool + Send + Sync + 'static,
    answer: ResponseTemplate,
    times: u64,
) {
    Mock::given(method("GET"))
        .and(path("/message"))
        .and(move |_: &wiremock::Request| when())
        .respond_with(answer)
        .up_to_n_times(times)
        .mount(tls.server())
        .await;
}

/// A container job whose cancellation comes once `ready` holds.
async fn mount_container_job_with_cancel(
    tls: &TlsMock,
    ready: impl Fn() -> bool + Clone + Send + Sync + 'static,
) {
    use crate::setup::tests::{JOB_BLOB, blobs, job_body};

    let mut body = job_body(tls);
    body["resources"]["endpoints"][0]["url"] = json!(tls.url("/job/"));
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000010",
        "type": "action",
        "condition": "false",
        "reference": { "type": "script" },
        "inputs": { "type": 2, "map": [{ "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "true" } }] }
    }]);
    session_and_token(tls).await;
    mount(
        tls,
        "GET",
        "/message",
        json_answer(200, &fixture_body_of(&job_request(tls))),
        1,
    )
    .await;
    let mut cancel = valid_cancellation();
    cancel["jobId"] = json!(basic_job_id(tls));
    let empty = ResponseTemplate::new(202).set_delay(Duration::from_millis(20));
    let waits = ready.clone();
    mount_poll_when(tls, move || !waits(), empty, 1000).await;
    mount_poll_when(tls, ready, cancellation(&cancel.to_string()), 1).await;
    mount(tls, "GET", "/message", held_poll(), 100).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 100).await;
    mount(tls, "POST", "/run/acquirejob", json_answer(200, &body), 100).await;
    mount(tls, "POST", "/job/renewjob", renewed(), 100).await;
    mount(
        tls,
        "POST",
        "/job/completejob",
        ResponseTemplate::new(204),
        100,
    )
    .await;
    for (at, blob) in [
        (
            "/results/twirp/results.services.receiver.Receiver/GetStepLogsSignedBlobURL",
            "/blob/step",
        ),
        (
            "/results/twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL",
            JOB_BLOB,
        ),
    ] {
        let answer = json!({
            "logs_url": format!("{}?sp=cw&sig=secret-signature", tls.url(blob)),
            "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
        });
        mount(tls, "POST", at, json_answer(200, &answer), 100).await;
    }
    for at in [
        STEPS_UPDATE,
        "/results/twirp/results.services.receiver.Receiver/CreateStepLogsMetadata",
        "/results/twirp/results.services.receiver.Receiver/CreateJobLogsMetadata",
    ] {
        mount(
            tls,
            "POST",
            at,
            json_answer(200, &json!({ "ok": true })),
            100,
        )
        .await;
    }
    blobs(tls, 201).await;
    delete_answer(tls, 204).await;
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn a_cancel_timeout_cuts_a_held_stop_containers_step_and_completes_as_canceled() {
    use crate::setup::tests::{JOB_BLOB, records, uploaded};
    use crate::steps::tests::{Answer, CANCELLED, START, calls, on_fake, recorded};

    let tls = TlsMock::start().await;
    let Ok(root) = tempfile::TempDir::new() else {
        panic!("create temp dir");
    };
    let mut answers = recorded(&START);
    answers.push(Answer::Hold);
    let (mut settings, dir) = on_fake(&root, &answers);
    settings.cancel_timeout = |_| Duration::from_millis(80);
    let fake = dir.clone();
    let held = move || calls(&fake).len() > START.len();
    mount_container_job_with_cancel(&tls, held).await;

    let registration = registration(&tls, false);
    let lines = Lines::default();
    let code = serve_hosting(
        &tls,
        (&registration, no_files()),
        hosting(settings),
        lines.clone(),
        async |sender| {
            stop_once_online_again(&tls, sender).await;
        },
    )
    .await;
    assert_eq!(code, SUCCESS);
    assert_eq!(calls(&dir).len(), START.len() + 1);
    let seen = records(&tls).await;
    assert!(seen.contains(&("Stop containers".to_owned(), json!(CANCELLED))));
    assert_eq!(
        seen.last().map(|(n, c)| (n.as_str(), c)),
        Some((openrunner_worker::timeline::COMPLETE_JOB, &json!(2)))
    );
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "canceled");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Canceled"));
    let log = uploaded(&tls, JOB_BLOB).await;
    let shutdown_line = format!("##[error]{}", crate::job::SHUTDOWN_SIGNAL);
    assert!(!log.contains(&shutdown_line), "{log:?}");
}

/// The registration of `tls` saved in a new temporary directory.
fn registration_dir(tls: &TlsMock) -> (tempfile::TempDir, PathBuf) {
    saved(&registration(tls, false))
}

/// A registration directory with the files of `registration`.
fn saved(registration: &Registration) -> (tempfile::TempDir, PathBuf) {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().join("runner");
    std::fs::create_dir(&dir).unwrap();
    RegistrationDir::new(&dir).save(registration).unwrap();
    (data, dir)
}

fn has_files(dir: &Path) -> [bool; 3] {
    [RUNNER_FILE, CREDENTIALS_FILE, RSA_PARAMS_FILE].map(|file| dir.join(file).exists())
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_runner_deletes_its_local_configuration() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 100).await;
    let (_data, dir) = registration_dir(&tls);
    let (code, lines) = serve_from(&tls, false, Some(&dir), async |sender| {
        never_stop(sender).await;
    })
    .await;
    // The local configuration is deleted.
    assert_eq!(code, SUCCESS);
    assert!(!dir.exists());
    assert!(lines.has("Removed .credentials"));
    assert!(lines.has("Removed .runner"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_registration_keeps_the_files_of_the_one_that_replaced_it() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    let late = gone.set_delay(Duration::from_millis(300));
    mount(&tls, "GET", "/message", late, 100).await;
    let (_data, dir) = registration_dir(&tls);
    let (_next_data, next) = registration_dir(&tls);
    let (code, _) = serve_from(&tls, false, Some(&dir), async |sender| {
        until_received(&tls, "GET", "/message", 1).await;
        // As a configure with --replace does: the old directory is moved
        // away and the new one takes its path.
        std::fs::rename(&dir, dir.with_file_name(".runner.old")).unwrap();
        std::fs::rename(&next, &dir).unwrap();
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    assert_eq!(has_files(&dir), [true, true, true]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_runner_deletes_its_local_configuration_after_its_job() {
    let tls = TlsMock::start().await;
    one_job(&tls).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let (_data, dir) = registration_dir(&tls);
    let (code, _) = serve_from(&tls, true, Some(&dir), async |sender| {
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_stopped_runner_keeps_its_local_configuration() {
    let tls = TlsMock::start().await;
    one_job(&tls).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let (_data, dir) = registration_dir(&tls);
    let (code, _) = serve_from(&tls, false, Some(&dir), async |sender| {
        while requests(&tls, "GET", "/message").await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sender.send_replace(true);
    })
    .await;
    // Only a removed registration and a finished one-time registration
    // clean up.
    assert_eq!(code, SUCCESS);
    assert_eq!(has_files(&dir), [true, true, true]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_file_the_cleanup_cannot_delete_fails_the_runner() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 100).await;
    let (_data, dir) = registration_dir(&tls);
    // A directory where .runner is: no file to delete, and the registration
    // directory cannot be removed.
    std::fs::remove_file(dir.join(RUNNER_FILE)).unwrap();
    std::fs::create_dir(dir.join(RUNNER_FILE)).unwrap();
    let (code, lines) = serve_from(&tls, false, Some(&dir), async |sender| {
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: Failed to delete the local configuration"));
}

/// The broker answer that carries `message`.
pub(crate) fn fixture_body_of(message: &Message) -> Value {
    json!({
        "messageId": message.message_id,
        "messageType": message.message_type,
        "body": message.body,
    })
}

// The process.

#[derive(Clone, Default)]
pub(crate) struct Screen(pub(crate) Rc<RefCell<Vec<String>>>);

impl Terminal for Screen {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.borrow_mut().push(text.to_owned());
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.0.borrow_mut().push(format!("error: {line}"));
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// Serves `served` with [`serve_all`]; `stop` gets the shutdown sender.
/// Returns the exit code and every write, error lines prefixed `error: `.
async fn serve_many(
    tls: &TlsMock,
    served: Vec<Served>,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> (u8, Vec<String>) {
    let (exit, shown) = serve_many_signalled(tls, served, async |shutdown, _drain| {
        stop(shutdown).await;
    })
    .await;
    assert!(!exit.drained, "no drain came");
    (exit.code, shown)
}

/// [`serve_many`] whose `signal` gets the drain sender too.
async fn serve_many_signalled(
    tls: &TlsMock,
    served: Vec<Served>,
    signal: impl AsyncFnOnce(watch::Sender<bool>, watch::Sender<bool>),
) -> (Exit, Vec<String>) {
    serve_many_hosting(tls, served, (host(), no_wait), signal).await
}

/// [`serve_many_signalled`] whose jobs share what `host` holds, and whose
/// waits last as long as `pause` says.
async fn serve_many_hosting(
    tls: &TlsMock,
    served: Vec<Served>,
    (host, pause): (Host, fn(Duration) -> Duration),
    signal: impl AsyncFnOnce(watch::Sender<bool>, watch::Sender<bool>),
) -> (Exit, Vec<String>) {
    let screen = Screen::default();
    let terminal = Rc::new(RefCell::new(screen.clone()));
    let (stop, shutdown) = watch::channel(false);
    let (start_drain, drain) = watch::channel(false);
    let service = Service {
        client: tls.trusting_client(),
        policy: vss::CONNECTION,
        host,
        terminal,
        signals: Signals::new(shutdown, drain),
        pause,
        retry: Duration::ZERO,
    };
    let both = async {
        let serving = serve_all(service, served, None, async |_| Ok(()));
        tokio::pin!(serving);
        tokio::select! {
            exit = &mut serving => exit,
            () = signal(stop, start_drain) => serving.await,
        }
    };
    let Ok(exit) = tokio::time::timeout(TEST_LIMIT, both).await else {
        let shown = screen.0.borrow().clone();
        panic!(
            "serve_all did not stop; requests {:?}, shown {shown:?}",
            arrivals(tls).await
        );
    };
    let shown = screen.0.borrow().clone();
    (exit, shown)
}

#[tokio::test(flavor = "current_thread")]
async fn one_broken_registration_fails_the_process_and_the_others_run_on() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let mut broken = registration(&tls, false);
    broken.settings.server_url_v2 = None;
    let unreadable = invalid(Path::new("/data/unreadable/.runner"), "not JSON");
    let served = vec![
        Served {
            name: "first".to_owned(),
            registration: Ok(broken),
            store: no_files(),
        },
        Served {
            name: "second".to_owned(),
            registration: Err(unreadable),
            store: no_files(),
        },
        Served {
            name: "third".to_owned(),
            registration: Ok(registration(&tls, false)),
            store: no_files(),
        },
    ];
    let (code, shown) = serve_many(&tls, served, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    for refused in [
        "error: [first] ServerUrlV2 is not set",
        "error: [second] /data/unreadable/.runner: not JSON",
        "[third] Listening for Jobs\n",
    ] {
        assert!(shown.contains(&refused.to_owned()), "{shown:?}");
    }
    // The third registration ran until the stop and closed its session.
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

const NAMES: [&str; 3] = ["a", "b", "c"];

/// The registration `name`, whose broker and token service are under
/// `/{name}/` on `tls`.
pub(crate) fn prefixed(tls: &TlsMock, name: &str) -> Served {
    let mut registration = registration(tls, false);
    registration.settings.agent_name = name.to_owned();
    registration.settings.server_url_v2 = Some(tls.url(&format!("/{name}/")));
    registration.credentials.authorization_url = tls.url(&format!("/{name}/token"));
    Served {
        name: name.to_owned(),
        registration: Ok(registration),
        store: no_files(),
    }
}

/// The session id the broker of `name` hands out; `name` is one hex digit.
pub(crate) fn session_of(name: &str) -> String {
    format!("00000000-0000-4000-8000-00000000000{name}")
}

/// The token service and broker of registration `name`: its own token and
/// session, `polls` for each poll, and session deletion.
pub(crate) async fn broker_of(tls: &TlsMock, name: &str, polls: ResponseTemplate) {
    let token = token_answer(&format!("token-{name}"));
    mount(tls, "POST", &format!("/{name}/token"), token, 100).await;
    let session = session_answer(&session_of(name));
    mount(tls, "POST", &format!("/{name}/session"), session, 1).await;
    mount(tls, "GET", &format!("/{name}/message"), polls, 100).await;
    Mock::given(method("DELETE"))
        .and(path(format!("/{name}/session")))
        .respond_with(ResponseTemplate::new(204))
        .mount(tls.server())
        .await;
}

pub(crate) async fn polls_of(tls: &TlsMock, name: &str) -> Vec<wiremock::Request> {
    requests(tls, "GET", &format!("/{name}/message")).await
}

/// Waits until each of `names` has polled at least `count` times.
pub(crate) async fn until_polled(tls: &TlsMock, names: &[&str], count: usize) {
    for name in names {
        while polls_of(tls, name).await.len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn every_registration_keeps_its_own_token_and_session() {
    let tls = TlsMock::start().await;
    for name in NAMES {
        broker_of(&tls, name, held_poll()).await;
    }
    let served = NAMES.map(|name| prefixed(&tls, name)).into();
    let (code, shown) = serve_many(&tls, served, async |sender| {
        until_polled(&tls, &NAMES, 1).await;
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
    for name in NAMES {
        let deletes = requests(&tls, "DELETE", &format!("/{name}/session")).await;
        assert_eq!(deletes.len(), 1, "{name}");
        assert_eq!(query(&deletes[0], "sessionId"), session_of(name));
        for poll in polls_of(&tls, name).await {
            assert_eq!(bearer(&poll), format!("Bearer token-{name}"));
        }
        let listening = format!("[{name}] Listening for Jobs\n");
        assert!(shown.contains(&listening), "{shown:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_that_ends_leaves_the_others_listening() {
    let tls = TlsMock::start().await;
    let shutdown = json_answer(200, &fixture_body(SHUTDOWN));
    broker_of(&tls, "a", shutdown).await;
    for name in ["b", "c"] {
        // The first poll comes back empty after `a` has ended.
        let empty = ResponseTemplate::new(202).set_delay(Duration::from_millis(300));
        mount(&tls, "GET", &format!("/{name}/message"), empty, 1).await;
        broker_of(&tls, name, held_poll()).await;
    }
    let served = NAMES.map(|name| prefixed(&tls, name)).into();
    let (code, _) = serve_many(&tls, served, async |sender| {
        until_polled(&tls, &["b", "c"], 2).await;
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
    // `a` keeps its session; the others closed theirs
    // at the stop.
    assert_eq!(requests(&tls, "DELETE", "/a/session").await.len(), 0);
    assert_eq!(polls_of(&tls, "a").await.len(), 1);
    for name in ["b", "c"] {
        let deletes = requests(&tls, "DELETE", &format!("/{name}/session")).await;
        assert_eq!(deletes.len(), 1, "{name}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_exit_code_is_that_of_the_first_failed_registration_in_order() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/a/token", token_answer("token-a"), 100).await;
    let conflict = ResponseTemplate::new(409);
    mount(&tls, "POST", "/a/session", conflict, 100).await;
    let unreadable = invalid(Path::new("/data/b/.runner"), "not JSON");
    let served = vec![
        prefixed(&tls, "a"),
        Served {
            name: "b".to_owned(),
            registration: Err(unreadable),
            store: no_files(),
        },
    ];
    // `b` fails at once, `a` only after its session conflicts.
    let (code, shown) = serve_many(&tls, served, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SESSION_CONFLICT);
    let refused = "error: [b] /data/b/.runner: not JSON".to_owned();
    assert!(shown.contains(&refused), "{shown:?}");
}

// The gate: with `max_concurrent_jobs` the jobs of all registrations share the
// places, and a job without one stays in its queue.

/// The jobs of a process that takes new ones only through `gate`.
fn gated(gate: &Rc<Gate>) -> Host {
    hosting(JobSettings {
        gate: Rc::clone(gate),
        ..no_results()
    })
}

/// A job in the queue of `name`: each poll of the idle registration brings it
/// until it is acknowledged.
async fn queued_job_of(tls: &TlsMock, name: &str) {
    let taken = Arc::new(AtomicBool::new(false));
    let is_taken = Arc::clone(&taken);
    let job = json_answer(200, &fixture_body_of(&job_request(tls)));
    Mock::given(method("GET"))
        .and(path(format!("/{name}/message")))
        .respond_with(move |request: &wiremock::Request| {
            if query(request, "status") == "Busy" || is_taken.load(Ordering::SeqCst) {
                held_poll()
            } else {
                job.clone()
            }
        })
        .mount(tls.server())
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/{name}/acknowledge")))
        .respond_with(move |_: &wiremock::Request| {
            taken.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200)
        })
        .mount(tls.server())
        .await;
}

/// The number of polls that all of [`NAMES`] have sent while idle.
async fn idle_polls(tls: &TlsMock) -> usize {
    let mut count = 0;
    for name in NAMES {
        let statuses = statuses(tls, "GET", &format!("/{name}/message")).await;
        count += statuses.iter().filter(|status| *status == "Online").count();
    }
    count
}

#[tokio::test(flavor = "current_thread")]
async fn three_registrations_with_one_place_run_their_jobs_one_after_the_other() {
    let tls = TlsMock::start().await;
    for name in NAMES {
        queued_job_of(&tls, name).await;
        broker_of(&tls, name, held_poll()).await;
    }
    run_service_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    let served = NAMES.map(|name| prefixed(&tls, name)).into();
    // The waits are short, so each registration keeps its one session.
    let host = (gated(&limited_to(1)), (|wait| wait) as fn(_) -> _);
    let (exit, _) = serve_many_hosting(&tls, served, host, async |shutdown, _drain| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        // The first job runs for 500 ms. The other two are offered again at
        // once by each poll, so their registrations send none.
        let polls = idle_polls(&tls).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(idle_polls(&tls).await, polls);
        until_received(&tls, "POST", "/job/completejob", 3).await;
        shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, NOT_DRAINED);
    let order: Vec<_> = arrivals(&tls)
        .await
        .iter()
        .filter_map(|line| line.rsplit('/').next().map(str::to_owned))
        .filter(|route| ["acknowledge", "completejob"].contains(&route.as_str()))
        .collect();
    assert_eq!(order, ["acknowledge", "completejob"].repeat(3));
}

#[tokio::test(flavor = "current_thread")]
async fn a_long_wait_for_a_place_closes_the_session_and_its_end_opens_a_new_one() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_C), 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    delete_answer(&tls, 204).await;
    let gate = limited_to(1);
    let host = gated(&gate);
    let live = Rc::clone(&host.jobs.get().live);
    let link = || live.registrations().first().map(|seen| seen.link);
    let registration = registration(&tls, false);
    let registered = (&registration, no_files());
    let lines = Lines::default();
    let code = serve_hosting(&tls, registered, host, lines.clone(), async |sender| {
        until_received(&tls, "GET", "/message", 1).await;
        let slot = gate.take().unwrap();
        until_received(&tls, "DELETE", "/session", 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(link(), Some(Link::Waiting));
        assert_eq!(requests(&tls, "GET", "/message").await.len(), 1);
        drop(slot);
        until_received(&tls, "GET", "/message", 2).await;
        assert_eq!(link(), Some(Link::Connected));
        // A stop ends the wait, and the closed session is not closed again.
        let _slot = gate.take().unwrap();
        until_received(&tls, "DELETE", "/session", 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
    for (verb, route) in [("GET", "/message"), ("DELETE", "/session")] {
        let sent = requests(&tls, verb, route).await;
        let ids: Vec<_> = sent
            .iter()
            .map(|request| query(request, "sessionId"))
            .collect();
        assert_eq!(ids, [SESSION_A, SESSION_C], "{verb} {route}");
    }
    assert_eq!(lines.count("\u{221a} Connected"), 1);
}

/// The server refuses the next start while the session of this one is open.
#[tokio::test(flavor = "current_thread")]
async fn a_stop_while_a_waiting_registration_closes_its_session_still_closes_it() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let slow = ResponseTemplate::new(204).set_delay(Duration::from_millis(500));
    mount(&tls, "DELETE", "/session", slow, 1).await;
    delete_answer(&tls, 204).await;
    let gate = limited_to(1);
    let _slot = gate.take().unwrap();
    let registration = registration(&tls, false);
    let registered = (&registration, no_files());
    let lines = Lines::default();
    let code = serve_hosting(&tls, registered, gated(&gate), lines, async |sender| {
        until_received(&tls, "DELETE", "/session", 1).await;
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
    // The first request was cut before its answer.
    let closed = requests(&tls, "DELETE", "/session").await;
    assert_eq!(closed.len(), 2);
    assert_eq!(query(&closed[1], "sessionId"), SESSION_A);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_registration_waits_for_a_place_and_then_runs_its_job() {
    let tls = TlsMock::start().await;
    job_with(&tls, renewed(), ResponseTemplate::new(204)).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_C), 1).await;
    // A session that the server does not close keeps no job away.
    delete_answer(&tls, 500).await;
    let gate = limited_to(1);
    let slot = gate.take().unwrap();
    let mut registration = registration(&tls, false);
    registration.settings.options.ephemeral = true;
    let registered = (&registration, no_files());
    let lines = Lines::default();
    let host = gated(&gate);
    let code = serve_hosting(&tls, registered, host, lines.clone(), async |sender| {
        until_received(&tls, "DELETE", "/session", 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(requests(&tls, "GET", "/message").await.len(), 0);
        drop(slot);
        never_stop(sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let kept = "warning: The session of the waiting registration was not deleted: ";
    assert_eq!(lines.count(kept), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_is_not_handed_out_gives_its_place_back() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 1).await;
    let refused = ResponseTemplate::new(409);
    mount(&tls, "POST", "/run/acquirejob", refused, 1).await;
    delete_answer(&tls, 204).await;
    let gate = limited_to(1);
    let registration = registration(&tls, false);
    let registered = (&registration, no_files());
    let lines = Lines::default();
    let code = serve_hosting(&tls, registered, gated(&gate), lines, async |sender| {
        until_received(&tls, "GET", "/message", 2).await;
        assert_eq!(gate.hold(), None);
        sender.send_replace(true);
    })
    .await;
    assert_eq!(code, SUCCESS);
}

// The drain: after an update no new job is taken, the running job goes on to
// its end, and only then the process is to be restarted.

const DRAINED: Exit = Exit {
    code: SUCCESS,
    drained: true,
    removed: false,
    spent: false,
};
const NOT_DRAINED: Exit = Exit {
    code: SUCCESS,
    drained: false,
    removed: false,
    spent: false,
};

/// Starts the drain once the first renew of the job is on its way, and
/// sends no shutdown.
async fn drain_during_the_job(
    tls: &TlsMock,
    shutdown: watch::Sender<bool>,
    drain: watch::Sender<bool>,
) {
    until_received(tls, "POST", "/job/renewjob", 1).await;
    drain.send_replace(true);
    never_stop(shutdown).await;
}

/// The first renew of a job answers after this, so the job runs that long;
/// a job told to stop before is not completed.
pub(crate) fn long_renew() -> ResponseTemplate {
    renewed().set_delay(Duration::from_millis(500))
}

#[tokio::test(flavor = "current_thread")]
async fn a_drain_ends_an_idle_registration_and_deletes_its_session() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let (exit, _) = serve_draining(&tls, false, async |shutdown, drain| {
        until_received(&tls, "GET", "/message", 1).await;
        drain.send_replace(true);
        never_stop(shutdown).await;
    })
    .await;
    assert_eq!(exit, DRAINED);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_drain_lets_the_running_job_complete_and_polls_for_no_other() {
    let tls = TlsMock::start().await;
    job_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (exit, lines) = serve_draining(&tls, false, async |shutdown, drain| {
        drain_during_the_job(&tls, shutdown, drain).await;
    })
    .await;
    assert_eq!(exit, DRAINED);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert!(lines.has("Job basic completed with result: "));
    // No poll offers to take a job once the job has ended.
    assert_eq!(statuses(&tls, "GET", "/message").await, ["Online", "Busy"]);
    let order = arrivals(&tls).await;
    assert_eq!(order.last().map(String::as_str), Some("DELETE /session"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_request_during_a_drain_is_not_taken_and_the_running_job_goes_on() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/message", job.clone(), 1).await;
    let second = job.set_delay(Duration::from_millis(200));
    mount(&tls, "GET", "/message", second, 1).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    mount(&tls, "POST", "/acknowledge", ResponseTemplate::new(200), 2).await;
    run_service_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (exit, lines) = serve_draining(&tls, false, async |shutdown, drain| {
        drain_during_the_job(&tls, shutdown, drain).await;
    })
    .await;
    assert_eq!(exit, DRAINED);
    assert_eq!(requests(&tls, "POST", "/acknowledge").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/run/acquirejob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(lines.count("A job request was not taken"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancellation_during_a_drain_still_cancels_the_job() {
    let tls = TlsMock::start().await;
    let mut body = valid_cancellation();
    body["jobId"] = json!(basic_job_id(&tls));
    let late = cancellation(&body.to_string()).set_delay(Duration::from_millis(200));
    job_then(&tls, late).await;
    let (exit, lines) = serve_draining(&tls, false, async |shutdown, drain| {
        drain_during_the_job(&tls, shutdown, drain).await;
    })
    .await;
    // The cancellation ends the wait for the first renew, so the job is
    // not completed.
    assert_eq!(exit, DRAINED);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 0);
    assert!(lines.has("Running job: basic"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

/// A cancellation that no message brings: the server learns of it from the
/// completion of the job. It works during a drain too.
#[tokio::test(flavor = "current_thread")]
async fn a_job_cancelled_in_the_history_completes_as_canceled() {
    let tls = TlsMock::start().await;
    job_with_results(&tls, Duration::from_millis(500)).await;
    mount(&tls, "GET", "/message", held_poll(), 100).await;
    let root = tempfile::TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let jobs = hosting(JobSettings {
        history: history.clone(),
        ..no_results()
    });
    let registration = registration(&tls, false);
    let registered = (&registration, no_files());
    let lines = Lines::default();
    let output = lines.clone();
    let exit = serve_signalled(&tls, registered, jobs, output, async |shutdown, drain| {
        until_received(&tls, "POST", STEPS_UPDATE, 1).await;
        drain.send_replace(true);
        let running = history.running();
        let (id, _) = running.first_key_value().unwrap();
        assert!(history.cancel(id, Duration::ZERO));
        never_stop(shutdown).await;
    })
    .await;
    assert_eq!(exit, DRAINED);
    let sent = completion(&tls).await;
    assert_eq!(sent["conclusion"], "canceled");
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Canceled"));
    let page = history.page(1).await.unwrap();
    let record = page.jobs[0].record.as_ref().unwrap();
    assert_eq!(record.conclusion, Some(Verdict::Cancelled));
    assert!(!history.cancel(&page.jobs[0].id, Duration::ZERO));
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_registration_whose_job_ends_during_a_drain_is_done() {
    let tls = TlsMock::start().await;
    job_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    delete_answer(&tls, 204).await;
    let (exit, _) = serve_draining(&tls, true, async |shutdown, drain| {
        drain_during_the_job(&tls, shutdown, drain).await;
    })
    .await;
    // It is spent, so there is nothing to restart for.
    let spent = Exit {
        spent: true,
        ..NOT_DRAINED
    };
    assert_eq!(exit, spent);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_during_a_drain_stops_the_job_and_nothing_is_restarted() {
    let tls = TlsMock::start().await;
    broker_of(&tls, "a", held_poll()).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/b/message", job, 1).await;
    broker_of(&tls, "b", held_poll()).await;
    mount(
        &tls,
        "POST",
        "/b/acknowledge",
        ResponseTemplate::new(200),
        1,
    )
    .await;
    let held_renew = renewed().set_delay(Duration::from_secs(60));
    run_service_with(&tls, held_renew, ResponseTemplate::new(204)).await;
    let served = vec![prefixed(&tls, "a"), prefixed(&tls, "b")];
    let (exit, _) = serve_many_signalled(&tls, served, async |shutdown, drain| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        drain.send_replace(true);
        // The idle registration has drained, the other one runs its job.
        until_received(&tls, "DELETE", "/a/session", 1).await;
        assert_eq!(requests(&tls, "DELETE", "/b/session").await.len(), 0);
        shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, NOT_DRAINED);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 0);
    assert_eq!(requests(&tls, "DELETE", "/b/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_process_is_drained_once_its_last_job_has_ended() {
    let tls = TlsMock::start().await;
    broker_of(&tls, "a", held_poll()).await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/b/message", job, 1).await;
    broker_of(&tls, "b", held_poll()).await;
    let acknowledged = ResponseTemplate::new(200);
    mount(&tls, "POST", "/b/acknowledge", acknowledged, 1).await;
    run_service_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    let served = vec![prefixed(&tls, "a"), prefixed(&tls, "b")];
    let (exit, _) = serve_many_signalled(&tls, served, async |shutdown, drain| {
        drain_during_the_job(&tls, shutdown, drain).await;
    })
    .await;
    assert_eq!(exit, DRAINED);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    for name in ["a", "b"] {
        let deletes = requests(&tls, "DELETE", &format!("/{name}/session")).await;
        assert_eq!(deletes.len(), 1, "{name}");
    }
}

#[test]
fn a_line_with_control_characters_stays_one_line() {
    // A JIT registration name and server text are not ours; neither may
    // start a line that seems to come from another registration.
    let screen = Screen::default();
    let mut named = Named {
        name: "jit\n[b] x".to_owned(),
        terminal: Rc::new(RefCell::new(screen.clone())),
    };
    named.line("first\n[b] Listening for Jobs\r").unwrap();
    named.error("bad\u{1b}[2J\n[b] forged").unwrap();
    // char::escape_default: \n, \r and U+001B are written as \n, \r and
    // \u{1b}.
    assert_eq!(
        *screen.0.borrow(),
        [
            "[jit\\n[b] x] first\\n[b] Listening for Jobs\\r\n",
            "error: [jit\\n[b] x] bad\\u{1b}[2J\\n[b] forged",
        ]
    );
}
