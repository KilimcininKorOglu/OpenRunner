use openrunner_protocol::job_cancel::kill_after;
use reqwest::Client;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::LocalSet;

use super::*;
use crate::access::tests::settings as login;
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
