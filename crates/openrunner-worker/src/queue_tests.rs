use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use tokio::time::{Instant, sleep};

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Upload(String),
    Update(String, Vec<String>),
}

/// Records what the queues send, at what time after the start.
struct Fake {
    start: Instant,
    sent: RefCell<Vec<(u128, Sent)>>,
    /// Record ids and parent ids whose send fails.
    failing: Vec<&'static str>,
    failures: RefCell<u32>,
}

impl Fake {
    fn new(failing: Vec<&'static str>) -> Self {
        Self {
            start: Instant::now(),
            sent: RefCell::new(Vec::new()),
            failing,
            failures: RefCell::new(0),
        }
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

    fn failed(&self, _: &QueueError) {
        *self.failures.borrow_mut() += 1;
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

fn sent(queues: Queues<Fake>) -> Vec<(u128, Sent)> {
    queues.sender.sent.into_inner()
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
async fn the_drain_sends_every_block_then_every_record() {
    // ShutdownAsync drains the results uploads, then the timeline, each in
    // one pass without a limit (JobServerQueue.cs:212-220).
    let queues = Queues::new(Fake::new(vec![]));
    let uploads = names("u", 12);
    let records = names("r", 27);
    for id in &records {
        queues.queue_record(task(id, "job"));
    }
    for id in &uploads {
        queues.queue_upload(upload(id));
    }
    queues.drain().await;
    let mut expected: Vec<_> = uploads.iter().map(|id| upload_sent(0, id)).collect();
    expected.push(update_sent(0, "job", &records));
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
    assert_eq!(*queues.sender.failures.borrow(), 1);
    let ids: Vec<_> = sent(queues).into_iter().map(|(_, sent)| sent).collect();
    assert_eq!(
        ids,
        ["u0", "u1", "u2", "u3", "u4"].map(|id| Sent::Upload(id.to_owned()))
    );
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
    assert_eq!(*queues.sender.failures.borrow(), 1);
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
