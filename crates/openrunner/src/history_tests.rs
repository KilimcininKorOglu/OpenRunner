use std::fs::File;
use std::future::ready;
use std::os::unix::fs::symlink;

use openrunner_testkit::TlsMock;
use openrunner_worker::log::Block;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::job::tests::{renew_gone, renewed};
use crate::job::{NO_RESULTS, SHUTDOWN_SIGNAL, Stop, UNREADABLE};
use crate::listener::tests::{hosting, json_answer, mount, requests};
use crate::setup::JobSettings;
use crate::setup::tests::{
    SETUP_LINES, STEP_BLOB, STEPS_UPDATE, blobs, block_lines, entries, job_body, mode,
    run_cancelled_after, run_job, run_without_error_lines, serving, settings, uploaded,
};
use crate::steps::tests::{
    Answer, NETWORK_MADE, START, calls, on_fake, recorded, run_stopped, serve,
};

const DAY: Duration = Duration::from_hours(24);
const FIRST: &str = "7c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f";
const SECOND: &str = "8d9e0f1a-2b3c-4d4e-8f5a-6b7c8d9e0f1a";
const THIRD: &str = "9e0f1a2b-3c4d-4e5f-9a6b-7c8d9e0f1a2b";

/// `settings(root)` with the history on in `<root>/history`.
fn recording(root: &Path) -> JobSettings {
    JobSettings {
        history: History::new(root.join("history"), Limits::default(), true),
        ..settings(root)
    }
}

/// Starts a job in `history` that nothing cancels.
pub(crate) async fn started(history: &History, record: JobRecord) -> Rc<Recorder> {
    let canceller = Canceller::new(|timeout| timeout);
    history.start(record, canceller).await.unwrap()
}

/// The directory of the only job in the history of `root`.
fn only_job(root: &Path) -> PathBuf {
    let jobs = entries(&root.join("history")).unwrap();
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    jobs[0].clone()
}

fn record(job: &Path) -> Value {
    serde_json::from_slice(&fs::read(job.join(RECORD)).unwrap()).unwrap()
}

/// The names of the files in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = entries(dir)
        .unwrap()
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

/// The last string member `name` of the github context of a job message.
fn github(body: &Value, name: &str) -> Value {
    let members = body["contextData"]["github"]["d"].as_array().unwrap();
    let member = members.iter().rfind(|member| member["k"] == name).unwrap();
    assert!(member["v"].is_string(), "{name}");
    member["v"].clone()
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_stays_in_the_history_with_its_step_logs_and_its_record() {
    let tls = TlsMock::start().await;
    let body = job_body(&tls);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let lines = run_job(&tls, hosting(recording(root.path()))).await;
    assert_eq!(lines.count("error: "), 0);
    let job = only_job(root.path());
    let record = record(&job);
    let step = record["steps"][0]["id"].as_str().unwrap();
    // The job log and the pages directory leave nothing.
    assert_eq!(
        names(&job),
        [format!("{step}.1"), RECORD.to_owned()],
        "{record}"
    );
    assert!(!root.path().join("pages").exists());
    let kept = fs::read(job.join(format!("{step}.1"))).unwrap();
    assert_eq!(block_lines(&kept), SETUP_LINES);
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    assert_eq!(mode(&job), 0o700);
    assert_eq!(mode(&job.join(RECORD)), 0o600);
    for (field, member) in [
        ("repository", "repository"),
        ("workflow", "workflow"),
        ("run_id", "run_id"),
        ("run_number", "run_number"),
        ("run_attempt", "run_attempt"),
        ("event", "event_name"),
        ("ref", "ref"),
        ("sha", "sha"),
    ] {
        assert_eq!(record[field], github(&body, member), "{field}");
    }
    assert_eq!(record["job_id"], body["jobId"]);
    assert_eq!(record["name"], "basic");
    assert_eq!(record["registration"], "runner");
    assert_eq!(record["conclusion"], "failure");
    assert_eq!(record["errors"], json!([]));
    assert!(record["started_at"].is_string() && record["finished_at"].is_string());
    assert_eq!(record["steps"].as_array().map(Vec::len), Some(1));
    assert_eq!(record["steps"][0]["number"], 1);
    assert_eq!(record["steps"][0]["name"], "Set up job");
    assert_eq!(record["steps"][0]["status"], "completed");
    assert_eq!(record["steps"][0]["conclusion"], "failure");
}

/// The owner turned the history off for a process without its web interface.
#[tokio::test(flavor = "current_thread")]
async fn a_history_that_is_off_gets_no_job() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(settings(root.path()))).await;
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    assert!(!root.path().join("history").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_log_that_was_not_uploaded_is_in_the_history_too() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 403).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(recording(root.path()))).await;
    let job = only_job(root.path());
    let step = record(&job)["steps"][0]["id"].as_str().unwrap().to_owned();
    let kept = fs::read(job.join(format!("{step}.1"))).unwrap();
    assert_eq!(block_lines(&kept), SETUP_LINES);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_job_is_cancelled_in_the_history() {
    let tls = TlsMock::start().await;
    let late = json_answer(200, &json!({ "ok": true })).set_delay(Duration::from_millis(300));
    mount(&tls, "POST", STEPS_UPDATE, late, 1).await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let host = hosting(recording(root.path()));
    run_cancelled_after(&tls, host, STEPS_UPDATE, 1).await;
    let record = record(&only_job(root.path()));
    assert_eq!(record["conclusion"], "cancelled");
}

/// The job message names no results service, so no step runs; the history
/// says why.
#[tokio::test(flavor = "current_thread")]
async fn a_job_that_cannot_run_is_in_the_history_with_its_reason() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let parameters = &mut body["resources"]["endpoints"][0]["authorization"]["parameters"];
    parameters["AccessToken"] = json!("");
    serving(&tls, &body).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(recording(root.path()))).await;
    let record = record(&only_job(root.path()));
    assert_eq!(record["conclusion"], "failure");
    assert_eq!(record["errors"], json!([NO_RESULTS]));
    assert_eq!(record["steps"], json!([]));
}

/// The line of a shutdown is in the job log alone, which the history does
/// not keep. The job is stopped while an image is pulled.
#[tokio::test(flavor = "current_thread")]
async fn the_error_of_a_shutdown_is_in_the_record_with_every_step() {
    let tls = TlsMock::start().await;
    serve(&tls).await;
    let mut answers = recorded(&START[..NETWORK_MADE]);
    answers.push(Answer::Hold);
    let root = TempDir::new().unwrap();
    let (jobs, dir) = on_fake(&root, &answers);
    let jobs = JobSettings {
        history: History::new(root.path().join("history"), Limits::default(), true),
        ..jobs
    };
    let pulling = async || calls(&dir).len() > NETWORK_MADE;
    run_stopped(&tls, hosting(jobs), Stop::Shutdown, pulling).await;
    let record = record(&only_job(root.path()));
    assert_eq!(record["conclusion"], "failure");
    assert_eq!(record["errors"], json!([SHUTDOWN_SIGNAL]));
    let steps: Vec<(&str, &str)> = record["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| {
            let text = |name: &str| step[name].as_str().unwrap();
            (text("name"), text("conclusion"))
        })
        .collect();
    let expected = [
        ("Set up job", "success"),
        ("Initialize containers", "cancelled"),
        ("Skipped step", "skipped"),
        ("Stop containers", "skipped"),
        ("Complete job", "success"),
    ];
    assert_eq!(steps, expected);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_lock_is_lost_is_abandoned_in_the_history() {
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
        ..recording(root.path())
    };
    run_job(&tls, hosting(jobs)).await;
    let record = record(&only_job(root.path()));
    assert_eq!(record["conclusion"], "abandoned");
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_first_renew_finds_no_job_is_not_in_the_history() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/job/renewjob", renew_gone(), 100).await;
    serving(&tls, &job_body(&tls)).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(recording(root.path()))).await;
    assert!(!root.path().join("history").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_history_that_cannot_be_written_is_reported_and_the_job_runs() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let history = root.path().join("history");
    fs::write(&history, "not a directory").unwrap();
    let lines = run_job(&tls, hosting(recording(root.path()))).await;
    assert_eq!(lines.count("error: The job history failed: "), 1);
    assert_eq!(fs::read_to_string(&history).unwrap(), "not a directory");
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

/// The history never changes the job: it completes even when nothing can say
/// that its history is missing.
#[tokio::test(flavor = "current_thread")]
async fn the_job_completes_when_a_failed_history_cannot_be_reported() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("history"), "not a directory").unwrap();
    run_without_error_lines(&tls, hosting(recording(root.path()))).await;
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}

/// A job message without steps is refused when it is read.
#[tokio::test(flavor = "current_thread")]
async fn a_job_whose_message_cannot_be_read_is_in_the_history_with_its_reason() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([]);
    serving(&tls, &body).await;
    let root = TempDir::new().unwrap();
    run_job(&tls, hosting(recording(root.path()))).await;
    let record = record(&only_job(root.path()));
    let reason = "the job message member steps is refused: the job has no steps";
    assert_eq!(record["job_id"], body["jobId"]);
    assert_eq!(record["conclusion"], "failure");
    assert_eq!(record["errors"], json!([format!("{UNREADABLE} {reason}.")]));
}

/// The limits hold without a restart: each job that ends removes what is
/// over them.
#[tokio::test(flavor = "current_thread")]
async fn the_end_of_a_job_removes_the_jobs_that_are_too_old() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let history = root.path().join("history");
    ended_job(&history, "old", 10, (SystemTime::now(), DAY * 91));
    run_job(&tls, hosting(recording(root.path()))).await;
    let kept = only_job(root.path());
    assert_ne!(kept, history.join("old"));
    assert_eq!(record(&kept)["conclusion"], "failure");
}

/// A job that has ended counts for the limits at once.
#[tokio::test(flavor = "current_thread")]
async fn a_job_alone_over_the_size_limit_goes_when_it_ends() {
    let tls = TlsMock::start().await;
    serving(&tls, &job_body(&tls)).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let dir = root.path().join("history");
    let jobs = JobSettings {
        history: History::new(dir.clone(), limits(90, 0), true),
        ..settings(root.path())
    };
    let lines = run_job(&tls, hosting(jobs)).await;
    assert_eq!(lines.count("error: "), 0);
    assert_eq!(uploaded(&tls, STEP_BLOB).await, SETUP_LINES);
    assert_eq!(names(&dir), Vec::<String>::new());
}

/// A record that no job message fills.
pub(crate) fn empty_record() -> JobRecord {
    JobRecord {
        registration: String::new(),
        job_id: String::new(),
        name: String::new(),
        repository: String::new(),
        workflow: String::new(),
        run_id: String::new(),
        run_number: String::new(),
        run_attempt: String::new(),
        event: String::new(),
        git_ref: String::new(),
        sha: String::new(),
        started_at: String::new(),
        finished_at: None,
        conclusion: None,
        steps: Vec::new(),
        errors: Vec::new(),
    }
}

fn step(id: &'static str, number: i32, status: StepStatus) -> Step<'static> {
    Step {
        external_id: id,
        number,
        name: "Run",
        status,
        started_at: None,
        completed_at: None,
        conclusion: StepConclusion::Unknown,
    }
}

/// Takes every call; an upload removes its file.
struct Taking;

impl Sender for Taking {
    fn upload(&self, upload: &Upload) -> impl Future<Output = Result<(), QueueError>> {
        ready(fs::remove_file(&upload.block.path).map_err(QueueError::Remove))
    }

    fn update(&self, _: &str, _: &[Step<'_>]) -> impl Future<Output = Result<(), QueueError>> {
        ready(Ok(()))
    }

    fn start_feed(&self) -> impl Future<Output = Vec<QueueError>> {
        ready(Vec::new())
    }

    fn feed(&self, _: &str, _: &[&str], _: i64) -> impl Future<Output = Vec<QueueError>> {
        ready(Vec::new())
    }

    fn close_feed(&self) -> Option<QueueError> {
        None
    }

    fn failed(&self, _: &QueueError) {}
}

#[tokio::test(flavor = "current_thread")]
async fn the_record_of_a_running_job_follows_its_steps() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let recorder = started(&history, empty_record()).await;
    let sender = Recorded {
        inner: Taking,
        recorder: Some(Rc::clone(&recorder)),
    };
    let steps = [
        step(SECOND, 2, StepStatus::Pending),
        step(FIRST, 1, StepStatus::InProgress),
    ];
    sender.update("", &steps).await.unwrap();
    let seen = record(recorder.dir());
    assert_eq!(seen["conclusion"], Value::Null);
    assert_eq!(seen["steps"][0]["id"], FIRST);
    assert_eq!(seen["steps"][0]["status"], "in_progress");
    assert_eq!(seen["steps"][1]["status"], "pending");
    // A step that changes is not a new one.
    let ended = Step {
        conclusion: StepConclusion::Success,
        ..step(FIRST, 1, StepStatus::Completed)
    };
    sender.update("", &[ended]).await.unwrap();
    let seen = record(recorder.dir());
    assert_eq!(seen["steps"].as_array().map(Vec::len), Some(2));
    assert_eq!(seen["steps"][0]["conclusion"], "success");
}

#[tokio::test(flavor = "current_thread")]
async fn a_step_summary_stays_and_a_diagnostic_archive_does_not() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let recorder = started(&history, empty_record()).await;
    let sender = Recorded {
        inner: Taking,
        recorder: Some(Rc::clone(&recorder)),
    };
    for kind in [UploadKind::Summary, UploadKind::DiagLog] {
        send(&sender, root.path(), kind, (FIRST, FIRST), "# Result\n").await;
    }
    let summary = format!("{FIRST}.summary");
    assert_eq!(names(recorder.dir()), [summary.as_str(), RECORD]);
    let kept = fs::read_to_string(recorder.dir().join(summary)).unwrap();
    assert_eq!(kept, "# Result\n");
}

/// The page and MCP show the steps of the job, so the summaries of the parts
/// of a composite action belong to its step. All of them stay, and text of
/// one does not run into the next.
#[tokio::test(flavor = "current_thread")]
async fn the_summaries_of_the_parts_of_a_step_stay_with_that_step() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let recorder = started(&history, empty_record()).await;
    let sender = Recorded {
        inner: Taking,
        recorder: Some(Rc::clone(&recorder)),
    };
    let summary = UploadKind::Summary;
    for (part, text) in [(SECOND, "one\n"), (THIRD, "two\n")] {
        send(&sender, root.path(), summary, (part, FIRST), text).await;
    }
    let name = format!("{FIRST}.summary");
    assert_eq!(names(recorder.dir()), [name.as_str(), RECORD]);
    let path = recorder.dir().join(name);
    assert_eq!(fs::read_to_string(&path).unwrap(), "one\n\ntwo\n");
    assert_eq!(mode(&path), 0o600);
}

/// Uploads `text` under the first id of `ids`, shown in the second one.
async fn send(
    sender: &Recorded<Taking>,
    root: &Path,
    kind: UploadKind,
    ids: (&str, &str),
    text: &str,
) {
    let path = root.join("file");
    fs::write(&path, text).unwrap();
    let upload = Upload {
        record_id: ids.0.to_owned(),
        shown_in: ids.1.to_owned(),
        kind,
        block: Block {
            path,
            first: true,
            last: true,
            total_lines: 0,
        },
    };
    sender.upload(&upload).await.unwrap();
}

/// Makes `<history>/<name>` with a record of `bytes` bytes, last written
/// `age` before `now`.
fn ended_job(history: &Path, name: &str, bytes: usize, (now, age): (SystemTime, Duration)) {
    let job = history.join(name);
    fs::create_dir_all(&job).unwrap();
    fs::write(job.join(RECORD), vec![b' '; bytes]).unwrap();
    changed(&job.join(RECORD), now - age);
}

fn changed(path: &Path, at: SystemTime) {
    File::open(path).unwrap().set_modified(at).unwrap();
}

fn limits(days: u32, max_bytes: u64) -> Limits {
    Limits {
        max_age: DAY * days,
        max_bytes,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_goes_once_it_is_older_than_the_limit() {
    let root = TempDir::new().unwrap();
    let now = SystemTime::now();
    ended_job(root.path(), "at-limit", 10, (now, DAY * 90));
    let over = DAY * 90 + Duration::from_secs(1);
    ended_job(root.path(), "over", 10, (now, over));
    let history = History::new(root.path().to_owned(), Limits::default(), true);
    assert_eq!(history.prune(now).await, Vec::<String>::new());
    assert_eq!(names(root.path()), ["at-limit"]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_oldest_jobs_go_until_the_rest_fits() {
    let root = TempDir::new().unwrap();
    let now = SystemTime::now();
    for (name, days) in [("c", 1), ("a", 3), ("b", 2)] {
        ended_job(root.path(), name, 100, (now, DAY * days));
    }
    let history = History::new(root.path().to_owned(), limits(90, 300), true);
    assert_eq!(history.prune(now).await, Vec::<String>::new());
    assert_eq!(names(root.path()), ["a", "b", "c"]);
    history.set_limits(limits(90, 299));
    assert_eq!(history.prune(now).await, Vec::<String>::new());
    assert_eq!(names(root.path()), ["b", "c"]);
    // One job alone over the limit goes too.
    history.set_limits(limits(90, 99));
    assert_eq!(history.prune(now).await, Vec::<String>::new());
    assert_eq!(names(root.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_running_job_is_over_no_limit_until_it_ends() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().to_owned(), limits(0, 0), true);
    let recorder = started(&history, empty_record()).await;
    let later = SystemTime::now() + DAY;
    assert_eq!(history.prune(later).await, Vec::<String>::new());
    assert!(recorder.dir().join(RECORD).exists());
    drop(recorder);
    assert_eq!(history.prune(later).await, Vec::<String>::new());
    assert_eq!(names(root.path()), Vec::<String>::new());
}

/// A job on the host can write to the history: what it leaves there goes at
/// its age, and a link never takes its target with it.
#[tokio::test(flavor = "current_thread")]
async fn what_is_no_job_goes_like_one_and_the_target_of_a_link_stays() {
    let root = TempDir::new().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), vec![b' '; 1000]).unwrap();
    let dir = root.path().join("history");
    let now = SystemTime::now();
    // Neither the age nor the size of a target counts for its link.
    changed(&outside.join("file"), now - DAY * 91);
    ended_job(&dir, "corrupt", 3, (now, DAY * 91));
    fs::create_dir(dir.join("no-record")).unwrap();
    changed(&dir.join("no-record"), now - DAY * 91);
    fs::write(dir.join("a-file"), "").unwrap();
    changed(&dir.join("a-file"), now - DAY * 91);
    fs::create_dir(dir.join("linked-record")).unwrap();
    symlink(outside.join("file"), dir.join("linked-record").join(RECORD)).unwrap();
    symlink(&outside, dir.join("a-link")).unwrap();
    let history = History::new(dir.clone(), limits(90, 500), true);
    assert_eq!(history.prune(now).await, Vec::<String>::new());
    assert_eq!(names(&dir), ["a-link", "linked-record"]);
    let later = now + DAY * 91;
    assert_eq!(history.prune(later).await, Vec::<String>::new());
    assert_eq!(names(&dir), Vec::<String>::new());
    assert_eq!(names(&outside), ["file"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_history_without_a_directory_has_nothing_to_remove() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let failures = history.prune(SystemTime::now()).await;
    assert_eq!(failures, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_cannot_be_removed_is_reported_and_stays() {
    let root = TempDir::new().unwrap();
    let now = SystemTime::now();
    ended_job(root.path(), "job", 10, (now, DAY * 91));
    let set_mode = |mode| {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(root.path().join("job"), mode).unwrap();
    };
    set_mode(0o500);
    let history = History::new(root.path().to_owned(), Limits::default(), true);
    let failures = history.prune(now).await;
    set_mode(0o700);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(root.path().join("job").join(RECORD).exists());
}
