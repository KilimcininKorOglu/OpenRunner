use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;

use openrunner_testkit::TlsMock;
use serde_json::json;
use wiremock::ResponseTemplate;

use super::*;
use crate::command::PromptError;
use crate::configure::tests as adding;
use crate::github_app::tests::connect_example;
use crate::history::Limits;
use crate::operation::tests::{Machine, addition};
use crate::registrations::StoreError;
use crate::remove::tests::{registration, settings};

/// Records what is written; the input is closed.
#[derive(Clone, Default)]
struct Recorder {
    output: Rc<RefCell<String>>,
    errors: Rc<RefCell<Vec<String>>>,
}

impl Recorder {
    fn output(&self) -> String {
        self.output.borrow().clone()
    }

    fn errors(&self) -> Vec<String> {
        self.errors.borrow().clone()
    }
}

impl Terminal for Recorder {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.borrow_mut().push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.errors.borrow_mut().push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// A config file whose data directory is inside the returned directory.
fn config() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let data = dir.path().join("data");
    fs::write(
        &path,
        format!("data_dir = {:?}\n", data.display().to_string()),
    )
    .unwrap();
    (dir, path)
}

fn words(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn vars(items: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    items
        .iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect()
}

fn run_with(items: &[&str], env: Vec<(OsString, OsString)>) -> (Result<u8, AppError>, Recorder) {
    let (_dir, path) = config();
    let terminal = Recorder::default();
    let result = run(words(items), env, &path, terminal.clone());
    (result, terminal)
}

#[test]
fn help_prints_the_usage() {
    for flag in ["--help", "/?"] {
        let (result, terminal) = run_with(&["configure", flag], Vec::new());
        assert_eq!(result.unwrap(), 0);
        assert_eq!(terminal.output(), cli::USAGE);
    }
}

#[test]
fn version_prints_the_openrunner_version() {
    let (result, terminal) = run_with(&["--version"], Vec::new());
    assert_eq!(result.unwrap(), 0);
    assert_eq!(
        terminal.output(),
        format!("{}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_proxy_that_cannot_be_used_is_reported_without_its_value() {
    let mut terminal = Recorder::default();
    let value = "socks5://user:secret-value@proxy.example:1080";
    let env = [("https_proxy".to_owned(), value.to_owned())];
    client(&env, &mut terminal).unwrap();
    assert_eq!(
        terminal.errors(),
        ["https_proxy does not hold an http or https proxy URL; requests go without this proxy."]
    );
    assert_eq!(terminal.output(), "");
}

#[test]
fn run_reports_a_jit_config_it_cannot_read_and_fails() {
    // The error message, then the terminated error. The value
    // comes from the command line or ACTIONS_RUNNER_INPUT_JITCONFIG.
    let value = "c2VjcmV0LXRva2Vu!";
    let from_line = run_with(&["run", "--jitconfig", value], Vec::new());
    let from_env = run_with(&["run"], vars(&[("ACTIONS_RUNNER_INPUT_JITCONFIG", value)]));
    for (result, terminal) in [from_line, from_env] {
        assert_eq!(result.unwrap(), TERMINATED_ERROR);
        let errors = terminal.errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("--jitconfig"), "{errors:?}");
        // The value is a secret and never shown.
        assert!(!errors[0].contains(value), "{errors:?}");
        assert_eq!(terminal.output(), "");
    }
}

#[test]
fn a_jit_config_is_served_alone_and_the_store_is_not_read() {
    let (dir, _) = config();
    let store = Registrations::new(&dir.path().join("data"));
    // A store that cannot be read would fail the run without a JIT config.
    let broken = store.root().join("broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join(".runner"), "{ not json").unwrap();
    let from_store = to_serve(None, &store).unwrap().unwrap();
    assert!(from_store[0].registration.is_err());
    let value = crate::jit::tests::encode_owned(&crate::jit::tests::valid_files());
    let served = to_serve(Some(&value), &store).unwrap().unwrap();
    assert_eq!(served.len(), 1);
    assert_eq!(served[0].name, "example-runner");
    let registration = served[0].registration.as_ref().unwrap();
    assert!(registration.settings.options.ephemeral);
}

/// The exit code tells a script about a registration that cannot be read.
#[test]
fn list_fails_with_a_registration_that_cannot_be_read() {
    let (dir, path) = config();
    let data = dir.path().join("data");
    registration(&data, "good", &settings(false));
    let listed = || {
        let terminal = Recorder::default();
        let code = run(words(&["list"]), Vec::new(), &path, terminal.clone()).unwrap();
        (code, terminal.output())
    };
    let (code, output) = listed();
    assert_eq!(code, 0);
    assert!(output.starts_with("good "), "{output}");
    let broken = registration(&data, "bad", &settings(false));
    fs::remove_file(broken.join(".runner")).unwrap();
    let (code, output) = listed();
    assert_eq!(code, TERMINATED_ERROR);
    assert_eq!(output.lines().count(), 2, "{output}");
}

#[test]
fn without_a_known_command_the_usage_is_printed_and_the_run_fails() {
    let (result, terminal) = run_with(&[], Vec::new());
    assert_eq!(result.unwrap(), TERMINATED_ERROR);
    assert_eq!(terminal.output(), cli::USAGE);
    let (result, terminal) = run_with(&["warmup"], Vec::new());
    assert_eq!(result.unwrap(), TERMINATED_ERROR);
    assert_eq!(
        terminal.errors(),
        [
            "This command does not recognize the command-line input arguments: 'warmup'. For usage refer to: openrunner --help"
        ]
    );
}

/// `app connect` is one command of two words, and a server keeps one App.
#[test]
fn app_connect_refuses_a_server_with_an_app_and_needs_both_words() {
    let (dir, path) = config();
    let data = dir.path().join("data");
    fs::create_dir_all(&data).unwrap();
    connect_example(&data);
    let before = fs::read(data.join("github-app.json")).unwrap();
    let terminal = Recorder::default();

    let code = run(
        words(&["app", "connect"]),
        Vec::new(),
        &path,
        terminal.clone(),
    );

    assert_eq!(code.unwrap(), TERMINATED_ERROR);
    assert_eq!(terminal.errors(), ["This server has a GitHub App already."]);
    assert_eq!(terminal.output(), "");
    assert_eq!(fs::read(data.join("github-app.json")).unwrap(), before);
    for alone in ["app", "connect"] {
        let (result, terminal) = run_with(&[alone], Vec::new());
        assert_eq!(result.unwrap(), TERMINATED_ERROR);
        assert_eq!(terminal.output(), cli::USAGE);
        assert_eq!(terminal.errors(), Vec::<String>::new());
    }
}

#[test]
fn an_argument_that_is_not_text_is_refused() {
    let (_dir, path) = config();
    let items = vec![OsString::from("configure"), OsString::from_vec(vec![0xff])];
    let error = run(items, Vec::new(), &path, Recorder::default()).unwrap_err();
    assert!(matches!(error, AppError::Arguments(_)), "{error}");
}

#[test]
fn an_environment_value_that_is_read_must_be_text() {
    let bad = |name: &str| vec![(OsString::from(name), OsString::from_vec(vec![0xff]))];
    let (result, _) = run_with(&["--help"], bad("actions_runner_input_URL"));
    assert_eq!(
        result.unwrap_err().to_string(),
        "the environment variable actions_runner_input_URL is not UTF-8 text"
    );
    let (result, _) = run_with(&["--help"], bad("OPENRUNNER_DATA_DIR"));
    assert!(matches!(result, Err(AppError::Environment(_))));
    // A proxy that is not text is refused, not left out without a word.
    for name in ["https_proxy", "HTTP_PROXY", "No_Proxy"] {
        let (result, _) = run_with(&["--help"], bad(name));
        assert!(
            matches!(&result, Err(AppError::Environment(read)) if read == name),
            "{name}: {result:?}"
        );
    }
    // So is a request or server setting; its name is read as it is written.
    for name in [
        http::RETRY_VARIABLE,
        http::TIMEOUT_VARIABLE,
        registration::FORCE_GHES,
        registration::FORCE_HOSTED,
    ] {
        let (result, _) = run_with(&["--help"], bad(name));
        assert!(
            matches!(&result, Err(AppError::Environment(read)) if read == name),
            "{name}: {result:?}"
        );
    }
    // A value OpenRunner never reads does not matter.
    for name in ["LANG", "github_actions_runner_http_retry"] {
        let (result, _) = run_with(&["--help"], bad(name));
        assert_eq!(result.unwrap(), 0, "{name}");
    }
}

#[test]
fn the_retry_variable_sets_the_policy_of_the_pipelines_calls() {
    // GITHUB_ACTIONS_RUNNER_HTTP_RETRY is read for every pipelines
    // connection; 10 retries are 11 attempts.
    let env = [(http::RETRY_VARIABLE.to_owned(), "10".to_owned())];
    let (_, _, policy) = client(&env, &mut Recorder::default()).unwrap();
    assert_eq!(policy.max_attempts, 11);
    assert!(!policy.server_error);
    let (_, _, policy) = client(&[], &mut Recorder::default()).unwrap();
    assert_eq!(policy, vss::CONNECTION);
    assert_eq!(policy.max_attempts, 4);
}

#[test]
fn unattended_without_a_url_ends_with_the_missing_value_message() {
    // The line for the run option, then the error for a missing value in
    // unattended mode.
    let (result, terminal) = run_with(
        &[
            "configure",
            "--unattended",
            "--jitconfig",
            "value-for-tests",
        ],
        Vec::new(),
    );
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            AppError::Configure(ConfigureError::Prompt(PromptError::Unattended("url")))
        ),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "Invalid configuration provided for url. Terminating unattended configuration."
    );
    assert_eq!(
        terminal.errors(),
        [
            "Unrecognized command-line input arguments for command configure: 'jitconfig'. For usage refer to: openrunner --help"
        ]
    );
    assert_eq!(terminal.output(), "\n# Authentication\n\n");
}

#[test]
fn a_bad_setting_stops_the_configure_before_any_prompt() {
    let (result, terminal) = run_with(
        &["configure", "--unattended"],
        vars(&[("OPENRUNNER_LABEL", "a,b")]),
    );
    assert!(matches!(result, Err(AppError::Config(_))), "{result:?}");
    assert_eq!(terminal.output(), "");
}

#[test]
fn the_registration_argument_names_the_directory() {
    let (dir, path) = config();
    fs::create_dir_all(dir.path().join("data/registrations/repo-a")).unwrap();
    let terminal = Recorder::default();
    let items = words(&["configure", "--registration", "repo-a"]);
    let error = run(items, Vec::new(), &path, terminal.clone()).unwrap_err();
    assert!(
        matches!(
            error,
            AppError::Configure(ConfigureError::Store(StoreError::Exists { .. }))
        ),
        "{error}"
    );
    assert_eq!(terminal.output(), "");
}

#[test]
fn remove_runs_on_the_registrations_of_the_data_directory() {
    let (dir, path) = config();
    let registration = dir.path().join("data/registrations/repo-a");
    fs::create_dir_all(&registration).unwrap();
    let terminal = Recorder::default();
    let items = words(&["remove", "--local"]);
    assert_eq!(run(items, Vec::new(), &path, terminal.clone()).unwrap(), 0);
    assert!(!registration.exists());
    assert_eq!(
        terminal.output(),
        "Does not exist. Skipping Removing .credentials\nDoes not exist. Skipping Removing .runner\n"
    );
}

#[test]
fn update_command_validates_options_before_network() {
    let (result, _) = run_with(&["update", "--version"], Vec::new());
    assert!(matches!(
        result,
        Err(AppError::Update(update::UpdateError::InvalidVersion(_)))
    ));

    let (result, _) = run_with(&["update", "--bin-link", "/"], Vec::new());
    assert!(matches!(
        result,
        Err(AppError::Update(update::UpdateError::Config(_)))
    ));
}

/// A directory of an ended job in `history`, which holds one byte.
fn ended_job(history: &Path, name: &str) -> PathBuf {
    let job = history.join(name);
    fs::create_dir_all(&job).unwrap();
    fs::write(job.join("job.json"), "0").unwrap();
    job
}

/// The limits hold for jobs that were recorded before the history was
/// turned off, and for ones that pass them while no job ends.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ended_jobs_over_the_limits_go_at_the_start_and_every_day() {
    let root = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_bytes: 0,
        ..Limits::default()
    };
    let history = History::new(root.path().to_owned(), limits, false);
    let terminal = Rc::new(RefCell::new(Recorder::default()));
    let first = ended_job(root.path(), "first");
    let looks = async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!first.exists());
        let second = ended_job(root.path(), "second");
        tokio::time::sleep(Duration::from_hours(23)).await;
        assert!(second.exists());
        tokio::time::sleep(Duration::from_hours(1)).await;
        assert!(!second.exists());
    };
    tokio::select! {
        ended = prune_history(Some(&history), SystemTime::now, &terminal) => panic!("{ended:?}"),
        () = looks => {}
    }
    assert_eq!(terminal.borrow().errors(), Vec::<String>::new());
}

/// The jobs of the service that owns the data directory may run in the
/// history, which a process with a JIT config cannot see.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_process_without_the_data_directory_removes_no_job() {
    let terminal = Rc::new(RefCell::new(Recorder::default()));
    let pruning = prune_history(None, SystemTime::now, &terminal);
    let waited = tokio::time::timeout(Duration::from_hours(48), pruning).await;
    assert!(waited.is_err());
}

/// Whether a process with `jit_config` and `config` has a web interface and
/// whether it records its jobs.
fn web_and_history(jit_config: Option<&str>, config: &Config) -> (bool, bool) {
    let listen = Listen::of(jit_config, config).unwrap();
    let policy = vss::Policy::connection(0);
    let host = runner_host(config, &[], &Proxies::default(), policy, &listen).unwrap();
    (listen.web.is_some(), host.jobs.get().history.is_on())
}

/// The history is there for the web interface alone. A process with a JIT
/// config shares the config file with the service that owns both.
#[test]
fn only_a_service_with_a_web_interface_records_its_jobs() {
    let mut config = crate::access::tests::settings(None);
    assert_eq!(web_and_history(None, &config), (false, false));
    config.web_listen = "127.0.0.1:0".parse().ok();
    assert_eq!(web_and_history(None, &config), (true, true));
    config.web_admin_user = None;
    assert_eq!(web_and_history(Some("jit"), &config), (false, false));
    let refused = Listen::of(None, &config);
    assert!(matches!(refused, Err(ConfigError::NoLogin)));
}

/// The eviction and the repair of the owner walk only their own directories.
/// A process with a JIT config may run beside the service that has the caches.
#[test]
fn only_the_cache_server_of_the_service_touches_the_local_caches() {
    let config = crate::access::tests::settings(None);
    let of = |jit_config| {
        let listen = Listen::of(jit_config, &config).unwrap();
        let policy = vss::Policy::connection(0);
        let host = runner_host(&config, &[], &Proxies::default(), policy, &listen);
        host.unwrap().jobs.get()
    };
    let jobs = of(None);
    let caches = jobs.cache_server.server.as_ref().unwrap().dir();
    assert!(caches.starts_with(&config.data_dir));
    for other in [jobs.cache.actions_dir(), jobs.cache.tools_dir()] {
        assert!(!caches.starts_with(&other), "{}", other.display());
        assert!(!other.starts_with(caches), "{}", other.display());
    }
    assert!(of(Some("jit")).cache_server.server.is_none());
}

/// The log of a process that is stopped, with `limit`, while GitHub takes
/// `answer` for its answer to an addition.
async fn stopped_while_adding(answer: Duration, limit: Duration) -> Vec<String> {
    let tls = TlsMock::start().await;
    let slow = ResponseTemplate::new(404).set_delay(answer);
    adding::mount(&tls, "POST", "/actions/runner-registration", slow).await;
    let machine = Machine::new(&tls, "");
    let (worker, _reloads) = machine.worker.take().unwrap();
    machine.operations.add(addition(&json!({}))).unwrap();
    // The web interface ends at the stop, and nobody can ask for more.
    drop(machine.operations);
    let (_stop, shutdown) = watch::channel(true);
    let ended = operate(worker, shutdown, limit, &machine.log);
    let ended = tokio::time::timeout(Duration::from_secs(10), ended).await;
    ended.expect("the process did not end").unwrap();
    let log = machine.log.borrow();
    log.errors.clone()
}

/// An addition that is cut may be on GitHub and nowhere else.
#[tokio::test(flavor = "current_thread")]
async fn a_stopped_process_waits_for_the_running_operation() {
    let (soon, late) = (Duration::from_millis(200), Duration::from_secs(30));
    let lines = stopped_while_adding(soon, late).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("example-runner was not added"),
        "{lines:?}"
    );

    let lines = stopped_while_adding(late, soon).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("example-runner was given up"),
        "{lines:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_process_without_an_operation_ends_without_a_word() {
    let tls = TlsMock::start().await;
    let machine = Machine::new(&tls, "");
    let (worker, _reloads) = machine.worker.take().unwrap();
    drop(machine.operations);
    let (_stop, shutdown) = watch::channel(false);
    let ended = operate(worker, shutdown, END_LIMIT, &machine.log);
    let ended = tokio::time::timeout(Duration::from_secs(10), ended).await;
    ended.expect("the process did not end").unwrap();
    assert_eq!(machine.log.borrow().errors, Vec::<String>::new());
}

/// An address in use must not leave the service without the web interface it
/// was told to open.
#[test]
fn an_address_in_use_is_named_and_fails_the_start() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();
    let Err(error) = runtime()
        .unwrap()
        .block_on(bind("web_listen", Some(address)))
    else {
        panic!("two listeners at {address}");
    };
    let shown = error.to_string();
    assert!(shown.contains("web_listen"), "{shown}");
    assert!(shown.contains(&address.to_string()), "{shown}");
}

#[test]
fn metrics_endpoint_responds_while_serving() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let Ok(rt) = runtime() else {
        panic!("runtime");
    };
    let result = rt.block_on(async {
        let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:0").await else {
            panic!("bind loopback");
        };
        let Ok(addr) = listener.local_addr() else {
            panic!("local addr");
        };
        let metrics = Rc::new(Metrics::new());
        metrics.add_crash_cleanups(2);
        let (stop, shutdown) = watch::channel(false);

        let mut serve_shutdown = shutdown.clone();
        let serving = async move {
            let _ = serve_shutdown.wait_for(|done| *done).await;
            0_u8
        };
        let client = async {
            let Ok(mut stream) = tokio::net::TcpStream::connect(addr).await else {
                stop.send_replace(true);
                panic!("connect");
            };
            assert!(
                stream
                    .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n")
                    .await
                    .is_ok()
            );
            let mut buf = Vec::new();
            let read_res = tokio::time::timeout(
                std::time::Duration::from_millis(300),
                stream.read_to_end(&mut buf),
            )
            .await;
            stop.send_replace(true);
            let Ok(read_res) = read_res else {
                panic!("metrics endpoint timed out while serving");
            };
            assert!(read_res.is_ok());
            String::from_utf8_lossy(&buf).into_owned()
        };
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let servers = Servers {
            metrics: Some((listener, Rc::clone(&metrics))),
            ..Servers::default()
        };
        tokio::join!(
            run_serving_and_servers(
                serving,
                std::future::pending::<io::Result<()>>(),
                servers.serve(shutdown, &terminal),
                &stop,
            ),
            client
        )
    });
    let Ok(code) = result.0 else {
        panic!("run_serving_and_servers error");
    };
    assert_eq!(code, 0);
    assert!(result.1.starts_with("HTTP/1.1 200 OK\r\n"), "{}", result.1);
    assert!(
        result.1.contains("openrunner_crash_cleanups_total 2\n"),
        "{}",
        result.1
    );
}
