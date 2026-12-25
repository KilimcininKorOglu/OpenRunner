//! With `auto_update` a serving process installs a new version without a
//! request; without it nothing is installed, and nothing is even asked for
//! unless the admin sees the answer.

use std::cell::Cell;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::time::SystemTime;

use openrunner_testkit::TlsMock;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::sleep;

use super::*;
use crate::config::Config;
use crate::listener::tests::hosting;
use crate::operation::tests::{addition, offline};
use crate::operation::{Kind, State, Worker};
use crate::password::tests::Console;
use crate::restart::{Restarter, StartCheck};
use crate::settings::tests::store;
use crate::setup::tests::settings;
use crate::test_files::symlink;
use crate::update::tests::{mount_here, sample_signer, trust_client};
use crate::updates::tests::{NEW, updates};

/// The second look does not come in the time of a test.
const ONCE: Looks = Looks {
    first: Duration::from_millis(1),
    interval: Duration::from_hours(1),
};
const OFTEN: Looks = Looks {
    first: Duration::from_millis(1),
    interval: Duration::from_millis(5),
};
/// Longer than many looks of [`OFTEN`].
const LATER: Duration = Duration::from_millis(100);

/// A process that serves, was started through a link and asks a mock for its
/// new versions.
struct Process {
    root: TempDir,
    manager: Rc<Manager>,
    updates: Rc<Updates>,
    worker: Cell<Option<Worker>>,
    /// Changes the setting `auto_update`.
    turn: watch::Sender<bool>,
    /// True while the process waits for its restart.
    restarts: watch::Sender<bool>,
    log: Rc<RefCell<Console>>,
}

impl Process {
    /// A process with the setting `is_on`.
    fn new(tls: &TlsMock, is_on: bool) -> Self {
        let root = TempDir::new().unwrap();
        let path = root.path().join("config.toml");
        let text = format!(
            "data_dir = {:?}\nupdate_url = \"{}\"\n",
            root.path(),
            tls.url("/releases")
        );
        fs::write(&path, &text).unwrap();
        let config = Config::parse(&text, &path, &|_| None).unwrap();
        let restarts = watch::Sender::new(false);
        let check = StartCheck::new(&path, true, &config, &[]);
        let restarter = Restarter::new(Some(check), restarts.clone());
        let store = Rc::new(store(&path, &config));
        let updates = updates(root.path(), Rc::clone(&store), trust_client(tls));
        let (operations, worker) = offline(root.path(), Rc::clone(&store), Rc::clone(&updates));
        let host = hosting(settings(root.path()));
        let now = SystemTime::UNIX_EPOCH;
        let manager = Manager::new(&host, now, restarter, store, operations);
        let process = Self {
            root,
            manager: Rc::new(manager),
            updates,
            worker: Cell::new(Some(worker)),
            turn: watch::Sender::new(is_on),
            restarts,
            log: Rc::default(),
        };
        process.link_to("0.0.1");
        process
    }

    fn binary(&self, version: &str) -> PathBuf {
        let versions = self.root.path().join("versions");
        versions.join(version).join("openrunner")
    }

    /// Makes `version` the installed one.
    fn link_to(&self, version: &str) {
        let binary = self.binary(version);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, "old").unwrap();
        let next = self.root.path().join("next");
        symlink(binary, &next).unwrap();
        fs::rename(next, self.root.path().join("link")).unwrap();
    }

    fn installed(&self) -> PathBuf {
        fs::read_link(self.root.path().join("link")).unwrap()
    }

    fn logged(&self) -> Vec<String> {
        self.log.borrow().errors.clone()
    }

    /// Fails unless nothing was installed or started.
    fn assert_untouched(&self, case: &str) {
        assert_eq!(self.installed(), self.binary("0.0.1"), "{case}");
        assert!(!self.binary(NEW).exists(), "{case}");
        assert_eq!(self.manager.operation(), None, "{case}");
    }

    fn last_is(&self, kind: Kind, state: State) -> bool {
        let last = self.manager.operation();
        last.is_some_and(|last| (last.kind, last.state) == (kind, state))
    }

    fn knows_new(&self) -> bool {
        self.updates.new_version().as_deref() == Some(NEW)
    }

    /// Looks for new versions as `looks` tells while `work` runs.
    async fn looking<T>(&self, looks: Looks, is_shown: bool, work: impl Future<Output = T>) -> T {
        let auto_update = AutoUpdate {
            manager: Rc::clone(&self.manager),
            updates: Rc::clone(&self.updates),
            is_on: self.turn.subscribe(),
            is_shown,
        };
        tokio::select! {
            ended = auto_update.follow(looks, &self.log) => panic!("the looks ended: {ended:?}"),
            done = tokio::time::timeout(Duration::from_secs(10), work) => {
                done.unwrap_or_else(|_| panic!("it did not come: {:?}", self.logged()))
            }
        }
    }

    /// Carries the operations out while `work` runs.
    async fn operating<T>(&self, work: impl Future<Output = T>) -> T {
        let worker = self.worker.take().unwrap();
        tokio::select! {
            ended = worker.run(&self.log) => panic!("the worker ended: {ended:?}"),
            done = work => done,
        }
    }
}

async fn until(seen: impl Fn() -> bool) {
    while !seen() {
        sleep(Duration::from_millis(2)).await;
    }
}

/// A mock that has [`NEW`], and its binary.
async fn released() -> (TlsMock, Vec<u8>) {
    let tls = TlsMock::start().await;
    let binary = mount_here(&tls, "v999.0.0", &sample_signer()).await;
    (tls, binary)
}

#[tokio::test(flavor = "current_thread")]
async fn a_new_version_is_installed_without_a_request() {
    let (tls, binary) = released().await;
    let process = Process::new(&tls, true);
    let done = until(|| process.last_is(Kind::Update, State::Done));
    process.operating(process.looking(ONCE, false, done)).await;
    assert_eq!(process.installed(), process.binary(NEW));
    assert_eq!(fs::read(process.binary(NEW)).unwrap(), binary);
    assert_eq!(process.logged(), Vec::<String>::new());
    // The admin finds out why the service restarts.
    let log = process.log.borrow().output().to_owned();
    assert!(log.contains(NEW) && log.contains("auto_update"), "{log}");
}

/// Nobody asked for a request to another server.
#[tokio::test(flavor = "current_thread")]
async fn without_the_setting_nothing_is_installed_and_only_the_admin_is_told() {
    let (tls, _) = released().await;
    let process = Process::new(&tls, false);
    let work = process.looking(OFTEN, false, sleep(LATER));
    process.operating(work).await;
    process.assert_untouched("hidden");
    let asked = tls.server().received_requests().await.unwrap();
    assert_eq!(asked.len(), 0);

    let process = Process::new(&tls, false);
    let known = async {
        until(|| process.knows_new()).await;
        sleep(LATER).await;
    };
    process.operating(process.looking(OFTEN, true, known)).await;
    process.assert_untouched("shown");
}

#[tokio::test(flavor = "current_thread")]
async fn the_setting_holds_at_once_when_it_is_turned_on() {
    let (tls, _) = released().await;
    for is_shown in [false, true] {
        let process = Process::new(&tls, false);
        let turned_on = async {
            until(|| process.knows_new() || !is_shown).await;
            sleep(LATER).await;
            process.assert_untouched("off");
            process.turn.send_replace(true);
            until(|| process.last_is(Kind::Update, State::Done)).await;
        };
        process
            .operating(process.looking(ONCE, is_shown, turned_on))
            .await;
        assert_eq!(process.installed(), process.binary(NEW), "{is_shown}");
    }
}

/// The restart would leave a service that does not come back.
#[tokio::test(flavor = "current_thread")]
async fn nothing_is_installed_when_the_next_process_could_not_start() {
    let (tls, _) = released().await;
    for wrong in ["web_listen = \"127.0.0.1:0\"", "history_max_days = -1", "="] {
        let process = Process::new(&tls, true);
        let path = process.root.path().join("config.toml");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{text}{wrong}\n")).unwrap();
        let told = async {
            until(|| !process.logged().is_empty()).await;
            sleep(LATER).await;
        };
        process.operating(process.looking(OFTEN, false, told)).await;
        process.assert_untouched(wrong);
        assert!(process.logged()[0].contains("new version"), "{wrong}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_new_version_waits_for_the_running_operation() {
    let (tls, _) = released().await;
    let process = Process::new(&tls, true);
    process
        .manager
        .add_registration(addition(&json!({})))
        .unwrap();
    let work = async {
        until(|| process.knows_new()).await;
        sleep(LATER).await;
        assert!(process.last_is(Kind::Add, State::Running));
        assert_eq!(process.installed(), process.binary("0.0.1"));
        assert_eq!(process.logged(), Vec::<String>::new());
        let done = until(|| process.last_is(Kind::Update, State::Done));
        process.operating(done).await;
    };
    // The next regular look is too late for this.
    process.looking(ONCE, false, work).await;
    assert_eq!(process.installed(), process.binary(NEW));
}

/// A drain has no time limit, so many looks may come before its end.
#[tokio::test(flavor = "current_thread")]
async fn nothing_is_installed_while_a_restart_waits_for_jobs() {
    let (tls, _) = released().await;
    let process = Process::new(&tls, true);
    process.restarts.send_replace(true);
    let known = async {
        until(|| process.knows_new()).await;
        sleep(LATER).await;
    };
    process
        .operating(process.looking(OFTEN, false, known))
        .await;
    process.assert_untouched("restarting");
    assert_eq!(process.logged(), Vec::<String>::new());
}

/// The program in a release may tell an older version than the release has.
/// The service would restart on it after each first look.
#[tokio::test(flavor = "current_thread")]
async fn a_version_that_is_installed_already_is_not_installed_again() {
    let (tls, _) = released().await;
    let process = Process::new(&tls, true);
    process.link_to(NEW);
    let told = async {
        until(|| !process.logged().is_empty()).await;
        sleep(LATER).await;
    };
    process.operating(process.looking(OFTEN, false, told)).await;
    assert_eq!(process.manager.operation(), None);
    assert_eq!(fs::read(process.binary(NEW)).unwrap(), b"old");
    assert!(process.logged()[0].contains(NEW));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_installation_comes_again_with_the_next_look() {
    let (tls, _) = released().await;
    let process = Process::new(&tls, true);
    let in_the_way = process.root.path().join("versions").join(NEW);
    fs::write(&in_the_way, "a file").unwrap();
    let work = async {
        until(|| process.last_is(Kind::Update, State::Failed)).await;
        assert_eq!(process.installed(), process.binary("0.0.1"));
        fs::remove_file(&in_the_way).unwrap();
        until(|| process.last_is(Kind::Update, State::Done)).await;
    };
    process.operating(process.looking(OFTEN, false, work)).await;
    assert_eq!(process.installed(), process.binary(NEW));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_look_is_told_and_a_later_one_finds_what_came_out() {
    let tls = TlsMock::start().await;
    let process = Process::new(&tls, false);
    let work = async {
        until(|| !process.logged().is_empty()).await;
        assert_eq!(process.updates.new_version(), None);
        mount_here(&tls, "v999.0.0", &sample_signer()).await;
        until(|| process.knows_new()).await;
    };
    process.looking(OFTEN, true, work).await;
    let line = &process.logged()[0];
    assert!(
        line.starts_with("The look for a new version failed: "),
        "{line}"
    );
}
