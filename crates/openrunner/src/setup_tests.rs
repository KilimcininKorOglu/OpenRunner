use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use openrunner_protocol::broker::Message;
use openrunner_protocol::http::upgrade_builder;
use openrunner_testkit::{TlsMock, WsAnswer, WsServer};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::ResponseTemplate;

use super::*;
use tokio::sync::watch;

use crate::dispatch::Dispatcher;
use crate::job::tests::{
    RESULTS_ENDPOINT as ENDPOINT_VARIABLE, handle_and_run, job_message, job_request, renew_gone,
    renewed,
};
use crate::job::{Stop, handle, run};
use crate::listener::tests::{
    Lines, SESSION_A, TEST_LIMIT, hosting, json_answer, mount, no_files, registration, requests,
    session_answer, token_answer, with_host,
};
use crate::listener::{Ended, Host, Listener};
use crate::retries::AcquireThrottle;

const JOB_TOKEN: &str = "setup-job-token";
const SIGNATURE: &str = "secret-signature";
const STEPS_UPDATE: &str =
    "/results/twirp/github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate";
const STEP_URL: &str = "/results/twirp/results.services.receiver.Receiver/GetStepLogsSignedBlobURL";
const STEP_METADATA: &str =
    "/results/twirp/results.services.receiver.Receiver/CreateStepLogsMetadata";
const JOB_URL: &str = "/results/twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL";
const JOB_METADATA: &str =
    "/results/twirp/results.services.receiver.Receiver/CreateJobLogsMetadata";
const STEP_BLOB: &str = "/blob/step";
const JOB_BLOB: &str = "/blob/job";

/// The lines of the "Set up job" step (`JobExtension.cs:83-100`, `:719`):
/// the version of `identity()`, the name of `registration()`, the group
/// variable and machine name of `job_body()` and `settings()`, masked, then
/// the error of a `PATH` without docker (`WhichUtil.cs:122-124`).
const SETUP_LINES: [&str; 5] = [
    "Current runner version: '3.0.0'",
    "Runner name: 'runner'",
    "Runner group name: '***-pool'",
    "Machine name: '***-box'",
    "##[error]docker: command not found",
];

/// Job settings whose block files go to `<root>/pages` and whose work and
/// externals directories are under `root`; their `PATH` holds no docker.
/// The proxy password is part of the machine name, so the masker must hide
/// it.
fn settings(root: &Path) -> JobSettings {
    JobSettings {
        pages: root.join("pages"),
        feed_client: Client::new(),
        host_secrets: vec!["proxy-pass".to_owned()],
        policy: vss::CONNECTION,
        pause: |_| Duration::ZERO,
        renew_interval: crate::job::RENEW_INTERVAL,
        clock: SystemTime::now,
        machine_name: "proxy-pass-box".to_owned(),
        image: "ubuntu:24.04".to_owned(),
        env: vec![("PATH".to_owned(), root.join("bin").display().to_string())],
        cwd: "/".to_owned(),
        work: root.join("work"),
        externals: root.join("externals"),
        proxies: openrunner_protocol::proxy::Proxies::default(),
    }
}

/// `settings(root)` with an executable `docker` file in `<root>/bin`, which
/// is on its `PATH`.
fn with_docker(root: &Path) -> JobSettings {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("docker"), "").unwrap();
    fs::set_permissions(bin.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    settings(root)
}

/// The recorded job message with a results service on `tls`, the group
/// `group-secret-pool` and the secret variable `group-secret`.
fn job_body(tls: &TlsMock) -> Value {
    let mut body = job_message(tls, "basic");
    body["resources"]["endpoints"][0]["authorization"]["parameters"]["AccessToken"] =
        json!(JOB_TOKEN);
    let variables = &mut body["variables"];
    variables[ENDPOINT_VARIABLE] = json!({ "value": tls.url("/results/") });
    variables[RUNNER_GROUP_NAME] = json!({ "value": "group-secret-pool" });
    variables["MY_SECRET"] = json!({ "value": "group-secret", "isSecret": true });
    body
}

/// A run service that hands out `body`, and a results service whose upload
/// URLs are on `tls`.
async fn serving(tls: &TlsMock, body: &Value) {
    run_service(tls, body).await;
    results(tls, &tls.url(STEP_BLOB), &tls.url(JOB_BLOB)).await;
}

/// A broker and run service that hand out `body` and accept the rest.
async fn run_service(tls: &TlsMock, body: &Value) {
    mount(tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(tls, "POST", "/acknowledge", ResponseTemplate::new(200), 100).await;
    mount(tls, "POST", "/run/acquirejob", json_answer(200, body), 100).await;
    mount(tls, "POST", "/job/renewjob", renewed(), 100).await;
    let completed = ResponseTemplate::new(204);
    mount(tls, "POST", "/job/completejob", completed, 100).await;
}

/// The results calls, whose upload URLs are `step` and `job` with a
/// signature.
async fn results(tls: &TlsMock, step: &str, job: &str) {
    for (at, blob) in [(STEP_URL, step), (JOB_URL, job)] {
        let answer = json!({
            "logs_url": format!("{blob}?sp=cw&sig={SIGNATURE}"),
            "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
        });
        mount(tls, "POST", at, json_answer(200, &answer), 100).await;
    }
    for at in [STEPS_UPDATE, STEP_METADATA, JOB_METADATA] {
        mount(
            tls,
            "POST",
            at,
            json_answer(200, &json!({ "ok": true })),
            100,
        )
        .await;
    }
}

async fn blobs(tls: &TlsMock, status: u16) {
    for at in [STEP_BLOB, JOB_BLOB] {
        mount(tls, "PUT", at, ResponseTemplate::new(status), 100).await;
    }
}

/// Opens a session and handles the job request; the lines it wrote.
async fn run_job(tls: &TlsMock, host: Host) -> Lines {
    let message = job_request(tls);
    let (next, run) = with_host(
        tls,
        &registration(tls, false),
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    assert!(next.is_ok(), "{next:?}");
    run.lines
}

/// Each request as `METHOD path`, in the order they came.
async fn calls(tls: &TlsMock) -> Vec<String> {
    let received = tls.server().received_requests().await.unwrap_or_default();
    received
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

/// The lines of an uploaded block without their time.
fn block_lines(body: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(body).unwrap();
    let text = text.strip_prefix('\u{feff}').unwrap();
    text.lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect()
}

async fn uploaded(tls: &TlsMock, at: &str) -> Vec<String> {
    let puts = requests(tls, "PUT", at).await;
    assert_eq!(puts.len(), 1, "{at}");
    block_lines(&puts[0].body)
}

/// The entries of `dir`, or `None` when it does not exist.
fn entries(dir: &Path) -> Option<Vec<std::path::PathBuf>> {
    let read = fs::read_dir(dir).ok()?;
    Some(read.map(|entry| entry.unwrap().path()).collect())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test(flavor = "current_thread")]
async fn a_readable_job_sends_its_failed_set_up_step_before_it_completes() {
    // JobRunner.cs:290-295: the queue drains in ShutdownQueue before the
    // job is completed; JobDispatcher renewed the job before the worker ran.
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(settings(root.path()))).await;
    assert_eq!(lines.count("error: "), 0);
    let calls = calls(&tls).await;
    let at = |call: &str| calls.iter().position(|seen| seen == call).unwrap();
    let completed = at("POST /job/completejob");
    assert_eq!(completed, calls.len() - 1, "{calls:?}");
    assert!(at("POST /job/renewjob") < at(&format!("POST {STEPS_UPDATE}")));
    for call in [STEP_METADATA, JOB_METADATA] {
        assert!(at(&format!("POST {call}")) < completed, "{calls:?}");
    }
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    // ExecutionContext.Write: every step line goes to the job log too.
    assert_eq!(uploaded(&tls, JOB_BLOB).await, SETUP_LINES);
    assert_eq!(entries(&root.path().join("pages")), Some(Vec::new()));
    let closings = requests(&tls, "POST", "/job/completejob").await;
    let sent: Value = serde_json::from_slice(&closings[0].body).unwrap();
    assert_eq!(sent["conclusion"], "failed");
    let expected = json!([{ "level": "failure", "message": crate::job::NOT_SET_UP }]);
    assert_eq!(sent["annotations"], expected);
}

/// The conclusion of each step update the results service got, in order.
async fn conclusions(tls: &TlsMock) -> Vec<Value> {
    let updates = requests(tls, "POST", STEPS_UPDATE).await;
    updates
        .iter()
        .flat_map(|update| {
            let sent: Value = serde_json::from_slice(&update.body).unwrap();
            let steps = sent["steps"].as_array().unwrap().clone();
            steps.into_iter().map(|step| step["conclusion"].clone())
        })
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_is_set_up_completes_as_failed_without_running_its_steps() {
    // JobExtension.cs:83-100: a "Set up job" that does not fail writes the
    // runner lines alone and succeeds (CONCLUSION_SUCCESS is 2).
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(with_docker(root.path()))).await;
    assert_eq!(lines.count("error: "), 0);
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES[..4]);
    assert_eq!(conclusions(&tls).await.last(), Some(&json!(2)));
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "failed");
    let expected = json!([{ "level": "failure", "message": crate::job::STEPS_CANNOT_RUN }]);
    assert_eq!(sent["annotations"], expected);
    assert!(lines.has("Job basic completed with result: Failed"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_lost_while_the_step_is_sent_completes_the_job_as_canceled() {
    // JobDispatcher.cs:612-640: a renew that ends sends the worker a cancel,
    // which completes the job as canceled; the listener writes Abandoned
    // (:700-702). The steps update is held, so the 404 comes before the
    // job is completed. These mocks come first, so they answer first.
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/job/renewjob", renewed(), 1).await;
    mount(&tls, "POST", "/job/renewjob", renew_gone(), 100).await;
    let held = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(600));
    mount(&tls, "POST", STEPS_UPDATE, held, 100).await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let jobs = JobSettings {
        renew_interval: Duration::from_millis(50),
        ..settings(root.path())
    };
    let lines = run_job(&tls, hosting(jobs)).await;
    assert_eq!(requests(&tls, "POST", "/job/renewjob").await.len(), 2);
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "canceled");
    assert!(lines.has("Job basic completed with result: Abandoned"));
}

#[tokio::test(flavor = "current_thread")]
async fn the_step_id_is_a_new_version_4_guid_used_by_every_call_of_the_step() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(settings(root.path()))).await;
    let update = requests(&tls, "POST", STEPS_UPDATE).await;
    let update: Value = serde_json::from_slice(&update[0].body).unwrap();
    let id = update["steps"][0]["external_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert!("89ab".contains(&id[19..20]), "{id}");
    for at in [STEP_URL, STEP_METADATA] {
        let sent = requests(&tls, "POST", at).await;
        let sent: Value = serde_json::from_slice(&sent[0].body).unwrap();
        assert_eq!(sent["step_backend_id"], json!(id), "{at}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_upload_keeps_its_block_and_a_job_that_comes_again_still_sends() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 403).await;
    let root = TempDir::new().unwrap();
    let host = hosting(settings(root.path()));
    let lines = run_job(&tls, host.clone()).await;
    assert!(lines.has("error: A job log queue call failed:"));
    assert_eq!(lines.count(SIGNATURE), 0);
    // JobServerQueue.cs:979-1007: a block that did not go stays.
    let kept = entries(&root.path().join("pages")).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(mode(&kept[0]), 0o700);
    let blocks = entries(&kept[0]).unwrap();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(blocks.iter().all(|block| mode(block) == 0o600));
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    // The same job, with the same job id, comes again and its blocks go.
    tls.server().reset().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let lines = run_job(&tls, host).await;
    assert_eq!(lines.count("error: "), 0);
    assert_eq!(uploaded(&tls, JOB_BLOB).await, SETUP_LINES);
    assert_eq!(entries(&root.path().join("pages")).unwrap(), kept);
}

#[tokio::test(flavor = "current_thread")]
async fn a_blob_store_that_cannot_be_reached_is_reported_without_the_signature() {
    let tls = TlsMock::start().await;
    run_service(&tls, &job_body(&tls)).await;
    let unreachable = "https://127.0.0.1:1/blob";
    results(&tls, unreachable, unreachable).await;
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(settings(root.path()))).await;
    assert!(lines.has("error: A job log queue call failed:"));
    assert_eq!(lines.count(SIGNATURE), 0);
    assert_eq!(lines.count(JOB_TOKEN), 0);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

/// Runs a job whose message `change` changed and checks that no results
/// call went out, the pages directory was not made and the job completed.
async fn closed_without_logs(change: impl FnOnce(&mut Value, &TlsMock)) -> Lines {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    change(&mut body, &tls);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let pages = root.path().join("pages");
    let lines = run_job(&tls, hosting(settings(root.path()))).await;
    let calls = calls(&tls).await;
    assert!(
        !calls.iter().any(|call| call.contains("/results/")),
        "{calls:?}"
    );
    assert_eq!(entries(&pages), None);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    lines
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_without_a_results_endpoint_or_token_sends_no_logs() {
    // JobServerQueue.cs:121-139: no results client without both.
    let lines = closed_without_logs(|body, _| {
        body["variables"][ENDPOINT_VARIABLE] = json!({ "value": "" });
    })
    .await;
    assert_eq!(lines.count("error: "), 0);
    let lines = closed_without_logs(|body, _| {
        let parameters = &mut body["resources"]["endpoints"][0]["authorization"]["parameters"];
        parameters["AccessToken"] = json!("");
    })
    .await;
    assert_eq!(lines.count("error: "), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_results_endpoint_that_is_not_https_is_reported_and_the_job_completes() {
    let lines = closed_without_logs(|body, _| {
        let endpoint = json!({ "value": "http://results.example.com/" });
        body["variables"][ENDPOINT_VARIABLE] = endpoint;
    })
    .await;
    assert!(lines.has("error: The Set up job step could not be sent: the results URL"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_pages_directory_that_cannot_be_made_is_reported_and_the_job_completes() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let pages = root.path().join("pages");
    fs::write(&pages, "not a directory").unwrap();
    let lines = run_job(&tls, hosting(settings(root.path()))).await;
    assert!(lines.has("error: The Set up job step could not be sent: the log directory"));
    assert_eq!(fs::read_to_string(&pages).unwrap(), "not a directory");
    let calls = calls(&tls).await;
    assert!(
        !calls.iter().any(|call| call.contains("/results/")),
        "{calls:?}"
    );
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_feed_url_is_found_without_regard_to_case_and_gets_the_lines() {
    // JobServerQueue.cs:113, :131-135; ServiceEndpoint.Data ignores case.
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let mut body = job_body(&tls);
    let endpoint = &mut body["resources"]["endpoints"][0];
    endpoint["name"] = json!("systemvssconnection");
    endpoint["data"] = json!({ "feedstreamurl": server.url("/ingest.sock") });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let mut jobs = settings(root.path());
    jobs.feed_client = server.trusting(upgrade_builder()).build().unwrap();
    let lines = run_job(&tls, hosting(jobs)).await;
    assert_eq!(lines.count("error: "), 0);
    let frames = server.wait(0, 2).await;
    let text: String = frames
        .iter()
        .filter(|frame| frame.opcode == 1)
        .map(|frame| String::from_utf8_lossy(&frame.payload).into_owned())
        .collect();
    assert!(text.contains("Runner name: 'runner'"), "{text}");
    assert!(text.contains("***-box"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_feed_url_that_is_not_wss_is_reported_and_the_logs_still_go() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let endpoint = &mut body["resources"]["endpoints"][0];
    endpoint["data"] = json!({ "FeedStreamUrl": "https://feed.example.com/ingest.sock" });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(settings(root.path()))).await;
    assert!(lines.has("error: The live console feed was not started: the live feed URL"));
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
}

// The queue reports feed, step record and upload failures through one
// sender, so the line names the queue, not an upload.
#[tokio::test(flavor = "current_thread")]
async fn a_feed_that_cannot_connect_is_reported_as_a_queue_failure_and_the_logs_still_go() {
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::WrongAccept, None).await;
    let mut body = job_body(&tls);
    let endpoint = &mut body["resources"]["endpoints"][0];
    endpoint["data"] = json!({ "FeedStreamUrl": server.url("/ingest.sock") });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let mut jobs = settings(root.path());
    jobs.feed_client = server.trusting(upgrade_builder()).build().unwrap();
    let lines = run_job(&tls, hosting(jobs)).await;
    assert!(lines.has(
        "error: A job log queue call failed: the live feed answer does not accept the websocket key"
    ));
    assert!(!lines.has("upload failed"));
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
}

/// An output whose error lines cannot be written.
#[derive(Clone)]
struct NoErrors;

impl Output for NoErrors {
    fn line(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }

    fn error(&mut self, _: &str) -> io::Result<()> {
        Err(io::Error::other("closed"))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_job_completes_even_when_a_failure_line_cannot_be_written() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][ENDPOINT_VARIABLE] = json!({ "value": "http://results.example.com/" });
    serving(&tls, &body).await;
    let root = TempDir::new().unwrap();
    let registration = registration(&tls, false);
    let mut listener = Listener::new(
        tls.trusting_client(),
        vss::CONNECTION,
        &registration,
        no_files(),
        hosting(settings(root.path())),
        NoErrors,
        |_| Duration::ZERO,
    )
    .unwrap();
    let message: Message = job_request(&tls);
    let handled = tokio::time::timeout(TEST_LIMIT, async {
        listener.open().await.unwrap();
        handle_and_run(&mut listener, &message, &mut AcquireThrottle::default()).await
    })
    .await
    .unwrap();
    assert!(matches!(handled, Err(Ended::Job(_))), "{handled:?}");
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancel_after_the_first_renew_completes_the_job_as_canceled_after_its_step() {
    let tls = TlsMock::start().await;
    // The first steps update answers late, so the cancel comes while the
    // set up step is sent.
    let late = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(300));
    mount(&tls, "POST", STEPS_UPDATE, late, 1).await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let host = hosting(settings(root.path()));
    let lines = run_cancelled_after(&tls, host, STEPS_UPDATE, 1).await;
    // The step is sent to its end and its logs go up (JobRunner.cs:290-295);
    // the job completes with TaskResult.Canceled, which Json.NET writes in
    // camel case.
    for call in [STEP_METADATA, JOB_METADATA] {
        assert_eq!(requests(&tls, "POST", call).await.len(), 1, "{call}");
    }
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "canceled");
    // JobRunner.cs:332 sends the job annotations, which stay empty without
    // the SendJobLevelAnnotations feature.
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_lost_after_a_cancel_leaves_the_job_canceled() {
    // JobDispatcher.cs:612-619: the task that ends first names the result,
    // so a renew that ends after the cancel does not make it Abandoned. The
    // second renew answers late; the cancel comes while it is sent.
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/job/renewjob", renewed(), 1).await;
    let late_gone = renew_gone().set_delay(Duration::from_millis(300));
    mount(&tls, "POST", "/job/renewjob", late_gone, 100).await;
    let held = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(900));
    mount(&tls, "POST", STEPS_UPDATE, held, 100).await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let jobs = JobSettings {
        renew_interval: Duration::from_millis(50),
        ..settings(root.path())
    };
    let lines = run_cancelled_after(&tls, hosting(jobs), "/job/renewjob", 2).await;
    assert_eq!(requests(&tls, "POST", "/job/renewjob").await.len(), 2);
    let completes = requests(&tls, "POST", "/job/completejob").await;
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "canceled");
    assert!(lines.has("Job basic completed with result: Canceled"));
    assert!(!lines.has("Abandoned"));
}

/// Handles the job request and runs its job, cancelled once `route` got
/// `count` requests; the lines it wrote.
async fn run_cancelled_after(tls: &TlsMock, host: Host, route: &str, count: usize) -> Lines {
    let message = job_request(tls);
    let registration = registration(tls, false);
    let (ran, run) = with_host(
        tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            listener.open().await.unwrap();
            let mut dispatcher = Dispatcher::new(listener.busy());
            let mut throttle = AcquireThrottle::default();
            handle(listener, &message, &mut throttle, &mut dispatcher)
                .await
                .unwrap();
            let job = dispatcher.take_acquired().unwrap();
            let (cancel, cancelled) = watch::channel(Stop::Run);
            let cancelling = async {
                while requests(tls, "POST", route).await.len() < count {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                crate::job::tell(&cancel, Stop::Cancel);
            };
            let (ran, ()) = tokio::join!(run(listener.job_inputs(), job, cancelled), cancelling);
            ran
        },
    )
    .await;
    assert!(ran.is_ok(), "{ran:?}");
    run.lines
}

#[test]
fn a_boolean_variable_reads_as_the_runner_reads_it() {
    // StringUtil.ConvertToBoolean (StringUtil.cs:46-66), default false.
    for text in ["1", "true", "TRUE", "$true", "$True"] {
        assert!(to_boolean(Some(text)), "{text}");
    }
    for text in ["0", "false", "$false", "yes", "", " true"] {
        assert!(!to_boolean(Some(text)), "{text}");
    }
    assert!(!to_boolean(None));
}
