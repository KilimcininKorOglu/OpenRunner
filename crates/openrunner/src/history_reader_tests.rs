use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::history::tests::empty_record;
use crate::history::{Progress, RunningJob, StepRecord, Verdict};
use crate::job::Canceller;

const JOB: &str = "7c8d9e0f-1a2b-4c3d-9e4f-5a6b7c8d9e0f";
const STEP: &str = "8d9e0f1a-2b3c-4d4e-8f5a-6b7c8d9e0f1a";
/// The most bytes of one part of a log.
const LIMIT: u64 = 64;

/// A history directory with a file beside it that no read may reach.
struct Disk {
    root: TempDir,
    running: RunningJobs,
}

impl Disk {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("history")).unwrap();
        fs::create_dir(root.path().join("outside")).unwrap();
        fs::write(root.path().join("outside/secret"), "secret").unwrap();
        Self {
            root,
            running: RunningJobs::default(),
        }
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("history")
    }

    fn outside(&self) -> PathBuf {
        self.root.path().join("outside")
    }

    /// Writes a file of the job `id`.
    fn write(&self, id: &str, name: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.dir().join(id).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// Writes the record of the job `id`, last changed `age` ago.
    fn record(&self, id: &str, record: &JobRecord, age: Duration) {
        let path = self.write(id, RECORD, serde_json::to_vec(record).unwrap());
        let changed = SystemTime::now() - age;
        File::open(path).unwrap().set_modified(changed).unwrap();
    }

    fn runs(&self, id: &str) {
        let job = RunningJob {
            registration: "registration".to_owned(),
            canceller: Canceller::new(|timeout| timeout),
        };
        locked(&self.running).insert(id.to_owned(), job);
    }

    fn page(&self, number: usize) -> JobPage {
        page(&self.dir(), &self.running, number).unwrap()
    }

    fn log(&self, from: Cursor) -> LogPart {
        log(&self.dir(), JOB, STEP, from, LIMIT).unwrap()
    }
}

fn numbered(number: usize) -> String {
    format!("{number:08x}-0000-4000-8000-000000000000")
}

fn ended() -> JobRecord {
    JobRecord {
        conclusion: Some(Verdict::Success),
        ..empty_record()
    }
}

fn ids(page: &JobPage) -> Vec<String> {
    page.jobs.iter().map(|job| job.id.clone()).collect()
}

/// The running jobs come first, then the ones that ended last.
#[test]
fn the_jobs_come_in_pages_with_the_running_and_the_newest_first() {
    let disk = Disk::new();
    let hours = |count: usize| Duration::from_hours(u64::try_from(count).unwrap());
    for number in 0..26 {
        disk.record(&numbered(number), &ended(), hours(number));
    }
    let oldest = numbered(99);
    disk.record(&oldest, &empty_record(), hours(99));
    disk.runs(&oldest);

    let first = disk.page(1);
    let mut expected = vec![oldest];
    expected.extend((0..24).map(numbered));
    assert_eq!(ids(&first), expected);
    assert_eq!((first.page, first.page_size, first.total), (1, 25, 27));
    let second = disk.page(2);
    assert_eq!(ids(&second), [numbered(24), numbered(25)]);
    assert_eq!(second.total, 27);
    for number in [3, usize::MAX] {
        assert_eq!(ids(&disk.page(number)), Vec::<String>::new());
    }
}

#[test]
fn a_history_without_a_directory_has_no_jobs() {
    let root = TempDir::new().unwrap();
    let page = page(&root.path().join("history"), &RunningJobs::default(), 1).unwrap();
    assert_eq!((page.total, page.jobs), (0, Vec::new()));
}

/// A list leaves out what only the page of the job shows.
#[test]
fn a_listed_job_has_no_steps_and_no_errors() {
    let disk = Disk::new();
    let step = StepRecord {
        id: STEP.to_owned(),
        number: 1,
        name: "Run".to_owned(),
        status: Progress::Completed,
        started_at: None,
        finished_at: None,
        conclusion: Some(Verdict::Failure),
    };
    let record = JobRecord {
        name: "build".to_owned(),
        steps: vec![step],
        errors: vec!["broken".to_owned()],
        ..ended()
    };
    disk.record(JOB, &record, Duration::ZERO);
    let listed = disk.page(1).jobs.remove(0).record.unwrap();
    assert_eq!(listed.name, "build");
    assert!(listed.steps.is_empty() && listed.errors.is_empty());
    let shown = job(&disk.dir(), &disk.running, JOB).unwrap();
    assert_eq!(shown.record, Some(record));
}

/// A job counts as running until its record says how it ended; without the
/// process that ran it, it does not run.
#[test]
fn a_job_runs_while_its_process_runs_it_and_its_record_has_no_end() {
    let disk = Disk::new();
    for (record, runs, running) in [
        (empty_record(), true, true),
        (empty_record(), false, false),
        (ended(), true, false),
        (ended(), false, false),
    ] {
        disk.record(JOB, &record, Duration::ZERO);
        locked(&disk.running).clear();
        if runs {
            disk.runs(JOB);
        }
        let shown = job(&disk.dir(), &disk.running, JOB).unwrap();
        assert_eq!(shown.running, running, "{:?} {runs}", record.conclusion);
        assert_eq!(disk.page(1).jobs[0].running, running);
    }
}

/// A job on the host can write to the history; one bad record hides no
/// other job.
#[test]
fn a_record_that_cannot_be_read_is_a_job_without_one() {
    let disk = Disk::new();
    let long = JobRecord {
        name: "x".repeat(4 * 1024 * 1024),
        ..ended()
    };
    let texts = [
        Vec::new(),
        b"[]".to_vec(),
        b"{\"name\":1}".to_vec(),
        serde_json::to_vec(&long).unwrap(),
    ];
    for (number, text) in texts.iter().enumerate() {
        disk.write(&numbered(number), RECORD, text);
    }
    disk.record(JOB, &ended(), Duration::ZERO);
    let page = disk.page(1);
    assert_eq!(page.total, 5);
    for entry in &page.jobs {
        assert_eq!(entry.record.is_some(), entry.id == JOB, "{}", entry.id);
    }
}

#[test]
fn what_is_no_job_is_not_listed_and_no_link_is_followed() {
    let disk = Disk::new();
    let outside = disk.outside();
    fs::write(outside.join(RECORD), serde_json::to_vec(&ended()).unwrap()).unwrap();
    fs::write(outside.join(format!("{STEP}.1")), "secret\n").unwrap();
    disk.write("no-guid", RECORD, "{}");
    fs::write(disk.dir().join(numbered(1)), "a file").unwrap();
    symlink(&outside, disk.dir().join(numbered(2))).unwrap();
    fs::create_dir(disk.dir().join(numbered(3))).unwrap();
    symlink(
        outside.join(RECORD),
        disk.dir().join(numbered(3)).join(RECORD),
    )
    .unwrap();
    assert_eq!(ids(&disk.page(1)), Vec::<String>::new());

    let linked = numbered(2);
    let read = log(&disk.dir(), &linked, STEP, Cursor::START, LIMIT);
    assert!(matches!(read, Err(ReadError::NotFound)), "{read:?}");
    let shown = job(&disk.dir(), &disk.running, &linked);
    assert!(matches!(shown, Err(ReadError::NotFound)), "{shown:?}");
    // A linked log and a linked summary are not there either.
    let secret = outside.join("secret");
    disk.record(JOB, &ended(), Duration::ZERO);
    symlink(&secret, disk.dir().join(JOB).join(format!("{STEP}.1"))).unwrap();
    symlink(
        &secret,
        disk.dir().join(JOB).join(format!("{STEP}{SUMMARY}")),
    )
    .unwrap();
    assert_eq!(disk.log(Cursor::START).text, "");
    let read = summary(&disk.dir(), JOB, STEP, 0, LIMIT);
    assert!(matches!(read, Err(ReadError::NotFound)), "{read:?}");
}

/// The names come from a request.
#[test]
fn a_name_that_is_no_guid_reads_nothing() {
    let disk = Disk::new();
    disk.record(JOB, &ended(), Duration::ZERO);
    disk.write(JOB, "secret.1", "secret");
    disk.write(JOB, "secret.summary", "secret");
    fs::write(disk.outside().join("x.1"), "secret").unwrap();
    let upper = JOB.to_uppercase();
    let dotted = format!("../history/{JOB}");
    for id in ["", ".", "..", "../outside", upper.as_str(), dotted.as_str()] {
        let shown = job(&disk.dir(), &disk.running, id);
        assert!(matches!(shown, Err(ReadError::NotFound)), "{id}: {shown:?}");
        let read = log(&disk.dir(), id, STEP, Cursor::START, LIMIT);
        assert!(matches!(read, Err(ReadError::NotFound)), "{id}: {read:?}");
    }
    for step in ["", "secret", "../../outside/x", "/etc/passwd"] {
        let read = log(&disk.dir(), JOB, step, Cursor::START, LIMIT);
        assert!(matches!(read, Err(ReadError::NotFound)), "{step}: {read:?}");
        let read = summary(&disk.dir(), JOB, step, 0, LIMIT);
        assert!(matches!(read, Err(ReadError::NotFound)), "{step}: {read:?}");
    }
}

fn at(block: u32, offset: u64) -> Cursor {
    Cursor { block, offset }
}

/// A reader that asks again from `next` gets each line once, over the blocks
/// and while the step writes.
#[test]
fn a_log_is_read_on_over_its_blocks_while_it_grows() {
    let disk = Disk::new();
    disk.record(JOB, &empty_record(), Duration::ZERO);
    let nothing = disk.log(Cursor::START);
    assert_eq!((nothing.text.as_str(), nothing.more), ("", false));
    assert_eq!(nothing.next, Cursor::START);

    disk.write(JOB, &format!("{STEP}.1"), "\u{feff}one\n");
    let first = disk.log(nothing.next);
    // The mark at the start is no text; it counts for the offset.
    assert_eq!((first.text.as_str(), first.more), ("one\n", false));
    assert_eq!(first.next, at(1, 7));
    assert_eq!(disk.log(first.next).text, "");

    disk.write(JOB, &format!("{STEP}.1"), "\u{feff}one\ntwo\n");
    disk.write(JOB, &format!("{STEP}.2"), "three\n");
    let second = disk.log(first.next);
    assert_eq!((second.text.as_str(), second.more), ("two\n", true));
    let third = disk.log(second.next);
    assert_eq!((third.text.as_str(), third.more), ("three\n", false));
    assert_eq!(third.next, at(2, 6));
}

#[test]
fn a_long_log_comes_in_parts_that_cut_no_character() {
    let disk = Disk::new();
    disk.record(JOB, &empty_record(), Duration::ZERO);
    let before = "x".repeat(63);
    disk.write(JOB, &format!("{STEP}.1"), format!("{before}ğ\n"));
    let first = disk.log(Cursor::START);
    assert_eq!(first.text, before);
    assert!(first.more);
    let second = disk.log(first.next);
    assert_eq!((second.text.as_str(), second.more), ("ğ\n", false));
}

/// The place comes from a request.
#[test]
fn a_place_after_the_end_of_a_log_reads_nothing() {
    let disk = Disk::new();
    disk.record(JOB, &ended(), Duration::ZERO);
    disk.write(JOB, &format!("{STEP}.1"), "one\n");
    for from in [at(1, u64::MAX), at(1, 5), at(u32::MAX, 0), at(9, 9)] {
        let part = disk.log(from);
        assert_eq!((part.text.as_str(), part.more), ("", false), "{from:?}");
    }
}

/// Bytes that are no text do not stop the reader.
#[test]
fn broken_text_is_replaced_and_passed() {
    let disk = Disk::new();
    disk.record(JOB, &ended(), Duration::ZERO);
    disk.write(JOB, &format!("{STEP}.1"), b"a\xffb\n");
    let part = disk.log(Cursor::START);
    assert_eq!(part.text, "a\u{fffd}b\n");
    assert_eq!(part.next, at(1, 4));
}

#[test]
fn a_job_names_the_steps_that_have_a_summary() {
    let disk = Disk::new();
    disk.record(JOB, &ended(), Duration::ZERO);
    disk.write(JOB, &format!("{STEP}{SUMMARY}"), "# Result\n");
    disk.write(JOB, &format!("no-guid{SUMMARY}"), "x");
    let running = Arc::clone(&disk.running);
    let shown = job(&disk.dir(), &running, JOB).unwrap();
    assert_eq!(shown.summaries, [STEP]);
    let read = summary(&disk.dir(), JOB, STEP, 0, LIMIT).unwrap();
    assert_eq!(read.text, "# Result\n");
}
