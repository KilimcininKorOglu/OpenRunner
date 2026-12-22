use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openrunner_protocol::results::{Step, StepConclusion, StepStatus};

use super::*;
use crate::log::LogError;
use crate::queue::{QueueError, Queues, Sender, Upload};

const JOB: &str = "0f6a2c1e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";
const SETUP: &str = "7c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f";
const SECOND: &str = "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e";
const SECRET: &str = "hunter2-value";

/// A fixed time with sub-second digits, for the line time format.
fn clock() -> SystemTime {
    UNIX_EPOCH + Duration::new(1_796_667_413, 614_763_600)
}

/// `{time:O} ` of `clock`.
const PREFIX: &str = "2026-12-07T18:16:53.6147636Z ";

const BOM: &str = "\u{feff}";

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    /// The record id and the text of the block file.
    Upload(String, String),
    Update(String, Vec<Sent2>),
    StartFeed,
    Feed(String, Vec<String>, i64),
    CloseFeed,
}

/// The fields of one step of an update.
#[derive(Debug, PartialEq, Eq)]
struct Sent2 {
    id: String,
    number: i32,
    name: String,
    status: StepStatus,
    conclusion: StepConclusion,
    started_at: Option<SystemTime>,
    completed_at: Option<SystemTime>,
}

#[derive(Default)]
struct Fake {
    sent: RefCell<Vec<Sent>>,
    failures: RefCell<Vec<String>>,
}

impl Sender for Fake {
    async fn upload(&self, upload: &Upload) -> Result<(), QueueError> {
        // A real send gives the other loops their turn.
        tokio::task::yield_now().await;
        let text = fs::read_to_string(&upload.block.path).map_err(QueueError::Read)?;
        let sent = Sent::Upload(upload.record_id.clone(), text);
        self.sent.borrow_mut().push(sent);
        Ok(())
    }

    async fn update(&self, parent_id: &str, steps: &[Step<'_>]) -> Result<(), QueueError> {
        tokio::task::yield_now().await;
        let steps = steps.iter().map(sent_step).collect();
        let sent = Sent::Update(parent_id.to_owned(), steps);
        self.sent.borrow_mut().push(sent);
        Ok(())
    }

    async fn start_feed(&self) -> Vec<QueueError> {
        tokio::task::yield_now().await;
        self.sent.borrow_mut().push(Sent::StartFeed);
        Vec::new()
    }

    async fn feed(&self, step_id: &str, lines: &[&str], start_line: i64) -> Vec<QueueError> {
        tokio::task::yield_now().await;
        let lines = lines.iter().map(|line| (*line).to_owned()).collect();
        let sent = Sent::Feed(step_id.to_owned(), lines, start_line);
        self.sent.borrow_mut().push(sent);
        Vec::new()
    }

    fn close_feed(&self) -> Option<QueueError> {
        self.sent.borrow_mut().push(Sent::CloseFeed);
        None
    }

    fn failed(&self, error: &QueueError) {
        self.failures.borrow_mut().push(error.to_string());
    }
}

fn sent_step(step: &Step<'_>) -> Sent2 {
    Sent2 {
        id: step.external_id.to_owned(),
        number: step.number,
        name: step.name.to_owned(),
        status: step.status,
        conclusion: step.conclusion,
        started_at: step.started_at,
        completed_at: step.completed_at,
    }
}

/// A fresh directory for one test's block files.
struct Dir(PathBuf);

impl Dir {
    fn new(test: &str) -> Self {
        let name = format!("openrunner-timeline-{}-{test}", std::process::id());
        let path = std::env::temp_dir().join(name);
        if path.exists() {
            fs::remove_dir_all(&path).expect("remove an old test directory");
        }
        fs::create_dir(&path).expect("create the test directory");
        Self(path)
    }

    fn remove(self) {
        fs::remove_dir_all(&self.0).expect("remove the test directory");
    }
}

fn masker() -> SecretMasker {
    let mut masker = SecretMasker::new();
    masker.add_value(SECRET).expect("add the secret");
    masker
}

fn runner(group: Option<&'static str>) -> RunnerLines<'static> {
    RunnerLines {
        version: "3.0.0",
        name: "runner-a",
        group,
        machine: "machine-a",
    }
}

/// Runs `fail_setup` inside `Queues::serve` and returns what was sent.
async fn failed_setup(test: &str, group: Option<&'static str>, error: &str) -> Vec<Sent> {
    let dir = Dir::new(test);
    let queues = Queues::new(Fake::default());
    let timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock).expect("a GUID job id");
    let runner = runner(group);
    queues
        .serve(async { fail_setup(timeline, SETUP, &runner, error) })
        .await
        .expect("the setup record is written");
    assert!(queues.sender().failures.borrow().is_empty());
    dir.remove();
    queues.sender().sent.take()
}

/// The text of a block file holding `lines`.
fn block(lines: &[&str]) -> String {
    let lines = lines.iter().flat_map(|line| [PREFIX, line, "\n"]);
    std::iter::once(BOM).chain(lines).collect()
}

fn uploads(sent: &[Sent]) -> Vec<(&str, &str)> {
    sent.iter()
        .filter_map(|sent| match sent {
            Sent::Upload(id, text) => Some((id.as_str(), text.as_str())),
            _ => None,
        })
        .collect()
}

fn feeds(sent: &[Sent]) -> Vec<(&str, Vec<String>, i64)> {
    sent.iter()
        .filter_map(|sent| match sent {
            Sent::Feed(id, lines, start) => Some((id.as_str(), lines.clone(), *start)),
            _ => None,
        })
        .collect()
}

const LINES: [&str; 5] = [
    "Current runner version: '3.0.0'",
    "Runner name: 'runner-a'",
    "Runner group name: 'group-a'",
    "Machine name: 'machine-a'",
    "##[error]The job cannot run.",
];

#[tokio::test(start_paused = true)]
async fn a_failed_setup_sends_one_failed_task_record_under_the_job() {
    // "Set up job" is the first child, so the record gets
    // order 1 and the job id as parent; it starts, then completes with the
    // result Failed. The three queued copies merge into one step of the job.
    let sent = failed_setup("record", Some("group-a"), "The job cannot run.").await;
    let updates: Vec<&Sent> = sent
        .iter()
        .filter(|sent| matches!(sent, Sent::Update(..)))
        .collect();
    let step = Sent2 {
        id: SETUP.to_owned(),
        number: 1,
        name: "Set up job".to_owned(),
        status: StepStatus::Completed,
        conclusion: StepConclusion::Failure,
        started_at: Some(clock()),
        completed_at: Some(clock()),
    };
    assert_eq!(updates, [&Sent::Update(JOB.to_owned(), vec![step])]);
}

#[tokio::test(start_paused = true)]
async fn the_step_log_ends_before_the_job_log_and_both_hold_every_line() {
    // Each line goes to the step log and to the job log; the
    // step completes before the job context does, so the step's last block
    // is queued first.
    let sent = failed_setup("logs", Some("group-a"), "The job cannot run.").await;
    let text = block(&LINES);
    assert_eq!(
        uploads(&sent),
        [(SETUP, text.as_str()), (JOB, text.as_str())]
    );
}

#[tokio::test(start_paused = true)]
async fn the_feed_numbers_the_lines_from_the_first_line_of_the_step_log() {
    // Each live line is queued with the record id and the step log's
    // line count plus one: the batch starts at line 1.
    let sent = failed_setup("feed", Some("group-a"), "The job cannot run.").await;
    let lines = LINES.iter().map(|line| (*line).to_owned()).collect();
    assert_eq!(feeds(&sent), [(SETUP, lines, 1)]);
}

#[tokio::test(start_paused = true)]
async fn the_feed_starts_first_and_closes_last() {
    // The queue drain sends the lines, the uploads and the records, then
    // closes the live feed.
    let sent = failed_setup("order", None, "The job cannot run.").await;
    assert_eq!(sent.first(), Some(&Sent::StartFeed));
    assert_eq!(sent.last(), Some(&Sent::CloseFeed));
    let kinds: Vec<&str> = sent[1..sent.len() - 1]
        .iter()
        .map(|sent| match sent {
            Sent::Feed(..) => "feed",
            Sent::Upload(..) => "upload",
            Sent::Update(..) => "update",
            Sent::StartFeed | Sent::CloseFeed => "feed socket",
        })
        .collect();
    assert_eq!(kinds, ["feed", "upload", "upload", "update"]);
}

#[tokio::test(start_paused = true)]
async fn without_a_group_variable_no_group_line_is_written() {
    // The group line is written only with `system.runnerGroupName`.
    let sent = failed_setup("group", None, "The job cannot run.").await;
    let lines = [LINES[0], LINES[1], LINES[3], LINES[4]];
    assert_eq!(uploads(&sent)[0], (SETUP, block(&lines).as_str()));
}

#[tokio::test(start_paused = true)]
async fn a_secret_in_a_server_value_is_masked_in_both_logs_and_the_feed() {
    // `{tag}{message}` is masked once and that text goes everywhere;
    // the group name comes from the server.
    let group = "group-hunter2-value";
    let sent = failed_setup("mask", Some(group), "The job cannot run.").await;
    let masked = "Runner group name: 'group-***'";
    let lines = [LINES[0], LINES[1], masked, LINES[3], LINES[4]];
    let text = block(&lines);
    assert_eq!(
        uploads(&sent),
        [(SETUP, text.as_str()), (JOB, text.as_str())]
    );
    assert_eq!(feeds(&sent)[0].1[2], masked);
    let all = format!("{sent:?}");
    assert!(!all.contains(SECRET), "{all}");
}

#[tokio::test(start_paused = true)]
async fn an_error_is_masked_before_it_is_cut() {
    // An issue message is masked, then its first 4096 units are kept.
    // A secret across the cut is masked
    // whole; cutting first would leave its start in the log.
    let message = format!("{}{SECRET}", "a".repeat(4094));
    let sent = failed_setup("cut", None, &message).await;
    let line = format!("##[error]{}**", "a".repeat(4094));
    let lines = [LINES[0], LINES[1], LINES[3], line.as_str()];
    assert_eq!(uploads(&sent)[0], (SETUP, block(&lines).as_str()));
}

#[tokio::test(start_paused = true)]
async fn an_empty_error_writes_no_line() {
    // An issue message is written only when it is not empty.
    let sent = failed_setup("empty", None, "").await;
    let lines = [LINES[0], LINES[1], LINES[3]];
    assert_eq!(uploads(&sent)[0], (SETUP, block(&lines).as_str()));
}

/// Runs `work` on a started step `SETUP` inside `Queues::serve`, then
/// completes the step and ends the job log; returns what was sent.
async fn container_step(
    test: &str,
    masker: SecretMasker,
    work: impl FnOnce(&mut Timeline<'_, Fake>, &mut StepRun) -> Result<(), LogError>,
) -> Vec<Sent> {
    let dir = Dir::new(test);
    let queues = Queues::new(Fake::default());
    queues
        .serve(async {
            let mut timeline = Timeline::new(&queues, masker, &dir.0, JOB, clock)?;
            let mut step = timeline.step(SETUP, "Initialize containers")?;
            timeline.start(&mut step);
            work(&mut timeline, &mut step)?;
            timeline.complete(step, TaskResult::Succeeded)?;
            timeline.end().map(drop)
        })
        .await
        .expect("the step is written");
    assert!(queues.sender().failures.borrow().is_empty());
    dir.remove();
    queues.sender().sent.take()
}

#[tokio::test(start_paused = true)]
async fn a_step_log_writes_each_kind_of_line_with_its_tag() {
    // A command line is written with `##[command]`, an output line
    // with no tag, and a warning with `##[warning]` as an issue.
    let sent = container_step("kinds", masker(), |timeline, step| {
        let mut log = StepLog::new(timeline, step);
        log.command("/usr/bin/docker ps");
        log.output("plain");
        log.warning("careful");
        log.finish()
    })
    .await;
    let lines = [
        "##[command]/usr/bin/docker ps",
        "plain",
        "##[warning]careful",
    ];
    let text = block(&lines);
    assert_eq!(
        uploads(&sent),
        [(SETUP, text.as_str()), (JOB, text.as_str())]
    );
}

#[tokio::test(start_paused = true)]
async fn a_warning_is_masked_before_it_is_cut_and_an_empty_one_is_not_written() {
    // An issue is masked and cut to 4096 units; only a message that is not
    // empty is written.
    let message = format!("{}{SECRET}", "a".repeat(4094));
    let sent = container_step("warning-cut", masker(), |timeline, step| {
        let mut log = StepLog::new(timeline, step);
        log.warning(&message);
        log.warning("");
        log.finish()
    })
    .await;
    let line = format!("##[warning]{}**", "a".repeat(4094));
    assert_eq!(uploads(&sent)[0], (SETUP, block(&[line.as_str()]).as_str()));
}

#[tokio::test(start_paused = true)]
async fn a_job_error_goes_to_the_job_log_and_the_job_feed_alone() {
    // A line the job context writes has no parent: it goes to its own log,
    // the job log, and to the feed of its record, the job, numbered by the
    // job log's line count plus one.
    let sent = container_step("job-error", masker(), |timeline, step| {
        timeline.output(step, "before")?;
        assert_eq!(timeline.job_error("The runner stopped.")?, Some(2));
        timeline.output(step, "after")?;
        Ok(())
    })
    .await;
    let error = "##[error]The runner stopped.";
    let step = block(&["before", "after"]);
    let job = block(&["before", error, "after"]);
    assert_eq!(
        uploads(&sent),
        [(SETUP, step.as_str()), (JOB, job.as_str())]
    );
    let feeds = feeds(&sent);
    assert!(
        feeds.contains(&(JOB, vec![error.to_owned()], 2)),
        "{feeds:?}"
    );
    let step_lines: Vec<String> = feeds
        .iter()
        .filter(|(id, ..)| *id == SETUP)
        .flat_map(|(_, lines, _)| lines.clone())
        .collect();
    assert_eq!(step_lines, ["before", "after"]);
}

#[tokio::test(start_paused = true)]
async fn a_job_error_is_masked_before_it_is_cut_and_an_empty_one_is_not_written() {
    // An issue is masked and cut to 4096 units; only a message that is not
    // empty is written.
    let message = format!("{}{SECRET}", "a".repeat(4094));
    let sent = container_step("job-error-cut", masker(), |timeline, _| {
        assert_eq!(timeline.job_error("")?, None);
        timeline.job_error(&message)?;
        Ok(())
    })
    .await;
    let line = format!("##[error]{}**", "a".repeat(4094));
    // The step wrote no line, so it has no block to upload.
    let job = block(&[line.as_str()]);
    assert!(
        uploads(&sent) == [(JOB, job.as_str())],
        "a different upload"
    );
}

#[tokio::test(start_paused = true)]
async fn after_a_failed_write_the_step_log_writes_nothing_and_finish_returns_it() {
    let dir = Dir::new("failed-write");
    let queues = Queues::new(Fake::default());
    let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock).expect("job");
    let mut step = timeline.step(SETUP, "Initialize containers").expect("step");
    let mut log = StepLog::new(&mut timeline, &mut step);
    // The block file of the first line cannot be made.
    fs::remove_dir(&dir.0).expect("remove the block directory");
    log.output("lost");
    fs::create_dir(&dir.0).expect("make the block directory again");
    log.command("/usr/bin/docker ps");
    log.output("after");
    log.warning("after");
    assert!(matches!(log.finish(), Err(LogError::Io(_))));
    queues.drain().await;
    assert_eq!(feeds(&queues.sender().sent.take()), []);
    assert_eq!(fs::read_dir(&dir.0).expect("list").count(), 0);
    dir.remove();
}

/// A proxy password with a quote, a backslash, a space and `@`, written
/// percent-encoded in the proxy URL with upper-case hex.
const PROXY_URL: &str = "http://u:p%22a%5Cs%20s%40x@proxy.example:3128";
const PROXY_PASSWORD: &str = "p\"a\\s s@x";

/// The job container of a job whose https proxy is `url`, and a masker that
/// holds the proxy passwords as the binary gives them (`app.rs`).
fn proxy_job(url: &str) -> (crate::container::JobContainer, SecretMasker) {
    use crate::container::{Directories, JobContainer, Names, Spec};
    use openrunner_protocol::proxy::Proxies;
    let proxies = Proxies::from_env(&|name| (name == "https_proxy").then(|| url.to_owned())).0;
    let mut masker = SecretMasker::new();
    for password in proxies.passwords() {
        masker.add_value(password).expect("add the password");
    }
    let directories = Directories::new(
        PathBuf::from("/srv/openrunner/work/r1"),
        PathBuf::from("/srv/openrunner/externals"),
        &|_| None,
    );
    let names = Names::from_ids("ubuntu:24.04", &"a".repeat(32), "bbbbbb", &"c".repeat(32));
    let job = JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "714225",
        names: &names,
        directories: &directories,
        workspace: &directories.work.join("repo/repo"),
        proxies: &proxies,
    });
    (job, masker)
}

#[tokio::test(start_paused = true)]
async fn a_proxy_password_in_the_create_command_and_its_error_is_masked_everywhere() {
    // The create arguments carry the proxy URL as the environment holds it;
    // the masker's percent-encoded form of the password is that URL's user
    // info.
    let (job, masker) = proxy_job(PROXY_URL);
    let arguments = format!(
        "create {}",
        crate::containers::create_arguments(&job, false)
    );
    assert!(arguments.contains(PROXY_URL), "{arguments}");
    let error = crate::containers::ContainerError::Exit {
        code: 125,
        docker: "/usr/bin/docker".to_owned(),
        arguments: arguments.clone(),
    }
    .to_string();
    let sent = container_step("proxy", masker, |timeline, step| {
        let mut log = StepLog::new(timeline, step);
        log.command(&format!("/usr/bin/docker {arguments}"));
        log.finish()?;
        timeline.error(step, &error).map(drop)
    })
    .await;
    let hidden = "http://u:***@proxy.example:3128";
    let (step_text, job_text) = (uploads(&sent)[0].1, uploads(&sent)[1].1);
    assert_eq!(step_text, job_text);
    assert_eq!(step_text.matches(hidden).count(), 4, "{step_text}");
    let all = format!("{sent:?}");
    for leak in ["p%22a%5Cs%20s%40x", "s%20s", PROXY_PASSWORD] {
        assert!(!all.contains(leak), "{leak}: {all}");
    }
    let feed = feeds(&sent);
    assert_eq!(feed[0].1.len(), 2);
    assert!(
        feed[0]
            .1
            .iter()
            .all(|line| line.matches(hidden).count() == 2)
    );
}

#[test]
fn a_proxy_password_written_with_other_escapes_is_masked_in_the_create_command() {
    // The password of each URL is masked in the form the URL writes it.
    // The fourth URL's quote reaches the line escaped as a docker argument;
    // the fifth URL's escaped colon belongs to the password after
    // unescaping.
    for (url, written, hidden) in [
        (
            "http://u:pa%20ss!word@proxy.example:3128",
            "pa%20ss!word",
            "http://u:***@proxy",
        ),
        (
            "http://u:pa%2fss-word@proxy.example:3128",
            "pa%2fss-word",
            "http://u:***@proxy",
        ),
        (
            "http://u:pa%41ss-word@proxy.example:3128",
            "pa%41ss-word",
            "http://u:***@proxy",
        ),
        (
            "http://u:pa%2fss\"x@proxy.example:3128",
            "pa%2fss\\\"x",
            "http://u:***@proxy",
        ),
        (
            "http://a%3Ab%2fx:c@proxy.example:3128",
            "b%2fx:c",
            "http://a%3A***@proxy",
        ),
    ] {
        let (job, masker) = proxy_job(url);
        let line = format!(
            "/usr/bin/docker create {}",
            crate::containers::create_arguments(&job, false)
        );
        assert!(line.contains(written), "{url}: {line}");
        let shown = masker.mask(&line);
        assert!(!shown.contains(written), "{url}: {shown}");
        // Both HTTPS_PROXY and https_proxy are set.
        assert_eq!(shown.matches(hidden).count(), 2, "{url}: {shown}");
    }
}

#[test]
fn a_cut_counts_utf16_units_and_drops_a_split_pair() {
    // The cut of an issue message counts UTF-16 units; a character of two
    // units across the limit cannot be kept as one half.
    let message = format!("{}é😀z", "a".repeat(4094));
    assert_eq!(
        utf16_prefix(&message, 4096),
        format!("{}é", "a".repeat(4094))
    );
    // `é` is one unit, so 4096 of them are kept whole and one more is cut.
    let full = "é".repeat(4096);
    assert_eq!(utf16_prefix(&full, 4096), full);
    assert_eq!(utf16_prefix(&format!("{full}é"), 4096), full);
}

#[tokio::test(start_paused = true)]
async fn each_step_takes_the_next_order() {
    // The child order goes up by one for each child.
    let dir = Dir::new("order-two");
    let queues = Queues::new(Fake::default());
    let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock).expect("job");
    let first = timeline.step(SETUP, "first").expect("first step");
    let second = timeline.step(SECOND, "second").expect("second step");
    assert_eq!((first.record.order, second.record.order), (1, 2));
    dir.remove();
}

#[tokio::test(start_paused = true)]
async fn a_step_id_that_is_not_a_guid_is_refused_and_queues_nothing() {
    let dir = Dir::new("bad-step");
    let queues = Queues::new(Fake::default());
    let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock).expect("job");
    for id in ["../escape", "7C8D9E0F-1A2B-4C3D-9E4F-5A6B7C8D9E0F", ""] {
        assert!(matches!(timeline.step(id, "bad"), Err(LogError::RecordId)));
    }
    let next = timeline.step(SECOND, "next").expect("a GUID step");
    assert_eq!(next.record.order, 1);
    queues.drain().await;
    let sent = queues.sender().sent.take();
    let ids: Vec<&str> = sent
        .iter()
        .flat_map(|sent| match sent {
            Sent::Update(_, steps) => steps.iter().map(|step| step.id.as_str()).collect(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(ids, [SECOND]);
    assert_eq!(fs::read_dir(&dir.0).expect("list").count(), 0);
    dir.remove();
}

#[tokio::test(start_paused = true)]
async fn a_job_id_that_is_not_a_guid_is_refused() {
    let dir = Dir::new("bad-job");
    let queues = Queues::new(Fake::default());
    let refused = Timeline::new(&queues, masker(), &dir.0, "../job", clock);
    assert!(matches!(refused, Err(LogError::RecordId)));
    queues.drain().await;
    assert_eq!(queues.sender().sent.take(), [Sent::CloseFeed]);
    dir.remove();
}

#[tokio::test(start_paused = true)]
async fn serve_returns_the_work_value_after_the_drain() {
    // The queues stop once the job is done and before the job is completed:
    // whatever the work queued has gone out when serve returns.
    let queues = Queues::new(Fake::default());
    let value = queues
        .serve(async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            queues.queue_line(SETUP, "late line", 7);
            42
        })
        .await;
    assert_eq!(value, 42);
    let sent = queues.sender().sent.take();
    let line = Sent::Feed(SETUP.to_owned(), vec!["late line".to_owned()], 7);
    assert!(sent.contains(&line), "{sent:?}");
    assert_eq!(sent.last(), Some(&Sent::CloseFeed));
}

#[tokio::test(start_paused = true)]
async fn a_set_up_job_that_succeeds_holds_the_runner_lines_alone() {
    // The job set-up writes the version, name and machine lines, and at its
    // end the step completes without a result, which is Succeeded.
    let dir = Dir::new("succeeded");
    let queues = Queues::new(Fake::default());
    let runner = runner(Some("group-a"));
    queues
        .serve(async {
            let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock)?;
            let step = start_setup(&mut timeline, SETUP, &runner)?;
            timeline.complete(step, TaskResult::Succeeded)?;
            timeline.end().map(drop)
        })
        .await
        .expect("the setup record is written");
    dir.remove();
    let sent = queues.sender().sent.take();
    assert_eq!(uploads(&sent)[0], (SETUP, block(&LINES[..4]).as_str()));
    let conclusions: Vec<StepConclusion> = sent
        .iter()
        .filter_map(|sent| match sent {
            Sent::Update(_, steps) => Some(steps.iter().map(|step| step.conclusion)),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(conclusions.last(), Some(&StepConclusion::Success));
}

const POST: &str = "2c3d4e5f-6a7b-4c8d-9e0f-1a2b3c4d5e6f";
const SECOND_POST: &str = "3d4e5f6a-7b8c-4d9e-8f0a-1b2c3d4e5f6a";
const LATER: &str = "4e5f6a7b-8c9d-4e0f-9a1b-2c3d4e5f6a7b";

/// The order each record id was last sent with.
fn orders(sent: &[Sent]) -> Vec<(String, i32)> {
    let mut orders: Vec<(String, i32)> = Vec::new();
    for step in sent.iter().filter_map(|sent| match sent {
        Sent::Update(_, steps) => Some(steps),
        _ => None,
    }) {
        for step in step {
            orders.retain(|(id, _)| *id != step.id);
            orders.push((step.id.clone(), step.number));
        }
    }
    orders.sort();
    orders
}

#[tokio::test(start_paused = true)]
async fn post_job_steps_take_the_orders_after_the_doubled_child_count() {
    // A post child: with two children, the first post job step
    // doubles the order to 4 and takes 4 - 0, the second 4 - 1; a later
    // child without an order takes the next order, 5.
    let dir = Dir::new("post");
    let queues = Queues::new(Fake::default());
    queues
        .serve(async {
            let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock)?;
            timeline.step(SETUP, "Set up job")?;
            timeline.step(SECOND, "Initialize containers")?;
            timeline.post_step(POST, "Stop containers")?;
            timeline.post_step(SECOND_POST, "Post step")?;
            timeline.step(LATER, "Complete job")?;
            Ok::<(), LogError>(())
        })
        .await
        .expect("the records are queued");
    dir.remove();
    let mut expected = vec![
        (SETUP.to_owned(), 1),
        (SECOND.to_owned(), 2),
        (POST.to_owned(), 4),
        (SECOND_POST.to_owned(), 3),
        (LATER.to_owned(), 5),
    ];
    expected.sort();
    assert_eq!(orders(&queues.sender().sent.take()), expected);
}

#[tokio::test(start_paused = true)]
async fn renaming_a_step_queues_its_updated_name() {
    let dir = Dir::new("rename");
    let queues = Queues::new(Fake::default());
    let result = queues
        .serve(async {
            let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock)?;
            let mut step = timeline.step(SECOND, "Run ${{ matrix.node }}")?;
            timeline.start(&mut step);
            timeline.rename(&mut step, "Run 20");
            tokio::time::sleep(crate::queue::RECORD_DELAY + Duration::from_millis(10)).await;
            timeline.complete(step, TaskResult::Succeeded)?;
            timeline.end().map(drop)
        })
        .await;
    dir.remove();
    assert!(result.is_ok(), "{result:?}");
    let sent = queues.sender().sent.take();
    let in_progress: Vec<String> = sent
        .iter()
        .filter_map(|item| match item {
            Sent::Update(_, steps) => Some(
                steps
                    .iter()
                    .filter(|step| step.status == StepStatus::InProgress)
                    .map(|step| step.name.clone()),
            ),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(
        in_progress.iter().any(|name| name == "Run 20"),
        "{in_progress:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn debug_lines_are_written_per_line_with_masking_only_when_enabled() {
    let mut masker_off = SecretMasker::new();
    assert!(masker_off.add_value(SECRET).is_ok());
    let off = container_step("debug-off", masker_off, |timeline, step| {
        timeline.debug(step, "ignored")
    })
    .await;
    assert!(uploads(&off).is_empty(), "{off:?}");

    let mut masker_on = SecretMasker::new();
    assert!(masker_on.add_value(SECRET).is_ok());
    let on = container_step("debug-on", masker_on, |timeline, step| {
        timeline.set_debug(true);
        timeline.debug(step, &format!("first {SECRET}\r\nsecond\nthird"))
    })
    .await;
    let expected = ["##[debug]first ***", "##[debug]second", "##[debug]third"];
    assert_eq!(uploads(&on)[0], (SETUP, block(&expected).as_str()));
}

/// The web interface shows the log of a step while the step runs, also when
/// the step is silent after a line.
#[tokio::test]
async fn a_live_step_log_can_be_read_after_each_line() {
    let dir = Dir::new("live");
    let queues = Queues::new(Fake::default());
    let mut timeline = Timeline::new(&queues, masker(), &dir.0, JOB, clock).expect("job");
    timeline.set_live(true);
    let mut step = timeline.step(SETUP, "Set up job").expect("step");
    let mut post = timeline.post_step(SECOND, "Post").expect("post step");
    for (run, id) in [(&mut step, SETUP), (&mut post, SECOND)] {
        timeline.output(run, "waiting").expect("write a line");
        let read = fs::read_to_string(dir.0.join(format!("{id}.1"))).expect("read the log");
        assert_eq!(read, block(&["waiting"]));
    }
    dir.remove();
}

fn record_limit_timeline(
    queues: &Queues<Fake>,
    masker: SecretMasker,
    dir: &std::path::Path,
) -> Result<CompletedTimeline, LogError> {
    let mut timeline = Timeline::new(queues, masker, dir, JOB, clock)?;
    timeline.set_debug(true);
    timeline.job_debug(&format!("job debug {SECRET}"))?;
    assert_eq!(timeline.job_error(&format!("job err {SECRET}"))?, Some(2));
    let mut s1 = timeline.step(SETUP, "Set up job")?;
    s1.set_telemetry("runner", Some("setup_job".to_owned()));
    timeline.start(&mut s1);
    assert_eq!(timeline.warning(&mut s1, "warn one")?, Some(1));
    assert_eq!(timeline.error(&mut s1, "   ")?, Some(2));
    log_ten_errors(&mut timeline, &mut s1)?;
    timeline.complete(s1, TaskResult::Failed)?;
    complete_skipped(&mut timeline)?;
    timeline.end()
}

fn complete_skipped(timeline: &mut Timeline<'_, Fake>) -> Result<(), LogError> {
    let mut s2 = timeline.step(SECOND, "Skipped")?;
    timeline.start(&mut s2);
    timeline.complete(s2, TaskResult::Skipped)?;
    Ok(())
}

fn log_ten_errors(timeline: &mut Timeline<'_, Fake>, step: &mut StepRun) -> Result<(), LogError> {
    for i in 0_u32..10 {
        let line = timeline.error(step, &format!("err {i}"))?;
        assert_eq!(line, Some(u64::from(i + 3)));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn timeline_collects_step_results_annotations_and_respects_issue_limit() {
    let dir = Dir::new("results-limit");
    let queues = Queues::new(Fake::default());
    let mut masker = SecretMasker::new();
    assert!(masker.add_value(SECRET).is_ok());
    let result = queues
        .serve(async { record_limit_timeline(&queues, masker, &dir.0) })
        .await;
    let Ok(completed) = result else {
        panic!("timeline end failed: {result:?}");
    };
    dir.remove();
    assert_collected_timeline(&completed);

    let sent = queues.sender().sent.take();
    let job_upload = uploads(&sent)
        .into_iter()
        .find(|(id, _)| *id == JOB)
        .map(|(_, body)| body.to_owned());
    assert!(
        job_upload
            .as_deref()
            .is_some_and(|text| text.contains("##[debug]job debug ***\n")
                && text.contains("##[error]err 9\n")),
        "{job_upload:?}"
    );
}

fn assert_collected_timeline(completed: &CompletedTimeline) {
    use openrunner_protocol::run_service::{AnnotationLevel, Conclusion, StepResultStatus};

    assert_eq!(completed.job_annotations.len(), 1);
    assert_eq!(completed.job_annotations[0].level, AnnotationLevel::Failure);
    assert_eq!(completed.job_annotations[0].message, "job err ***");
    assert_eq!(completed.job_annotations[0].start_line, 2);
    assert_eq!(completed.job_annotations[0].step_number, 0);

    assert_eq!(completed.step_results.len(), 2);
    let r1 = &completed.step_results[0];
    assert_eq!(r1.number, 1);
    assert_eq!(r1.step_type.as_deref(), Some("runner"));
    assert_eq!(r1.action_name.as_deref(), Some("setup_job"));
    assert_eq!(r1.status, StepResultStatus::Completed);
    assert_eq!(r1.conclusion, Conclusion::Failed);
    assert_eq!(r1.annotations.len(), 10);
    assert_eq!(r1.annotations[0].level, AnnotationLevel::Warning);
    assert_eq!(r1.annotations[0].start_line, 1);
    assert_eq!(r1.annotations[0].step_number, 1);
    assert_eq!(r1.annotations[9].level, AnnotationLevel::Failure);
    assert_eq!(r1.annotations[9].message, "err 8");
    assert_eq!(r1.annotations[9].start_line, 11);

    let r2 = &completed.step_results[1];
    assert_eq!(r2.number, 2);
    assert_eq!(r2.step_type, None);
    assert_eq!(r2.action_name, None);
    assert_eq!(r2.conclusion, Conclusion::Skipped);
    assert_eq!(r2.annotations, []);
}

#[tokio::test(start_paused = true)]
async fn timeline_rich_issue_add_mask_notice_diag_and_summary_uploads() {
    let dir = Dir::new("rich-issue");
    let queues = Queues::new(Fake::default());
    let mut timeline = match Timeline::new(&queues, masker(), &dir.0, JOB, clock) {
        Ok(tl) => tl,
        Err(err) => panic!("timeline init: {err:?}"),
    };
    assert!(matches!(timeline.add_mask("top-secret-cmd"), Ok(true)));
    assert!(matches!(timeline.add_mask("   "), Ok(false)));
    assert_eq!(timeline.mask("say top-secret-cmd"), "say ***");
    timeline.record_diag("trace top-secret-cmd");

    let Ok(mut step) = timeline.step(SETUP, "Run") else {
        panic!("step");
    };
    timeline.start(&mut step);
    assert!(timeline.notice(&mut step, "note top-secret-cmd").is_ok());
    assert!(
        timeline
            .issue(
                &mut step,
                Issue {
                    level: AnnotationLevel::Warning,
                    message: "bad style top-secret-cmd".to_owned(),
                    file: Some("src/main.rs".to_owned()),
                    start_line: 12,
                    end_line: 12,
                    start_column: 4,
                    end_column: 9,
                    title: Some("Lint".to_owned()),
                    log_override: Some("raw matched line".to_owned()),
                },
            )
            .is_ok()
    );
    let summary_path = dir.0.join("sum");
    assert!(fs::write(&summary_path, b"summary").is_ok());
    timeline.queue_summary(&step, SECOND, summary_path);
    assert!(timeline.complete(step, TaskResult::Succeeded).is_ok());
    let diag = timeline.take_diag_bytes();
    let diag_text = String::from_utf8_lossy(&diag);
    assert!(!diag_text.contains("top-secret-cmd"), "{diag_text}");
    assert!(diag_text.contains("trace ***"), "{diag_text}");

    let diag_path = dir.0.join("diag.zip");
    assert!(fs::write(&diag_path, b"zip").is_ok());
    timeline.queue_diag(diag_path);

    let Ok(completed) = queues.serve(async { timeline.end() }).await else {
        panic!("timeline end");
    };
    let anns = &completed.step_results[0].annotations;
    assert_eq!(anns.len(), 2);
    assert_eq!(anns[0].level, AnnotationLevel::Notice);
    assert_eq!(anns[0].message, "note ***");
    assert_eq!(anns[0].start_line, 1);
    assert_eq!(anns[1].level, AnnotationLevel::Warning);
    assert_eq!(anns[1].path.as_deref(), Some("src/main.rs"));
    assert_eq!(anns[1].start_line, 12);
    assert_eq!(anns[1].start_column, 4);
    assert_eq!(anns[1].end_column, 9);
    assert_eq!(anns[1].title.as_deref(), Some("Lint"));

    let sent = queues.sender().sent.take();
    assert!(sent.iter().any(|item| matches!(item, Sent::Upload(id, body) if id == SETUP && body.contains("##[warning]raw matched line"))));
    dir.remove();
}
