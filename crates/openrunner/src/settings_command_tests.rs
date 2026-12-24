use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::app::{AppError, TERMINATED_ERROR, run};
use crate::remove::tests::{registration, settings};

/// Records what is written; the input is closed.
#[derive(Clone, Default)]
struct Recorder(Rc<RefCell<String>>);

impl Terminal for Recorder {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.borrow_mut().push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.write(&format!("error: {line}\n"))
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// A machine with a config file and a data directory.
struct Machine {
    dir: TempDir,
}

impl Machine {
    /// `text` follows the data directory in the file.
    fn new(text: &str) -> Self {
        let machine = Self {
            dir: TempDir::new().unwrap(),
        };
        fs::create_dir(machine.data()).unwrap();
        let data = machine.data().display().to_string();
        fs::write(machine.path(), format!("data_dir = {data:?}\n{text}")).unwrap();
        machine
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.path()).unwrap()
    }

    /// Runs the command `words` with `env`; returns the exit code and what it
    /// wrote.
    fn run_with(&self, words: &[&str], env: &[(&str, &str)]) -> (Result<u8, AppError>, String) {
        let words: Vec<OsString> = words.iter().map(OsString::from).collect();
        let env: Vec<(OsString, OsString)> = env
            .iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        let terminal = Recorder::default();
        let code = run(words, env, &self.path(), terminal.clone());
        let written = terminal.0.borrow().clone();
        (code, written)
    }

    fn run(&self, words: &[&str]) -> (Result<u8, AppError>, String) {
        self.run_with(words, &[])
    }

    /// A service that gives `answer` to one request; returns the request.
    fn service(&self, answer: &'static str) -> JoinHandle<Vec<u8>> {
        let listener = UnixListener::bind(self.data().join("control.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        thread::spawn(move || {
            let mut stream = client_of(&listener);
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(CLIENT_LIMIT)).unwrap();
            let mut request = vec![0; 7];
            stream.read_exact(&mut request).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            request
        })
    }
}

/// How long the service waits for a command that may never ask.
const CLIENT_LIMIT: Duration = Duration::from_secs(5);

fn client_of(listener: &UnixListener) -> UnixStream {
    let start = Instant::now();
    while start.elapsed() < CLIENT_LIMIT {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    }
    panic!("no command asked the service");
}

/// The line of `text` that starts with `key`, its words one space apart.
fn row(text: &str, key: &str) -> String {
    let line = text.lines().find(|line| line.starts_with(key));
    let words: Vec<_> = line.unwrap_or_default().split_whitespace().collect();
    words.join(" ")
}

#[test]
fn set_writes_one_setting_and_keeps_the_rest_of_the_file() {
    let machine = Machine::new("# why\nlog_level = \"info\" # here\nlabel = \"a\"\n");
    let before = machine.text();
    let (code, written) = machine.run(&["set", "log_level", "debug"]);
    assert_eq!(code.unwrap(), 0, "{written}");
    assert_eq!(machine.text(), before.replace("\"info\"", "\"debug\""));
    let mode = fs::metadata(machine.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // Nobody waits for a service that does not run.
    assert!(written.contains("No running service"), "{written}");
}

/// The text of a command line becomes the type that the file needs.
#[test]
fn set_takes_every_kind_of_value() {
    let machine = Machine::new("");
    for (key, value, line) in [
        (
            "default_image",
            "debian:13",
            "default_image = \"debian:13\"",
        ),
        ("history_max_days", "7", "history_max_days = 7"),
        ("max_concurrent_jobs", "2", "max_concurrent_jobs = 2"),
        ("min_free_disk", "10GB", "min_free_disk = \"10GB\""),
        ("cache_max_size", "5GB", "cache_max_size = \"5GB\""),
        ("auto_update", "true", "auto_update = true"),
        (
            "fork_pull_requests_disabled",
            "api,web",
            "fork_pull_requests_disabled = [\"api\", \"web\"]",
        ),
        (
            "fork_pull_requests_disabled",
            "",
            "fork_pull_requests_disabled = []",
        ),
        // A value that is also the name of a command.
        ("label", "run", "label = \"run\""),
    ] {
        let (code, written) = machine.run(&["set", key, value]);
        assert_eq!(code.unwrap(), 0, "{key}: {written}");
        let text = machine.text();
        assert!(text.lines().any(|known| known == line), "{key}: {text}");
    }
}

#[test]
fn a_refused_change_leaves_the_file_as_it_is() {
    let machine = Machine::new("log_level = \"info\"\n");
    registration(&machine.data(), "api", &settings(false));
    let before = machine.text();
    for words in [
        vec!["set"],
        vec!["set", "log_level"],
        vec!["set", "log_level", "debug", "error"],
        vec!["set", "log_level", "loud"],
        vec!["set", "history_max_days", "-1"],
        vec!["set", "history_max_days", "seven"],
        vec!["set", "auto_update", "yes"],
        vec!["set", "log_levle", "debug"],
        // Only an edit of the file changes a secret.
        vec!["set", "mcp_token_hash", "x"],
        vec!["set", "web_admin_password_hash", "x"],
        // Without the name the value would hold for every registration.
        vec!["set", "execution_mode", "host", "--registration"],
        vec!["set", "execution_mode", "host", "--registrations", "api"],
        vec!["set", "execution_mode", "host", "--registration", "apl"],
        vec!["set", "execution_mode", "host", "--registration", "../api"],
        vec!["set", "log_level", "debug", "--registration", "api"],
        // A service with a page and no login ends at once.
        vec!["set", "web_listen", "127.0.0.1:0"],
    ] {
        let (code, written) = machine.run(&words);
        assert!(code.is_err(), "{words:?}: {code:?} {written}");
        assert_eq!(machine.text(), before, "{words:?}");
        assert!(!written.contains("Saved"), "{words:?}: {written}");
    }
    let env = [("OPENRUNNER_LOG_LEVEL", "warn")];
    let (code, _) = machine.run_with(&["set", "log_level", "debug"], &env);
    assert!(code.unwrap_err().to_string().contains("environment"));
    assert_eq!(machine.text(), before);
}

#[test]
fn set_changes_and_removes_the_value_of_one_registration() {
    let machine = Machine::new("execution_mode = \"auto\"\n");
    let api = registration(&machine.data(), "api", &settings(false));
    let of_api = |value| ["set", "execution_mode", value, "--registration", "api"];
    assert_eq!(machine.run(&of_api("host")).0.unwrap(), 0);
    let (code, shown) = machine.run(&["settings"]);
    assert_eq!(code.unwrap(), 0);
    let row_of_api = "execution_mode --registration api";
    assert_eq!(
        row(&shown, row_of_api),
        format!("{row_of_api} host for new jobs")
    );
    assert_eq!(
        row(&shown, "execution_mode  "),
        "execution_mode auto for new jobs"
    );
    // A registration that is gone leaves its value in the file.
    fs::remove_dir_all(api).unwrap();
    assert!(machine.run(&of_api("container")).0.is_err());
    assert_eq!(machine.run(&of_api("")).0.unwrap(), 0);
    let (_, shown) = machine.run(&["settings"]);
    assert_eq!(row(&shown, row_of_api), "");
}

#[test]
fn the_variables_of_a_registration_are_set_as_lines_and_shown_one_by_one() {
    let machine = Machine::new("");
    registration(&machine.data(), "api", &settings(false));
    let of_api = |value| ["set", "extra_env", value, "--registration", "api"];
    let (code, written) = machine.run(&of_api("TOOLS=/a:/b\nLANG=C"));
    assert_eq!(code.unwrap(), 0, "{written}");
    let table = "[registrations.api.extra_env]\nLANG = \"C\"\nTOOLS = \"/a:/b\"\n";
    assert!(machine.text().contains(table), "{}", machine.text());
    let (_, shown) = machine.run(&["settings"]);
    let rows: Vec<Vec<&str>> = shown
        .lines()
        .filter(|row| row.starts_with("extra_env --registration api "))
        .map(|row| row.split_whitespace().collect())
        .collect();
    let values: Vec<_> = rows.iter().map(|row| row[3]).collect();
    assert_eq!(values, ["LANG=C", "TOOLS=/a:/b"], "{shown}");

    let before = machine.text();
    let (code, written) = machine.run(&of_api("TOOLS"));
    assert!(!matches!(code, Ok(0)), "{written}");
    assert_eq!(machine.text(), before);

    let (code, written) = machine.run(&of_api(""));
    assert_eq!(code.unwrap(), 0, "{written}");
    assert!(!machine.text().contains("extra_env"), "{}", machine.text());
}

#[test]
fn settings_shows_what_holds_and_no_secret() {
    let hash = crate::token::TokenHash::of("a-token-for-the-test").to_string();
    let machine = Machine::new(&format!("mcp_token_hash = \"{hash}\"\nlabel = \"gpu\"\n"));
    let env = [("OPENRUNNER_LOG_LEVEL", "warn")];
    let (code, shown) = machine.run_with(&["settings"], &env);
    assert_eq!(code.unwrap(), 0);
    assert_eq!(row(&shown, "label"), "label gpu for the next command");
    assert_eq!(
        row(&shown, "log_level"),
        "log_level warn set by OPENRUNNER_LOG_LEVEL"
    );
    assert_eq!(row(&shown, "web_listen"), "web_listen - after a restart");
    assert!(!shown.contains("hash"), "{shown}");
}

#[test]
fn a_running_service_is_asked_to_use_the_change() {
    let machine = Machine::new("");
    let service = machine.service("ok\nIn use now.\n");
    let (code, written) = machine.run(&["set", "log_level", "debug"]);
    assert_eq!(code.unwrap(), 0, "{written}");
    assert!(service.join().unwrap().starts_with(b"reload"));
    assert!(written.contains("In use now."), "{written}");
    assert!(!written.contains("No running service"), "{written}");
}

/// A script must learn that the service does not use the change yet.
#[test]
fn a_service_that_does_not_take_the_change_fails_the_command() {
    let machine = Machine::new("");
    let service = machine.service("error\nThe file is broken.\n");
    let (code, written) = machine.run(&["set", "log_level", "debug"]);
    service.join().unwrap();
    assert_eq!(code.unwrap(), TERMINATED_ERROR);
    assert!(written.contains("error: The file is broken."), "{written}");

    fs::remove_file(machine.data().join("control.sock")).unwrap();
    let service = machine.service("");
    let (code, written) = machine.run(&["set", "log_level", "warn"]);
    service.join().unwrap();
    let error = code.unwrap_err().to_string();
    assert!(error.contains("the change is saved"), "{error}");
    assert!(written.contains("Saved"), "{written}");
    assert!(machine.text().contains("log_level = \"warn\""));
}
