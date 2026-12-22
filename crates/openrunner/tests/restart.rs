//! Runs the `openrunner` binary through a link, installs another program
//! behind that link, changes the config file or the registrations, and
//! checks what the running process does.

use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

use openrunner::registration::{
    OAuthCredentials, Registration, RegistrationDir, RunnerOptions, RunnerSettings,
};
use openrunner_protocol::key::RunnerKey;

/// Longer than the wait between two looks at the link.
const LIMIT: Duration = Duration::from_secs(30);

/// Nothing listens there, so the registration tries to connect forever.
const NO_SERVER: &str = "https://127.0.0.1:1/";

/// Stands for the new version: it writes its process id and arguments.
const NEXT: &str = "#!/bin/sh\nprintf '%s %s\\n' \"$$\" \"$*\" > \"$NEXT_LOG.tmp\"\nmv \"$NEXT_LOG.tmp\" \"$NEXT_LOG\"\n";

/// A data directory with one registration, and a link to the binary.
struct Service {
    root: tempfile::TempDir,
}

/// A started process that does not outlive its test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let ended = self.0.kill().and_then(|()| self.0.wait());
        // A second panic would hide the failure of the test itself.
        if !std::thread::panicking() {
            assert!(ended.is_ok(), "end the process: {ended:?}");
        }
    }
}

impl Service {
    fn new() -> Result<Self, Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let service = Self { root };
        service.register()?;
        fs::write(service.path("next"), NEXT)?;
        fs::set_permissions(service.path("next"), fs::Permissions::from_mode(0o755))?;
        symlink(env!("CARGO_BIN_EXE_openrunner"), service.path("link"))?;
        Ok(service)
    }

    /// Writes the registration directory.
    fn register(&self) -> Result<(), Box<dyn Error>> {
        let registration = self.path("registrations/example");
        fs::create_dir_all(&registration)?;
        fs::set_permissions(&registration, fs::Permissions::from_mode(0o700))?;
        RegistrationDir::new(&registration).save(&example()?)?;
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Starts `run` from `program`.
    fn start(&self, program: &Path) -> io::Result<Running> {
        let output = fs::File::create(self.path("out.log"))?;
        Command::new(program)
            .arg("run")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .env("OPENRUNNER_DATA_DIR", self.root.path())
            .env("OPENRUNNER_BIN_LINK", self.path("link"))
            .env("OPENRUNNER_EXECUTION_MODE", "host")
            .env("NEXT_LOG", self.path("next.log"))
            .stderr(output.try_clone()?)
            .stdout(output)
            .spawn()
            .map(Running)
    }

    /// Runs `reload` with the config file and data directory of the process.
    fn reload(&self) -> io::Result<Output> {
        Command::new(self.path("link"))
            .arg("reload")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .env("OPENRUNNER_DATA_DIR", self.root.path())
            .output()
    }

    /// Waits until the process serves its registration.
    fn wait_until_serving(&self) -> io::Result<()> {
        self.wait_until_shown("[example]", 1)
    }

    /// Waits until the process has written `part` `count` times.
    fn wait_until_shown(&self, part: &str, count: usize) -> io::Result<()> {
        let started = Instant::now();
        loop {
            let shown = fs::read_to_string(self.path("out.log"))?;
            if shown.matches(part).count() >= count {
                return Ok(());
            }
            if started.elapsed() > LIMIT {
                return Err(io::Error::other(format!("no {part:?} in {shown:?}")));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Points the link to the next version in one step.
    fn install_next(&self) -> io::Result<()> {
        symlink(self.path("next"), self.path("link.tmp"))?;
        fs::rename(self.path("link.tmp"), self.path("link"))
    }

    /// What the next version wrote within `limit`.
    fn next_log(&self, limit: Duration) -> io::Result<Option<String>> {
        let started = Instant::now();
        while started.elapsed() < limit {
            if self.path("next.log").try_exists()? {
                return fs::read_to_string(self.path("next.log")).map(Some);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(None)
    }
}

fn example() -> Result<Registration, Box<dyn Error>> {
    Ok(Registration {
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
        rsa: RunnerKey::generate()?.parameters().clone(),
    })
}

#[test]
fn an_idle_process_runs_the_newly_installed_binary_with_the_same_process_id() {
    let service = Service::new().unwrap();
    let running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    service.install_next().unwrap();
    let expected = format!("{} run\n", running.0.id());
    assert_eq!(service.next_log(LIMIT).unwrap(), Some(expected));
}

#[test]
fn the_reload_command_gives_the_running_process_the_changed_settings() {
    let service = Service::new().unwrap();
    let without_process = service.reload().unwrap();
    assert_eq!(without_process.status.code(), Some(1));
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    fs::write(
        service.path("config.toml"),
        "default_image = \"example/next:1\"\n",
    )
    .unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    let shown = String::from_utf8(reloaded.stdout).unwrap();
    assert!(shown.contains("default_image"), "{shown}");
    // The process writes the same line to its own log.
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(log.contains(shown.trim_end()), "{log}");
}

#[test]
fn a_process_without_a_registration_waits_for_one_and_outlives_it() {
    let service = Service::new().unwrap();
    fs::remove_dir_all(service.path("registrations")).unwrap();
    let mut running = service.start(&service.path("link")).unwrap();
    service
        .wait_until_shown("No registration to serve.", 1)
        .unwrap();
    // The process finds the registration by itself.
    service.register().unwrap();
    service.wait_until_serving().unwrap();
    fs::remove_dir_all(service.path("registrations/example")).unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    let shown = String::from_utf8(reloaded.stdout).unwrap();
    assert!(
        shown.contains("Registration example was removed"),
        "{shown}"
    );
    service
        .wait_until_shown("No registration to serve.", 2)
        .unwrap();
    // A stop signal ends it with success.
    let stopped = Command::new("kill")
        .args(["-TERM", &running.0.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    assert_eq!(running.0.wait().unwrap().code(), Some(0));
}

#[test]
fn a_process_not_started_through_the_link_keeps_running() {
    let service = Service::new().unwrap();
    let copy = service.path("copy");
    fs::copy(env!("CARGO_BIN_EXE_openrunner"), &copy).unwrap();
    let mut running = service.start(&copy).unwrap();
    service.wait_until_serving().unwrap();
    service.install_next().unwrap();
    // Longer than two looks at the link.
    assert_eq!(service.next_log(Duration::from_secs(12)).unwrap(), None);
    assert!(running.0.try_wait().unwrap().is_none());
}
