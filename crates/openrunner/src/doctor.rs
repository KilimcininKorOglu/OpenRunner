//! `openrunner doctor`: looks for what keeps this installation from running
//! jobs. It changes nothing: it reads files, asks the running service, the
//! docker engine and GitHub, and forgets the tokens it gets.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openrunner_protocol::http::HttpError;
use openrunner_protocol::key::RunnerKey;
use openrunner_worker::engine::{check_version, server_line};
use openrunner_worker::prepare::enforces;
use openrunner_worker::process::{self, Ended, Stream, Waits};
use openrunner_worker::which;
use reqwest::{Client, Url};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::app::{load_config, lookup};
use crate::command::Terminal;
use crate::config::{Config, ExecutionPolicy};
use crate::list::{NONE, columns};
use crate::listener::{CallError, SetupError, request_token};
use crate::registration::{Registration, RegistrationDir, RegistrationError};
use crate::registrations::{Registrations, StoreError};
use crate::reload::{self, Request, RequestError};
use crate::restart::{StartError, check_data_dir, check_start};

/// How long one answer of GitHub or of the docker engine may take.
pub const LIMIT: Duration = Duration::from_secs(15);

/// The header GitHub gives each of its answers.
const REQUEST_ID: &str = "x-github-request-id";
/// The same for the services that carry the jobs.
const SERVICE_ID: &str = "x-vss-e2eid";

/// The addresses every installation needs and the header that tells that
/// GitHub gave the answer.
pub const ADDRESSES: [(&str, &str); 5] = [
    ("https://api.github.com/", REQUEST_ID),
    ("https://codeload.github.com/_ping", REQUEST_ID),
    (
        "https://results-receiver.actions.githubusercontent.com/health",
        REQUEST_ID,
    ),
    (
        "https://vstoken.actions.githubusercontent.com/_apis/health",
        SERVICE_ID,
    ),
    (
        "https://pipelines.actions.githubusercontent.com/_apis/health",
        SERVICE_ID,
    ),
];

/// The path at which the server that sends the jobs tells that it is up.
const BROKER_HEALTH: &str = "/health";

/// Asks the docker engine for its API version.
const ENGINE_VERSION: &str = "version --format '{{.Server.APIVersion}}'";

/// The directory docker runs in: one that every user can enter.
const ROOT: &str = "/";

/// The names of the checks.
const CONFIG: &str = "config file";
const DATA_DIR: &str = "data directory";
const SERVICE: &str = "service";
const DOCKER: &str = "docker";
const SELINUX: &str = "selinux";
const CONNECTION: &str = "connection";
const REGISTRATION: &str = "registration";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Warning,
    Error,
    Skipped,
}

impl Level {
    const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

/// What one check found.
struct Finding {
    level: Level,
    check: &'static str,
    text: String,
}

impl Finding {
    fn new(level: Level, check: &'static str, text: impl Into<String>) -> Self {
        Self {
            level,
            check,
            text: text.into(),
        }
    }

    /// The text of `outcome`; a failure is a finding of the level `failed`.
    fn of(check: &'static str, failed: Level, outcome: Result<String, String>) -> Self {
        match outcome {
            Ok(text) => Self::new(Level::Ok, check, text),
            Err(text) => Self::new(failed, check, text),
        }
    }

    fn row(&self) -> Vec<String> {
        vec![
            self.level.name().to_owned(),
            self.check.to_owned(),
            self.text.clone(),
        ]
    }
}

/// Runs the docker program that `env` leads to with `arguments`; returns its
/// path and the lines it printed, or why there is no answer within `limit`.
pub(crate) async fn ask_docker(
    env: &[(String, String)],
    arguments: &str,
    limit: Duration,
) -> Result<(String, Vec<String>), String> {
    let variable = |name: &str| lookup(env, name);
    let docker = which::find_docker(variable("PATH").as_deref(), ROOT, &variable)
        .map_err(|error| error.to_string())?;
    let command = process::Command {
        program: &docker,
        arguments,
        directory: Path::new(ROOT),
        env,
    };
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let mut keep = |stream, line: String| match stream {
        Stream::Stdout => output.push(line),
        Stream::Stderr => errors.push(line),
    };
    let ended = timeout(
        limit,
        process::run(&command, Waits::default(), None, &mut keep),
    )
    .await
    .map_err(|_| no_answer(&docker, limit))?
    .map_err(|error| error.to_string())?;
    if ended != Ended::Exited(0) {
        let reason = errors.into_iter().find(|line| !line.trim().is_empty());
        return Err(reason.unwrap_or_else(|| format!("{docker} failed")));
    }
    Ok((docker, output))
}

fn no_answer(asked: &str, limit: Duration) -> String {
    let seconds = limit.as_secs();
    format!("{asked} gave no answer within {seconds} seconds")
}

/// A registration on disk by its name.
type Loaded = (String, Result<Registration, RegistrationError>);

pub struct Doctor<'a> {
    pub config_path: &'a Path,
    pub env: &'a [(String, String)],
    pub client: Client,
    /// The addresses to reach, each with the header its answer must have.
    pub addresses: &'a [(&'a str, &'a str)],
    /// Whether this system can run jobs in containers.
    pub containers: bool,
    /// The file that tells whether `SELinux` enforces.
    pub selinux_enforce: &'a Path,
    /// Reads the `SELinux` label of a file.
    pub label: fn(&Path) -> io::Result<String>,
    /// How long one answer may take.
    pub limit: Duration,
}

impl Doctor<'_> {
    /// Writes a line for each check; returns whether none found an error.
    ///
    /// # Errors
    ///
    /// Fails when `terminal` cannot be written.
    pub async fn run<T: Terminal>(&self, terminal: &mut T) -> io::Result<bool> {
        let findings = self.findings().await;
        let rows: Vec<_> = findings.iter().map(Finding::row).collect();
        terminal.write(&columns(&rows))?;
        Ok(findings.iter().all(|found| found.level != Level::Error))
    }

    async fn findings(&self) -> Vec<Finding> {
        let config = match load_config(self.config_path, self.env) {
            Ok(config) => config,
            Err(error) => {
                return vec![
                    Finding::new(Level::Error, CONFIG, error.to_string()),
                    Finding::new(Level::Skipped, "other checks", "they need the settings"),
                ];
            }
        };
        let (service, runs) = service(&config.data_dir).await;
        let mut findings = vec![
            self.settings(&config, runs),
            data_dir(&config.data_dir),
            service,
        ];
        let store = Registrations::new(&config.data_dir);
        let (loaded, unlisted) = match load(&store) {
            Ok(loaded) => (loaded, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let policies = policies(&config, &loaded);
        let (docker, connections, registrations) = tokio::join!(
            self.docker(&policies),
            self.connections(brokers(&loaded)),
            self.registrations(loaded),
        );
        findings.push(docker);
        findings.push(self.selinux(&config.bin_link));
        findings.extend(connections);
        findings.extend(match unlisted {
            Some(error) => vec![Finding::new(Level::Error, REGISTRATION, error.to_string())],
            None => registrations,
        });
        findings.extend(leftovers(&store));
        findings
    }

    /// Whether a service could start with `config`; one that `runs` did.
    fn settings(&self, config: &Config, runs: bool) -> Finding {
        let path = self.config_path.display();
        let outcome = match check_start(config, runs) {
            // Only a held address is in the way: a service from before the
            // socket holds its own and does not answer.
            Err(error @ StartError::Listen { .. }) if check_start(config, true).is_ok() => {
                Err(format!(
                    "{error}; when an older version still runs, a restart of the service ends this"
                ))
            }
            Err(error) => Err(error.to_string()),
            Ok(()) if self.config_path.exists() => Ok(path.to_string()),
            Ok(()) => Ok(format!("{path} does not exist; the defaults hold")),
        };
        Finding::of(CONFIG, Level::Error, outcome)
    }

    /// Whether the jobs that `policies` send to a container can run there.
    async fn docker(&self, policies: &[ExecutionPolicy]) -> Finding {
        if !self.containers {
            return Finding::new(Level::Skipped, DOCKER, "only Linux runs jobs in containers");
        }
        let failed = if policies.contains(&ExecutionPolicy::Container) {
            Level::Error
        } else if policies.contains(&ExecutionPolicy::Auto) {
            Level::Warning
        } else {
            return Finding::new(Level::Skipped, DOCKER, "every job runs on the host");
        };
        Finding::of(DOCKER, failed, self.engine().await)
    }

    async fn engine(&self) -> Result<String, String> {
        let (docker, output) = ask_docker(self.env, ENGINE_VERSION, self.limit).await?;
        let version = server_line(&output)
            .and_then(|line| check_version(line, &docker))
            .map_err(|error| error.to_string())?;
        Ok(format!("{docker}, engine API version {version}"))
    }

    /// Whether the system manager may start `binary`.
    fn selinux(&self, binary: &Path) -> Finding {
        match enforces(fs::read(self.selinux_enforce)) {
            Ok(true) => {}
            Ok(false) => {
                return Finding::new(Level::Skipped, SELINUX, "SELinux does not enforce");
            }
            Err(error) => return Finding::new(Level::Warning, SELINUX, error.to_string()),
        }
        let path = binary.display();
        let (level, text) = match (self.label)(binary) {
            Err(error) => (
                Level::Warning,
                format!("cannot read the label of {path}: {error}"),
            ),
            Ok(label) if label.split(':').nth(2) == Some("bin_t") => {
                (Level::Ok, format!("{path} has the type bin_t"))
            }
            Ok(label) => (
                Level::Error,
                format!(
                    "{path} has the label {label}; the service cannot start without the type bin_t"
                ),
            ),
        };
        Finding::new(level, SELINUX, text)
    }

    /// Whether GitHub answers at each address and at each of `brokers`.
    async fn connections(&self, brokers: BTreeSet<String>) -> Vec<Finding> {
        let brokers = brokers.iter().map(|url| (url.as_str(), REQUEST_ID));
        let tasks = self
            .addresses
            .iter()
            .copied()
            .chain(brokers)
            .map(|(url, header)| {
                let request = self.client.get(url).timeout(self.limit);
                tokio::spawn(reach(request, url.to_owned(), header.to_owned()))
            })
            .collect();
        ended(CONNECTION, tasks).await
    }

    /// Whether GitHub knows each of `loaded`.
    async fn registrations(&self, loaded: Vec<Loaded>) -> Vec<Finding> {
        if loaded.is_empty() {
            return vec![Finding::new(Level::Skipped, REGISTRATION, NONE.trim_end())];
        }
        let tasks = loaded
            .into_iter()
            .map(|(name, registration)| {
                let client = self.client.clone();
                let limit = self.limit;
                let late = no_answer("GitHub", limit);
                tokio::spawn(async move {
                    let known = timeout(limit, authenticate(&client, &name, registration));
                    match known.await.unwrap_or(Err(late)) {
                        Ok(()) => Ok(format!("{name}: GitHub knows it")),
                        Err(reason) => Err(format!("{name}: {reason}")),
                    }
                })
            })
            .collect();
        ended(REGISTRATION, tasks).await
    }
}

/// The findings of `tasks` in their order.
async fn ended(
    check: &'static str,
    tasks: Vec<JoinHandle<Result<String, String>>>,
) -> Vec<Finding> {
    let mut findings = Vec::with_capacity(tasks.len());
    for task in tasks {
        let outcome = task.await.unwrap_or_else(|error| Err(error.to_string()));
        findings.push(Finding::of(check, Level::Error, outcome));
    }
    findings
}

fn data_dir(path: &Path) -> Finding {
    let outcome = check_data_dir(path).map(|()| path.display().to_string());
    let outcome = outcome.map_err(|error| error.to_string());
    Finding::of(DATA_DIR, Level::Error, outcome)
}

/// Whether a service answers, and whether one runs: one that does not answer
/// well holds its addresses too.
async fn service(data_dir: &Path) -> (Finding, bool) {
    let error = match reload::send(data_dir, Request::Status).await {
        Ok((_, text)) => {
            let first = text.lines().next().unwrap_or_default();
            return (Finding::new(Level::Ok, SERVICE, first), true);
        }
        Err(error) => error,
    };
    let runs = !matches!(
        &error,
        RequestError::NoProcess { source, .. }
            if matches!(source.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
    );
    (
        Finding::new(Level::Warning, SERVICE, error.to_string()),
        runs,
    )
}

fn load(store: &Registrations) -> Result<Vec<Loaded>, StoreError> {
    let load = |name: String| {
        let registration = RegistrationDir::new(store.dir(&name)).load();
        (name, registration)
    };
    Ok(store.names()?.into_iter().map(load).collect())
}

/// Where the jobs of each registration run; without one, those of the next.
fn policies(config: &Config, loaded: &[Loaded]) -> Vec<ExecutionPolicy> {
    if loaded.is_empty() {
        return vec![config.execution_mode];
    }
    let policy = |(name, _): &Loaded| config.execution_policy(name);
    loaded.iter().map(policy).collect()
}

/// The addresses at which the servers that send the jobs tell that they are
/// up.
fn brokers(loaded: &[Loaded]) -> BTreeSet<String> {
    let readable = loaded.iter().filter_map(|(_, loaded)| loaded.as_ref().ok());
    readable
        .filter_map(|registration| registration.settings.server_url_v2.as_deref())
        .filter_map(|url| Url::parse(url).ok()?.join(BROKER_HEALTH).ok())
        .map(String::from)
        .collect()
}

/// A configure that stopped blocks the next one of the same name.
fn leftovers(store: &Registrations) -> Vec<Finding> {
    // A directory that cannot be listed is an error of its own already.
    let paths = store.leftovers().unwrap_or_default();
    let found = |path| StoreError::Leftover { path }.to_string();
    paths
        .into_iter()
        .map(|path| Finding::new(Level::Warning, REGISTRATION, found(path)))
        .collect()
}

/// Sends `request` to `url`. An answer without `header` comes from something
/// between this machine and GitHub. With it even a refusal shows that GitHub
/// is reached, such as the one of too many requests without a login.
async fn reach(
    request: reqwest::RequestBuilder,
    url: String,
    header: String,
) -> Result<String, String> {
    let answer = match request.send().await {
        Ok(answer) => answer,
        Err(source) => return Err(HttpError::Transport { url, source }.to_string()),
    };
    let status = answer.status();
    if !answer.headers().contains_key(&header) {
        return Err(format!(
            "{url} answered {status} without the header {header}; a proxy or a firewall may answer in place of GitHub"
        ));
    }
    if status.is_server_error() {
        return Err(format!("{url} answered {status}"));
    }
    Ok(url)
}

/// Asks GitHub for an access token of the registration `name` and drops it.
async fn authenticate(
    client: &Client,
    name: &str,
    registration: Result<Registration, RegistrationError>,
) -> Result<(), String> {
    let registration = registration.map_err(|error| error.to_string())?;
    let broker = registration.settings.server_url_v2.as_deref();
    if broker.is_none_or(str::is_empty) {
        return Err(SetupError::NoBroker.to_string());
    }
    let key = RunnerKey::from_parameters(registration.rsa).map_err(|error| error.to_string())?;
    let (key, credentials) = (Arc::new(key), registration.credentials);
    let asked = request_token(client, &key, &credentials, |wait| wait).await;
    asked.map(drop).map_err(|error| refused(name, &error))
}

/// Why GitHub gave no token for the registration `name`.
fn refused(name: &str, error: &CallError) -> String {
    match error {
        CallError::Token(token) if token.is_invalid_client() => format!(
            "GitHub no longer has it; 'openrunner remove --local --registration {name}' removes it here"
        ),
        CallError::Token(token) if token.is_clock_skew() => {
            format!("the clock of this machine is wrong: {token}")
        }
        _ => error.to_string(),
    }
}

/// The `SELinux` label of the file behind `path`.
///
/// # Errors
///
/// Fails when the file has none or cannot be read.
#[cfg(unix)]
pub fn label(path: &Path) -> io::Result<String> {
    let mut label = [0; 256];
    let length = rustix::fs::getxattr(path, "security.selinux", &mut label[..])?;
    let label = String::from_utf8_lossy(&label[..length]);
    Ok(label.trim_end_matches('\0').to_owned())
}

/// No file has a `SELinux` label on this system.
///
/// # Errors
///
/// Always.
#[cfg(windows)]
pub fn label(_: &Path) -> io::Result<String> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
