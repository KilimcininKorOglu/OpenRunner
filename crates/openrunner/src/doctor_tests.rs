//! Expected behavior: a line for each check with `ok`, `warning`, `error` or
//! `skipped`, a failure when any is an error, and nothing changed on disk.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::SystemTime;

use openrunner_testkit::TlsMock;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use wiremock::ResponseTemplate;

use super::*;
use crate::listener::tests::{json_answer, mount, registration, token_answer};

const TOKEN: &str = "token-value-for-tests";
const RUNNING: &str = "OpenRunner 1.0.0 serves since 2026-01-02T03:04:05.000Z.";

/// Records the output; the input is closed.
#[derive(Default)]
struct Output(String);

impl Terminal for Output {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        Err(io::Error::other(line.to_owned()))
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// What the command found.
struct Report {
    well: bool,
    text: String,
}

impl Report {
    /// The level and the text of each line of `check`.
    fn of(&self, check: &str) -> Vec<(&str, &str)> {
        let lines = self.text.lines().map(|line| {
            let mut cells = line.splitn(2, "  ");
            let level = cells.next().unwrap().trim();
            (level, cells.next().unwrap().trim_start())
        });
        lines
            .filter_map(|(level, rest)| {
                let text = rest.strip_prefix(check)?.strip_prefix("  ")?;
                Some((level, text.trim_start()))
            })
            .collect()
    }

    /// The one line of `check`.
    fn one(&self, check: &str) -> (&str, &str) {
        let lines = self.of(check);
        assert_eq!(lines.len(), 1, "{check}: {}", self.text);
        lines[0]
    }
}

/// A machine on which everything is well but that no service runs.
struct Machine {
    dir: TempDir,
    tls: TlsMock,
    label: fn(&Path) -> io::Result<String>,
    containers: bool,
    limit: Duration,
}

impl Machine {
    async fn new() -> Self {
        let machine = Self {
            dir: TempDir::new().unwrap(),
            tls: TlsMock::start().await,
            label: |_| Ok("system_u:object_r:bin_t:s0".to_owned()),
            containers: true,
            limit: LIMIT,
        };
        fs::create_dir_all(machine.path("data/registrations")).unwrap();
        fs::create_dir(machine.path("bin")).unwrap();
        fs::write(machine.path("enforce"), "1").unwrap();
        machine.docker("echo \"'1.57'\"");
        machine.config("");
        let well = ResponseTemplate::new(200).insert_header(REQUEST_ID, "1");
        for route in ["/api", BROKER_HEALTH] {
            mount(&machine.tls, "GET", route, well.clone(), 100).await;
        }
        mount(&machine.tls, "POST", "/token", token_answer(TOKEN), 100).await;
        machine
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Writes the config file with `extra` lines.
    fn config(&self, extra: &str) {
        let data = self.path("data").display().to_string();
        let text = format!("data_dir = {data:?}\n{extra}\n");
        fs::write(self.path("config.toml"), text).unwrap();
    }

    /// Makes `docker` a program that runs `script`.
    fn docker(&self, script: &str) {
        let path = self.path("bin/docker");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Saves the registration `name` after `change`.
    fn registration(&self, name: &str, change: impl FnOnce(&mut Registration)) {
        let mut registration = registration(&self.tls, false);
        change(&mut registration);
        let dir = self.path("data/registrations").join(name);
        fs::create_dir(&dir).unwrap();
        RegistrationDir::new(dir).save(&registration).unwrap();
    }

    async fn report(&self) -> Report {
        self.report_of(&[&self.tls.url("/api")]).await
    }

    /// The report with a request to each of `addresses`.
    async fn report_of(&self, addresses: &[&str]) -> Report {
        let env = [("PATH".to_owned(), self.path("bin").display().to_string())];
        let addresses: Vec<_> = addresses.iter().map(|url| (*url, REQUEST_ID)).collect();
        let doctor = Doctor {
            config_path: &self.path("config.toml"),
            env: &env,
            client: self.tls.trusting_client(),
            addresses: &addresses,
            containers: self.containers,
            selinux_enforce: &self.path("enforce"),
            label: self.label,
            limit: self.limit,
        };
        let mut output = Output::default();
        let well = doctor.run(&mut output).await.unwrap();
        Report {
            well,
            text: output.0,
        }
    }

    /// The report while a service answers.
    async fn report_with_service(&self) -> Report {
        let listener = UnixListener::bind(self.path("data").join(reload::SOCKET)).unwrap();
        let service = async {
            let (mut client, _) = listener.accept().await.unwrap();
            client.read_exact(&mut [0; 7]).await.unwrap();
            let answer = format!("ok\n{RUNNING}\napi  connected  idle\n");
            client.write_all(answer.as_bytes()).await.unwrap();
        };
        tokio::join!(service, self.report()).1
    }

    /// The content and the time of the last change of everything in the data
    /// directory.
    fn data(&self) -> BTreeMap<PathBuf, (SystemTime, Vec<u8>)> {
        let mut found = BTreeMap::new();
        let mut directories = vec![self.path("data")];
        while let Some(directory) = directories.pop() {
            let changed = fs::metadata(&directory).unwrap().modified().unwrap();
            for entry in fs::read_dir(&directory).unwrap() {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                if metadata.is_dir() {
                    directories.push(entry.path());
                } else if metadata.is_file() {
                    let content = fs::read(entry.path()).unwrap();
                    found.insert(entry.path(), (metadata.modified().unwrap(), content));
                }
            }
            found.insert(directory, (changed, Vec::new()));
        }
        found
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_machine_without_a_fault_has_only_good_lines_and_shows_no_secret() {
    let machine = Machine::new().await;
    machine.registration("api", |_| {});
    let report = machine.report_with_service().await;
    assert!(report.well, "{}", report.text);
    for line in report.text.lines() {
        assert!(line.starts_with("ok "), "{}", report.text);
    }
    assert_eq!(report.one(SERVICE).1, RUNNING);
    assert!(report.one(DOCKER).1.contains("1.57"), "{}", report.text);
    assert!(
        report.one(REGISTRATION).1.starts_with("api: "),
        "{}",
        report.text
    );
    let reached: Vec<_> = report.of(CONNECTION).iter().map(|line| line.1).collect();
    assert_eq!(
        reached,
        [machine.tls.url("/api"), machine.tls.url(BROKER_HEALTH)]
    );
    assert!(!report.text.contains(TOKEN), "{}", report.text);
}

#[tokio::test(flavor = "current_thread")]
async fn nothing_in_the_data_directory_changes() {
    let machine = Machine::new().await;
    machine.registration("api", |_| {});
    mount(&machine.tls, "POST", "/gone", deleted(), 1).await;
    machine.registration("gone", |registration| {
        registration.credentials.authorization_url = machine.tls.url("/gone");
    });
    fs::create_dir(machine.path("data/registrations/.half.new")).unwrap();
    let before = machine.data();
    let report = machine.report().await;
    assert!(!report.well, "{}", report.text);
    assert!(before == machine.data(), "{}", report.text);
}

/// The wrong line may hold the hash of a password.
#[tokio::test(flavor = "current_thread")]
async fn a_config_file_that_cannot_be_read_is_one_error_line_without_its_content() {
    let machine = Machine::new().await;
    machine.config("web_admin_password_hash = hash-value-for-tests");
    let report = machine.report().await;
    assert!(!report.well);
    let (level, text) = report.one(CONFIG);
    assert_eq!(level, "error");
    assert!(text.contains("config.toml"), "{text}");
    assert!(text.contains("line 2"), "{text}");
    assert!(!report.text.contains("hash-value-for-tests"), "{text}");
    assert!(!text.contains("\\n"), "{text}");
    assert_eq!(report.text.lines().count(), 2, "{}", report.text);
    assert_eq!(report.one("other checks").0, "skipped");
}

#[tokio::test(flavor = "current_thread")]
async fn settings_no_service_could_start_with_are_an_error() {
    let machine = Machine::new().await;
    machine.config("web_listen = \"127.0.0.1:0\"");
    let report = machine.report().await;
    assert!(!report.well);
    assert_eq!(report.one(CONFIG).0, "error");
}

/// The running service holds its own addresses, any other program blocks them.
#[tokio::test(flavor = "current_thread")]
async fn an_address_in_use_is_an_error_only_while_no_service_runs() {
    let machine = Machine::new().await;
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = other.local_addr().unwrap();
    machine.config(&format!("metrics_listen = \"{address}\""));
    let report = machine.report().await;
    let (level, text) = report.one(CONFIG);
    assert_eq!(level, "error");
    assert!(text.contains(&address.to_string()), "{text}");
    // A service from before the socket holds the address and cannot answer.
    assert!(text.contains("older version"), "{text}");
    let report = machine.report_with_service().await;
    assert_eq!(report.one(CONFIG).0, "ok", "{}", report.text);
}

#[tokio::test(flavor = "current_thread")]
async fn a_data_directory_that_cannot_be_used_is_an_error() {
    let machine = Machine::new().await;
    fs::remove_dir_all(machine.path("data")).unwrap();
    let report = machine.report().await;
    assert!(!report.well);
    assert_eq!(report.one(DATA_DIR).0, "error");
    assert!(!machine.path("data").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_service_that_does_not_run_is_only_a_warning() {
    let report = Machine::new().await.report().await;
    assert!(report.well, "{}", report.text);
    assert_eq!(report.one(SERVICE).0, "warning");
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_docker_is_as_bad_as_the_jobs_need_it() {
    let machine = Machine::new().await;
    fs::remove_file(machine.path("bin/docker")).unwrap();
    machine.registration("api", |_| {});
    let pinned = "execution_mode = \"host\"\n[registrations.api]\nexecution_mode = \"container\"";
    for (config, level, well) in [
        ("execution_mode = \"auto\"", "warning", true),
        ("execution_mode = \"container\"", "error", false),
        ("execution_mode = \"host\"", "skipped", true),
        (pinned, "error", false),
    ] {
        machine.config(config);
        let report = machine.report().await;
        assert_eq!(report.one(DOCKER).0, level, "{config}: {}", report.text);
        assert_eq!(report.well, well, "{config}: {}", report.text);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn docker_is_not_looked_at_where_no_job_runs_in_a_container() {
    let mut machine = Machine::new().await;
    machine.docker("exit 1");
    machine.containers = false;
    assert_eq!(machine.report().await.one(DOCKER).0, "skipped");
}

#[tokio::test(flavor = "current_thread")]
async fn a_docker_engine_that_cannot_be_used_is_named_with_its_reason() {
    let mut machine = Machine::new().await;
    machine.limit = Duration::from_secs(1);
    machine.config("execution_mode = \"container\"");
    for (script, reason) in [
        ("echo 'permission denied' >&2; exit 1", "permission denied"),
        ("echo \"'1.34'\"", "1.34"),
        ("exit 0", "Server"),
        ("while :; do :; done", "no answer"),
    ] {
        machine.docker(script);
        let report = machine.report().await;
        let (level, text) = report.one(DOCKER);
        assert_eq!(level, "error", "{script}: {text}");
        assert!(text.contains(reason), "{script}: {text}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_enforcing_selinux_needs_the_label_of_a_program() {
    let mut machine = Machine::new().await;
    machine.label = |_| Ok("system_u:object_r:var_lib_t:s0".to_owned());
    let report = machine.report().await;
    assert!(!report.well);
    let (level, text) = report.one(SELINUX);
    assert_eq!(level, "error");
    assert!(text.contains("var_lib_t"), "{text}");
    machine.label = |_| Err(io::Error::from(io::ErrorKind::PermissionDenied));
    assert_eq!(machine.report().await.one(SELINUX).0, "warning");
    fs::write(machine.path("enforce"), "0").unwrap();
    assert_eq!(machine.report().await.one(SELINUX).0, "skipped");
}

/// A proxy that answers in place of GitHub sends no request id of GitHub.
#[tokio::test(flavor = "current_thread")]
async fn only_an_answer_of_github_itself_counts_as_a_connection() {
    let mut machine = Machine::new().await;
    machine.limit = Duration::from_secs(1);
    let answer = |status| ResponseTemplate::new(status);
    let own = |status| answer(status).insert_header(REQUEST_ID, "1");
    mount(&machine.tls, "GET", "/proxy", answer(200), 1).await;
    mount(&machine.tls, "GET", "/down", own(503), 1).await;
    mount(&machine.tls, "GET", "/limited", own(403), 1).await;
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = format!("https://{}/", silent.local_addr().unwrap());
    let closed = "https://127.0.0.1:1/";
    let tls = &machine.tls;
    let report = machine
        .report_of(&[
            &tls.url("/proxy"),
            &tls.url("/down"),
            &tls.url("/limited"),
            &silent,
            closed,
        ])
        .await;
    assert!(!report.well);
    let lines = report.of(CONNECTION);
    let levels: Vec<_> = lines.iter().map(|line| line.0).collect();
    assert_eq!(levels, ["error", "error", "ok", "error", "error"]);
    assert!(lines[0].1.contains(REQUEST_ID), "{}", report.text);
    assert!(lines[1].1.contains("503"), "{}", report.text);
    assert!(lines[4].1.contains(closed), "{}", report.text);
}

/// The answer for a registration that GitHub has deleted.
fn deleted() -> ResponseTemplate {
    json_answer(
        400,
        &json!({ "error": "invalid_client", "error_description": "gone" }),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn each_registration_that_cannot_work_is_named_with_its_reason() {
    let machine = Machine::new().await;
    mount(&machine.tls, "POST", "/gone", deleted(), 1).await;
    machine.registration("a-deleted", |registration| {
        registration.credentials.authorization_url = machine.tls.url("/gone");
    });
    machine.registration("b-broken", |_| {});
    fs::write(machine.path("data/registrations/b-broken/.runner"), "{").unwrap();
    machine.registration("c-good", |_| {});
    machine.registration("d-no-server", |registration| {
        registration.settings.server_url_v2 = None;
    });
    fs::create_dir(machine.path("data/registrations/.half.new")).unwrap();
    let report = machine.report().await;
    assert!(!report.well);
    let lines = report.of(REGISTRATION);
    let expected = [
        ("error", "a-deleted: "),
        ("error", "b-broken: "),
        ("ok", "c-good: "),
        ("error", "d-no-server: "),
        ("warning", ""),
    ];
    assert_eq!(lines.len(), expected.len(), "{}", report.text);
    for ((level, text), (wanted, start)) in lines.iter().zip(expected) {
        assert_eq!(*level, wanted, "{text}");
        assert!(text.starts_with(start), "{text}");
    }
    let removal = "openrunner remove --local --registration a-deleted";
    assert!(lines[0].1.contains(removal), "{}", report.text);
    assert!(lines[4].1.contains(".half.new"), "{}", report.text);
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_that_does_not_come_is_an_error_after_the_limit() {
    let mut machine = Machine::new().await;
    machine.limit = Duration::from_secs(1);
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", silent.local_addr().unwrap());
    machine.registration("api", |registration| {
        registration.credentials.authorization_url = url;
    });
    let report = machine.report().await;
    let (level, text) = report.one(REGISTRATION);
    assert_eq!(level, "error");
    assert!(text.contains("no answer"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_machine_without_a_registration_is_told_so() {
    let report = Machine::new().await.report().await;
    let (level, text) = report.one(REGISTRATION);
    assert_eq!(level, "skipped");
    assert!(text.contains("openrunner configure"), "{text}");
}
