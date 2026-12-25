//! Runs the service process of the real `openrunner` binary through the
//! junction of an installation and checks what it starts, writes and ends.
#![cfg(windows)]
#![cfg(test)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use openrunner::registration::{
    OAuthCredentials, Registration, RegistrationDir, RunnerOptions, RunnerSettings,
};
use openrunner_protocol::key::RunnerKey;
use openrunner_windows::junction;
use openrunner_windows::process::{end, list};
use tempfile::TempDir;

/// Longer than the wait before a new start and between two looks at the link.
const LIMIT: Duration = Duration::from_secs(40);

/// Nothing listens there, so the registration tries to connect forever.
const NO_SERVER: &str = "https://127.0.0.1:1/";

/// The start of each line of the registration.
const SERVING: &str = "[example]";

/// An installation with two versions and one registration.
struct Installation {
    root: TempDir,
}

/// A service process that does not outlive its test.
struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let ended = self.0.kill().and_then(|()| self.0.wait());
        // A second panic would hide the failure of the test itself.
        if !std::thread::panicking() {
            assert!(ended.is_ok(), "end the service: {ended:?}");
        }
    }
}

/// Asks `found` again until it gives a value or the limit is over.
fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(start.elapsed() < LIMIT, "no {what} within {LIMIT:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn example() -> Registration {
    Registration {
        settings: RunnerSettings {
            agent_id: 7,
            agent_name: "example".to_owned(),
            options: RunnerOptions::default(),
            server_url_v2: Some(NO_SERVER.to_owned()),
            ..RunnerSettings::default()
        },
        credentials: OAuthCredentials {
            client_id: "client".to_owned(),
            authorization_url: format!("{NO_SERVER}token"),
            oauth_endpoint_url: None,
            require_fips_cryptography: false,
            enable_auth_migration_by_default: false,
            authorization_url_v2: None,
        },
        rsa: RunnerKey::generate().unwrap().parameters().clone(),
    }
}

impl Installation {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let new = Self { root };
        for version in ["first", "second"] {
            fs::create_dir_all(new.path("versions").join(version)).unwrap();
            fs::copy(env!("CARGO_BIN_EXE_openrunner"), new.binary(version)).unwrap();
        }
        new.install("first");
        let registration = new.path("registrations").join("example");
        fs::create_dir_all(&registration).unwrap();
        RegistrationDir::new(&registration)
            .save(&example())
            .unwrap();
        new
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn binary(&self, version: &str) -> PathBuf {
        self.path("versions").join(version).join("openrunner.exe")
    }

    fn install(&self, version: &str) {
        let versions = self.path("versions");
        junction::point(&versions.join("current"), &versions.join(version)).unwrap();
    }

    fn start(&self) -> Service {
        Command::new(self.binary("current"))
            .arg("service")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .env("OPENRUNNER_DATA_DIR", self.root.path())
            .env("OPENRUNNER_BIN_LINK", self.binary("current"))
            .env("OPENRUNNER_EXECUTION_MODE", "host")
            .env("RUNNER_TOOL_CACHE", self.path("tools"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Service)
            .unwrap()
    }

    fn log(&self) -> String {
        match fs::read_to_string(self.path("logs").join("openrunner.log")) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => panic!("read the log: {error}"),
        }
    }

    fn wait_for_line(&self, text: &str, count: usize) {
        let start = Instant::now();
        while self.log().matches(text).count() < count {
            assert!(
                start.elapsed() < LIMIT,
                "no {count} times {text:?} in the log:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until the serving process tries to connect; gives its id.
    fn wait_until_serving(&self, service: &Service) -> u32 {
        self.wait_for_line(SERVING, 1);
        wait_for("serving process", || service.child())
    }
}

impl Service {
    /// The serving process that the service started.
    fn child(&self) -> Option<u32> {
        list()
            .unwrap()
            .iter()
            .find(|process| process.parent == self.0.id())
            .map(|process| process.pid)
    }

    /// Another serving process than `old`.
    fn child_after(&self, old: u32) -> u32 {
        wait_for("new serving process", || {
            self.child().filter(|pid| *pid != old)
        })
    }

    /// Asks for the end and waits for it.
    fn stop(&mut self) -> ExitStatus {
        drop(self.0.stdin.take());
        wait_for("end of the service", || self.0.try_wait().unwrap())
    }
}

fn runs(pid: u32) -> bool {
    list().unwrap().iter().any(|process| process.pid == pid)
}

/// The system refuses to delete the file of a program that runs.
fn is_running_from(binary: &Path) -> bool {
    match fs::remove_file(binary) {
        Ok(()) => false,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => true,
        Err(error) => panic!("delete the binary: {error}"),
    }
}

#[test]
fn a_stop_ends_the_serving_process_in_order_and_its_lines_are_in_the_log() {
    let installation = Installation::new();
    let mut service = installation.start();
    let child = installation.wait_until_serving(&service);
    assert!(service.stop().success());
    assert!(!runs(child));
    let log = installation.log();
    assert!(log.contains("Exiting..."), "{log}");
}

#[test]
fn a_new_version_behind_the_junction_runs_and_the_service_process_stays() {
    let installation = Installation::new();
    let mut service = installation.start();
    let first = installation.wait_until_serving(&service);
    installation.install("second");
    installation.wait_for_line("No job runs any more. Restarting.", 1);
    let second = service.child_after(first);
    assert!(is_running_from(&installation.binary("second")));
    assert_eq!(service.child(), Some(second));
    assert!(service.stop().success());
}

#[test]
fn a_serving_process_ends_by_itself_when_the_service_process_dies() {
    let installation = Installation::new();
    let mut service = installation.start();
    let child = installation.wait_until_serving(&service);
    service.0.kill().unwrap();
    service.0.wait().unwrap();
    wait_for("end of the serving process", || {
        (!runs(child)).then_some(())
    });
}

#[test]
fn a_process_that_fails_or_is_killed_is_started_again() {
    let installation = Installation::new();
    fs::write(installation.path("config.toml"), "log_level = \"loud\"\n").unwrap();
    let mut service = installation.start();
    installation.wait_for_line("log_level", 2);
    fs::write(installation.path("config.toml"), "").unwrap();
    let first = installation.wait_until_serving(&service);
    end(first).unwrap();
    service.child_after(first);
    assert!(service.stop().success());
}

#[test]
fn a_directory_that_is_served_already_gets_no_second_process() {
    let installation = Installation::new();
    let mut first = installation.start();
    let child = installation.wait_until_serving(&first);
    let mut second = installation.start();
    // Each start is refused before it touches what the first process uses.
    installation.wait_for_line("belongs to another running process", 2);
    let log = installation.log();
    assert_eq!(log.matches("Cleaning up").count(), 1, "{log}");
    assert!(second.stop().success());
    assert_eq!(first.child(), Some(child));
    assert!(first.stop().success());
}
