use openrunner_protocol::job_cancel::kill_after;
use reqwest::Client;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::LocalSet;

use super::*;
use crate::access::tests::settings as login;
use crate::gate::tests::limited_to;
use crate::history::tests::empty_record;
use crate::history::{Limits, Recorder};
use crate::job::{Canceller, Stop};
use crate::listener::tests::hosting;
use crate::operation::tests::offline;
use crate::settings::tests::store;
use crate::setup::JobSettings;
use crate::setup::tests::settings;
use crate::updates::tests::updates;

/// A job in the history and what it is told.
async fn job(history: &History) -> (Rc<Recorder>, String, watch::Receiver<Stop>) {
    let canceller = Canceller::new(kill_after);
    let told = canceller.subscribe();
    let recorder = history.start(empty_record(), canceller).await.unwrap();
    let id = recorder.dir().file_name().unwrap().to_str().unwrap();
    let id = id.to_owned();
    (recorder, id, told)
}

/// Lets `time` pass and the tasks that waited for it run.
async fn pass(time: Duration) {
    tokio::time::advance(time).await;
    tokio::task::yield_now().await;
}

/// The status of a process with a registration for each of `seen`.
fn status(seen: &[(&str, Link, bool)]) -> Status {
    let registrations = seen.iter().map(|(name, link, busy)| RegistrationStatus {
        name: (*name).to_owned(),
        link: *link,
        busy: *busy,
        job: None,
    });
    Status {
        version: "1.0.0",
        machine: "example-host".to_owned(),
        os: "Linux".to_owned(),
        architecture: "X64".to_owned(),
        started_at: "2026-01-02T03:04:05.000Z".to_owned(),
        can_restart: true,
        restarting: false,
        hold: None,
        new_version: None,
        can_update: false,
        registrations: registrations.collect(),
    }
}

/// The words of each line of `status`.
fn lines(status: &Status) -> Vec<String> {
    let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
    status.text().lines().map(words).collect()
}

#[test]
fn the_status_text_tells_the_link_and_the_work_of_each_registration() {
    let told = lines(&status(&[
        ("api", Link::Connected, true),
        ("docs", Link::Connected, false),
        ("site", Link::Failed, false),
        ("web", Link::Reconnecting, true),
    ]));
    assert!(told[0].contains("1.0.0"), "{told:?}");
    assert!(told[0].contains("2026-01-02T03:04:05.000Z"), "{told:?}");
    assert_eq!(
        told[1..],
        [
            "api connected busy",
            "docs connected idle",
            "site failed",
            "web reconnecting busy",
        ]
    );
}

#[test]
fn the_status_text_tells_a_waiting_restart_and_a_new_version_only_when_there_is_one() {
    let usual = status(&[]);
    assert_eq!(lines(&usual).len(), 2);
    assert!(usual.text().contains("No registration"));
    let told = lines(&Status {
        restarting: true,
        new_version: Some("1.0.1".to_owned()),
        ..usual
    });
    assert_eq!(told.len(), 4, "{told:?}");
    assert!(told[1].contains("restart"), "{told:?}");
    assert!(told[2].contains("1.0.1"), "{told:?}");
}

/// A registration directory may have any name, and a terminal carries out the
/// escape sequences written to it.
#[test]
fn the_status_text_keeps_control_characters_from_the_terminal() {
    let told = status(&[("a\u{1b}[2J\nforged connected", Link::Failed, false)]).text();
    assert_eq!(told.lines().count(), 2, "{told:?}");
    assert!(!told.contains('\u{1b}'), "{told:?}");
}

#[tokio::test]
async fn the_status_tells_why_no_new_job_is_taken_and_which_registrations_wait() {
    let root = TempDir::new().unwrap();
    let gate = limited_to(1);
    let live = Rc::new(Live::default());
    live.set("a", Link::Connected);
    live.set("b", Link::Reconnecting);
    let jobs = JobSettings {
        gate: Rc::clone(&gate),
        live,
        ..settings(root.path())
    };
    let store = Rc::new(store(&root.path().join("config.toml"), &login(None)));
    let updates = updates(root.path(), Rc::clone(&store), Client::new());
    let (operations, _worker) = offline(root.path(), Rc::clone(&store), updates);
    let restarter = Restarter::new(None, watch::channel(false).0);
    let now = SystemTime::UNIX_EPOCH;
    let manager = Manager::new(&hosting(jobs), now, restarter, store, operations);
    let told = lines(&manager.status());
    assert_eq!(told[1..], ["a connected idle", "b reconnecting"]);

    let slot = gate.take().unwrap();
    let told = lines(&manager.status());
    assert_eq!(told.len(), 4, "{told:?}");
    assert!(told[1].contains("max_concurrent_jobs is 1"), "{told:?}");
    assert_eq!(told[2..], ["a waiting", "b reconnecting"]);
    let hold = serde_json::json!(manager.status().hold);
    assert_eq!(hold, serde_json::json!({ "reason": "jobs", "limit": 1 }));

    drop(slot);
    assert_eq!(manager.status().hold, None);
}

/// A cancelled job has at least 60 s, and it is cut 15 s before they end.
#[tokio::test(start_paused = true)]
async fn a_cancelled_job_is_cut_after_45_seconds_and_another_job_goes_on() {
    let root = TempDir::new().unwrap();
    let history = History::new(root.path().join("history"), Limits::default(), true);
    let jobs = JobSettings {
        history: history.clone(),
        ..settings(root.path())
    };
    let restarter = Restarter::new(None, watch::channel(false).0);
    let store = Rc::new(store(&root.path().join("config.toml"), &login(None)));
    let updates = updates(root.path(), Rc::clone(&store), Client::new());
    let (operations, _worker) = offline(root.path(), Rc::clone(&store), updates);
    let now = SystemTime::UNIX_EPOCH;
    let manager = Manager::new(&hosting(jobs), now, restarter, store, operations);
    let (recorder, id, told) = job(&history).await;
    let (_other, _, other_told) = job(&history).await;
    // The server that was asked may end long before the job does.
    let server = LocalSet::new();
    assert!(server.run_until(async { manager.cancel(&id) }).await);
    drop(server);
    tokio::task::yield_now().await;
    assert_eq!(*told.borrow(), Stop::Cancel);
    pass(Duration::from_secs(30)).await;
    // Asking again gives the job neither more nor less time.
    assert!(manager.cancel(&id));
    pass(Duration::from_secs(14)).await;
    assert_eq!(*told.borrow(), Stop::Cancel);
    pass(Duration::from_secs(1)).await;
    assert_eq!(*told.borrow(), Stop::CancelTimeout);

    drop(recorder);
    for ended_or_unknown in [id.as_str(), "", "../.."] {
        assert!(!manager.cancel(ended_or_unknown), "{ended_or_unknown}");
    }
    assert_eq!(*other_told.borrow(), Stop::Run);
}
