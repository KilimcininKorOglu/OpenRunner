use std::fs;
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

use crate::cache_server::CacheServer;
use crate::cache_server::tests::{of_main, users};
use crate::dispatch::Dispatcher;
use crate::history::Limits;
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
use crate::test_files::{PermissionsExt, mode};

const JOB_TOKEN: &str = "setup-job-token";
const SIGNATURE: &str = "secret-signature";
pub(crate) const STEPS_UPDATE: &str =
    "/results/twirp/github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate";
const STEP_URL: &str = "/results/twirp/results.services.receiver.Receiver/GetStepLogsSignedBlobURL";
const STEP_METADATA: &str =
    "/results/twirp/results.services.receiver.Receiver/CreateStepLogsMetadata";
const JOB_URL: &str = "/results/twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL";
pub(crate) const JOB_METADATA: &str =
    "/results/twirp/results.services.receiver.Receiver/CreateJobLogsMetadata";
pub(crate) const STEP_BLOB: &str = "/blob/step";
pub(crate) const JOB_BLOB: &str = "/blob/job";

/// The lines of the "Set up job" step:
/// the version of `identity()`, the name of `registration()`, the group
/// variable and machine name of `job_body()` and `settings()`, masked,
/// permissions, secret source, cache mode, workflow folder setup, and then
/// the error of a `PATH` without docker.
pub(crate) const SETUP_LINES: [&str; 13] = [
    "Current runner version: '3.0.0'",
    "Runner name: 'runner'",
    "Runner group name: '***-pool'",
    "Machine name: '***-box'",
    "##[group]GITHUB_TOKEN Permissions",
    "Contents: example-8cd36d1b1516",
    "Metadata: example-8cd36d1b1516",
    "Packages: example-8cd36d1b1516",
    "##[endgroup]",
    "Secret source: example-f6886e4727fd",
    "Cache mode: example-b912c75d82dd",
    "Prepare workflow directory",
    "##[error]docker: command not found",
];

/// Job settings whose block files go to `<root>/pages` and whose work and
/// externals directories are under `root`; their `PATH` holds no docker.
/// The proxy password is part of the machine name, so the masker must hide
/// it. The engine socket, cgroup and enforce files are paths in `root`
/// that do not exist, so no test reaches the engine of the machine.
pub(crate) fn settings(root: &Path) -> JobSettings {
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
        docker_waits: Waits {
            interrupt: Duration::from_millis(300),
            terminate: Duration::from_millis(300),
            streams: Duration::from_millis(300),
        },
        cgroup: root.join("cgroup"),
        selinux_enforce: root.join("enforce"),
        backoff: || 0,
        cancel_timeout: openrunner_protocol::job_cancel::kill_after,
        step_timeout_unit: Duration::from_secs(60),
        fork_pull_requests_disabled: Vec::new(),
        cache: openrunner_worker::cache::CacheManager::new(
            root.join("cache/actions"),
            root.join("cache/tools"),
            openrunner_worker::cache::DEFAULT_CACHE_MAX_BYTES,
        ),
        node_locks: openrunner_worker::node::NodeLocks::default(),
        registration_limits: std::collections::BTreeMap::new(),
        execution_mode: crate::config::ExecutionPolicy::Container,
        registration_execution_modes: std::collections::BTreeMap::new(),
        registration_extra_env: std::collections::BTreeMap::new(),
        metrics: std::rc::Rc::new(crate::metrics::Metrics::new()),
        live: std::rc::Rc::default(),
        gate: crate::gate::tests::open(),
        history: History::new(root.join("history"), Limits::default(), false),
        cache_server: crate::cache_server::CacheServing::default(),
        images: crate::job_images::JobImages::new(root.join("job-images.json")),
    }
}

/// `settings(root)` with an executable `docker` file in `<root>/bin`, which
/// is on its `PATH`, and a cgroup file.
pub(crate) fn with_docker(root: &Path) -> JobSettings {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("docker"), "").unwrap();
    fs::set_permissions(bin.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("cgroup"), "0::/\n").unwrap();
    settings(root)
}

/// The recorded job message with a results service on `tls`, the group
/// `group-secret-pool` and the secret variable `group-secret`.
pub(crate) fn job_body(tls: &TlsMock) -> Value {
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
pub(crate) async fn serving(tls: &TlsMock, body: &Value) {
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

pub(crate) async fn blobs(tls: &TlsMock, status: u16) {
    for at in [STEP_BLOB, JOB_BLOB] {
        mount(tls, "PUT", at, ResponseTemplate::new(status), 100).await;
    }
}

/// Opens a session and handles the job request; the lines it wrote.
pub(crate) async fn run_job(tls: &TlsMock, host: Host) -> Lines {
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
pub(crate) fn block_lines(body: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(body).unwrap();
    let text = text.strip_prefix('\u{feff}').unwrap();
    text.lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect()
}

pub(crate) async fn uploaded(tls: &TlsMock, at: &str) -> Vec<String> {
    let puts = requests(tls, "PUT", at).await;
    assert_eq!(puts.len(), 1, "{at}");
    block_lines(&puts[0].body)
}

/// The entries of `dir`, or `None` when it does not exist.
pub(crate) fn entries(dir: &Path) -> Option<Vec<std::path::PathBuf>> {
    let read = fs::read_dir(dir).ok()?;
    Some(read.map(|entry| entry.unwrap().path()).collect())
}

#[tokio::test(flavor = "current_thread")]
async fn a_readable_job_sends_its_failed_set_up_step_before_it_completes() {
    // The queue drains before the job is completed; the job was renewed
    // before the job work ran.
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
    // Every step line goes to the job log too.
    assert_eq!(uploaded(&tls, JOB_BLOB).await, SETUP_LINES);
    assert_eq!(entries(&root.path().join("pages")), Some(Vec::new()));
    let closings = requests(&tls, "POST", "/job/completejob").await;
    let sent: Value = serde_json::from_slice(&closings[0].body).unwrap();
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(sent["annotations"], json!([]));
    assert_eq!(sent["outputs"], json!({}));
    assert_eq!(sent["stepResults"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        sent["stepResults"][0]["annotations"],
        json!([{
            "level": "failure",
            "message": "docker: command not found",
            "startLine": 13,
            "endLine": 13,
            "stepNumber": 1,
        }])
    );
}

/// The name and last conclusion of each step record the results service
/// got, in the order the records first came.
pub(crate) async fn records(tls: &TlsMock) -> Vec<(String, Value)> {
    let mut records: Vec<(String, String, Value)> = Vec::new();
    for update in requests(tls, "POST", STEPS_UPDATE).await {
        let sent: Value = serde_json::from_slice(&update.body).unwrap();
        for step in sent["steps"].as_array().unwrap() {
            let id = step["external_id"].as_str().unwrap().to_owned();
            let record = (
                id,
                step["name"].as_str().unwrap().to_owned(),
                step["conclusion"].clone(),
            );
            match records.iter_mut().find(|known| known.0 == record.0) {
                Some(known) => *known = record,
                None => records.push(record),
            }
        }
    }
    records
        .into_iter()
        .map(|(_, name, conclusion)| (name, conclusion))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_lost_while_the_step_is_sent_completes_the_job_as_canceled() {
    // A renew that ends cancels the job work, which completes the job as
    // canceled; the listener writes Abandoned. The steps update is held, so the 404 comes before the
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
    // A block that did not go stays.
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

/// The token of the message has the permissions of the job, and a job without
/// them still has the cache that its message names.
#[tokio::test(flavor = "current_thread")]
async fn a_job_has_the_local_cache_server_until_it_ends_or_a_warning_tells_why_not() {
    const WARNING: &str = "warning: The job does not use the local cache server: ";
    for (token, is_used) in [(of_main("1"), true), (JOB_TOKEN.to_owned(), false)] {
        let tls = TlsMock::start().await;
        let mut body = job_body(&tls);
        body["resources"]["endpoints"][0]["authorization"]["parameters"]["AccessToken"] =
            json!(token);
        serving(&tls, &body).await;
        blobs(&tls, 201).await;
        let root = TempDir::new().unwrap();
        let mut settings = settings(root.path());
        let server = CacheServer::new(root.path().join("caches"), 1000);
        settings.cache_server.server = Some(server.clone());
        settings.cache_server.is_on = true;
        let run = run_job(&tls, hosting(settings));
        let lines = tokio::task::LocalSet::new().run_until(run).await;
        assert_eq!(server.dir().is_dir(), is_used);
        assert_eq!(lines.has(WARNING), !is_used);
        assert_eq!(users(&server), 0);
        assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    }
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
    // No results client without both.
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
    // The endpoint data keys compare without case.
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

/// Handles the job request and runs its job, which has an error line that
/// cannot be written.
pub(crate) async fn run_without_error_lines(tls: &TlsMock, host: Host) {
    let registration = registration(tls, false);
    let mut listener = Listener::new(
        tls.trusting_client(),
        vss::CONNECTION,
        &registration,
        no_files(),
        host,
        NoErrors,
        |_| Duration::ZERO,
    )
    .unwrap();
    let message: Message = job_request(tls);
    let handled = tokio::time::timeout(TEST_LIMIT, async {
        listener.open().await.unwrap();
        handle_and_run(&mut listener, &message, &mut AcquireThrottle::default()).await
    })
    .await
    .unwrap();
    assert!(matches!(handled, Err(Ended::Job(_))), "{handled:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn the_job_completes_even_when_a_failure_line_cannot_be_written() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][ENDPOINT_VARIABLE] = json!({ "value": "http://results.example.com/" });
    serving(&tls, &body).await;
    let root = TempDir::new().unwrap();
    run_without_error_lines(&tls, hosting(settings(root.path()))).await;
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
    // The step is sent to its end and its logs go up; the job completes as
    // `canceled`.
    for call in [STEP_METADATA, JOB_METADATA] {
        assert_eq!(requests(&tls, "POST", call).await.len(), 1, "{call}");
    }
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(completes.len(), 1);
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "canceled");
    // The job annotations stay empty without the job-level annotations
    // feature.
    assert_eq!(sent["annotations"], json!([]));
    assert!(lines.has("Job basic completed with result: Canceled"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_lost_after_a_cancel_leaves_the_job_canceled() {
    // The task that ends first names the result,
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
pub(crate) async fn run_cancelled_after(
    tls: &TlsMock,
    host: Host,
    route: &str,
    count: usize,
) -> Lines {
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
fn a_boolean_variable_reads_its_true_forms_and_defaults_to_false() {
    // The value is read as a bool, default false.
    for text in ["1", "true", "TRUE", "$true", "$True"] {
        assert!(to_boolean(Some(text)), "{text}");
    }
    for text in ["0", "false", "$false", "yes", "", " true"] {
        assert!(!to_boolean(Some(text)), "{text}");
    }
    assert!(!to_boolean(None));
}

#[test]
fn evaluate_job_env_and_defaults_evaluate_mappings_and_reject_bad_tokens() {
    let tls_body = json!({
        "steps": [{
            "id": "00000000-0000-0000-0000-000000000001",
            "type": "action",
            "condition": "success()",
            "reference": { "type": "script" }
        }],
        "contextData": {
            "github": { "t": 2, "d": [{ "k": "ref", "v": "refs/heads/topic" }] }
        },
        "environmentVariables": [
            {
                "type": 2,
                "map": [
                    { "Key": { "type": 0, "lit": "FIRST" }, "Value": { "type": 3, "expr": "github.ref" } },
                    { "Key": { "type": 0, "lit": "KEPT" }, "Value": { "type": 0, "lit": "yes" } }
                ]
            },
            {
                "type": 2,
                "map": [
                    { "Key": { "type": 0, "lit": "first" }, "Value": { "type": 3, "expr": "env.FIRST" } }
                ]
            },
            {
                "type": 2,
                "map": [
                    { "Key": { "type": 0, "lit": "FIRST" }, "Value": { "type": 0, "lit": "override" } }
                ]
            }
        ],
        "defaults": [{
            "type": 2,
            "map": [{
                "Key": { "type": 0, "lit": "RUN" },
                "Value": {
                    "type": 2,
                    "map": [
                        { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "bash" } },
                        { "Key": { "type": 0, "lit": "working-directory" }, "Value": { "type": 3, "expr": "format('dir/{0}', env.first)" } }
                    ]
                }
            }]
        }]
    });
    let Ok(body) = openrunner_protocol::job_message::parse(&tls_body.to_string()) else {
        panic!("valid job body");
    };
    let Ok(mut contexts) = JobContexts::from_message(&body) else {
        panic!("valid contexts");
    };
    let mut expected = vec![
        ("FIRST".to_owned(), "override".to_owned()),
        ("KEPT".to_owned(), "yes".to_owned()),
    ];
    let directory = match EnvNames::HOST {
        EnvNames::Exact => {
            expected.push(("first".to_owned(), "refs/heads/topic".to_owned()));
            "dir/refs/heads/topic"
        }
        EnvNames::IgnoreCase => "dir/override",
    };
    assert_eq!(evaluate_job_env(&body, &mut contexts, None), Ok(expected));
    assert_eq!(
        evaluate_job_defaults(&body, &contexts, None),
        Ok(Some(vec![
            ("shell".to_owned(), "bash".to_owned()),
            ("working-directory".to_owned(), directory.to_owned()),
        ]))
    );

    let mut bad_env = body.clone();
    bad_env.environment_variables = vec![openrunner_protocol::job_message::Token::new(
        openrunner_protocol::job_message::TokenValue::String("not-a-map".to_owned()),
    )];
    assert!(evaluate_job_env(&bad_env, &mut contexts, None).is_err());

    let mut bad_defaults = body;
    bad_defaults.defaults = vec![openrunner_protocol::job_message::Token::new(
        openrunner_protocol::job_message::TokenValue::String("not-a-map".to_owned()),
    )];
    assert!(evaluate_job_defaults(&bad_defaults, &contexts, None).is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn setup_job_reports_missing_launch_endpoint_when_preparing_action_step() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    if let Some(vars) = body["variables"].as_object_mut() {
        vars.remove("system.github.launch_endpoint");
    }
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000010",
        "type": "action",
        "condition": "success()",
        "reference": {
            "type": "repository",
            "name": "actions/checkout",
            "ref": "v4",
            "repositoryType": "GitHub"
        }
    }]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    run_job(&tls, hosting(with_docker(root.path()))).await;
    assert_eq!(
        records(&tls).await,
        vec![("Set up job".to_owned(), json!(3))]
    );
    let log = uploaded(&tls, JOB_BLOB).await;
    assert!(
        log.iter().any(|line| line
            .contains("##[error]Missing required variable 'system.github.launch_endpoint'")),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn setup_job_logs_env_defaults_and_display_name_debug_lines() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    body["steps"][0]["displayNameToken"] = json!({ "type": 3, "expr": "steps.prev.outputs.x" });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    run_job(&tls, hosting(with_docker(root.path()))).await;
    let log = uploaded(&tls, JOB_BLOB).await;
    assert!(log.contains(&"##[debug]Evaluating job-level environment variables".to_owned()));
    assert!(log.contains(&"##[debug]Evaluating job defaults".to_owned()));
    assert!(
        log.contains(
            &"##[debug]Set step 'example-a0e7e105eac3' display name to: '${{ steps.prev.outputs.x }}'"
                .to_owned()
        ),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn setup_job_logs_proxies_debug_boundaries_and_bad_permissions() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["variables"][crate::contexts::STEP_DEBUG] = json!({ "value": "true" });
    body["variables"]["system.github.token.permissions"] = json!({ "value": "not-json" });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let (proxies, unusable) = openrunner_protocol::proxy::Proxies::from_env(&|name| match name {
        "http_proxy" => Some("http://user:hidden-word@127.0.0.1:8080".to_owned()),
        "https_proxy" => Some("https://127.0.0.1:8443".to_owned()),
        _ => None,
    });
    assert_eq!(unusable, Vec::new());
    let mut job_settings = settings(root.path());
    job_settings.proxies = proxies;
    run_job(&tls, hosting(job_settings)).await;
    let log = uploaded(&tls, JOB_BLOB).await;
    let reg = registration(&tls, false);
    let temp = root
        .path()
        .join("work")
        .join(&reg.settings.agent_name)
        .join("_temp");
    let expected_temp = format!("##[debug]Cleaning runner temp folder: {}", temp.display());
    for needle in [
        "##[debug]Starting: basic",
        expected_temp.as_str(),
        "##[debug]Starting: Set up job",
        "Fail to parse and display GITHUB_TOKEN permissions list:",
        "Runner is running behind proxy server 'http://127.0.0.1:8080/' for all HTTP requests.",
        "Runner is running behind proxy server 'https://127.0.0.1:8443/' for all HTTPS requests.",
        "##[debug]Finishing: Set up job",
        "##[debug]Finishing: basic",
    ] {
        assert!(
            log.iter().any(|seen| seen.contains(needle)),
            "{needle}: {log:?}"
        );
    }
    // The log also holds the random name of the temporary directory, which can
    // hold any short text.
    assert!(
        !log.iter().any(|seen| seen.contains("hidden-word")),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn macos_job_without_docker_sets_up_and_skips_initialize_containers() {
    let tls = TlsMock::start().await;
    let body = job_body(&tls);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let work = root.path().join("work/runner");
    assert!(fs::create_dir_all(work.join("_actions/a")).is_ok());
    assert!(fs::write(work.join("_actions/a/index.js"), "keep").is_ok());
    assert!(fs::create_dir_all(work.join("_tool/node/20")).is_ok());
    assert!(fs::write(work.join("_tool/node/20/bin"), "keep").is_ok());
    assert!(fs::create_dir_all(work.join("example-4de3a61bce0b/example-4de3a61bce0b")).is_ok());
    assert!(
        fs::write(
            work.join("example-4de3a61bce0b/example-4de3a61bce0b/stale.txt"),
            "remove"
        )
        .is_ok()
    );

    let mut job_settings = settings(root.path());
    job_settings.execution_mode = crate::config::ExecutionPolicy::Auto;
    let mut host = hosting(job_settings);
    host.identity.os = "macOS".to_owned();
    host.identity.architecture = "ARM64".to_owned();
    let message = job_request(&tls);
    let _ = with_host(
        &tls,
        &registration(&tls, false),
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            let Ok(()) = listener.open().await else {
                panic!("open listener");
            };
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    let log = uploaded(&tls, JOB_BLOB).await;
    assert!(
        !log.iter()
            .any(|line| line.contains("docker: command not found")),
        "expected macOS job setup to skip docker lookup: {log:?}"
    );
    let step_names: Vec<String> = records(&tls).await.into_iter().map(|(n, _)| n).collect();
    assert!(
        step_names.contains(&"Set up job".to_owned()),
        "{step_names:?}"
    );
    assert!(
        step_names.contains(&"Complete job".to_owned()),
        "{step_names:?}"
    );
    assert!(
        !step_names.contains(&"Initialize containers".to_owned()),
        "{step_names:?}"
    );
    assert!(
        !step_names.contains(&"Stop containers".to_owned()),
        "{step_names:?}"
    );
    assert!(work.join("_actions/a/index.js").is_file());
    assert!(work.join("_tool/node/20/bin").is_file());
    assert_eq!(
        entries(&work.join("example-4de3a61bce0b/example-4de3a61bce0b")),
        Some(Vec::new())
    );
    assert_eq!(entries(&work.join("_temp")), Some(Vec::new()));
}

#[tokio::test(flavor = "current_thread")]
async fn macos_host_policy_refuses_job_container_and_service_containers() {
    for (field, val) in [
        ("jobContainer", json!({ "type": 0, "lit": "alpine:3.20" })),
        (
            "jobServiceContainers",
            json!({
                "type": 2,
                "map": [{
                    "Key": { "type": 0, "lit": "redis" },
                    "Value": { "type": 0, "lit": "redis:7" }
                }]
            }),
        ),
    ] {
        let tls = TlsMock::start().await;
        let mut body = job_body(&tls);
        body[field] = val;
        serving(&tls, &body).await;
        blobs(&tls, 201).await;
        let Ok(root) = TempDir::new() else {
            panic!("create temp dir");
        };
        let mut job_settings = settings(root.path());
        job_settings.execution_mode = crate::config::ExecutionPolicy::Host;
        let mut host = hosting(job_settings);
        host.identity.os = "macOS".to_owned();
        host.identity.architecture = "ARM64".to_owned();
        let message = job_request(&tls);
        let _ = with_host(
            &tls,
            &registration(&tls, false),
            no_files(),
            vss::CONNECTION,
            host,
            async |listener| {
                let Ok(()) = listener.open().await else {
                    panic!("open listener");
                };
                handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
            },
        )
        .await;
        let log = uploaded(&tls, JOB_BLOB).await;
        assert!(
            log.iter().any(|line| {
                line.contains("##[error]Container operations are only supported on Linux runners")
            }),
            "{field}: {log:?}"
        );
    }
}

async fn run_os_container_setup_case(
    os: &str,
    field: Option<(&str, Value)>,
    policy: crate::config::ExecutionPolicy,
    install_docker: bool,
) -> (Vec<String>, Vec<String>) {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    if let Some((key, val)) = field {
        body[key] = val;
    }
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let mut job_settings = if install_docker {
        with_docker(root.path())
    } else {
        settings(root.path())
    };
    job_settings.execution_mode = policy;
    let mut host = hosting(job_settings);
    host.identity.os = os.to_owned();
    host.identity.architecture = "ARM64".to_owned();
    let message = job_request(&tls);
    let _ = with_host(
        &tls,
        &registration(&tls, false),
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            let Ok(()) = listener.open().await else {
                panic!("open listener");
            };
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    let step_names = records(&tls).await.into_iter().map(|(n, _)| n).collect();
    let log = uploaded(&tls, JOB_BLOB).await;
    (step_names, log)
}

#[tokio::test(flavor = "current_thread")]
async fn macos_auto_promotes_job_container_and_service_containers() {
    for (field, val) in [
        ("jobContainer", json!({ "type": 0, "lit": "alpine:3.20" })),
        (
            "jobServiceContainers",
            json!({
                "type": 2,
                "map": [{
                    "Key": { "type": 0, "lit": "redis" },
                    "Value": { "type": 0, "lit": "redis:7" }
                }]
            }),
        ),
    ] {
        let (step_names, log) = run_os_container_setup_case(
            "macOS",
            Some((field, val)),
            crate::config::ExecutionPolicy::Auto,
            true,
        )
        .await;
        assert!(
            step_names.contains(&"Initialize containers".to_owned()),
            "{field}: {step_names:?} log={log:?}"
        );
        assert!(
            step_names.contains(&"Stop containers".to_owned()),
            "{field}: {step_names:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn macos_auto_job_container_without_docker_fails_with_command_not_found() {
    let (step_names, log) = run_os_container_setup_case(
        "macOS",
        Some(("jobContainer", json!({ "type": 0, "lit": "alpine:3.20" }))),
        crate::config::ExecutionPolicy::Auto,
        false,
    )
    .await;
    assert!(!step_names.contains(&"Initialize containers".to_owned()));
    assert!(
        log.iter()
            .any(|line| line.contains("docker: command not found")),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn macos_container_policy_prepares_container_without_explicit_job_container() {
    let (step_names, log) = run_os_container_setup_case(
        "macOS",
        None,
        crate::config::ExecutionPolicy::Container,
        true,
    )
    .await;
    assert!(
        step_names.contains(&"Initialize containers".to_owned()),
        "{step_names:?} log={log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn linux_auto_runs_plain_job_on_host_without_docker() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000031",
        "type": "action",
        "contextName": "linux_host",
        "condition": "success()",
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [
                { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "printf 'linux host ok\\n'" } },
                { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "sh" } }
            ]
        }
    }]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let mut job_settings = settings(root.path());
    job_settings.execution_mode = crate::config::ExecutionPolicy::Auto;
    job_settings.cwd = root.path().display().to_string();
    job_settings.env = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let mut host = hosting(job_settings);
    host.identity.os = "Linux".to_owned();
    host.identity.architecture = "ARM64".to_owned();
    let message = job_request(&tls);
    let _ = with_host(
        &tls,
        &registration(&tls, false),
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            let Ok(()) = listener.open().await else {
                panic!("open listener");
            };
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    let step_names: Vec<String> = records(&tls).await.into_iter().map(|(n, _)| n).collect();
    assert!(!step_names.contains(&"Initialize containers".to_owned()));
    assert!(!step_names.contains(&"Stop containers".to_owned()));
    let log = uploaded(&tls, JOB_BLOB).await;
    assert!(
        log.iter().any(|line| line.contains("linux host ok")),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn linux_host_policy_refuses_job_container_and_service_containers() {
    for (field, val) in [
        ("jobContainer", json!({ "type": 0, "lit": "alpine:3.20" })),
        (
            "jobServiceContainers",
            json!({
                "type": 2,
                "map": [{
                    "Key": { "type": 0, "lit": "redis" },
                    "Value": { "type": 0, "lit": "redis:7" }
                }]
            }),
        ),
    ] {
        let (_, log) = run_os_container_setup_case(
            "Linux",
            Some((field, val)),
            crate::config::ExecutionPolicy::Host,
            false,
        )
        .await;
        assert!(
            log.iter().any(|line| {
                line.contains("##[error]Container operations are disabled in host execution mode")
            }),
            "{field}: {log:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn linux_auto_promotes_job_container_and_service_containers() {
    for (field, val) in [
        ("jobContainer", json!({ "type": 0, "lit": "alpine:3.20" })),
        (
            "jobServiceContainers",
            json!({
                "type": 2,
                "map": [{
                    "Key": { "type": 0, "lit": "redis" },
                    "Value": { "type": 0, "lit": "redis:7" }
                }]
            }),
        ),
    ] {
        let (step_names, log) = run_os_container_setup_case(
            "Linux",
            Some((field, val)),
            crate::config::ExecutionPolicy::Auto,
            true,
        )
        .await;
        assert!(
            step_names.contains(&"Initialize containers".to_owned()),
            "{field}: {step_names:?} log={log:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn macos_job_uploads_step_summary_before_temp_cleanup() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000021",
        "type": "action",
        "contextName": "sum",
        "condition": "success()",
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [
                { "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": "printf '## mac summary\\n' >> \"$GITHUB_STEP_SUMMARY\"" } },
                { "Key": { "type": 0, "lit": "shell" }, "Value": { "type": 0, "lit": "sh" } }
            ]
        }
    }]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let summary_url_path =
        "/results/twirp/results.services.receiver.Receiver/GetStepSummarySignedBlobURL";
    let summary_meta_path =
        "/results/twirp/results.services.receiver.Receiver/CreateStepSummaryMetadata";
    mount(
        &tls,
        "POST",
        summary_url_path,
        json_answer(
            200,
            &json!({
                "summary_url": tls.url("/summary_blob?sp=cw&sig=sig"),
                "soft_size_limit": "1048576",
                "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
            }),
        ),
        10,
    )
    .await;
    mount(
        &tls,
        "POST",
        summary_meta_path,
        json_answer(200, &json!({ "ok": true })),
        10,
    )
    .await;
    mount(&tls, "PUT", "/summary_blob", ResponseTemplate::new(201), 10).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    let mut job_settings = settings(root.path());
    job_settings.execution_mode = crate::config::ExecutionPolicy::Auto;
    job_settings.cwd = root.path().display().to_string();
    job_settings.env = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let mut host = hosting(job_settings);
    host.identity.os = "macOS".to_owned();
    host.identity.architecture = "ARM64".to_owned();
    let message = job_request(&tls);
    let (_, ran) = with_host(
        &tls,
        &registration(&tls, false),
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            let Ok(()) = listener.open().await else {
                panic!("open listener");
            };
            handle_and_run(listener, &message, &mut AcquireThrottle::default()).await
        },
    )
    .await;
    assert!(
        !ran.lines.has("a log block could not be read"),
        "expected no log block read error"
    );
    assert_eq!(requests(&tls, "PUT", "/summary_blob").await.len(), 1);
    assert_eq!(requests(&tls, "POST", summary_meta_path).await.len(), 1);
    let work = root.path().join("work/runner");
    assert_eq!(entries(&work.join("_temp")), Some(Vec::new()));
    assert_eq!(
        entries(&work.join("example-4de3a61bce0b/example-4de3a61bce0b")),
        Some(Vec::new())
    );
}
