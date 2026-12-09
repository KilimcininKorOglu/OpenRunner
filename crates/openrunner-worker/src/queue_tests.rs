use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use tokio::time::{Instant, sleep};

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Upload(String),
    Update(String, Vec<String>),
    StartFeed,
    Feed(String, Vec<String>, i64),
    CloseFeed,
}

/// A step id whose feed message never ends.
const HANGING: &str = "hanging";

/// The id that makes the feed start fail.
const START: &str = "start";

/// The id that makes the feed close fail.
const CLOSE: &str = "close";

/// Records what the queues send, at what time after the start.
struct Fake {
    start: Instant,
    sent: RefCell<Vec<(u128, Sent)>>,
    /// Record ids, parent ids and step ids whose send fails.
    failing: Vec<&'static str>,
    failures: RefCell<Vec<String>>,
    /// How long the feed takes to connect.
    connecting: Duration,
}

impl Fake {
    fn new(failing: Vec<&'static str>) -> Self {
        Self {
            start: Instant::now(),
            sent: RefCell::new(Vec::new()),
            failing,
            failures: RefCell::new(Vec::new()),
            connecting: Duration::ZERO,
        }
    }

    fn failure_count(&self) -> usize {
        self.failures.borrow().len()
    }

    fn log(&self, sent: Sent) {
        let at = self.start.elapsed().as_millis();
        self.sent.borrow_mut().push((at, sent));
    }

    fn outcome(&self, id: &str) -> Result<(), QueueError> {
        if self.failing.contains(&id) {
            Err(QueueError::Blocking)
        } else {
            Ok(())
        }
    }
}

impl Sender for Fake {
    async fn upload(&self, upload: &Upload) -> Result<(), QueueError> {
        // A real send gives the other loop its turn.
        tokio::task::yield_now().await;
        self.log(Sent::Upload(upload.record_id.clone()));
        self.outcome(&upload.record_id)
    }

    async fn update(&self, parent_id: &str, steps: &[Step<'_>]) -> Result<(), QueueError> {
        tokio::task::yield_now().await;
        let ids = steps
            .iter()
            .map(|step| step.external_id.to_owned())
            .collect();
        self.log(Sent::Update(parent_id.to_owned(), ids));
        self.outcome(parent_id)
    }

    async fn start_feed(&self) -> Vec<QueueError> {
        self.log(Sent::StartFeed);
        sleep(self.connecting).await;
        self.outcome(START).err().into_iter().collect()
    }

    async fn feed(&self, step_id: &str, lines: &[&str], start_line: i64) -> Vec<QueueError> {
        tokio::task::yield_now().await;
        let lines = lines.iter().map(|line| (*line).to_owned()).collect();
        self.log(Sent::Feed(step_id.to_owned(), lines, start_line));
        if step_id == HANGING {
            std::future::pending::<()>().await;
        }
        self.outcome(step_id).err().into_iter().collect()
    }

    fn close_feed(&self) -> Option<QueueError> {
        self.log(Sent::CloseFeed);
        self.outcome(CLOSE).err()
    }

    fn failed(&self, error: &QueueError) {
        self.failures.borrow_mut().push(error.to_string());
    }
}

fn upload(id: &str) -> Upload {
    Upload {
        record_id: id.to_owned(),
        block: Block {
            path: PathBuf::from(id),
            first: true,
            last: true,
            total_lines: 1,
        },
    }
}

fn task(id: &str, parent_id: &str) -> Record {
    Record {
        id: id.to_owned(),
        parent_id: parent_id.to_owned(),
        record_type: RecordType::Task,
        order: 1,
        name: id.to_owned(),
        state: RecordState::Pending,
        start_time: None,
        finish_time: None,
        result: None,
    }
}

fn upload_sent(at: u128, id: &str) -> (u128, Sent) {
    (at, Sent::Upload(id.to_owned()))
}

fn update_sent(at: u128, parent_id: &str, ids: &[String]) -> (u128, Sent) {
    (at, Sent::Update(parent_id.to_owned(), ids.to_vec()))
}

fn names(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|index| format!("{prefix}{index}")).collect()
}

/// Runs the loops of `queues` and stops them after `after`.
async fn run_for(queues: &Queues<Fake>, after: Duration) {
    tokio::join!(queues.run(), async {
        sleep(after).await;
        queues.stop();
    });
}

/// What the queues sent, without the feed start every `run` makes first.
fn sent(queues: Queues<Fake>) -> Vec<(u128, Sent)> {
    let mut sent = queues.sender.sent.into_inner();
    sent.retain(|(_, sent)| *sent != Sent::StartFeed);
    sent
}

fn feed_sent(at: u128, step_id: &str, lines: &[String], start_line: i64) -> (u128, Sent) {
    (
        at,
        Sent::Feed(step_id.to_owned(), lines.to_vec(), start_line),
    )
}

/// Queues `count` lines of `step_id` numbered from `first`, and returns them.
fn queue_lines(queues: &Queues<Fake>, step_id: &str, first: i64, count: usize) -> Vec<String> {
    let lines = names(&format!("{step_id}-line"), count);
    for (number, line) in (first..).zip(&lines) {
        queues.queue_line(step_id, line, number);
    }
    lines
}

fn queued(queues: &Queues<Fake>) -> Vec<ConsoleLine> {
    queues.lines.borrow().iter().cloned().collect()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn each_upload_pass_takes_eleven_blocks_a_second() {
    // JobServerQueue.cs:533-537 stops after more than 10; :609 waits 1000 ms.
    let queues = Queues::new(Fake::new(vec![]));
    let ids = names("u", 12);
    for id in &ids {
        queues.queue_upload(upload(id));
    }
    run_for(&queues, Duration::from_millis(1250)).await;
    let mut expected: Vec<_> = ids[..11].iter().map(|id| upload_sent(0, id)).collect();
    expected.push(upload_sent(1000, &ids[11]));
    assert_eq!(sent(queues), expected);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn each_record_pass_takes_twenty_six_records_every_half_second() {
    // JobServerQueue.cs:642-646 stops after more than 25; :774 waits 500 ms.
    let queues = Queues::new(Fake::new(vec![]));
    let ids = names("r", 27);
    for id in &ids {
        queues.queue_record(task(id, "job"));
    }
    run_for(&queues, Duration::from_millis(750)).await;
    assert_eq!(
        sent(queues),
        [
            update_sent(0, "job", &ids[..26]),
            update_sent(500, "job", &ids[26..]),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_drain_sends_the_lines_every_block_every_record_then_closes_the_feed() {
    // ShutdownAsync drains the web console lines, the results uploads and
    // the timeline, each in one pass without a limit, and disposes the
    // results server, which closes the feed, last (JobServerQueue.cs:201-229).
    let queues = Queues::new(Fake::new(vec![]));
    let uploads = names("u", 12);
    let records = names("r", 27);
    for id in &records {
        queues.queue_record(task(id, "job"));
    }
    for id in &uploads {
        queues.queue_upload(upload(id));
    }
    let lines = queue_lines(&queues, "step", 1, 1);
    queues.drain().await;
    let mut expected = vec![feed_sent(0, "step", &lines, 1)];
    expected.extend(uploads.iter().map(|id| upload_sent(0, id)));
    expected.push(update_sent(0, "job", &records));
    expected.push((0, Sent::CloseFeed));
    assert_eq!(sent(queues), expected);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_upload_is_reported_and_the_next_block_still_goes() {
    // JobServerQueue.cs:578-590: caught, counted, and with resultsServiceOnly
    // the results client stays on.
    let queues = Queues::new(Fake::new(vec!["u1"]));
    for id in ["u0", "u1", "u2", "u3", "u4"] {
        queues.queue_upload(upload(id));
    }
    queues.drain().await;
    assert_eq!(queues.sender.failure_count(), 1);
    let ids: Vec<_> = sent(queues).into_iter().map(|(_, sent)| sent).collect();
    let mut expected: Vec<_> = ["u0", "u1", "u2", "u3", "u4"]
        .map(|id| Sent::Upload(id.to_owned()))
        .into();
    expected.push(Sent::CloseFeed);
    assert_eq!(ids, expected);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_step_update_is_dropped_and_the_loop_goes_on() {
    // JobServerQueue.cs:701-719: the results update failure is caught inside
    // the try whose catch buffers records for a retry, so nothing is resent.
    let queues = Queues::new(Fake::new(vec!["first"]));
    queues.queue_record(task("a", "first"));
    queues.queue_record(task("b", "second"));
    tokio::join!(queues.run(), async {
        sleep(Duration::from_millis(250)).await;
        queues.queue_record(task("c", "second"));
        sleep(Duration::from_millis(500)).await;
        queues.stop();
    });
    assert_eq!(queues.sender.failure_count(), 1);
    let one = |id: &str| vec![id.to_owned()];
    assert_eq!(
        sent(queues),
        [
            update_sent(0, "first", &one("a")),
            update_sent(0, "second", &one("b")),
            update_sent(500, "second", &one("c")),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn each_line_pass_takes_five_hundred_and_one_lines_in_batches_of_a_hundred() {
    // JobServerQueue.cs:362-366 stops after more than 500; :372-390 cuts
    // batches of 100, each sent with the number of its first line; the
    // first passes wait 250 ms (:32, :446).
    let queues = Queues::new(Fake::new(vec![]));
    let lines = queue_lines(&queues, "step", 1, 502);
    run_for(&queues, Duration::from_millis(300)).await;
    let mut expected: Vec<_> = lines[..501]
        .chunks(100)
        .zip((1..).step_by(100))
        .map(|(batch, first)| feed_sent(0, "step", batch, first))
        .collect();
    expected.push(feed_sent(250, "step", &lines[501..], 502));
    assert_eq!(sent(queues), expected);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_line_loop_waits_longer_after_two_hundred_and_forty_passes() {
    // JobServerQueue.cs:340-344: the count goes up at the start of each
    // pass, so pass 240 still waits 250 ms and pass 241 waits 500 ms (:33).
    // Pass 241 starts at 240 * 250 ms.
    let queues = Queues::new(Fake::new(vec![]));
    let one = |line: &str| vec![line.to_owned()];
    tokio::join!(queues.run(), async {
        sleep(Duration::from_millis(59_900)).await;
        queues.queue_line("step", "a", 1);
        sleep(Duration::from_millis(200)).await;
        queues.queue_line("step", "b", 2);
        sleep(Duration::from_millis(500)).await;
        queues.stop();
    });
    assert_eq!(
        sent(queues),
        [
            feed_sent(60_000, "step", &one("a"), 1),
            feed_sent(60_500, "step", &one("b"), 2),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn lines_go_by_step_in_the_order_each_step_first_appears() {
    // JobServerQueue.cs:353-357 and :369.
    let queues = Queues::new(Fake::new(vec![]));
    queues.queue_line("a", "a1", 1);
    queues.queue_line("b", "b1", 1);
    queues.queue_line("a", "a2", 2);
    queues.drain().await;
    let lines = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sent(queues),
        [
            feed_sent(0, "a", &lines(&["a1", "a2"]), 1),
            feed_sent(0, "b", &lines(&["b1"]), 1),
            (0, Sent::CloseFeed),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_drain_sends_only_the_last_two_batches_of_each_step() {
    // The drain takes every line (JobServerQueue.cs:363), then
    // TakeLast(2) of the batches (:394-402): of 602 lines the batches of
    // lines 501-600 and 601-602 go, not the last 200 lines.
    let queues = Queues::new(Fake::new(vec![]));
    let lines = queue_lines(&queues, "step", 1, 602);
    let other = queue_lines(&queues, "other", 1, 1);
    queues.drain().await;
    assert_eq!(
        sent(queues),
        [
            feed_sent(0, "step", &lines[500..600], 501),
            feed_sent(0, "step", &lines[600..], 601),
            feed_sent(0, "other", &other, 1),
            (0, Sent::CloseFeed),
        ]
    );
}

#[test]
fn a_full_line_queue_drops_the_next_line_and_keeps_what_it_holds() {
    // JobServerQueue.cs:93 and :242: a line is queued while fewer than 1024
    // wait.
    let queues = Queues::new(Fake::new(vec![]));
    queue_lines(&queues, "step", 1, 1024);
    let held = queued(&queues);
    assert_eq!(held.len(), 1024);
    queues.queue_line("step", "one more", 1025);
    assert_eq!(queued(&queues), held);
}

#[test]
fn the_line_queue_drops_an_empty_line_and_cuts_a_long_one() {
    // JobServerQueue.cs:242-249.
    let queues = Queues::new(Fake::new(vec![]));
    queues.queue_line("step", "", 1);
    assert_eq!(queued(&queues), []);
    queues.queue_line("step", &"x".repeat(1025), 2);
    let cut = ConsoleLine {
        step_id: "step".to_owned(),
        line: format!("{}...", "x".repeat(1024)),
        number: 2,
    };
    assert_eq!(queued(&queues), [cut]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_feed_message_is_cut_after_sixty_seconds_and_the_next_one_goes() {
    // JobServerQueue.cs:409-410 gives each message 60 s; :425-430 catches
    // the cancellation, traces it and goes on.
    let queues = Queues::new(Fake::new(vec![]));
    let hanging = queue_lines(&queues, HANGING, 1, 1);
    let next = queue_lines(&queues, "step", 1, 1);
    queues.drain().await;
    assert_eq!(queues.sender.failure_count(), 1);
    assert_eq!(
        sent(queues),
        [
            feed_sent(0, HANGING, &hanging, 1),
            feed_sent(60_000, "step", &next, 1),
            (60_000, Sent::CloseFeed),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_feed_message_is_reported_and_the_next_one_goes() {
    // JobServerQueue.cs:425-430.
    let queues = Queues::new(Fake::new(vec!["bad"]));
    let bad = queue_lines(&queues, "bad", 1, 1);
    let good = queue_lines(&queues, "good", 1, 1);
    queues.drain().await;
    assert_eq!(queues.sender.failure_count(), 1);
    assert_eq!(
        sent(queues),
        [
            feed_sent(0, "bad", &bad, 1),
            feed_sent(0, "good", &good, 1),
            (0, Sent::CloseFeed),
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_feed_connects_before_the_first_line_pass_without_the_message_limit() {
    // The runner starts the connect with the queue and awaits it, without
    // the 60 s token, before the first message (ResultsServer.cs:225-228).
    let mut fake = Fake::new(vec![]);
    fake.connecting = Duration::from_secs(90);
    let queues = Queues::new(fake);
    let lines = queue_lines(&queues, "step", 1, 1);
    run_for(&queues, Duration::from_millis(90_100)).await;
    assert_eq!(queues.sender.failure_count(), 0);
    assert_eq!(
        queues.sender.sent.into_inner(),
        [(0, Sent::StartFeed), feed_sent(90_000, "step", &lines, 1)]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_feed_start_and_a_failed_close_are_reported() {
    let queues = Queues::new(Fake::new(vec![START, CLOSE]));
    run_for(&queues, Duration::from_millis(100)).await;
    assert_eq!(queues.sender.failure_count(), 1);
    queues.drain().await;
    assert_eq!(queues.sender.failure_count(), 2);
}

#[test]
fn merged_records_take_each_later_value_but_keep_the_first_order_and_parent() {
    // MergeTimelineRecords (JobServerQueue.cs:779-882): `rec.X ?? earlier.X`
    // for each merged field; Order and ParentId are not in the list.
    let started = UNIX_EPOCH + Duration::from_secs(10);
    let finished = UNIX_EPOCH + Duration::from_secs(20);
    let first = Record {
        order: 1,
        state: RecordState::InProgress,
        start_time: Some(started),
        ..task("step", "job")
    };
    let later = Record {
        parent_id: "other".to_owned(),
        order: 9,
        name: "renamed".to_owned(),
        state: RecordState::Completed,
        finish_time: Some(finished),
        result: Some(TaskResult::Failed),
        ..task("step", "job")
    };
    let expected = Record {
        order: 1,
        name: "renamed".to_owned(),
        state: RecordState::Completed,
        start_time: Some(started),
        finish_time: Some(finished),
        result: Some(TaskResult::Failed),
        ..task("step", "job")
    };
    assert_eq!(merge(vec![first, later]), [expected]);
}

#[test]
fn merged_records_keep_the_place_where_each_id_first_appears() {
    let records = vec![task("a", "job"), task("b", "job"), task("a", "job")];
    let ids: Vec<String> = merge(records).into_iter().map(|record| record.id).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn only_task_records_are_sent_grouped_by_parent_in_first_order() {
    // ResultsHttpClient.cs:587-594: RecordType "Task", GroupBy ParentId.
    let job = Record {
        record_type: RecordType::Job,
        ..task("job", "")
    };
    let records = vec![
        job.clone(),
        task("t1", "j1"),
        task("t2", "j2"),
        task("t3", "j1"),
    ];
    let groups: Vec<(&str, Vec<&str>)> = step_updates(&records)
        .into_iter()
        .map(|(parent, steps)| (parent, steps.iter().map(|step| step.external_id).collect()))
        .collect();
    assert_eq!(groups, [("j1", vec!["t1", "t3"]), ("j2", vec!["t2"])]);
    assert_eq!(step_updates(&[job]), Vec::<(&str, Vec<Step<'_>>)>::new());
}

#[test]
fn a_step_carries_the_record_as_the_runner_converts_it() {
    // ConvertTimelineRecordToStep and its two maps (ResultsHttpClient.cs:515-582).
    let started = UNIX_EPOCH + Duration::from_secs(10);
    let finished = UNIX_EPOCH + Duration::from_secs(20);
    let record = Record {
        order: 7,
        name: "Run tests".to_owned(),
        state: RecordState::Completed,
        start_time: Some(started),
        finish_time: Some(finished),
        result: Some(TaskResult::Succeeded),
        ..task("step", "job")
    };
    let updates = step_updates(std::slice::from_ref(&record));
    assert_eq!(
        updates[0].1,
        [Step {
            external_id: "step",
            number: 7,
            name: "Run tests",
            status: StepStatus::Completed,
            started_at: Some(started),
            completed_at: Some(finished),
            conclusion: StepConclusion::Success,
        }]
    );
}

#[test]
fn states_and_results_map_as_the_runner_maps_them() {
    let states = [
        (RecordState::Pending, StepStatus::Pending),
        (RecordState::InProgress, StepStatus::InProgress),
        (RecordState::Completed, StepStatus::Completed),
    ];
    for (state, status) in states {
        assert_eq!(status_of(state), status);
    }
    let results = [
        (TaskResult::Succeeded, StepConclusion::Success),
        (TaskResult::SucceededWithIssues, StepConclusion::Success),
        (TaskResult::Failed, StepConclusion::Failure),
        (TaskResult::Canceled, StepConclusion::Cancelled),
        (TaskResult::Skipped, StepConclusion::Skipped),
        (TaskResult::Abandoned, StepConclusion::Unknown),
    ];
    for (result, conclusion) in results {
        assert_eq!(conclusion_of(result), conclusion);
    }
    // No result yet: ConclusionUnknown (ResultsHttpClient.cs:563-566).
    let pending = [task("step", "job")];
    let updates = step_updates(&pending);
    assert_eq!(updates[0].1[0].conclusion, StepConclusion::Unknown);
}
