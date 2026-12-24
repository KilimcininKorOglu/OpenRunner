use std::os::unix::fs::MetadataExt;
use std::time::SystemTime;

use tempfile::TempDir;
use tokio::time::sleep;

use super::*;
use crate::cache_server::CacheServer;
use crate::cache_server::tests::limit;
use crate::config::ExecutionPolicy;
use crate::configure::tests::host;
use crate::gate::Hold;
use crate::history::{History, Limits};
use crate::listener::tests::no_results;
use crate::registrations::Registrations;
use crate::roster::{Change, Changes};

/// Longer than one look at the file and the time it has to stay the same.
const NOTICED: Duration = Duration::from_secs(12);

/// What the process tells the one who asks for its status.
const STATUS: &str = "first line\nerror\n";

/// Records each written text and error; the input is closed.
#[derive(Default)]
struct Console(Vec<String>);

impl Console {
    fn count(&self, part: &str) -> usize {
        self.0.iter().filter(|line| line.contains(part)).count()
    }
}

impl Terminal for Console {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.push(text.to_owned());
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.0.push(format!("error: {line}"));
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// A process that serves with the settings of a config file.
struct Service {
    dir: TempDir,
    jobs: CurrentSettings,
    log_level: Rc<Cell<LogLevel>>,
    log_format: Rc<Cell<LogFormat>>,
    auto_update: watch::Sender<bool>,
    github_app_sync: watch::Sender<bool>,
    host: Rc<RefCell<Host>>,
    log: Rc<RefCell<Console>>,
    /// The changes the last started process sent.
    changes: RefCell<Option<Changes>>,
    /// Asks the last started process for a reload from within.
    asks: RefCell<Option<mpsc::Sender<oneshot::Sender<()>>>>,
}

impl Service {
    /// Starts with `settings` in the config file and `env`; no file is
    /// written for none.
    fn new(settings: Option<&str>, env: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let jobs = CurrentSettings::new(JobSettings {
            env,
            ..no_results()
        });
        let service = Self {
            dir,
            jobs,
            log_level: Rc::new(Cell::new(LogLevel::Info)),
            log_format: Rc::new(Cell::new(LogFormat::Text)),
            auto_update: watch::Sender::new(false),
            github_app_sync: watch::Sender::new(true),
            host: Rc::new(RefCell::new(host())),
            log: Rc::default(),
            changes: RefCell::default(),
            asks: RefCell::default(),
        };
        if let Some(settings) = settings {
            service.write(settings);
        }
        service
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join(SOCKET)
    }

    /// Puts `settings` and the data directory in the config file.
    fn write(&self, settings: &str) {
        let data = self.dir.path().display().to_string();
        fs::write(self.config(), format!("data_dir = {data:?}\n{settings}\n")).unwrap();
    }

    fn reloader(&self) -> Reloader {
        let seen = FileState::of(&self.config());
        let mut config = Config::load(&self.config(), false, &|_| None).unwrap();
        config.data_dir = self.dir.path().to_path_buf();
        let (followed, changes) = Followed::new(&self.registrations()).unwrap();
        self.changes.replace(Some(changes));
        let in_use = InUse {
            jobs: self.jobs.clone(),
            access: Rc::new(Access::new(&config)),
            log_level: Rc::clone(&self.log_level),
            log_format: Rc::clone(&self.log_format),
            auto_update: self.auto_update.clone(),
            github_app_sync: self.github_app_sync.clone(),
            host: Rc::clone(&self.host),
        };
        let (asks, requests) = mpsc::channel(1);
        self.asks.replace(Some(asks));
        Reloader::new(&self.config(), seen, config, in_use, followed, requests)
    }

    fn registrations(&self) -> Registrations {
        Registrations::new(self.dir.path())
    }

    /// Writes `text` to `file` of the registration `name`.
    fn write_registration(&self, name: &str, file: &str, text: &str) {
        let dir = self.registrations().dir(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), text).unwrap();
    }

    /// The changes sent since the last call.
    fn sent(&self) -> Vec<Change> {
        let mut changes = self.changes.borrow_mut();
        let received = &mut changes.as_mut().unwrap().received;
        std::iter::from_fn(|| received.try_recv().ok()).collect()
    }

    /// Runs `work` while the process follows its file.
    async fn while_running<T>(&self, work: impl Future<Output = T>) -> T {
        tokio::select! {
            ended = self.reloader().run(|| STATUS.to_owned(), &self.log) => {
                panic!("the reloader ended: {ended:?}")
            }
            done = work => done,
        }
    }

    fn image(&self) -> String {
        self.jobs.get().image.clone()
    }

    fn logged(&self, part: &str) -> usize {
        self.log.borrow().count(part)
    }

    /// The outcome of `openrunner reload` and what it wrote.
    async fn request(&self) -> (Result<bool, RequestError>, String) {
        self.ask(Request::Reload).await
    }

    /// The outcome of the command that sends `request` and what it wrote.
    async fn ask(&self, request: Request) -> (Result<bool, RequestError>, String) {
        let mut console = Console::default();
        let result = ask(self.dir.path(), request, &mut console).await;
        (result, console.0.concat())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_status_request_is_answered_and_reloads_nothing() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            sleep(Duration::from_millis(50)).await;
            service.write("default_image = \"example/next:1\"");
            let (result, shown) = service.ask(Request::Status).await;
            assert!(result.unwrap());
            assert_eq!(shown, STATUS);
            assert_eq!(service.image(), "ubuntu:24.04");
        })
        .await;
    assert_eq!(service.log.borrow().0, Vec::<String>::new());
}

/// A service goes on with its old version until it restarts. One from before
/// the status request reads seven bytes and closes the connection.
#[tokio::test(flavor = "current_thread")]
async fn a_process_that_does_not_know_the_request_is_called_an_older_version() {
    let service = Service::new(Some(""), &[]);
    let listener = UnixListener::bind(service.socket()).unwrap();
    let older = async {
        let (mut client, _) = listener.accept().await.unwrap();
        client.read_exact(&mut [0; 7]).await.unwrap();
    };
    let ((), (result, shown)) = tokio::join!(older, service.ask(Request::Status));
    let error = result.unwrap_err().to_string();
    assert!(error.contains("older version"), "{error}");
    assert_eq!(shown, "");
}

/// A change through the web interface is in use when its answer comes.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_request_of_the_process_itself_reloads_at_once() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            tokio::task::yield_now().await;
            for image in ["example/next:1", "example/next:2"] {
                service.write(&format!("default_image = \"{image}\""));
                let (done, reloaded) = oneshot::channel();
                let asks = service.asks.borrow().clone().unwrap();
                asks.send(done).await.unwrap();
                let waited = tokio::time::timeout(Duration::from_secs(1), reloaded).await;
                assert_eq!(waited.unwrap(), Ok(()));
                assert_eq!(service.image(), image);
            }
        })
        .await;
    assert_eq!(service.logged("Settings reloaded: default_image."), 2);
}

/// The version is told to GitHub with each session, so it stays the one the
/// process started with.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_label_goes_to_the_registrations_added_later() {
    let service = Service::new(Some(""), &[]);
    let started = service.host.borrow().version.clone();
    service
        .while_running(async {
            service.write("label = \"team\"\nreported_version = \"9.9.9\"");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.host.borrow().label, "team");
    assert_eq!(service.host.borrow().version, started);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_file_gives_later_jobs_its_settings() {
    let service = Service::new(Some(""), &[]);
    let running = service.jobs.get();
    service
        .while_running(async {
            service.write(
                "default_image = \"example/next:1\"\nexecution_mode = \"host\"\nfork_pull_requests_disabled = [\"repo-a\"]\ncache_max_size = 4096\n[registrations.repo-b]\nexecution_mode = \"container\"\ncpus = 2",
            );
            sleep(NOTICED).await;
        })
        .await;
    let next = service.jobs.get();
    assert_eq!(next.image, "example/next:1");
    assert_eq!(next.execution_mode, ExecutionPolicy::Host);
    assert_eq!(next.fork_pull_requests_disabled, ["repo-a"]);
    assert_eq!(next.execution_policy("repo-b"), ExecutionPolicy::Container);
    assert!(next.registration_limits.contains_key("repo-b"));
    // The cache is one for all jobs; the rest of a started job stays.
    assert_eq!(running.cache.max_bytes(), 4096);
    assert_eq!(running.image, "ubuntu:24.04");
    assert_eq!(service.logged("Settings reloaded"), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn later_jobs_get_the_changed_variables_of_their_registration() {
    let service = Service::new(Some(""), &[]);
    let running = service.jobs.get();
    service
        .while_running(async {
            service.write("[registrations.repo-b.extra_env]\nTOOLS = \"/t\"");
            sleep(NOTICED).await;
        })
        .await;
    let own = |jobs, name| JobSettings::for_registration(jobs, name).variable("TOOLS");
    let next = service.jobs.get();
    assert_eq!(own(next.clone(), "repo-b").as_deref(), Some("/t"));
    assert_eq!(own(next, "repo-a"), None);
    assert_eq!(own(running, "repo-b"), None);
    assert_eq!(service.logged("Settings reloaded"), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_cache_server_can_be_turned_on_without_a_restart() {
    let service = Service::new(Some(""), &[]);
    let running = service.jobs.get();
    service
        .while_running(async {
            service.write("cache_server = true\n[registrations.repo-b]\ncache_server = false");
            sleep(NOTICED).await;
        })
        .await;
    let next = service.jobs.get();
    assert!(next.cache_server.is_on);
    assert_eq!(next.cache_server.registrations.get("repo-b"), Some(&false));
    // A started job keeps the cache it began with.
    assert!(!running.cache_server.is_on);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_cache_server_can_be_limited_and_turned_off_without_a_restart() {
    let service = Service::new(Some("cache_server = true"), &[]);
    let server = CacheServer::new(service.dir.path().join("caches"), 1000);
    let mut jobs = JobSettings::clone(&service.jobs.get());
    jobs.cache_server.server = Some(server.clone());
    jobs.cache_server.is_on = true;
    service.jobs.replace(jobs);
    service
        .while_running(async {
            service.write("cache_server = true\ncache_server_max_size = \"4KB\"");
            sleep(NOTICED).await;
            // The limit is one for all jobs, so it holds for running ones too.
            assert_eq!(limit(&server), 4096);
            assert!(service.jobs.get().cache_server.is_on);
            service.write("cache_server = false");
            sleep(NOTICED).await;
        })
        .await;
    assert!(!service.jobs.get().cache_server.is_on);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_log_level_holds_without_a_restart() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            service.write("log_level = \"trace\"");
            sleep(NOTICED).await;
            assert_eq!(service.log_level.get(), LogLevel::Trace);
            // A level that does not exist changes nothing.
            service.write("log_level = \"loud\"");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.log_level.get(), LogLevel::Trace);
    assert_eq!(service.logged("Settings reloaded: log_level."), 1);
    assert_eq!(service.logged("error: "), 1);
}

/// Each time it is told of the setting, the service asks for a new version.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_auto_update_is_told_once_without_a_restart() {
    let service = Service::new(Some(""), &[]);
    let mut told = service.auto_update.subscribe();
    service
        .while_running(async {
            service.write("auto_update = true");
            sleep(NOTICED).await;
            assert!(told.has_changed().unwrap());
            assert!(*told.borrow_and_update());
            service.write("auto_update = true\nlog_level = \"debug\"");
            sleep(NOTICED).await;
            assert!(!told.has_changed().unwrap());
            service.write("");
            sleep(NOTICED).await;
            assert!(!*told.borrow_and_update());
        })
        .await;
    assert_eq!(service.logged("Settings reloaded: auto_update."), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_github_app_sync_is_told_once_without_a_restart() {
    let service = Service::new(Some(""), &[]);
    let mut told = service.github_app_sync.subscribe();
    service
        .while_running(async {
            service.write("github_app_sync = false");
            sleep(NOTICED).await;
            assert!(told.has_changed().unwrap());
            assert!(!*told.borrow_and_update());
            service.write("github_app_sync = false\nlog_level = \"debug\"");
            sleep(NOTICED).await;
            assert!(!told.has_changed().unwrap());
            // Without the key it is on.
            service.write("");
            sleep(NOTICED).await;
            assert!(*told.borrow_and_update());
        })
        .await;
    assert_eq!(service.logged("Settings reloaded: github_app_sync."), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_changed_log_format_holds_without_a_restart() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            service.write("log_format = \"json\"");
            sleep(NOTICED).await;
            assert_eq!(service.log_format.get(), LogFormat::Json);
            // A format that does not exist changes nothing.
            service.write("log_format = \"xml\"");
            sleep(NOTICED).await;
            assert_eq!(service.log_format.get(), LogFormat::Json);
            service.write("");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.log_format.get(), LogFormat::Text);
    assert_eq!(service.logged("Settings reloaded: log_format."), 2);
    assert_eq!(service.logged("error: "), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn changed_history_limits_hold_for_the_history_in_use() {
    let service = Service::new(Some(""), &[]);
    let dir = service.dir.path().join("history");
    service.jobs.replace(JobSettings {
        history: History::new(dir.clone(), Limits::default(), true),
        ..no_results()
    });
    let started = service.jobs.get();
    fs::create_dir_all(dir.join("ended")).unwrap();
    fs::write(dir.join("ended/job.json"), "0123456789").unwrap();
    let now = SystemTime::now();
    assert_eq!(started.history.prune(now).await, Vec::<String>::new());
    assert!(dir.join("ended").exists());
    service
        .while_running(async {
            service.write("history_max_size = 9\nhistory_max_days = 7");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(
        service.logged("Settings reloaded: history_max_days, history_max_size."),
        1
    );
    assert_eq!(started.history.prune(now).await, Vec::<String>::new());
    assert!(!dir.join("ended").exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn changed_limits_for_new_jobs_hold_at_once() {
    let service = Service::new(Some(""), &[]);
    let gate = Rc::clone(&service.jobs.get().gate);
    let _running = gate.take().unwrap();
    assert_eq!(gate.hold(), None);
    service
        .while_running(async {
            service.write("max_concurrent_jobs = 1");
            sleep(NOTICED).await;
            assert_eq!(gate.hold(), Some(Hold::Jobs { limit: 1 }));
            // No disk has a million gigabytes.
            service.write("min_free_disk = \"1000000GB\"");
            sleep(NOTICED).await;
            assert!(matches!(gate.hold(), Some(Hold::Disk { .. })));
            service.write("");
            sleep(NOTICED).await;
            assert_eq!(gate.hold(), None);
        })
        .await;
    assert_eq!(
        service.logged("Settings reloaded: max_concurrent_jobs, min_free_disk."),
        1
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_file_that_is_still_written_is_not_taken() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            // Seen by the look at 5 s, changed again before 6 s.
            service.write("default_image = \"example/half:1\"");
            sleep(Duration::from_millis(5500)).await;
            service.write("default_image = \"example/complete:1\"");
            sleep(Duration::from_secs(1)).await;
            assert_eq!(service.image(), "ubuntu:24.04");
            sleep(Duration::from_secs(1)).await;
            assert_eq!(service.image(), "example/complete:1");
        })
        .await;
    assert_eq!(service.logged("Settings reloaded"), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_file_that_cannot_be_used_changes_nothing_until_it_is_corrected() {
    let bad = [
        "default_image = ",
        "execution_mode = \"root\"\ndefault_image = \"example/bad:1\"",
        "cache_max_size = -1\ndefault_image = \"example/worse:1\"",
    ];
    for settings in bad {
        let service = Service::new(Some("default_image = \"example/first:1\""), &[]);
        service.jobs.replace(JobSettings {
            image: "example/first:1".to_owned(),
            ..no_results()
        });
        service
            .while_running(async {
                service.write(settings);
                sleep(NOTICED * 3).await;
                assert_eq!(service.image(), "example/first:1", "{settings}");
                assert_eq!(service.logged("error: "), 1, "{settings}");
                service.write("default_image = \"example/corrected:1\"");
                sleep(NOTICED).await;
                assert_eq!(service.image(), "example/corrected:1", "{settings}");
            })
            .await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_lost_file_does_not_bring_the_defaults_back() {
    let service = Service::new(Some("execution_mode = \"host\""), &[]);
    service.jobs.replace(JobSettings {
        execution_mode: ExecutionPolicy::Host,
        ..no_results()
    });
    service
        .while_running(async {
            fs::remove_file(service.config()).unwrap();
            sleep(NOTICED * 3).await;
        })
        .await;
    assert_eq!(service.jobs.get().execution_mode, ExecutionPolicy::Host);
    assert_eq!(service.logged("error: "), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_file_that_did_not_exist_at_the_start_is_taken() {
    let service = Service::new(None, &[]);
    service
        .while_running(async {
            service.write("default_image = \"example/next:1\"");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.image(), "example/next:1");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_environment_variable_still_overrides_the_reloaded_file() {
    let service = Service::new(
        Some(""),
        &[("OPENRUNNER_DEFAULT_IMAGE", "example/environment:1")],
    );
    service
        .while_running(async {
            service.write("default_image = \"example/file:1\"");
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.image(), "example/environment:1");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_setting_only_the_start_reads_is_named_at_each_reload() {
    let service = Service::new(Some(""), &[]);
    let later = "metrics_listen = \"127.0.0.1:9\"\nreported_version = \"3.1.0\"\nbin_link = \"/opt/example/openrunner\"";
    service
        .while_running(async {
            service.write(later);
            sleep(NOTICED).await;
            service.write(&format!("{later}\ndefault_image = \"example/next:1\""));
            sleep(NOTICED).await;
        })
        .await;
    let line = "only with a restart of the service: bin_link, metrics_listen, reported_version.";
    assert_eq!(service.logged(line), 2, "{:?}", service.log.borrow().0);
    assert_eq!(service.image(), "example/next:1");
}

fn serve(name: &str) -> Change {
    Change::Serve(name.to_owned())
}

fn retire(name: &str) -> Change {
    Change::Retire(name.to_owned())
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn added_replaced_and_removed_registrations_are_sent_once() {
    let service = Service::new(Some(""), &[]);
    for name in ["kept", "replaced", "removed"] {
        service.write_registration(name, ".runner", "first");
    }
    let dir = |name: &str| service.registrations().dir(name);
    service
        .while_running(async {
            // The running registration writes these files itself, and a
            // configure works in directories whose names start with a dot.
            service.write_registration("kept", ".runner_migrated", "new");
            service.write_registration("kept", ".credentials_migrated", "new");
            service.write_registration(".added.new", ".runner", "first");
            sleep(NOTICED).await;
            assert_eq!(service.sent(), []);
            fs::rename(dir(".added.new"), dir("added")).unwrap();
            fs::rename(dir("replaced"), dir(".replaced.old")).unwrap();
            service.write_registration("replaced", ".runner", "first");
            fs::remove_dir_all(dir("removed")).unwrap();
            sleep(NOTICED).await;
            assert_eq!(
                service.sent(),
                [serve("added"), serve("replaced"), retire("removed")]
            );
            sleep(NOTICED * 2).await;
            assert_eq!(service.sent(), []);
        })
        .await;
    for line in [
        "Registration added was added.",
        "Registration replaced was replaced",
        "Registration removed was removed",
    ] {
        assert_eq!(service.logged(line), 1, "{line}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_registration_that_is_still_copied_is_not_sent() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            // Seen by the look at 5 s, completed before 6 s.
            service.write_registration("copied", ".runner", "text");
            sleep(Duration::from_millis(5500)).await;
            service.write_registration("copied", ".credentials", "text");
            sleep(Duration::from_secs(1)).await;
            assert_eq!(service.sent(), []);
            sleep(Duration::from_secs(1)).await;
            assert_eq!(service.sent(), [serve("copied")]);
        })
        .await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn registrations_that_cannot_be_listed_are_not_removed() {
    let service = Service::new(Some(""), &[]);
    service.write_registration("kept", ".runner", "first");
    let root = service.registrations().root().to_path_buf();
    let aside = service.dir.path().join("aside");
    service
        .while_running(async {
            fs::rename(&root, &aside).unwrap();
            fs::write(&root, "not a directory").unwrap();
            sleep(NOTICED * 3).await;
            fs::remove_file(&root).unwrap();
            fs::rename(&aside, &root).unwrap();
            sleep(NOTICED).await;
        })
        .await;
    assert_eq!(service.sent(), []);
    assert_eq!(service.logged("error: The registrations stay"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_takes_new_registrations_beside_a_file_with_an_error() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            sleep(Duration::from_millis(50)).await;
            service.write("default_image = ");
            service.write_registration("added", ".runner", "text");
            let (result, shown) = service.request().await;
            assert!(!result.unwrap());
            assert!(shown.contains("The settings were not reloaded"), "{shown}");
            assert!(shown.contains("Registration added was added."), "{shown}");
            assert_eq!(service.sent(), [serve("added")]);
        })
        .await;
    assert_eq!(service.image(), "ubuntu:24.04");
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_reloads_at_once_and_shows_the_outcome() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            sleep(Duration::from_millis(50)).await;
            service.write("default_image = \"example/next:1\"");
            let (result, shown) = service.request().await;
            assert!(result.unwrap());
            assert!(shown.contains("default_image"), "{shown}");
            assert_eq!(service.image(), "example/next:1");
            service.write("default_image = ");
            let (result, shown) = service.request().await;
            assert!(!result.unwrap());
            assert!(shown.starts_with("error: "), "{shown}");
            assert_eq!(service.image(), "example/next:1");
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_that_sends_something_else_or_nothing_is_refused() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            sleep(Duration::from_millis(50)).await;
            service.write("default_image = \"example/next:1\"");
            let mut client = UnixStream::connect(service.socket()).await.unwrap();
            client.write_all(&[b'x'; 4096]).await.unwrap();
            sleep(Duration::from_millis(100)).await;
            assert_eq!(service.logged("error: The request of a command failed"), 1);
            assert_eq!(service.image(), "ubuntu:24.04");
            // This one stays connected and silent while the next one asks.
            let silent = UnixStream::connect(service.socket()).await.unwrap();
            let (result, _) = service.request().await;
            assert!(result.unwrap());
            drop(silent);
        })
        .await;
    assert_eq!(service.image(), "example/next:1");
    assert_eq!(service.logged("error: The request of a command failed"), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_owner_reaches_the_socket_and_it_goes_with_the_process() {
    let service = Service::new(Some(""), &[]);
    service
        .while_running(async {
            sleep(Duration::from_millis(50)).await;
            let mode = fs::metadata(service.socket()).unwrap().mode();
            assert_eq!(mode & 0o777, 0o600);
        })
        .await;
    assert!(!service.socket().exists());
    let (result, _) = service.request().await;
    assert!(
        matches!(result, Err(RequestError::NoProcess { .. })),
        "{result:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_socket_of_a_crashed_process_is_replaced_and_no_other_file_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SOCKET);
    drop(UnixListener::bind(&path).unwrap());
    let first = ControlSocket::bind(dir.path()).await.unwrap();
    let second = ControlSocket::bind(dir.path()).await.map(drop);
    assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    assert!(UnixStream::connect(&path).await.is_ok());
    drop(first);
    fs::write(&path, "kept").unwrap();
    assert!(ControlSocket::bind(dir.path()).await.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
}
