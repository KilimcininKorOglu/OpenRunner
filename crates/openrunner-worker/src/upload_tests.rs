use std::cell::RefCell;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use openrunner_protocol::feed::{FeedError, feed_url};
use openrunner_protocol::github::Secret;
use openrunner_protocol::http::upgrade_builder;
use openrunner_protocol::results::{StepConclusion, StepStatus};
use openrunner_testkit::{TlsMock, WsAnswer, WsServer};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::log::Block;

const PLAN: &str = "3a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const JOB: &str = "5b6c7d8e-9f0a-4b1c-8d2e-3f4a5b6c7d8e";
const STEP: &str = "7c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f";

const STEP_URL: &str = "/twirp/results.services.receiver.Receiver/GetStepLogsSignedBlobURL";
const STEP_METADATA: &str = "/twirp/results.services.receiver.Receiver/CreateStepLogsMetadata";
const SUMMARY_URL: &str = "/twirp/results.services.receiver.Receiver/GetStepSummarySignedBlobURL";
const SUMMARY_METADATA: &str =
    "/twirp/results.services.receiver.Receiver/CreateStepSummaryMetadata";
const JOB_URL: &str = "/twirp/results.services.receiver.Receiver/GetJobLogsSignedBlobURL";
const JOB_METADATA: &str = "/twirp/results.services.receiver.Receiver/CreateJobLogsMetadata";
const DIAG_URL: &str = "/twirp/results.services.receiver.Receiver/GetJobDiagLogsSignedBlobURL";
const STEPS_UPDATE: &str =
    "/twirp/github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate";
const BLOB: &str = "/blob";

const CONTENT: &[u8] = b"\xEF\xBB\xBF2000-02-29T12:34:56.7899999Z line\n";

/// 2000-02-29T12:34:56.789 UTC with digits after the milliseconds.
fn clock() -> SystemTime {
    UNIX_EPOCH + Duration::new(951_827_696, 789_999_900)
}

const UPLOADED_AT: &str = "2000-02-29T12:34:56.789Z";

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

/// A fresh directory for one test's block files.
struct Dir(PathBuf);

impl Dir {
    fn new(test: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("openrunner-upload-{}-{test}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path).expect("remove an old test directory");
        }
        fs::create_dir(&path).expect("create the test directory");
        Self(path)
    }

    fn block(&self, record_id: &str, first: bool, last: bool) -> Upload {
        let path = self.0.join(format!("{record_id}.1"));
        fs::write(&path, CONTENT).expect("write a block file");
        Upload {
            record_id: record_id.to_owned(),
            shown_in: record_id.to_owned(),
            kind: UploadKind::Log,
            block: Block {
                path,
                first,
                last,
                total_lines: 3,
            },
        }
    }

    #[cfg(unix)]
    fn mode(&self, mode: u32) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(mode))
            .expect("set the test directory mode");
    }

    fn remove(self) {
        fs::remove_dir_all(&self.0).expect("remove the test directory");
    }
}

/// A results service and blob store that answer with `put` for each blob
/// request and with `metadata` for each metadata call.
async fn serving(put: u16, metadata: u16) -> TlsMock {
    let tls = TlsMock::start().await;
    let logs = json!({
        "logs_url": tls.url(&format!("{BLOB}?sp=cw&sig=signed")),
        "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
    });
    for at in [STEP_URL, JOB_URL] {
        mount(
            &tls,
            "POST",
            at,
            ResponseTemplate::new(200).set_body_json(&logs),
        )
        .await;
    }
    let ok = ResponseTemplate::new(metadata).set_body_json(json!({ "ok": true }));
    for at in [STEP_METADATA, JOB_METADATA, STEPS_UPDATE] {
        mount(&tls, "POST", at, ok.clone()).await;
    }
    mount(&tls, "PUT", BLOB, ResponseTemplate::new(put)).await;
    tls
}

async fn mount(tls: &TlsMock, verb: &str, at: &str, template: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(template)
        .mount(tls.server())
        .await;
}

/// A sender for `tls` whose reports are counted in `reports`.
fn sender(tls: &TlsMock, reports: &Rc<RefCell<u32>>) -> ResultsSender {
    let token = Secret::new("access-token".to_owned());
    let reports = Rc::clone(reports);
    ResultsSender {
        client: tls.trusting_client(),
        results: Results::new(&tls.url("/"), token, vss::CONNECTION, no_pause).unwrap(),
        plan_id: PLAN.to_owned(),
        job_id: JOB.to_owned(),
        use_sdk: false,
        policy: vss::CONNECTION,
        pause: no_pause,
        clock,
        feed: None,
        keep_step_logs: false,
        report: Box::new(move |_| *reports.borrow_mut() += 1),
    }
}

async fn requests(tls: &TlsMock) -> Vec<wiremock::Request> {
    tls.server().received_requests().await.unwrap_or_default()
}

/// Each request as `METHOD path?query`.
async fn calls(tls: &TlsMock) -> Vec<String> {
    requests(tls)
        .await
        .iter()
        .map(|request| {
            let query = request.url.query().map(|query| format!("?{query}"));
            format!(
                "{} {}{}",
                request.method,
                request.url.path(),
                query.unwrap_or_default()
            )
        })
        .collect()
}

async fn body_of(tls: &TlsMock, at: &str) -> Value {
    let requests = requests(tls).await;
    let request = requests
        .iter()
        .find(|request| request.url.path() == at)
        .unwrap();
    request.body_json().unwrap()
}

fn header<'a>(request: &'a wiremock::Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .get(name)
        .map(|value| value.to_str().unwrap())
}

#[tokio::test(flavor = "current_thread")]
async fn a_single_block_step_log_gets_its_url_blob_and_metadata_then_goes() {
    // A step log: URL, the one block as a block blob with text/plain,
    // metadata with the lines.
    let tls = serving(201, 200).await;
    let dir = Dir::new("single");
    let upload = dir.block(STEP, true, true);
    let reports = Rc::new(RefCell::new(0));
    sender(&tls, &reports).upload(&upload).await.unwrap();
    assert_eq!(
        calls(&tls).await,
        [
            format!("POST {STEP_URL}"),
            format!("PUT {BLOB}?sp=cw&sig=signed"),
            format!("POST {STEP_METADATA}"),
        ]
    );
    assert_eq!(
        body_of(&tls, STEP_URL).await,
        json!({ "workflow_job_run_backend_id": JOB, "workflow_run_backend_id": PLAN, "step_backend_id": STEP })
    );
    let put = &requests(&tls).await[1];
    assert_eq!(put.body, CONTENT);
    assert_eq!(header(put, "content-type"), Some("text/plain"));
    assert_eq!(header(put, "x-ms-blob-type"), Some("BlockBlob"));
    assert_eq!(
        body_of(&tls, STEP_METADATA).await,
        json!({
            "workflow_run_backend_id": PLAN,
            "workflow_job_run_backend_id": JOB,
            "step_backend_id": STEP,
            "uploaded_at": UPLOADED_AT,
            "line_count": 3,
        })
    );
    assert!(!upload.block.path.exists());
    assert_eq!(*reports.borrow(), 0);
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn a_block_of_the_job_record_goes_to_the_job_log_calls() {
    // The job's own record id is the job log.
    let tls = serving(201, 200).await;
    let dir = Dir::new("job");
    let upload = dir.block(JOB, true, true);
    let reports = Rc::new(RefCell::new(0));
    sender(&tls, &reports).upload(&upload).await.unwrap();
    assert_eq!(
        calls(&tls).await,
        [
            format!("POST {JOB_URL}"),
            format!("PUT {BLOB}?sp=cw&sig=signed"),
            format!("POST {JOB_METADATA}"),
        ]
    );
    assert_eq!(
        body_of(&tls, JOB_METADATA).await,
        json!({
            "workflow_run_backend_id": PLAN,
            "workflow_job_run_backend_id": JOB,
            "uploaded_at": UPLOADED_AT,
            "line_count": 3,
        })
    );
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn a_first_block_that_is_not_the_last_starts_an_append_blob_without_metadata() {
    // The first block starts an append blob; metadata comes only after the
    // last block.
    let tls = serving(201, 200).await;
    let dir = Dir::new("first");
    let upload = dir.block(STEP, true, false);
    let reports = Rc::new(RefCell::new(0));
    sender(&tls, &reports).upload(&upload).await.unwrap();
    assert_eq!(
        calls(&tls).await,
        [
            format!("POST {STEP_URL}"),
            format!("PUT {BLOB}?sp=cw&sig=signed"),
            format!("PUT {BLOB}?sp=cw&sig=signed&comp=appendblock"),
        ]
    );
    assert!(!upload.block.path.exists());
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_blob_upload_keeps_the_block_file_and_sends_no_metadata() {
    // The block file is deleted only after a successful upload.
    let tls = serving(403, 200).await;
    let dir = Dir::new("failed-blob");
    let upload = dir.block(STEP, true, true);
    let reports = Rc::new(RefCell::new(0));
    assert!(sender(&tls, &reports).upload(&upload).await.is_err());
    assert_eq!(
        calls(&tls).await,
        [
            format!("POST {STEP_URL}"),
            format!("PUT {BLOB}?sp=cw&sig=signed")
        ]
    );
    assert_eq!(fs::read(&upload.block.path).unwrap(), CONTENT);
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_metadata_call_keeps_the_block_file() {
    let tls = serving(201, 400).await;
    let dir = Dir::new("failed-metadata");
    let upload = dir.block(STEP, true, true);
    let reports = Rc::new(RefCell::new(0));
    assert!(sender(&tls, &reports).upload(&upload).await.is_err());
    assert_eq!(fs::read(&upload.block.path).unwrap(), CONTENT);
    dir.remove();
}

/// The history keeps the step logs. The job log repeats their lines, so its
/// block goes.
#[tokio::test(flavor = "current_thread")]
async fn a_kept_step_log_stays_after_its_upload_and_the_job_log_goes() {
    let tls = serving(201, 200).await;
    let dir = Dir::new("history");
    let step = dir.block(STEP, true, true);
    let job = dir.block(JOB, true, true);
    let reports = Rc::new(RefCell::new(0));
    let keeping = ResultsSender {
        keep_step_logs: true,
        ..sender(&tls, &reports)
    };
    keeping.upload(&step).await.unwrap();
    keeping.upload(&job).await.unwrap();
    assert_eq!(fs::read(&step.block.path).unwrap(), CONTENT);
    assert!(!job.block.path.exists());
    assert_eq!(*reports.borrow(), 0);
    dir.remove();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_block_file_that_cannot_be_removed_is_reported_and_the_upload_stands() {
    // A failed delete after a successful upload is only reported.
    let tls = serving(201, 200).await;
    let dir = Dir::new("kept");
    let upload = dir.block(STEP, true, true);
    dir.mode(0o500);
    let reports = Rc::new(RefCell::new(0));
    let result = sender(&tls, &reports).upload(&upload).await;
    dir.mode(0o700);
    result.unwrap();
    assert_eq!(*reports.borrow(), 1);
    assert_eq!(calls(&tls).await.len(), 3);
    assert!(upload.block.path.exists());
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn a_step_update_names_the_parent_as_the_job() {
    // `workflow_job_run_backend_id` is the parent record of the steps.
    let tls = serving(201, 200).await;
    let reports = Rc::new(RefCell::new(0));
    let step = Step {
        external_id: STEP,
        number: 1,
        name: "Run",
        status: StepStatus::InProgress,
        started_at: None,
        completed_at: None,
        conclusion: StepConclusion::Unknown,
    };
    sender(&tls, &reports)
        .update("parent-record", &[step])
        .await
        .unwrap();
    let body = body_of(&tls, STEPS_UPDATE).await;
    assert_eq!(body["workflow_job_run_backend_id"], "parent-record");
    assert_eq!(body["workflow_run_backend_id"], PLAN);
    assert_eq!(body["steps"][0]["external_id"], STEP);
}

/// The message of one line, in the recorded layout
/// (`tests/fixtures/feed/frames.jsonl`).
const ONE_LINE: &str = "{\n  \"value\": [\n    \"line\"\n  ],\n  \"stepId\": \"7c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f\",\n  \"startLine\": 4,\n  \"count\": 1\n}";

#[tokio::test(flavor = "current_thread")]
async fn a_feed_batch_goes_over_the_socket_and_the_close_ends_it() {
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let reports = Rc::new(RefCell::new(0));
    let feeding = feeding_sender(&tls, &server, &reports);
    assert!(feeding.start_feed().await.is_empty());
    assert_eq!(server.heads().len(), 1);
    assert!(feeding.feed(STEP, &["line"], 4).await.is_empty());
    assert!(feeding.close_feed().is_none());
    let frames = server.wait(0, 2).await;
    assert_eq!(frames[0].opcode, 1);
    assert!(frames[0].fin);
    assert_eq!(frames[0].payload, ONE_LINE.as_bytes());
    assert_eq!(frames[1].opcode, 8);
    assert_eq!(*reports.borrow(), 0);
}

/// A sender whose feed goes to `server`.
fn feeding_sender(tls: &TlsMock, server: &WsServer, reports: &Rc<RefCell<u32>>) -> ResultsSender {
    let client = server.trusting(upgrade_builder()).build().unwrap();
    let url = feed_url(&server.url("/ingest.sock")).unwrap();
    let token = Secret::new("feed-token".to_owned());
    ResultsSender {
        feed: Some(Feed::new(Wss::new(client, url, token))),
        ..sender(tls, reports)
    }
}

fn is_refused_upgrade(error: &QueueError) -> bool {
    matches!(error, QueueError::Feed(FeedError::Status(_)))
}

// The feed connection is tried three times; the call that met the failures
// hands them to the queue.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_feed_upgrade_goes_back_to_the_queue() {
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::NoUpgrade, None).await;
    let reports = Rc::new(RefCell::new(0));
    let started = feeding_sender(&tls, &server, &reports).start_feed().await;
    assert_eq!(started.len(), 3, "{started:?}");
    assert!(started.iter().all(is_refused_upgrade), "{started:?}");
    let fed = feeding_sender(&tls, &server, &reports)
        .feed(STEP, &["line"], 1)
        .await;
    assert_eq!(fed.len(), 3, "{fed:?}");
    assert!(fed.iter().all(is_refused_upgrade), "{fed:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_batch_that_goes_on_a_new_socket_tells_that_the_failure_was_made_good() {
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::Upgrade, Some(1)).await;
    let reports = Rc::new(RefCell::new(0));
    let feeding = feeding_sender(&tls, &server, &reports);
    assert!(feeding.feed(STEP, &["first"], 1).await.is_empty());
    server.wait(0, 1).await;
    // The close frame reaches the client.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let fed = feeding.feed(STEP, &["line"], 4).await;
    assert!(
        matches!(fed[..], [QueueError::FeedRetried(FeedError::Closed)]),
        "{fed:?}"
    );
    assert_eq!(server.wait(1, 1).await[0].payload, ONE_LINE.as_bytes());
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_without_a_feed_sends_no_lines() {
    let tls = TlsMock::start().await;
    let reports = Rc::new(RefCell::new(0));
    let plain = sender(&tls, &reports);
    assert!(plain.start_feed().await.is_empty());
    assert!(plain.feed(STEP, &["line"], 1).await.is_empty());
    assert!(plain.close_feed().is_none());
    assert_eq!(requests(&tls).await.len(), 0);
}

fn temp_file(dir: &Dir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.0.join(name);
    assert!(fs::write(&path, bytes).is_ok(), "write temp upload file");
    path
}

#[tokio::test(flavor = "current_thread")]
async fn summary_upload_sends_plain_blob_and_metadata_without_text_content_type() {
    let dir = Dir::new("summary-ok");
    let path = temp_file(&dir, "summary", b"# Summary\nhello\n");
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        SUMMARY_URL,
        ResponseTemplate::new(200).set_body_json(json!({
            "summary_url": tls.url(&format!("{BLOB}?sp=cw&sig=signed")),
            "soft_size_limit": "1024",
            "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
        })),
    )
    .await;
    mount(
        &tls,
        "POST",
        SUMMARY_METADATA,
        ResponseTemplate::new(200).set_body_json(json!({ "ok": true })),
    )
    .await;
    mount(&tls, "PUT", BLOB, ResponseTemplate::new(201)).await;

    let reports = Rc::new(RefCell::new(0));
    let upload = Upload {
        record_id: STEP.to_owned(),
        shown_in: JOB.to_owned(),
        kind: UploadKind::Summary,
        block: Block {
            path: path.clone(),
            first: true,
            last: true,
            total_lines: 0,
        },
    };
    let result = sender(&tls, &reports).upload(&upload).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!path.exists());

    let reqs = requests(&tls).await;
    let Some(put) = reqs.iter().find(|r| r.method == "PUT") else {
        panic!("missing PUT request");
    };
    assert_eq!(put.headers.get("content-type"), None);
    assert_eq!(put.body, b"# Summary\nhello\n");

    let meta = body_of(&tls, SUMMARY_METADATA).await;
    assert_eq!(meta["step_backend_id"], STEP);
    assert_eq!(meta["size"], 16);
    assert_eq!(meta["uploaded_at"], UPLOADED_AT);
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn summary_upload_refuses_when_exceeding_soft_size_limit() {
    let dir = Dir::new("summary-too-large");
    let path = temp_file(&dir, "summary", b"0123456789abcdef");
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        SUMMARY_URL,
        ResponseTemplate::new(200).set_body_json(json!({
            "summary_url": tls.url(&format!("{BLOB}?sp=cw&sig=signed")),
            "soft_size_limit": "8",
            "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
        })),
    )
    .await;

    let reports = Rc::new(RefCell::new(0));
    let upload = Upload {
        record_id: STEP.to_owned(),
        shown_in: JOB.to_owned(),
        kind: UploadKind::Summary,
        block: Block {
            path: path.clone(),
            first: true,
            last: true,
            total_lines: 0,
        },
    };
    let Err(error) = sender(&tls, &reports).upload(&upload).await else {
        panic!("expected SummaryTooLarge");
    };
    assert!(matches!(
        error,
        QueueError::SummaryTooLarge { size: 16, limit: 8 }
    ));
    assert!(path.exists());
    dir.remove();
}

#[tokio::test(flavor = "current_thread")]
async fn diag_upload_sends_zip_blob_without_metadata() {
    let dir = Dir::new("diag-ok");
    let path = temp_file(&dir, "diag.zip", b"PK\x03\x04diag");
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        DIAG_URL,
        ResponseTemplate::new(200).set_body_json(json!({
            "diag_logs_url": tls.url(&format!("{BLOB}?sp=cw&sig=signed")),
            "blob_storage_type": "BLOB_STORAGE_TYPE_AZURE",
        })),
    )
    .await;
    mount(&tls, "PUT", BLOB, ResponseTemplate::new(201)).await;

    let reports = Rc::new(RefCell::new(0));
    let upload = Upload {
        record_id: JOB.to_owned(),
        shown_in: JOB.to_owned(),
        kind: UploadKind::DiagLog,
        block: Block {
            path: path.clone(),
            first: true,
            last: true,
            total_lines: 0,
        },
    };
    let result = sender(&tls, &reports).upload(&upload).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!path.exists());
    assert_eq!(
        calls(&tls).await,
        vec![
            format!("POST {DIAG_URL}"),
            format!("PUT {BLOB}?sp=cw&sig=signed"),
        ]
    );
    dir.remove();
}
