use std::fs;
use std::path::Path;

use openrunner_protocol::job_cancel::kill_after;
use reqwest::Client;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::LocalSet;

use super::*;
use crate::access::tests::settings as login;
use crate::gate::tests::limited_to;
use crate::github_app::tests::connect_example;
use crate::history::tests::empty_record;
use crate::history::{Limits, Recorder};
use crate::job::{Canceller, Stop};
use crate::listener::tests::hosting;
use crate::operation::tests::{addition, offline};
use crate::operation::{Kind, State, Worker};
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
        github_app: AppLink::None,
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

/// A manager of a process whose data directory is `root`.
fn manager(root: &Path) -> (Manager, Worker) {
    let jobs = settings(root);
    let store = Rc::new(store(&root.join("config.toml"), &login(None)));
    let updates = updates(root, Rc::clone(&store), Client::new());
    let (operations, worker) = offline(root, Rc::clone(&store), updates);
    let restarter = Restarter::new(None, watch::channel(false).0);
    let now = SystemTime::UNIX_EPOCH;
    let manager = Manager::new(&hosting(jobs), now, restarter, store, operations);
    // Nobody carries the operations out, so a started one goes on.
    (manager, worker)
}

fn state_of(form: &Form) -> String {
    let (_, state) = form.action.split_once("?state=").unwrap();
    state.to_owned()
}

fn created(code: &str, state: &str) -> Created {
    Created {
        code: code.to_owned(),
        state: state.to_owned(),
    }
}

#[test]
fn the_status_tells_which_github_app_the_server_has() {
    let root = TempDir::new().unwrap();
    let (manager, _worker) = manager(root.path());
    assert_eq!(manager.status().github_app, AppLink::None);
    assert!(!manager.status().text().contains("GitHub App"));

    connect_example(root.path());
    let status = manager.status();
    // The address where GitHub lets the owner pick the repositories.
    let connected = AppLink::Connected {
        slug: "example-app".to_owned(),
        owner: "example-owner".to_owned(),
        install: "https://github.com/apps/example-app/installations/new".to_owned(),
        read: None,
    };
    assert_eq!(status.github_app, connected);
    let line = "The GitHub App example-app of example-owner is connected.";
    assert!(lines(&status).contains(&line.to_owned()), "{status:?}");
    assert!(!status.text().contains("repositories"), "{status:?}");

    // The one that reads the repositories of the App tells of each read.
    manager.app_read().replace(Some(LastRead {
        at: "2026-01-02T03:04:05.000Z".to_owned(),
        repositories: Some(3),
        failure: None,
    }));
    let line = "It may see 3 repositories, read at 2026-01-02T03:04:05.000Z.";
    assert!(lines(&manager.status()).contains(&line.to_owned()));
    manager.app_read().replace(Some(LastRead {
        at: "2026-01-02T03:09:05.000Z".to_owned(),
        repositories: None,
        failure: Some("GitHub answered 401\nmore".to_owned()),
    }));
    let status = manager.status();
    // A line break of the failure must not start a line of its own.
    let line =
        "Its repositories were not read at 2026-01-02T03:09:05.000Z: GitHub answered 401\\nmore.";
    assert!(lines(&status).contains(&line.to_owned()), "{status:?}");
    manager.app_read().replace(None);

    fs::write(root.path().join("github-app.json"), "{}").unwrap();
    let status = manager.status();
    assert!(matches!(status.github_app, AppLink::Broken { .. }));
    assert!(status.text().contains("The GitHub App cannot be used"));
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_answer_to_the_form_of_this_server_starts_the_connection() {
    let root = TempDir::new().unwrap();
    let (manager, _worker) = manager(root.path());
    let none = created("0123456789abcdef", "");
    assert!(matches!(
        manager.finish_connect(none),
        Err(OperationError::State)
    ));

    let form = manager.start_connect("https://runner.example.com").unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&form.manifest).unwrap();
    assert_eq!(manifest["redirect_url"], "https://runner.example.com/");
    let name = manifest["name"].as_str().unwrap();
    assert!(name.starts_with("openrunner-proxypassbox-"), "{name}");
    let wrong = created("0123456789abcdef", "a-wrong-state");
    assert!(matches!(
        manager.finish_connect(wrong),
        Err(OperationError::State)
    ));
    assert_eq!(manager.operation(), None);

    // A wrong answer does not end the form of the admin.
    let right = || created("0123456789abcdef", &state_of(&form));
    let started = manager.finish_connect(right()).unwrap();
    assert_eq!(
        (started.kind, started.state),
        (Kind::Connect, State::Running)
    );
    assert_eq!(started.name, "github-app");
    assert_eq!(manager.operation(), Some(started));
    // The form is good for one answer that starts the connection.
    assert!(matches!(
        manager.finish_connect(right()),
        Err(OperationError::State)
    ));
}

/// An admin without an open page of the server gets the address of a page
/// that sends the form. The page shows the secret of the form, so only the
/// secret of the address opens it.
#[tokio::test(flavor = "current_thread")]
async fn the_page_of_the_form_opens_with_the_secret_of_its_address_until_the_answer() {
    let root = TempDir::new().unwrap();
    let (manager, _worker) = manager(root.path());
    assert_eq!(manager.connect_page(""), None);

    let address = manager.start_connect_page("http://127.0.0.1:8123").unwrap();
    let secret = address.strip_prefix("http://127.0.0.1:8123/github-app/start/");
    let secret = secret.unwrap();
    for wrong in ["", "x", &secret[..42]] {
        assert_eq!(manager.connect_page(wrong), None, "{wrong}");
    }
    let form = manager.connect_page(secret).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&form.manifest).unwrap();
    let back = "http://127.0.0.1:8123/github-app/created";
    assert_eq!(manifest["redirect_url"], back);
    assert_eq!(manager.connect_page(&state_of(&form)), None);

    let answer = created("0123456789abcdef", &state_of(&form));
    let started = manager.finish_connect(answer).unwrap();
    assert_eq!(started.kind, Kind::Connect);
    assert_eq!(manager.connect_page(secret), None);
}

/// GitHub takes the code for one hour, and the App is in the account of the
/// owner by then: an answer that comes while nothing can start must not be
/// lost.
#[tokio::test(flavor = "current_thread")]
async fn an_answer_that_could_not_start_the_connection_is_good_again() {
    let root = TempDir::new().unwrap();
    let (manager, _worker) = manager(root.path());
    let form = manager.start_connect("https://runner.example.com").unwrap();
    let running = manager
        .add_registration(addition(&serde_json::json!({})))
        .unwrap();

    for _ in 0..2 {
        let answer = created("0123456789abcdef", &state_of(&form));
        let refused = manager.finish_connect(answer);
        assert!(matches!(refused, Err(OperationError::Busy)), "{refused:?}");
    }
    assert_eq!(manager.operation(), Some(running));
    assert!(!root.path().join("github-app.json").exists());
}

#[test]
fn a_server_with_an_app_gives_out_no_form() {
    let root = TempDir::new().unwrap();
    let (manager, _worker) = manager(root.path());
    let form = manager.start_connect("https://runner.example.com").unwrap();
    fs::write(root.path().join("github-app.json"), "{}").unwrap();

    let again = manager.start_connect("https://runner.example.com");
    assert!(matches!(again, Err(OperationError::Connected)), "{again:?}");
    let page = manager.start_connect_page("http://127.0.0.1:8123");
    assert!(matches!(page, Err(OperationError::Connected)), "{page:?}");
    let answer = created("0123456789abcdef", &state_of(&form));
    let finished = manager.finish_connect(answer);
    assert!(
        matches!(finished, Err(OperationError::Connected)),
        "{finished:?}"
    );
    assert_eq!(manager.operation(), None);
}
