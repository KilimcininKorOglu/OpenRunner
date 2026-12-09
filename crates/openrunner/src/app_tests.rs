use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;

use super::*;
use crate::command::PromptError;
use crate::registrations::StoreError;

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
fn run_without_a_registration_fails_like_an_unconfigured_runner() {
    // Runner.cs:279-284.
    let (result, terminal) = run_with(&["run"], Vec::new());
    assert_eq!(result.unwrap(), TERMINATED_ERROR);
    assert_eq!(terminal.errors(), ["Runner is not configured."]);
    assert_eq!(terminal.output(), cli::USAGE);
}

#[test]
fn run_reports_a_registration_it_cannot_read_and_fails() {
    // One unreadable registration does not keep the others from being
    // served; it is reported under its name and fails the process.
    let (dir, path) = config();
    let broken = dir.path().join("data/registrations/broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join(".runner"), "{ not json").unwrap();
    let terminal = Recorder::default();
    let result = run(words(&["run"]), Vec::new(), &path, terminal.clone());
    assert_eq!(result.unwrap(), TERMINATED_ERROR);
    let errors = terminal.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("[broken] "), "{errors:?}");
    assert!(errors[0].contains(".runner"), "{errors:?}");
    // The file is left as it was.
    let kept = fs::read_to_string(broken.join(".runner")).unwrap();
    assert_eq!(kept, "{ not json");
}

#[test]
fn a_proxy_that_cannot_be_used_is_reported_without_its_value() {
    let (dir, path) = config();
    let broken = dir.path().join("data/registrations/broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join(".runner"), "{ not json").unwrap();
    let terminal = Recorder::default();
    let proxy = vars(&[(
        "https_proxy",
        "socks5://user:secret-value@proxy.example:1080",
    )]);
    let result = run(words(&["run"]), proxy, &path, terminal.clone());
    assert_eq!(result.unwrap(), TERMINATED_ERROR);
    let errors = terminal.errors();
    assert_eq!(
        errors[0],
        "https_proxy does not hold an http or https proxy URL; requests go without this proxy."
    );
    assert!(
        errors.iter().all(|line| !line.contains("secret-value")),
        "{errors:?}"
    );
}

#[test]
fn run_reports_a_jit_config_it_cannot_read_and_fails() {
    // Runner.cs:262-266: the error message, then TerminatedError. The value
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
    // So is a request setting; its name is read as it is written.
    for name in [http::RETRY_VARIABLE, http::TIMEOUT_VARIABLE] {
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
    // VssUtil.CreateConnection reads GITHUB_ACTIONS_RUNNER_HTTP_RETRY for
    // every VSS connection; 10 retries are 11 attempts.
    let env = [(http::RETRY_VARIABLE.to_owned(), "10".to_owned())];
    let (_, policy) = client(&env, &mut Recorder::default()).unwrap();
    assert_eq!(policy.max_attempts, 11);
    assert!(!policy.server_error);
    let (_, policy) = client(&[], &mut Recorder::default()).unwrap();
    assert_eq!(policy, vss::CONNECTION);
    assert_eq!(policy.max_attempts, 4);
}

#[test]
fn unattended_without_a_url_ends_with_the_official_message() {
    // Program.cs:117 for the run option, then PromptManager.cs:76-79.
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
