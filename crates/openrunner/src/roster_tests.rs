use std::fs;

use openrunner_testkit::TlsMock;
use wiremock::ResponseTemplate;

use super::*;
use crate::job::tests::job_request;
use crate::listener::tests::{
    RUNNER_NOT_FOUND, TEST_LIMIT, fixture_body, host, json_answer, mount, requests, session_answer,
};
use crate::registration::{Registration, RegistrationDir};
use crate::serve::tests::{
    Screen, arrivals, broker_of, fixture_body_of, held_poll, long_renew, no_wait, polls_of,
    prefixed, run_service_with, session_of, statuses, until_polled, until_received,
};
use crate::setup::JobSettings;
use crate::test_files::PermissionsExt;

/// The directory of the work of every registration.
const WORK: &str = "work";

/// A process that follows its registrations directory, as the test sees it.
struct Process {
    root: tempfile::TempDir,
    store: Registrations,
    changes: mpsc::UnboundedSender<Change>,
    shutdown: watch::Sender<bool>,
    drain: watch::Sender<bool>,
    /// Whether the clean-up at the start is over.
    cleaned: watch::Sender<bool>,
    screen: Screen,
    live: Rc<Live>,
}

impl Process {
    /// Each registration in the live table: its name, its link and whether a
    /// job runs.
    fn seen(&self) -> Vec<(String, Link, bool)> {
        let registrations = self.live.registrations().into_iter();
        registrations
            .map(|seen| (seen.name, seen.link, seen.busy))
            .collect()
    }

    fn shown(&self, part: &str) -> usize {
        let lines = self.screen.0.borrow();
        lines.iter().filter(|line| line.contains(part)).count()
    }

    /// Waits until the process has no registration and waits for one.
    async fn until_idle(&self) {
        while self.shown(IDLE) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    /// Writes the registration directory `name`; one that is there is moved
    /// away first, so the new one is another directory.
    fn write(&self, name: &str, registration: &Registration) {
        let dir = self.store.dir(name);
        if dir.exists() {
            fs::rename(&dir, self.root.path().join(format!("old-{name}"))).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        RegistrationDir::new(&dir).save(registration).unwrap();
    }

    fn add(&self, tls: &TlsMock, name: &str) {
        self.write(name, &prefixed(tls, name).registration.unwrap());
        self.changes.send(Change::Serve(name.to_owned())).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_dir_all(self.store.dir(name)).unwrap();
        self.changes.send(Change::Retire(name.to_owned())).unwrap();
    }
}

/// Runs a process that starts with `registrations` while `work` changes it;
/// returns how it ended and what the test can still ask it.
async fn follow(
    tls: &TlsMock,
    registrations: Vec<(&str, Registration)>,
    work: impl AsyncFnOnce(&Process),
) -> (Exit, Process) {
    follow_with(tls, RETRY, registrations, work).await
}

/// [`follow`] that tries a failed registration again after `retry`.
async fn follow_with(
    tls: &TlsMock,
    retry: Duration,
    registrations: Vec<(&str, Registration)>,
    work: impl AsyncFnOnce(&Process),
) -> (Exit, Process) {
    follow_after(tls, retry, registrations, true, work).await
}

/// [`follow`] whose clean-up at the start lasts until `work` ends it.
async fn follow_cleaning(
    tls: &TlsMock,
    registrations: Vec<(&str, Registration)>,
    work: impl AsyncFnOnce(&Process),
) -> (Exit, Process) {
    follow_after(tls, RETRY, registrations, false, work).await
}

async fn follow_after(
    tls: &TlsMock,
    retry: Duration,
    registrations: Vec<(&str, Registration)>,
    cleaned: bool,
    work: impl AsyncFnOnce(&Process),
) -> (Exit, Process) {
    let root = tempfile::tempdir().unwrap();
    let store = Registrations::new(root.path());
    let (changes, received) = mpsc::unbounded_channel();
    let (shutdown, stopped) = watch::channel(false);
    let (drain, drained) = watch::channel(false);
    let (cleaned, mut cleaning) = watch::channel(cleaned);
    let host = host();
    host.jobs.replace(JobSettings {
        work: root.path().join(WORK),
        ..JobSettings::clone(&host.jobs.get())
    });
    let process = Process {
        live: Rc::clone(&host.jobs.get().live),
        root,
        store: store.clone(),
        changes,
        shutdown,
        drain,
        cleaned,
        screen: Screen::default(),
    };
    let mut served = Vec::new();
    for (name, registration) in registrations {
        process.write(name, &registration);
        served.push(Served::load(&store, name.to_owned()));
    }
    let service = Service {
        client: tls.trusting_client(),
        policy: vss::CONNECTION,
        host,
        terminal: Rc::new(RefCell::new(process.screen.clone())),
        signals: Signals::new(stopped, drained),
        pause: no_wait as fn(Duration) -> Duration,
        retry,
    };
    let both = async {
        let clean_up = async |_: &[Served]| {
            turned(&mut cleaning).await;
            Ok(())
        };
        let changes = Some(Changes { store, received });
        let serving = serve_all(service, served, changes, clean_up);
        tokio::pin!(serving);
        tokio::select! {
            exit = &mut serving => exit,
            () = work(&process) => serving.await,
        }
    };
    let Ok(exit) = tokio::time::timeout(TEST_LIMIT, both).await else {
        let shown = process.screen.0.borrow().clone();
        panic!(
            "the process did not end; requests {:?}, shown {shown:?}",
            arrivals(tls).await
        );
    };
    (exit, process)
}

/// The registration `name` as the process has it at its start.
fn started<'a>(tls: &TlsMock, name: &'a str) -> (&'a str, Registration) {
    (name, prefixed(tls, name).registration.unwrap())
}

/// A broker that gives `name` one job, which runs for a while, and then
/// holds its polls.
async fn job_for(tls: &TlsMock, name: &str) {
    let job = json_answer(200, &fixture_body_of(&job_request(tls)));
    mount(tls, "GET", &format!("/{name}/message"), job, 1).await;
    let acknowledged = ResponseTemplate::new(200);
    let route = format!("/{name}/acknowledge");
    mount(tls, "POST", &route, acknowledged, 100).await;
    run_service_with(tls, long_renew(), ResponseTemplate::new(204)).await;
    broker_of(tls, name, held_poll()).await;
}

/// The broker answer for a registration GitHub does not know any more.
fn unknown() -> ResponseTemplate {
    json_answer(404, &fixture_body(RUNNER_NOT_FOUND))
}

const SUCCEEDED: Exit = Exit {
    code: SUCCESS,
    drained: false,
    removed: false,
    spent: false,
};

#[tokio::test(flavor = "current_thread")]
async fn an_added_registration_is_served_beside_the_running_ones() {
    let tls = TlsMock::start().await;
    broker_of(&tls, "a", held_poll()).await;
    broker_of(&tls, "b", held_poll()).await;
    let (exit, _) = follow(&tls, vec![started(&tls, "a")], async |process| {
        until_polled(&tls, &["a"], 1).await;
        process.add(&tls, "b");
        until_polled(&tls, &["b"], 1).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    // The running one kept its session and its poll.
    assert_eq!(requests(&tls, "POST", "/a/session").await.len(), 1);
    assert_eq!(polls_of(&tls, "a").await.len(), 1);
    for name in ["a", "b"] {
        let deletes = requests(&tls, "DELETE", &format!("/{name}/session")).await;
        assert_eq!(deletes.len(), 1, "{name}");
    }
}

/// The registration `name` as the live table has it during the clean-up.
fn starting(name: &str) -> (String, Link, bool) {
    (name.to_owned(), Link::Starting, false)
}

// A job uses what the clean-up removes, so none may come before its end.
#[tokio::test(flavor = "current_thread")]
async fn the_registrations_show_as_starting_and_wait_for_the_clean_up() {
    let tls = TlsMock::start().await;
    for name in ["a", "b", "c"] {
        broker_of(&tls, name, held_poll()).await;
    }
    let registrations = vec![started(&tls, "a"), started(&tls, "b")];
    let (exit, _) = follow_cleaning(&tls, registrations, async |process| {
        while process.seen() != [starting("a"), starting("b")] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The admin can remove one and add another one meanwhile.
        process.remove("b");
        process.add(&tls, "c");
        while process.seen() != [starting("a"), starting("c")] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(arrivals(&tls).await, Vec::<String>::new());
        process.cleaned.send_replace(true);
        until_polled(&tls, &["a", "c"], 1).await;
        let served = |name: &str| (name.to_owned(), Link::Connected, false);
        assert_eq!(process.seen(), [served("a"), served("c")]);
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(requests(&tls, "POST", "/b/session").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_of_the_clean_up_is_written_and_ends_the_process() {
    let tls = TlsMock::start().await;
    let screen = Screen::default();
    let (_shutdown, stopped) = watch::channel(false);
    let (_drain, drained) = watch::channel(false);
    let service = Service {
        client: tls.trusting_client(),
        policy: vss::CONNECTION,
        host: host(),
        terminal: Rc::new(RefCell::new(screen.clone())),
        signals: Signals::new(stopped, drained),
        pause: no_wait as fn(Duration) -> Duration,
        retry: RETRY,
    };
    let served = vec![prefixed(&tls, "a")];
    let failed = async |_: &[Served]| Err(io::Error::other("the disk is gone"));
    let exit = serve_all(service, served, None, failed).await;
    assert_eq!(exit, Exit::with(TERMINATED_ERROR));
    let shown = screen.0.borrow().join("\n");
    assert!(shown.contains("the disk is gone"), "{shown}");
    assert_eq!(arrivals(&tls).await, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_does_not_wait_for_the_clean_up() {
    let tls = TlsMock::start().await;
    let registrations = vec![started(&tls, "a")];
    let (exit, process) = follow_cleaning(&tls, registrations, async |process| {
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert!(!*process.cleaned.borrow());
    assert_eq!(arrivals(&tls).await, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_drain_during_the_clean_up_leaves_the_registrations_to_the_new_version() {
    let tls = TlsMock::start().await;
    for added in [false, true] {
        let registrations = vec![started(&tls, "a")];
        let (exit, _) = follow_cleaning(&tls, registrations, async |process| {
            process.drain.send_replace(true);
            if added {
                process.add(&tls, "b");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            process.cleaned.send_replace(true);
        })
        .await;
        let expected = Exit {
            drained: true,
            ..SUCCEEDED
        };
        assert_eq!(exit, expected, "added: {added}");
        assert_eq!(arrivals(&tls).await, Vec::<String>::new());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_registration_ends_its_job_first_and_fails_nothing() {
    let tls = TlsMock::start().await;
    // GitHub may have dropped the session with the registration.
    let no_session = ResponseTemplate::new(404);
    mount(&tls, "DELETE", "/a/session", no_session, 100).await;
    job_for(&tls, "a").await;
    broker_of(&tls, "b", held_poll()).await;
    let (exit, process) = follow(&tls, vec![started(&tls, "a")], async |process| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        process.remove("a");
        until_received(&tls, "DELETE", "/a/session", 1).await;
        // The process outlives its only registration.
        process.until_idle().await;
        process.add(&tls, "b");
        until_polled(&tls, &["b"], 1).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(process.shown("Job basic completed with result: "), 1);
    // No poll offered to take a job after the running one.
    assert_eq!(
        statuses(&tls, "GET", "/a/message").await,
        ["Online", "Busy"]
    );
    assert_eq!(process.shown("error: [a]"), 0);
    assert_eq!(process.shown(IDLE), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_offered_to_a_removed_registration_does_not_cancel_the_running_one() {
    let tls = TlsMock::start().await;
    let job = json_answer(200, &fixture_body_of(&job_request(&tls)));
    mount(&tls, "GET", "/a/message", job.clone(), 1).await;
    let second = job.set_delay(Duration::from_millis(200));
    mount(&tls, "GET", "/a/message", second, 1).await;
    let acknowledged = ResponseTemplate::new(200);
    mount(&tls, "POST", "/a/acknowledge", acknowledged, 100).await;
    run_service_with(&tls, long_renew(), ResponseTemplate::new(204)).await;
    broker_of(&tls, "a", held_poll()).await;
    let (exit, process) = follow(&tls, vec![started(&tls, "a")], async |process| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        process.remove("a");
        until_received(&tls, "DELETE", "/a/session", 1).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(requests(&tls, "POST", "/a/acknowledge").await.len(), 1);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
    assert_eq!(process.shown("A job request was not taken"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_replaced_registration_starts_after_the_job_of_the_old_one() {
    let tls = TlsMock::start().await;
    // One session for the old registration and one for the new.
    let session = session_answer(&session_of("a"));
    mount(&tls, "POST", "/a/session", session, 1).await;
    job_for(&tls, "a").await;
    let (exit, _) = follow(&tls, vec![started(&tls, "a")], async |process| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        process.add(&tls, "a");
        until_received(&tls, "POST", "/a/session", 2).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    let order: Vec<String> = arrivals(&tls)
        .await
        .into_iter()
        .filter(|call| call.ends_with("/a/session") || call.ends_with("/completejob"))
        .take(4)
        .collect();
    assert_eq!(
        order,
        [
            "POST /a/session",
            "POST /job/completejob",
            "DELETE /a/session",
            "POST /a/session",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_process_waits_after_github_removed_its_last_registration() {
    let tls = TlsMock::start().await;
    broker_of(&tls, "a", unknown()).await;
    broker_of(&tls, "b", held_poll()).await;
    let (exit, process) = follow(&tls, vec![started(&tls, "a")], async |process| {
        process.until_idle().await;
        assert!(!process.store.dir("a").exists());
        process.add(&tls, "b");
        until_polled(&tls, &["b"], 1).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(process.shown(IDLE), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_process_without_a_registration_ends_with_the_signals() {
    let tls = TlsMock::start().await;
    let (exit, _) = follow(&tls, Vec::new(), async |process| {
        process.until_idle().await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    // The new version waits for the first registration then.
    let (exit, _) = follow(&tls, Vec::new(), async |process| {
        process.until_idle().await;
        process.drain.send_replace(true);
    })
    .await;
    assert_eq!(
        exit,
        Exit {
            drained: true,
            ..SUCCEEDED
        }
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_registration_counts_until_it_is_removed() {
    let tls = TlsMock::start().await;
    for removed in [false, true] {
        broker_of(&tls, "a", held_poll()).await;
        let mut broken = prefixed(&tls, "b").registration.unwrap();
        broken.settings.server_url_v2 = None;
        let registrations = vec![started(&tls, "a"), ("b", broken)];
        let polls = polls_of(&tls, "a").await.len();
        let (exit, process) = follow(&tls, registrations, async |process| {
            until_polled(&tls, &["a"], polls + 1).await;
            if removed {
                process.remove("b");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            process.shutdown.send_replace(true);
        })
        .await;
        assert_eq!(process.shown("error: [b] ServerUrlV2 is not set"), 1);
        let code = if removed { SUCCESS } else { TERMINATED_ERROR };
        assert_eq!(exit.code, code, "removed: {removed}");
    }
}

/// The registration `name` that no listener can start with.
fn broken<'a>(tls: &TlsMock, name: &'a str) -> (&'a str, Registration) {
    let (name, mut registration) = started(tls, name);
    registration.settings.server_url_v2 = None;
    (name, registration)
}

// The clean-up asks for containers and networks each time, and only an added
// registration can have something of an earlier one.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_registration_is_not_cleaned_up_before_each_new_try() {
    let tls = TlsMock::start().await;
    let retry = Duration::from_millis(20);
    let registrations = vec![broken(&tls, "b")];
    let (_, process) = follow_with(&tls, retry, registrations, async |process| {
        let temp = process.root.path().join(WORK).join("b/_temp");
        fs::create_dir_all(&temp).unwrap();
        fs::write(temp.join("file"), "x").unwrap();
        while process.shown("error: [b] ServerUrlV2 is not set") < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        process.shutdown.send_replace(true);
    })
    .await;
    assert!(process.root.path().join("work/b/_temp/file").exists());
}

// The service must not end because of a failed registration.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_registration_is_tried_again_until_it_works() {
    let tls = TlsMock::start().await;
    broker_of(&tls, "b", held_poll()).await;
    let retry = Duration::from_millis(20);
    let registrations = vec![broken(&tls, "b")];
    let (exit, process) = follow_with(&tls, retry, registrations, async |process| {
        while process.shown("error: [b] ServerUrlV2 is not set") < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The files are replaced in place, which is no change to follow.
        let (_, repaired) = started(&tls, "b");
        let dir = process.store.dir("b");
        RegistrationDir::new(&dir).save(&repaired).unwrap();
        until_polled(&tls, &["b"], 1).await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(process.shown(IDLE), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_registration_waits_before_it_is_tried_again() {
    let tls = TlsMock::start().await;
    let registrations = vec![broken(&tls, "b")];
    let (exit, process) = follow(&tls, registrations, async |process| {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(process.seen(), [("b".to_owned(), Link::Failed, false)]);
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit.code, TERMINATED_ERROR);
    assert_eq!(process.shown("error: [b] ServerUrlV2 is not set"), 1);
    assert_eq!(process.shown("[b] It is tried again in 60 seconds."), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_registration_ends_no_process_that_tries_another_one_again() {
    let tls = TlsMock::start().await;
    job_for(&tls, "a").await;
    let (name, mut registration) = started(&tls, "a");
    registration.settings.options.ephemeral = true;
    let registrations = vec![(name, registration), broken(&tls, "b")];
    let (exit, process) = follow(&tls, registrations, async |process| {
        // "a" leaves the table when its task has ended, after its directory.
        while process.store.dir("a").exists() || process.seen().len() > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        process.remove("b");
        process.until_idle().await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(process.shown(IDLE), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_live_table_shows_what_each_registration_does() {
    let tls = TlsMock::start().await;
    job_for(&tls, "a").await;
    broker_of(&tls, "c", unknown()).await;
    let mut broken = prefixed(&tls, "b").registration.unwrap();
    broken.settings.server_url_v2 = None;
    let registrations = vec![started(&tls, "a"), ("b", broken), started(&tls, "c")];
    let (exit, _) = follow(&tls, registrations, async |process| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        // The server removes "c".
        while process.seen().len() > 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let failed = ("b".to_owned(), Link::Failed, false);
        let working = ("a".to_owned(), Link::Connected, true);
        assert_eq!(process.seen(), [working.clone(), failed]);
        process.remove("b");
        while process.seen().len() > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(process.seen(), [working]);
        process.remove("a");
        process.until_idle().await;
        assert_eq!(process.seen(), []);
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_registration_ends_the_process_after_its_job() {
    let tls = TlsMock::start().await;
    job_for(&tls, "a").await;
    let (name, mut registration) = started(&tls, "a");
    registration.settings.options.ephemeral = true;
    let (exit, process) = follow(&tls, vec![(name, registration)], async |_| {
        std::future::pending::<()>().await;
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert!(!process.store.dir("a").exists());
    assert_eq!(process.shown(IDLE), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_one_time_registration_that_ended_before_the_others_ends_no_process() {
    let tls = TlsMock::start().await;
    job_for(&tls, "a").await;
    broker_of(&tls, "b", held_poll()).await;
    let (name, mut registration) = started(&tls, "a");
    registration.settings.options.ephemeral = true;
    let registrations = vec![(name, registration), started(&tls, "b")];
    let (exit, process) = follow(&tls, registrations, async |process| {
        while process.store.dir("a").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        until_polled(&tls, &["b"], 1).await;
        // The removal of the first one is not noticed yet.
        process.remove("b");
        process.until_idle().await;
        process.shutdown.send_replace(true);
    })
    .await;
    assert_eq!(exit, SUCCEEDED);
    assert_eq!(process.shown(IDLE), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_added_during_a_drain_is_left_to_the_new_version() {
    let tls = TlsMock::start().await;
    job_for(&tls, "a").await;
    broker_of(&tls, "b", held_poll()).await;
    let (name, mut registration) = started(&tls, "a");
    registration.settings.options.ephemeral = true;
    let (exit, _) = follow(&tls, vec![(name, registration)], async |process| {
        until_received(&tls, "POST", "/job/renewjob", 1).await;
        process.drain.send_replace(true);
        process.add(&tls, "b");
        std::future::pending::<()>().await;
    })
    .await;
    // The one-time registration is spent, the added one is not.
    assert!(exit.drained);
    assert_eq!(requests(&tls, "POST", "/b/session").await.len(), 0);
    assert_eq!(requests(&tls, "POST", "/job/completejob").await.len(), 1);
}
