//! `config.toml`: process-wide settings. Every key can also come from an
//! environment variable named `OPENRUNNER_<KEY>` in upper case, which wins over
//! the file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf, is_separator};
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;

use crate::access::Credentials;
use crate::files::{self, Access, FileError};
use crate::gate;
use crate::history::Limits;
use crate::password::PasswordHash;
use crate::registrations;
use crate::token::TokenHash;

#[cfg(unix)]
pub const DEFAULT_CONFIG_PATH: &str = "/etc/openrunner/config.toml";
#[cfg(windows)]
pub const DEFAULT_CONFIG_PATH: &str = r"C:\ProgramData\openrunner\config.toml";
#[cfg(unix)]
pub const DEFAULT_DATA_DIR: &str = "/var/lib/openrunner";
#[cfg(windows)]
pub const DEFAULT_DATA_DIR: &str = r"C:\ProgramData\openrunner";
pub const DEFAULT_UPDATE_URL: &str =
    "https://api.github.com/repos/KilimcininKorOglu/OpenRunner/releases";
#[cfg(unix)]
pub const DEFAULT_BIN_LINK: &str = "/usr/local/bin/openrunner";
#[cfg(windows)]
pub const DEFAULT_BIN_LINK: &str = r"C:\ProgramData\openrunner\versions\current\openrunner.exe";
/// The version sent to GitHub. GitHub refuses versions it considers too old.
pub const DEFAULT_REPORTED_VERSION: &str = "3.0.0";
/// The system label that marks an `OpenRunner` registration.
pub const DEFAULT_LABEL: &str = "openrunner";
/// The image of a job that names no container: the `full` target of
/// `images/Dockerfile`, with the tools that jobs expect.
pub const DEFAULT_IMAGE: &str = "ghcr.io/kilimcininkoroglu/openrunner-job:full";
/// Default shared action/tool cache limit (10 GiB).
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// Default limit of the local cache server for all repositories (20 GiB).
pub const DEFAULT_CACHE_SERVER_MAX_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// The days a job may stay in the history.
const HISTORY_DAYS: RangeInclusive<u32> = 1..=36_500;
/// The longest label a configure takes, in UTF-16 code units.
const MAX_LABEL_LENGTH: usize = 256;

const ENV_PREFIX: &str = "OPENRUNNER_";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error("{path}: {reason}")]
    Toml { path: PathBuf, reason: String },
    #[error("{origin}: {key}: {reason}")]
    Invalid {
        origin: String,
        key: &'static str,
        reason: String,
    },
    #[error(
        "web_listen needs web_admin_user and web_admin_password_hash, or mcp_token_hash; 'openrunner web-password' and 'openrunner mcp-token' make the hashes"
    )]
    NoLogin,
}

impl ConfigError {
    /// The setting that is wrong; none when the file as a whole is.
    #[must_use]
    pub fn key(&self) -> Option<&'static str> {
        match self {
            Self::File(_) | Self::Toml { .. } => None,
            Self::Invalid { key, .. } => Some(key),
            Self::NoLogin => Some("web_admin_password_hash"),
        }
    }
}

/// How much a line of the service log matters; a later one is written only
/// when more of the log is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Something was given up: the process, a registration, a job or a
    /// request.
    Error,
    /// Something failed and is tried again or done another way.
    Warn,
    Info,
    /// A failure after the first in a row, and each message.
    Debug,
    /// What happens again and again while all is well.
    Trace,
}

impl LogLevel {
    /// Every value of the setting.
    pub const NAMES: [&'static str; 5] = [
        Self::Error.name(),
        Self::Warn.name(),
        Self::Info.name(),
        Self::Debug.name(),
        Self::Trace.name(),
    ];

    /// The value of the setting.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "error" => Ok(Self::Error),
            "warn" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            _ => Err("must be error, warn, info, debug or trace".to_owned()),
        }
    }
}

/// The form of a line of the service log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogFormat {
    /// The text alone.
    Text,
    /// A JSON object with the text and what it is about.
    Json,
}

impl LogFormat {
    /// Every value of the setting.
    pub const NAMES: [&'static str; 2] = [Self::Text.name(), Self::Json.name()];

    /// The value of the setting.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
        }
    }
}

impl FromStr for LogFormat {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            _ => Err("must be text or json".to_owned()),
        }
    }
}

/// Per-registration CPU and memory limits applied when creating job and service containers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    pub cpus: Option<String>,
    pub memory: Option<String>,
}

/// Whether jobs run on the host or in Docker containers; `Auto` decides it for
/// each job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionPolicy {
    #[default]
    Auto,
    Host,
    Container,
}

impl ExecutionPolicy {
    /// Every name in the settings.
    pub const NAMES: [&'static str; 3] =
        [Self::Auto.name(), Self::Host.name(), Self::Container.name()];

    /// Its name in the settings.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Host => "host",
            Self::Container => "container",
        }
    }
}

impl FromStr for ExecutionPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "host" => Ok(Self::Host),
            "container" => Ok(Self::Container),
            _ => Err("must be auto, host or container".to_owned()),
        }
    }
}

/// The values of environment variables by their names. An empty value removes
/// the variable.
pub type Variables = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Holds registrations, caches and work directories.
    pub data_dir: PathBuf,
    /// Sent as `runnerVersion` and `agent.version`.
    pub reported_version: String,
    pub log_level: LogLevel,
    pub log_format: LogFormat,
    /// The system label added to every registration.
    pub label: String,
    /// The image a job without a container runs in.
    pub default_image: String,
    /// Default job execution mode (`auto`, `host`, or `container`).
    pub execution_mode: ExecutionPolicy,
    /// Registration names whose fork pull request jobs are refused.
    pub fork_pull_requests_disabled: Vec<String>,
    /// Shared action and tool cache limit in bytes.
    pub cache_max_size: u64,
    /// Whether the jobs keep their dependency caches on this machine.
    pub cache_server: bool,
    /// The bytes that those caches may take together.
    pub cache_server_max_size: u64,
    /// The registrations with a value of their own for `cache_server`.
    pub registration_cache_servers: BTreeMap<String, bool>,
    /// What the ended jobs of the history may take.
    pub history: Limits,
    /// When no new job is taken.
    pub gate: gate::Limits,
    /// Optional per-registration CPU and memory container limits.
    pub registration_limits: BTreeMap<String, ResourceLimits>,
    /// Optional per-registration execution mode overrides.
    pub registration_execution_modes: BTreeMap<String, ExecutionPolicy>,
    /// The registrations with environment variables of their own.
    pub registration_extra_env: BTreeMap<String, Variables>,
    /// Optional TCP socket address for Prometheus `/metrics`.
    pub metrics_listen: Option<SocketAddr>,
    /// The loopback address of the web interface and of MCP, which are off
    /// without one.
    pub web_listen: Option<SocketAddr>,
    /// The origin (`https://host`) that address has behind a proxy.
    pub web_url: Option<String>,
    pub web_admin_user: Option<String>,
    pub web_admin_password_hash: Option<PasswordHash>,
    pub mcp_token_hash: Option<TokenHash>,
    /// Whether a serving process installs a new version without a request.
    pub auto_update: bool,
    /// Whether a serving process opens and closes registrations for the
    /// repositories of its GitHub App.
    pub github_app_sync: bool,
    /// Base URL for release metadata queries during `update`.
    pub update_url: String,
    /// Symlink path replaced atomically by `update`.
    pub bin_link: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct FileRegistrationLimits {
    cpus: Option<toml::Value>,
    memory: Option<String>,
    execution_mode: Option<String>,
    cache_server: Option<bool>,
    extra_env: Option<Variables>,
}

/// The keys of `config.toml`, all optional. Unknown keys are ignored, so a
/// file written for a newer `OpenRunner` still loads.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct FileValues {
    data_dir: Option<String>,
    reported_version: Option<String>,
    log_level: Option<String>,
    log_format: Option<String>,
    label: Option<String>,
    default_image: Option<String>,
    execution_mode: Option<String>,
    fork_pull_requests_disabled: Option<Vec<String>>,
    cache_max_size: Option<toml::Value>,
    cache_server: Option<bool>,
    cache_server_max_size: Option<toml::Value>,
    history_max_days: Option<i64>,
    history_max_size: Option<toml::Value>,
    max_concurrent_jobs: Option<i64>,
    min_free_disk: Option<toml::Value>,
    registrations: Option<BTreeMap<String, FileRegistrationLimits>>,
    metrics_listen: Option<String>,
    web_listen: Option<String>,
    web_url: Option<String>,
    web_admin_user: Option<String>,
    web_admin_password_hash: Option<String>,
    mcp_token_hash: Option<String>,
    auto_update: Option<bool>,
    github_app_sync: Option<bool>,
    update_url: Option<String>,
    bin_link: Option<String>,
}

/// The line, the reason and the key of an error in `text`, on one line. It
/// repeats neither the line nor the value, because both may be a secret.
fn without_content(mut error: toml::de::Error, text: &str) -> String {
    let place = error.span().map_or_else(String::new, |span| {
        let before = text.bytes().take(span.start);
        let line = before.filter(|byte| *byte == b'\n').count() + 1;
        format!(" at line {line}")
    });
    error.set_input(None);
    let told = error.to_string();
    let reason = told
        .strip_prefix("invalid ")
        .and_then(|found| found.rsplit_once(", expected "))
        .map_or_else(|| told.clone(), |(_, wanted)| format!("expected {wanted}"));
    let reason: Vec<_> = reason.lines().collect();
    format!("TOML parse error{place}: {}", reason.join(" "))
}

/// One setting as read, with where it came from for error messages.
struct Raw {
    value: Option<String>,
    origin: String,
}

impl Config {
    /// Reads `path` and the environment. A missing file is an error when
    /// `must_exist` is true and means "all defaults" otherwise.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or parsed, or when a value from the
    /// file or the environment is invalid.
    pub fn load(
        path: &Path,
        must_exist: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Self::parse(&read_file(path, must_exist)?, path, env)
    }

    /// The settings of `text`, which is or would be the file at `path`, and
    /// of the environment.
    ///
    /// # Errors
    ///
    /// Fails when `text` is not TOML, or when a value is invalid.
    pub fn parse(
        text: &str,
        path: &Path,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let file = toml::from_str(text).map_err(|error| ConfigError::Toml {
            path: path.to_path_buf(),
            reason: without_content(error, text),
        })?;
        Self::from_file(file, &path.display().to_string(), env)
    }

    fn from_file(
        file: FileValues,
        origin: &str,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let core = parse_core_settings(&file, origin, env)?;
        let update = parse_update_settings(&file, origin, env)?;
        let servers = parse_server_settings(&file, origin, env)?;
        let limits = parse_limit_settings(&file, origin, env)?;
        let execution_mode = parse_name(
            pick("execution_mode", file.execution_mode.clone(), origin, env),
            ExecutionPolicy::Auto,
        )?;
        let github_app_sync = file.github_app_sync.map(|is_on| is_on.to_string());
        let github_app_sync = pick("github_app_sync", github_app_sync, origin, env);
        let own = parse_registration_settings(file.registrations, origin, env)?;
        Ok(Self {
            github_app_sync: parse_switch_or(github_app_sync, true)?,
            data_dir: core.data_dir,
            reported_version: core.reported_version,
            log_level: core.log_level,
            log_format: core.log_format,
            label: core.label,
            default_image: core.default_image,
            execution_mode,
            fork_pull_requests_disabled: parse_fork_disabled(
                file.fork_pull_requests_disabled,
                origin,
                env,
            )?,
            cache_max_size: limits.cache_max_size,
            cache_server: limits.cache_server,
            cache_server_max_size: limits.cache_server_max_size,
            registration_cache_servers: own.cache_servers,
            history: limits.history,
            gate: limits.gate,
            registration_limits: own.limits,
            registration_execution_modes: own.execution_modes,
            registration_extra_env: own.extra_env,
            metrics_listen: servers.metrics_listen,
            web_listen: servers.web_listen,
            web_url: servers.web_url,
            web_admin_user: servers.web_admin_user,
            web_admin_password_hash: servers.web_admin_password_hash,
            mcp_token_hash: servers.mcp_token_hash,
            auto_update: update.auto_update,
            update_url: update.update_url,
            bin_link: update.bin_link,
        })
    }

    /// Where the jobs of the registration `name` run.
    #[must_use]
    pub fn execution_policy(&self, name: &str) -> ExecutionPolicy {
        self.registration_execution_modes
            .get(name)
            .copied()
            .unwrap_or(self.execution_mode)
    }

    /// The login of the web interface; none unless both parts are set.
    #[must_use]
    pub fn credentials(&self) -> Option<Credentials> {
        let user = self.web_admin_user.clone()?;
        let password = self.web_admin_password_hash.clone()?;
        Some(Credentials { user, password })
    }

    /// Checks what a process that serves needs beside valid values. The
    /// other commands go on without it, the ones that make the hashes among
    /// them.
    ///
    /// # Errors
    ///
    /// Fails when `web_listen` is set and there is neither a login for the
    /// web interface nor a token for MCP.
    pub fn check_serving(&self) -> Result<(), ConfigError> {
        let has_secret = self.credentials().is_some() || self.mcp_token_hash.is_some();
        if self.web_listen.is_some() && !has_secret {
            return Err(ConfigError::NoLogin);
        }
        Ok(())
    }
}

/// The settings that every process has a value for.
struct CoreSettings {
    data_dir: PathBuf,
    reported_version: String,
    log_level: LogLevel,
    log_format: LogFormat,
    label: String,
    default_image: String,
}

fn parse_core_settings(
    file: &FileValues,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<CoreSettings, ConfigError> {
    let setting =
        |key: &'static str, file_value: &Option<String>| pick(key, file_value.clone(), origin, env);
    Ok(CoreSettings {
        data_dir: parse_data_dir(setting("data_dir", &file.data_dir))?,
        reported_version: parse_version(setting("reported_version", &file.reported_version))?,
        log_level: parse_name(setting("log_level", &file.log_level), LogLevel::Info)?,
        log_format: parse_name(setting("log_format", &file.log_format), LogFormat::Text)?,
        label: parse_label(setting("label", &file.label))?,
        default_image: parse_image(setting("default_image", &file.default_image))?,
    })
}

/// How new versions come to this machine.
struct UpdateSettings {
    auto_update: bool,
    update_url: String,
    bin_link: PathBuf,
}

fn parse_update_settings(
    file: &FileValues,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<UpdateSettings, ConfigError> {
    let auto_update = file.auto_update.map(|is_on| is_on.to_string());
    Ok(UpdateSettings {
        auto_update: parse_switch(pick("auto_update", auto_update, origin, env))?,
        update_url: parse_update_url(pick("update_url", file.update_url.clone(), origin, env))?,
        bin_link: parse_bin_link(pick("bin_link", file.bin_link.clone(), origin, env))?,
    })
}

/// A setting that is off when it is missing.
fn parse_switch(picked: (&'static str, Raw)) -> Result<bool, ConfigError> {
    parse_switch_or(picked, false)
}

/// A switch that is `default` while nothing sets it.
fn parse_switch_or((key, raw): (&'static str, Raw), default: bool) -> Result<bool, ConfigError> {
    match raw.value.as_deref() {
        None => Ok(default),
        Some(value) => value
            .parse()
            .map_err(|_| invalid(key, &raw, "must be true or false")),
    }
}

/// The settings of the HTTP servers, each off or unset when it is empty.
struct ServerSettings {
    metrics_listen: Option<SocketAddr>,
    web_listen: Option<SocketAddr>,
    web_url: Option<String>,
    web_admin_user: Option<String>,
    web_admin_password_hash: Option<PasswordHash>,
    mcp_token_hash: Option<TokenHash>,
}

fn parse_server_settings(
    file: &FileValues,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ServerSettings, ConfigError> {
    let setting =
        |key: &'static str, file_value: &Option<String>| pick(key, file_value.clone(), origin, env);
    Ok(ServerSettings {
        metrics_listen: parse_optional(
            setting("metrics_listen", &file.metrics_listen),
            socket_address,
        )?,
        web_listen: parse_optional(setting("web_listen", &file.web_listen), loopback_address)?,
        web_url: parse_optional(setting("web_url", &file.web_url), https_origin)?,
        web_admin_user: parse_optional(setting("web_admin_user", &file.web_admin_user), |user| {
            Ok(user.to_owned())
        })?,
        web_admin_password_hash: parse_optional(
            setting("web_admin_password_hash", &file.web_admin_password_hash),
            |hash| hash.parse().map_err(str::to_owned),
        )?,
        mcp_token_hash: parse_optional(setting("mcp_token_hash", &file.mcp_token_hash), |hash| {
            hash.parse().map_err(str::to_owned)
        })?,
    })
}

/// The own values of the registrations, by their names.
struct RegistrationSettings {
    limits: BTreeMap<String, ResourceLimits>,
    execution_modes: BTreeMap<String, ExecutionPolicy>,
    cache_servers: BTreeMap<String, bool>,
    extra_env: BTreeMap<String, Variables>,
}

fn parse_registration_settings(
    file: Option<BTreeMap<String, FileRegistrationLimits>>,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<RegistrationSettings, ConfigError> {
    Ok(RegistrationSettings {
        execution_modes: parse_registration_execution_modes(file.as_ref(), origin, env)?,
        cache_servers: parse_registration_cache_servers(file.as_ref(), origin, env)?,
        extra_env: parse_registration_extra_env(file.as_ref(), origin, env)?,
        limits: parse_registration_limits(file, origin, env)?,
    })
}

fn parse_registration_limits(
    file_value: Option<BTreeMap<String, FileRegistrationLimits>>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, ResourceLimits>, ConfigError> {
    const KEY: &str = "registration_limits";
    const ENV_NAME: &str = "OPENRUNNER_REGISTRATION_LIMITS";
    if let Some(raw) = env(ENV_NAME) {
        let origin = format!("environment variable {ENV_NAME}");
        return parse_env_limits(&raw).map_err(|reason| ConfigError::Invalid {
            origin,
            key: KEY,
            reason,
        });
    }
    let mut out = BTreeMap::new();
    for (name, item) in file_value.unwrap_or_default() {
        check_reg_name(&name).map_err(|reason| ConfigError::Invalid {
            origin: file_origin.to_owned(),
            key: KEY,
            reason,
        })?;
        let cpus = item
            .cpus
            .map(parse_toml_cpus)
            .transpose()
            .map_err(|reason| ConfigError::Invalid {
                origin: file_origin.to_owned(),
                key: KEY,
                reason,
            })?;
        let memory = item
            .memory
            .as_deref()
            .map(|raw| validate_memory(raw).map(str::to_owned))
            .transpose()
            .map_err(|reason| ConfigError::Invalid {
                origin: file_origin.to_owned(),
                key: KEY,
                reason: reason.to_owned(),
            })?;
        if cpus.is_some() || memory.is_some() {
            out.insert(name, ResourceLimits { cpus, memory });
        }
    }
    Ok(out)
}

fn parse_registration_execution_modes(
    file_value: Option<&BTreeMap<String, FileRegistrationLimits>>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, ExecutionPolicy>, ConfigError> {
    const KEY: &str = "registration_execution_modes";
    const ENV_NAME: &str = "OPENRUNNER_REGISTRATION_EXECUTION_MODES";
    if let Some(raw) = env(ENV_NAME) {
        let origin = format!("environment variable {ENV_NAME}");
        return parse_env_execution_modes(&raw).map_err(|reason| ConfigError::Invalid {
            origin,
            key: KEY,
            reason,
        });
    }
    let mut out = BTreeMap::new();
    let Some(entries) = file_value else {
        return Ok(out);
    };
    for (name, item) in entries {
        check_reg_name(name).map_err(|reason| ConfigError::Invalid {
            origin: file_origin.to_owned(),
            key: KEY,
            reason,
        })?;
        if let Some(raw) = &item.execution_mode {
            let mode = raw.parse().map_err(|reason| ConfigError::Invalid {
                origin: file_origin.to_owned(),
                key: KEY,
                reason,
            })?;
            out.insert(name.clone(), mode);
        }
    }
    Ok(out)
}

fn parse_env_execution_modes(raw: &str) -> Result<BTreeMap<String, ExecutionPolicy>, String> {
    parse_env_entries(raw, "auto|host|container", str::parse)
}

/// The registrations with a value of their own for `cache_server`.
fn parse_registration_cache_servers(
    file_value: Option<&BTreeMap<String, FileRegistrationLimits>>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, bool>, ConfigError> {
    const KEY: &str = "registration_cache_servers";
    let env_name = env_name(KEY);
    if let Some(raw) = env(&env_name) {
        let parse = |raw: &str| raw.parse().map_err(|_| "must be true or false".to_owned());
        return parse_env_entries(&raw, "true|false", parse).map_err(|reason| {
            ConfigError::Invalid {
                origin: format!("environment variable {env_name}"),
                key: KEY,
                reason,
            }
        });
    }
    let mut out = BTreeMap::new();
    for (name, item) in file_value.into_iter().flatten() {
        check_reg_name(name).map_err(|reason| ConfigError::Invalid {
            origin: file_origin.to_owned(),
            key: KEY,
            reason,
        })?;
        if let Some(is_on) = item.cache_server {
            out.insert(name.clone(), is_on);
        }
    }
    Ok(out)
}

/// The registrations with environment variables of their own. No error repeats
/// a value, because it may be a secret.
fn parse_registration_extra_env(
    file_value: Option<&BTreeMap<String, FileRegistrationLimits>>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, Variables>, ConfigError> {
    const KEY: &str = "registration_extra_env";
    let env_name = env_name(KEY);
    let (origin, entries) = match env(&env_name) {
        Some(raw) => (
            format!("environment variable {env_name}"),
            parse_env_variables(&raw),
        ),
        None => (file_origin.to_owned(), Ok(file_variables(file_value))),
    };
    entries
        .and_then(checked_variables)
        .map_err(|reason| ConfigError::Invalid {
            origin,
            key: KEY,
            reason,
        })
}

fn file_variables(
    file_value: Option<&BTreeMap<String, FileRegistrationLimits>>,
) -> BTreeMap<String, Variables> {
    let entries = file_value.into_iter().flatten();
    entries
        .filter_map(|(name, item)| Some((name.clone(), item.extra_env.clone()?)))
        .collect()
}

fn parse_env_variables(raw: &str) -> Result<BTreeMap<String, Variables>, String> {
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(raw)
        .map_err(|_| r#"must be JSON of the form {"<registration>":{"<NAME>":"<value>"}}"#.into())
}

/// `entries` without the registrations that have no variable.
fn checked_variables(
    mut entries: BTreeMap<String, Variables>,
) -> Result<BTreeMap<String, Variables>, String> {
    for (registration, variables) in &entries {
        check_reg_name(registration)?;
        for (name, value) in variables {
            check_variable(name, value)?;
        }
    }
    entries.retain(|_, variables| !variables.is_empty());
    Ok(entries)
}

/// Refuses what an environment or a line `NAME=value` cannot hold.
fn check_variable(name: &str, value: &str) -> Result<(), String> {
    const BREAKS: [char; 3] = ['\0', '\n', '\r'];
    if name.is_empty() || name.contains('=') || name.contains(BREAKS) {
        return Err("the name of a variable must not be empty or hold '=' or a line break".into());
    }
    if value.contains(BREAKS) {
        return Err("the value of a variable must be one line".into());
    }
    Ok(())
}

/// The entries `<registration>=<value>` of `raw` with a comma between them;
/// `form` names the values in an error.
fn parse_env_entries<T>(
    raw: &str,
    form: &str,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<BTreeMap<String, T>, String> {
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut map = BTreeMap::new();
    for entry in raw.split(',') {
        let Some((name, value)) = entry.split_once('=') else {
            return Err(format!("entry must have form '<registration>=<{form}>'"));
        };
        check_reg_name(name)?;
        if map.insert(name.to_owned(), parse(value)?).is_some() {
            return Err(format!("duplicate registration '{name}'"));
        }
    }
    Ok(map)
}

fn check_reg_name(name: &str) -> Result<(), String> {
    registrations::check_name(name).map_err(|err| err.to_string())
}

fn parse_env_limits(raw: &str) -> Result<BTreeMap<String, ResourceLimits>, String> {
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut map = BTreeMap::new();
    for entry in raw.split(',') {
        let Some((name, pairs)) = entry.split_once(':') else {
            return Err("entry must have form '<registration>:cpus=<n>;memory=<size>'".to_owned());
        };
        check_reg_name(name)?;
        if pairs.is_empty() {
            return Err("registration limits entry must specify cpus or memory".to_owned());
        }
        let parsed = parse_env_limit_pairs(pairs)?;
        if map.insert(name.to_owned(), parsed).is_some() {
            return Err(format!("duplicate registration '{name}'"));
        }
    }
    Ok(map)
}

fn parse_env_limit_pairs(pairs: &str) -> Result<ResourceLimits, String> {
    let mut limits = ResourceLimits::default();
    for pair in pairs.split(';') {
        let Some((key, val)) = pair.split_once('=') else {
            return Err("limit item must have form 'cpus=<n>' or 'memory=<size>'".to_owned());
        };
        match key {
            "cpus" if limits.cpus.is_some() => return Err("duplicate 'cpus' key".to_owned()),
            "cpus" => limits.cpus = Some(validate_cpus(val)?.to_owned()),
            "memory" if limits.memory.is_some() => return Err("duplicate 'memory' key".to_owned()),
            "memory" => limits.memory = Some(validate_memory(val)?.to_owned()),
            other => return Err(format!("unknown limit key '{other}'")),
        }
    }
    Ok(limits)
}

fn parse_toml_cpus(value: toml::Value) -> Result<String, String> {
    match value {
        toml::Value::Integer(n) => validate_cpus(&n.to_string())
            .map(str::to_owned)
            .map_err(str::to_owned),
        toml::Value::Float(x) => validate_cpus(&x.to_string())
            .map(str::to_owned)
            .map_err(str::to_owned),
        toml::Value::String(s) => validate_cpus(&s).map(str::to_owned).map_err(str::to_owned),
        _ => Err("cpus must be a positive number or decimal string".to_owned()),
    }
}

fn is_positive_decimal(raw: &str) -> bool {
    let mut parts = raw.split('.');
    let valid_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let ok_parts = match (parts.next(), parts.next(), parts.next()) {
        (Some(whole), None, None) => valid_digits(whole),
        (Some(whole), Some(frac), None) => valid_digits(whole) && valid_digits(frac),
        _ => false,
    };
    ok_parts && raw.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0)
}

fn validate_cpus(raw: &str) -> Result<&str, &'static str> {
    if !is_positive_decimal(raw) {
        return Err("cpus must be a positive decimal number");
    }
    Ok(raw)
}

fn validate_memory(raw: &str) -> Result<&str, &'static str> {
    let num_end = raw
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.')
        .count();
    let (num, unit) = raw.split_at(num_end);
    if !is_positive_decimal(num) {
        return Err("memory must start with a positive number");
    }
    size_multiplier(&unit.to_ascii_uppercase())?;
    Ok(raw)
}

fn parse_fork_disabled(
    file_value: Option<Vec<String>>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<String>, ConfigError> {
    let key = "fork_pull_requests_disabled";
    let env_name = "OPENRUNNER_FORK_PULL_REQUESTS_DISABLED";
    let (items, origin) = match env(env_name) {
        Some(raw) if raw.is_empty() => return Ok(Vec::new()),
        Some(raw) => (
            raw.split(',').map(str::to_owned).collect(),
            format!("environment variable {env_name}"),
        ),
        None => (file_value.unwrap_or_default(), file_origin.to_owned()),
    };
    for name in &items {
        if let Err(err) = registrations::check_name(name) {
            return Err(ConfigError::Invalid {
                origin,
                key,
                reason: err.to_string(),
            });
        }
    }
    Ok(items)
}

fn parse_history(
    max_days: Option<i64>,
    max_size: Option<toml::Value>,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Limits, ConfigError> {
    let defaults = Limits::default();
    let days = max_days.map(|days| days.to_string());
    Ok(Limits {
        max_age: parse_days(
            pick("history_max_days", days, origin, env),
            defaults.max_age,
        )?,
        max_bytes: parse_size(
            "history_max_size",
            max_size,
            defaults.max_bytes,
            origin,
            env,
        )?,
    })
}

struct LimitSettings {
    cache_max_size: u64,
    cache_server: bool,
    cache_server_max_size: u64,
    history: Limits,
    gate: gate::Limits,
}

fn parse_limit_settings(
    file: &FileValues,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<LimitSettings, ConfigError> {
    let cache_server = file.cache_server.map(|is_on| is_on.to_string());
    Ok(LimitSettings {
        cache_server: parse_switch(pick("cache_server", cache_server, origin, env))?,
        cache_server_max_size: parse_size(
            "cache_server_max_size",
            file.cache_server_max_size.clone(),
            DEFAULT_CACHE_SERVER_MAX_BYTES,
            origin,
            env,
        )?,
        cache_max_size: parse_size(
            "cache_max_size",
            file.cache_max_size.clone(),
            DEFAULT_CACHE_MAX_BYTES,
            origin,
            env,
        )?,
        history: parse_history(
            file.history_max_days,
            file.history_max_size.clone(),
            origin,
            env,
        )?,
        gate: parse_gate(
            file.max_concurrent_jobs,
            file.min_free_disk.clone(),
            origin,
            env,
        )?,
    })
}

fn parse_gate(
    max_jobs: Option<i64>,
    min_free_disk: Option<toml::Value>,
    origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<gate::Limits, ConfigError> {
    let max_jobs = max_jobs.map(|count| count.to_string());
    Ok(gate::Limits {
        max_jobs: parse_count(pick("max_concurrent_jobs", max_jobs, origin, env))?,
        min_free_disk: parse_size("min_free_disk", min_free_disk, 0, origin, env)?,
    })
}

/// A count that is no limit when it is missing or zero.
fn parse_count((key, raw): (&'static str, Raw)) -> Result<u32, ConfigError> {
    let value = raw.value.as_deref().unwrap_or("0");
    value
        .parse()
        .map_err(|_| invalid(key, &raw, "must be a whole number; 0 is no limit"))
}

fn parse_days((key, raw): (&'static str, Raw), default: Duration) -> Result<Duration, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(default);
    };
    match value.parse::<u32>() {
        Ok(days) if HISTORY_DAYS.contains(&days) => Ok(Duration::from_hours(u64::from(days) * 24)),
        _ => Err(invalid(
            key,
            &raw,
            format!(
                "must be a whole number of days from {} to {}",
                HISTORY_DAYS.start(),
                HISTORY_DAYS.end()
            ),
        )),
    }
}

/// A byte count or a size with a unit.
fn parse_size(
    key: &'static str,
    file_value: Option<toml::Value>,
    default: u64,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<u64, ConfigError> {
    let name = env_name(key);
    let (parsed, origin) = match env(&name) {
        Some(raw) => (
            parse_byte_size(&raw),
            format!("environment variable {name}"),
        ),
        None => (
            file_value.map_or(Ok(default), |value| toml_size(&value)),
            file_origin.to_owned(),
        ),
    };
    parsed.map_err(|reason| ConfigError::Invalid {
        origin,
        key,
        reason: reason.to_owned(),
    })
}

fn toml_size(value: &toml::Value) -> Result<u64, &'static str> {
    match value {
        toml::Value::Integer(bytes) => u64::try_from(*bytes).map_err(|_| "must be non-negative"),
        toml::Value::String(text) => parse_byte_size(text),
        _ => Err("must be an integer byte count or size string such as 10GB"),
    }
}

fn parse_byte_size(raw: &str) -> Result<u64, &'static str> {
    let digits_end = raw.bytes().take_while(u8::is_ascii_digit).count();
    if digits_end == 0 {
        return Err("must be an integer byte count or size string such as 10GB");
    }
    let value: u64 = raw[..digits_end]
        .parse()
        .map_err(|_| "size exceeds 64-bit integer range")?;
    let unit = raw[digits_end..].trim().to_ascii_uppercase();
    let multiplier = size_multiplier(&unit)?;
    value
        .checked_mul(multiplier)
        .ok_or("size exceeds 64-bit integer range")
}

fn size_multiplier(unit: &str) -> Result<u64, &'static str> {
    match unit {
        "" | "B" => Ok(1),
        "K" | "KB" | "KIB" => Ok(1024),
        "M" | "MB" | "MIB" => Ok(1024 * 1024),
        "G" | "GB" | "GIB" => Ok(1024 * 1024 * 1024),
        "T" | "TB" | "TIB" => Ok(1024 * 1024 * 1024 * 1024),
        _ => Err("unsupported size unit; use B, KB, MB, GB or TB"),
    }
}

/// The text of the file, which is empty for a missing one that need not
/// exist.
///
/// # Errors
///
/// Fails when the file cannot be read.
pub fn read_file(path: &Path, must_exist: bool) -> Result<String, FileError> {
    if must_exist {
        return files::read_text(path, Access::Shared);
    }
    let text = files::read_text_if_present(path, Access::Shared)?;
    Ok(text.unwrap_or_default())
}

/// The environment variable that sets `key`.
#[must_use]
pub fn env_name(key: &str) -> String {
    format!("{ENV_PREFIX}{}", key.to_ascii_uppercase())
}

fn pick(
    key: &'static str,
    file_value: Option<String>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> (&'static str, Raw) {
    let name = env_name(key);
    let raw = match env(&name) {
        Some(value) => Raw {
            value: Some(value),
            origin: format!("environment variable {name}"),
        },
        None => Raw {
            value: file_value,
            origin: file_origin.to_owned(),
        },
    };
    (key, raw)
}

fn invalid(key: &'static str, raw: &Raw, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        origin: raw.origin.clone(),
        key,
        reason: reason.into(),
    }
}

/// A setting that is off when it is missing or empty.
fn parse_optional<T>(
    (key, raw): (&'static str, Raw),
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Option<T>, ConfigError> {
    let Some(value) = raw.value.as_deref().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(invalid(key, &raw, "must not contain control characters"));
    }
    match parse(value) {
        Ok(value) => Ok(Some(value)),
        Err(reason) => Err(invalid(key, &raw, reason)),
    }
}

fn socket_address(value: &str) -> Result<SocketAddr, String> {
    value
        .parse()
        .map_err(|error| format!("must be host:port socket address: {error}"))
}

fn loopback_address(value: &str) -> Result<SocketAddr, String> {
    let address = socket_address(value)?;
    if address.ip().is_loopback() {
        Ok(address)
    } else {
        Err("must be a loopback address such as 127.0.0.1:8090; a proxy on this host makes it reachable from outside".to_owned())
    }
}

/// The origin of an `https` URL that has nothing after its host and port.
fn https_origin(value: &str) -> Result<String, String> {
    let url = url::Url::parse(value).map_err(|error| format!("must be an https URL: {error}"))?;
    let origin = url.origin().ascii_serialization();
    // Anything else the URL holds makes its text differ from the origin's.
    if url.scheme() == "https" && url.as_str().strip_suffix('/') == Some(origin.as_str()) {
        Ok(origin)
    } else {
        Err("must be an https URL with a host and without user, path or query".to_owned())
    }
}

fn parse_data_dir((key, raw): (&'static str, Raw)) -> Result<PathBuf, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(PathBuf::from(DEFAULT_DATA_DIR));
    };
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(invalid(key, &raw, "must be an absolute path"));
    }
    Ok(path)
}

/// Accepts `MAJOR.MINOR.PATCH` with decimal numbers only; the value goes into a URL query.
fn parse_version((key, raw): (&'static str, Raw)) -> Result<String, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(DEFAULT_REPORTED_VERSION.to_owned());
    };
    let parts: Vec<&str> = value.split('.').collect();
    let numeric = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 3 || !parts.iter().all(numeric) {
        return Err(invalid(key, &raw, "must look like 3.0.0"));
    }
    Ok(value.clone())
}

/// One of a fixed set of names; `default` without a value.
fn parse_name<T: FromStr<Err = String>>(
    (key, raw): (&'static str, Raw),
    default: T,
) -> Result<T, ConfigError> {
    match &raw.value {
        None => Ok(default),
        Some(value) => value
            .parse()
            .map_err(|reason: String| invalid(key, &raw, reason)),
    }
}

/// One label as a configure with `--labels` keeps it: the list is split at
/// commas and each part trimmed, and a label has at most 256 UTF-16 units.
fn parse_label((key, raw): (&'static str, Raw)) -> Result<String, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(DEFAULT_LABEL.to_owned());
    };
    if value.is_empty() || value.trim() != value || value.contains(',') {
        return Err(invalid(
            key,
            &raw,
            "must be one label: not empty, no comma, no surrounding spaces",
        ));
    }
    if value.encode_utf16().count() > MAX_LABEL_LENGTH {
        return Err(invalid(key, &raw, "must be at most 256 characters"));
    }
    Ok(value.clone())
}

/// An image that stays one argument of the docker commands it is written
/// into: not empty, no space, tab or double quote, and no leading `-`.
fn parse_image((key, raw): (&'static str, Raw)) -> Result<String, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(DEFAULT_IMAGE.to_owned());
    };
    if value.is_empty() || value.starts_with('-') || value.contains([' ', '\t', '"']) {
        return Err(invalid(
            key,
            &raw,
            "must be one image reference: not empty, no space, tab or double quote, no leading -",
        ));
    }
    Ok(value.clone())
}

/// Validates an HTTPS update base URL without whitespace, query or fragment.
pub(crate) fn validate_update_url(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("must be an https URL without whitespace".to_owned());
    }
    let parsed = url::Url::parse(raw).map_err(|err| format!("must be an https URL: {err}"))?;
    let valid = parsed.scheme() == "https"
        && parsed.host_str().is_some()
        && parsed.query().is_none()
        && parsed.fragment().is_none();
    if !valid {
        return Err("must be an https URL with host and without query or fragment".to_owned());
    }
    Ok(raw.trim_end_matches('/').to_owned())
}

fn parse_update_url((key, raw): (&'static str, Raw)) -> Result<String, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(DEFAULT_UPDATE_URL.to_owned());
    };
    validate_update_url(value).map_err(|reason| invalid(key, &raw, reason))
}

/// Validates a target symlink path: non-empty absolute file path, not root.
pub(crate) fn validate_bin_link(raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty() || raw.contains(['\n', '\r']) || raw.ends_with(is_separator) {
        return Err("must be a non-root absolute file path");
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("must be a non-root absolute file path");
    }
    Ok(path)
}

fn parse_bin_link((key, raw): (&'static str, Raw)) -> Result<PathBuf, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(PathBuf::from(DEFAULT_BIN_LINK));
    };
    validate_bin_link(value).map_err(|reason| invalid(key, &raw, reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SETTINGS;
    use crate::test_files::absolute;
    use std::collections::HashMap;
    use std::fs;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn config_file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    /// A new key is a setting the admin sees or one kept out on purpose.
    #[test]
    fn every_key_of_the_file_is_in_the_table_of_the_settings() {
        let file = serde_json::to_value(FileValues::default()).unwrap();
        let mut keys: Vec<&str> = file
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut table: Vec<&str> = SETTINGS.iter().map(|setting| setting.key).collect();
        keys.sort_unstable();
        table.sort_unstable();
        assert_eq!(table, keys);
    }

    fn default_data_dir() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            r"C:\ProgramData\openrunner"
        } else {
            "/var/lib/openrunner"
        })
    }

    #[test]
    fn a_missing_optional_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(&dir.path().join("config.toml"), false, &no_env).unwrap();
        assert_eq!(
            config,
            Config {
                data_dir: default_data_dir(),
                reported_version: "3.0.0".to_owned(),
                log_level: LogLevel::Info,
                log_format: LogFormat::Text,
                label: "openrunner".to_owned(),
                default_image: "ghcr.io/kilimcininkoroglu/openrunner-job:full".to_owned(),
                execution_mode: ExecutionPolicy::Auto,
                fork_pull_requests_disabled: Vec::new(),
                cache_max_size: DEFAULT_CACHE_MAX_BYTES,
                // An update must not move the caches of a job by itself.
                cache_server: false,
                cache_server_max_size: 20 * 1024 * 1024 * 1024,
                registration_cache_servers: BTreeMap::new(),
                history: limits(90, 5 * 1024 * 1024 * 1024),
                // An update must not start to hold back jobs by itself.
                gate: gate::Limits {
                    max_jobs: 0,
                    min_free_disk: 0,
                },
                registration_limits: BTreeMap::new(),
                registration_execution_modes: BTreeMap::new(),
                registration_extra_env: BTreeMap::new(),
                metrics_listen: None,
                web_listen: None,
                web_url: None,
                web_admin_user: None,
                web_admin_password_hash: None,
                mcp_token_hash: None,
                auto_update: false,
                github_app_sync: true,
                update_url: DEFAULT_UPDATE_URL.to_owned(),
                bin_link: PathBuf::from(DEFAULT_BIN_LINK),
            }
        );
    }

    #[test]
    fn the_limits_for_new_jobs_come_from_the_file_or_the_environment() {
        let (_dir, path) = config_file("max_concurrent_jobs = 2\nmin_free_disk = \"10GB\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.gate.max_jobs, 2);
        assert_eq!(config.gate.min_free_disk, 10 * 1024 * 1024 * 1024);
        let env = env_of(&[
            ("OPENRUNNER_MAX_CONCURRENT_JOBS", "0"),
            ("OPENRUNNER_MIN_FREE_DISK", "500MB"),
        ]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.gate.max_jobs, 0);
        assert_eq!(config.gate.min_free_disk, 500 * 1024 * 1024);
    }

    /// A limit that cannot be read must not pass for no limit.
    #[test]
    fn a_wrong_limit_for_new_jobs_is_refused() {
        for (text, key) in [
            ("max_concurrent_jobs = -1", "max_concurrent_jobs"),
            ("max_concurrent_jobs = 4294967296", "max_concurrent_jobs"),
            ("min_free_disk = -1", "min_free_disk"),
            ("min_free_disk = \"ten\"", "min_free_disk"),
            ("min_free_disk = 1.5", "min_free_disk"),
        ] {
            let (_dir, path) = config_file(text);
            let error = Config::load(&path, true, &no_env).unwrap_err();
            assert_eq!(error.key(), Some(key), "{text}");
        }
        for (name, key) in [
            ("OPENRUNNER_MAX_CONCURRENT_JOBS", "max_concurrent_jobs"),
            ("OPENRUNNER_MIN_FREE_DISK", "min_free_disk"),
        ] {
            let (_dir, path) = config_file("");
            let error = Config::load(&path, true, &env_of(&[(name, "")])).unwrap_err();
            assert_eq!(error.key(), Some(key), "{name}");
        }
    }

    #[test]
    fn the_default_image_comes_from_the_file_or_the_environment() {
        let (_dir, path) = config_file("default_image = \"debian:13\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.default_image, "debian:13");
        let env = env_of(&[("OPENRUNNER_DEFAULT_IMAGE", "ghcr.io/example/runner:1")]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.default_image, "ghcr.io/example/runner:1");
    }

    /// The image is written into the argument texts of `docker pull` and
    /// `docker create`; a value that would not stay one argument, or would
    /// read as an option, is refused before any job.
    #[test]
    fn a_default_image_that_is_not_one_plain_argument_is_refused() {
        let refused = [
            "",
            " busybox",
            "busybox ",
            "busy box",
            "busybox\t",
            "busy\"box",
            "--all-tags",
        ];
        for image in refused {
            let env = env_of(&[("OPENRUNNER_DEFAULT_IMAGE", image)]);
            let dir = tempfile::tempdir().unwrap();
            let err = Config::load(&dir.path().join("config.toml"), false, &env).unwrap_err();
            assert_eq!(
                err.to_string(),
                "environment variable OPENRUNNER_DEFAULT_IMAGE: default_image: must be one image reference: not empty, no space, tab or double quote, no leading -",
                "{image:?}"
            );
        }
    }

    #[test]
    fn the_label_comes_from_the_file_or_the_environment() {
        let (_dir, path) = config_file("label = \"gpu-pool\"\n");
        assert_eq!(
            Config::load(&path, true, &no_env).unwrap().label,
            "gpu-pool"
        );
        let env = env_of(&[("OPENRUNNER_LABEL", "edge")]);
        assert_eq!(Config::load(&path, true, &env).unwrap().label, "edge");
    }

    #[test]
    fn a_label_that_is_not_one_label_is_refused() {
        // A comma would split it into two labels; GitHub takes 256 UTF-16
        // units; an empty or padded value is not what a configure keeps.
        let long = "\u{1F600}".repeat(129);
        for bad in ["", "a,b", " a", "a ", ",", long.as_str()] {
            let env = env_of(&[("OPENRUNNER_LABEL", bad)]);
            let dir = tempfile::tempdir().unwrap();
            let result = Config::load(&dir.path().join("config.toml"), false, &env);
            assert!(
                matches!(result, Err(ConfigError::Invalid { key: "label", .. })),
                "{bad:?}"
            );
        }
        let longest = "x".repeat(256);
        let env = env_of(&[("OPENRUNNER_LABEL", longest.as_str())]);
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(&dir.path().join("config.toml"), false, &env).unwrap();
        assert_eq!(config.label, longest);
    }

    #[test]
    fn a_missing_required_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = Config::load(&dir.path().join("config.toml"), true, &no_env).unwrap_err();
        assert!(matches!(err, ConfigError::File(FileError::Io { .. })));
    }

    #[test]
    fn file_values_are_read() {
        let data_dir = absolute("/srv/openrunner");
        let (_dir, path) = config_file(&format!(
            "data_dir = \"{data_dir}\"\nreported_version = \"3.1.0\"\nlog_level = \"debug\"\n"
        ));
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.data_dir, PathBuf::from(data_dir));
        assert_eq!(config.reported_version, "3.1.0");
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn environment_variables_win_over_the_file() {
        let (_dir, path) = config_file("data_dir = \"/srv/openrunner\"\nlog_level = \"debug\"\n");
        let data_dir = absolute("/data/openrunner");
        let env = env_of(&[
            ("OPENRUNNER_DATA_DIR", &data_dir),
            ("OPENRUNNER_REPORTED_VERSION", "3.2.0"),
        ]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.data_dir, PathBuf::from(data_dir));
        assert_eq!(config.reported_version, "3.2.0");
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn an_unknown_key_is_ignored() {
        let (_dir, path) = config_file("data_dri = \"/srv/openrunner\"\nlog_level = \"debug\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.data_dir, default_data_dir());
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn a_relative_data_dir_is_refused() {
        let (_dir, path) = config_file("data_dir = \"openrunner\"\n");
        let err = Config::load(&path, true, &no_env).unwrap_err();
        assert!(
            err.to_string()
                .contains("data_dir: must be an absolute path"),
            "{err}"
        );
    }

    #[test]
    fn a_bad_value_in_the_environment_names_the_variable() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_of(&[("OPENRUNNER_LOG_LEVEL", "verbose")]);
        let err = Config::load(&dir.path().join("config.toml"), false, &env).unwrap_err();
        assert_eq!(
            err.to_string(),
            "environment variable OPENRUNNER_LOG_LEVEL: log_level: must be error, warn, info, debug or trace"
        );
    }

    #[test]
    fn the_log_format_is_text_or_json_and_nothing_else() {
        let (_dir, path) = config_file("log_format = \"json\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.log_format, LogFormat::Json);
        let env = env_of(&[("OPENRUNNER_LOG_FORMAT", "text")]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.log_format, LogFormat::Text);
        for bad in ["", "JSON", "json ", "logfmt"] {
            let env = env_of(&[("OPENRUNNER_LOG_FORMAT", bad)]);
            let error = Config::load(&path, true, &env).unwrap_err();
            assert_eq!(error.key(), Some("log_format"), "{bad:?}");
        }
    }

    /// The registrations of the GitHub App follow its repositories unless
    /// the owner turns that off, in the file or with the variable.
    #[test]
    fn github_app_sync_is_on_until_it_is_turned_off() {
        let (_dir, path) = config_file("");
        assert!(Config::load(&path, true, &no_env).unwrap().github_app_sync);
        let env = env_of(&[("OPENRUNNER_GITHUB_APP_SYNC", "false")]);
        assert!(!Config::load(&path, true, &env).unwrap().github_app_sync);
        let (_dir, path) = config_file("github_app_sync = false\n");
        assert!(!Config::load(&path, true, &no_env).unwrap().github_app_sync);
        let env = env_of(&[("OPENRUNNER_GITHUB_APP_SYNC", "true")]);
        assert!(Config::load(&path, true, &env).unwrap().github_app_sync);
        for bad in ["", "0", "no", "False", "off"] {
            let env = env_of(&[("OPENRUNNER_GITHUB_APP_SYNC", bad)]);
            let error = Config::load(&path, true, &env).unwrap_err();
            assert_eq!(error.key(), Some("github_app_sync"), "{bad:?}");
        }
    }

    /// A text that only looks like a yes must not turn it on or off unseen.
    #[test]
    fn auto_update_is_true_or_false_and_nothing_else() {
        let (_dir, path) = config_file("auto_update = true\n");
        assert!(Config::load(&path, true, &no_env).unwrap().auto_update);
        for (value, is_on) in [("false", false), ("true", true)] {
            let env = env_of(&[("OPENRUNNER_AUTO_UPDATE", value)]);
            let config = Config::load(&path, true, &env).unwrap();
            assert_eq!(config.auto_update, is_on);
        }
        for bad in ["", "1", "yes", "True", "true "] {
            let env = env_of(&[("OPENRUNNER_AUTO_UPDATE", bad)]);
            let error = Config::load(&path, true, &env).unwrap_err();
            assert_eq!(error.key(), Some("auto_update"), "{bad:?}");
        }
        for bad in ["\"true\"", "1", "[true]"] {
            let (_dir, path) = config_file(&format!("auto_update = {bad}\n"));
            let error = Config::load(&path, true, &no_env).unwrap_err();
            assert!(error.to_string().contains("auto_update"), "{error}");
        }
    }

    /// The log and a collector get this error; the wrong line may hold the
    /// hash of a password.
    #[test]
    fn an_error_in_the_file_tells_the_place_and_not_the_content() {
        for wrong in [
            "web_admin_password_hash = hash-value",
            "web_admin_password_hash = \"hash-value",
            "web_admin_password_hash = \"hash-value\" x",
            "web_admin_password_hash = [\"hash-value\"]",
            "history_max_days = \"hash-value\"",
        ] {
            let (_dir, path) = config_file(&format!("label = \"a\"\n{wrong}\n"));
            let error = Config::load(&path, true, &no_env).unwrap_err().to_string();
            assert!(error.contains("config.toml"), "{error}");
            assert!(error.contains("line 2"), "{error}");
            assert!(!error.contains("hash-value"), "{error}");
            assert_eq!(error.lines().count(), 1, "{error}");
        }
        // A password in place of its hash; the key alone tells what is wrong.
        let (_dir, path) = config_file("web_admin_password_hash = 73915\n");
        let error = Config::load(&path, true, &no_env).unwrap_err().to_string();
        assert!(error.contains("web_admin_password_hash"), "{error}");
        assert!(!error.contains("73915"), "{error}");
    }

    #[test]
    fn a_reported_version_that_could_change_the_query_is_refused() {
        for bad in ["3.0", "3.0.0&os=x", "3.0.0.1", "v3.0.0", "3..0", ""] {
            let env = env_of(&[("OPENRUNNER_REPORTED_VERSION", bad)]);
            let dir = tempfile::tempdir().unwrap();
            let result = Config::load(&dir.path().join("config.toml"), false, &env);
            assert!(result.is_err(), "{bad}");
        }
    }

    #[test]
    fn a_file_that_is_not_toml_is_refused() {
        let (_dir, path) = config_file("data_dir = \n");
        assert!(matches!(
            Config::load(&path, true, &no_env),
            Err(ConfigError::Toml { .. })
        ));
    }

    #[test]
    fn fork_pull_requests_disabled_reads_toml_env_and_rejects_bad_names() {
        let (_dir, path) = config_file("fork_pull_requests_disabled = [\"reg-a\", \"reg.b\"]\n");
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid toml config");
        };
        assert_eq!(
            cfg.fork_pull_requests_disabled,
            vec!["reg-a".to_owned(), "reg.b".to_owned()]
        );

        let env = env_of(&[("OPENRUNNER_FORK_PULL_REQUESTS_DISABLED", "one,two")]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env override");
        };
        assert_eq!(
            cfg_env.fork_pull_requests_disabled,
            vec!["one".to_owned(), "two".to_owned()]
        );

        let clear = env_of(&[("OPENRUNNER_FORK_PULL_REQUESTS_DISABLED", "")]);
        let Ok(cfg_clear) = Config::load(&path, true, &clear) else {
            panic!("empty env clears list");
        };
        assert_eq!(cfg_clear.fork_pull_requests_disabled, Vec::<String>::new());

        for bad in ["a,,b", " a", "../x", "."] {
            let bad_env = env_of(&[("OPENRUNNER_FORK_PULL_REQUESTS_DISABLED", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "fork_pull_requests_disabled",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }

        let (_bad_dir, bad_path) = config_file("fork_pull_requests_disabled = [\"ok\", \"\"]\n");
        assert!(matches!(
            Config::load(&bad_path, true, &no_env),
            Err(ConfigError::Invalid {
                key: "fork_pull_requests_disabled",
                ..
            })
        ));
    }

    #[test]
    fn cache_max_size_reads_toml_env_and_refuses_invalid_values() {
        let (_dir, path) = config_file("cache_max_size = \"512MB\"\n");
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid string cache_max_size");
        };
        assert_eq!(cfg.cache_max_size, 512 * 1024 * 1024);

        let (_dir2, int_path) = config_file("cache_max_size = 2048\n");
        let Ok(cfg_int) = Config::load(&int_path, true, &no_env) else {
            panic!("valid int cache_max_size");
        };
        assert_eq!(cfg_int.cache_max_size, 2048);

        let env = env_of(&[("OPENRUNNER_CACHE_MAX_SIZE", "2GiB")]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env cache_max_size");
        };
        assert_eq!(cfg_env.cache_max_size, 2 * 1024 * 1024 * 1024);

        for bad in ["", "-5", "10XB", "99999999999999999999GB", "1.5GB"] {
            let bad_env = env_of(&[("OPENRUNNER_CACHE_MAX_SIZE", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "cache_max_size",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }

        let (_bad_dir, bad_toml) = config_file("cache_max_size = -1\n");
        assert!(matches!(
            Config::load(&bad_toml, true, &no_env),
            Err(ConfigError::Invalid {
                key: "cache_max_size",
                ..
            })
        ));
    }

    fn limits(days: u64, max_bytes: u64) -> Limits {
        Limits {
            max_age: Duration::from_secs(days * 24 * 60 * 60),
            max_bytes,
        }
    }

    #[test]
    fn the_history_limits_come_from_the_file_or_the_environment() {
        let (_dir, path) = config_file("history_max_days = 7\nhistory_max_size = \"1GB\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.history, limits(7, 1024 * 1024 * 1024));
        let env = env_of(&[
            ("OPENRUNNER_HISTORY_MAX_DAYS", "36500"),
            ("OPENRUNNER_HISTORY_MAX_SIZE", "2048"),
        ]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.history, limits(36_500, 2048));
    }

    #[test]
    fn a_history_limit_that_is_no_limit_is_refused() {
        let names_key = |error: &ConfigError, key: &str| error.to_string().contains(key);
        for (key, value) in [
            ("history_max_days", "0"),
            ("history_max_days", "-1"),
            ("history_max_days", "36501"),
            ("history_max_days", "99999999999999999999"),
            ("history_max_days", "1.5"),
            ("history_max_days", "\"7\""),
            ("history_max_size", "-1"),
            ("history_max_size", "\"5XB\""),
            ("history_max_size", "true"),
        ] {
            let (_dir, path) = config_file(&format!("{key} = {value}\n"));
            let error = Config::load(&path, true, &no_env).unwrap_err();
            assert!(names_key(&error, key), "{value}: {error}");
        }
        let dir = tempfile::tempdir().unwrap();
        for (name, value) in [
            ("OPENRUNNER_HISTORY_MAX_DAYS", ""),
            ("OPENRUNNER_HISTORY_MAX_DAYS", "0"),
            ("OPENRUNNER_HISTORY_MAX_DAYS", "7 days"),
            ("OPENRUNNER_HISTORY_MAX_SIZE", ""),
            ("OPENRUNNER_HISTORY_MAX_SIZE", "-5"),
        ] {
            let env = env_of(&[(name, value)]);
            let error = Config::load(&dir.path().join("config.toml"), false, &env).unwrap_err();
            assert!(names_key(&error, name), "{value}: {error}");
        }
    }

    #[test]
    fn registration_limits_reads_toml_env_and_refuses_invalid_values() {
        let (_dir, path) = config_file(
            "[registrations.p88-1]\ncpus = 1.5\nmemory = \"512m\"\n[registrations.\"p88.2\"]\ncpus = \"2\"\n",
        );
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid toml registration limits");
        };
        assert_eq!(
            cfg.registration_limits.get("p88-1"),
            Some(&ResourceLimits {
                cpus: Some("1.5".to_owned()),
                memory: Some("512m".to_owned()),
            })
        );
        assert_eq!(
            cfg.registration_limits.get("p88.2"),
            Some(&ResourceLimits {
                cpus: Some("2".to_owned()),
                memory: None,
            })
        );

        let env = env_of(&[(
            "OPENRUNNER_REGISTRATION_LIMITS",
            "p88-1:cpus=2;memory=2g,p88-2:memory=512m",
        )]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env registration limits");
        };
        assert_eq!(cfg_env.registration_limits.len(), 2);
        assert_eq!(
            cfg_env.registration_limits.get("p88-1"),
            Some(&ResourceLimits {
                cpus: Some("2".to_owned()),
                memory: Some("2g".to_owned()),
            })
        );

        let clear = env_of(&[("OPENRUNNER_REGISTRATION_LIMITS", "")]);
        let Ok(cfg_clear) = Config::load(&path, true, &clear) else {
            panic!("empty env clears registration limits");
        };
        assert!(cfg_clear.registration_limits.is_empty());

        for bad in [
            "p88-1",
            "../x:cpus=1",
            "p88-1:cpus=0",
            "p88-1:cpus=-1",
            "p88-1:cpus=NaN",
            "p88-1:cpus=1 --privileged",
            "p88-1:memory=0",
            "p88-1:memory=512x",
            "p88-1:disk=10g",
            "p88-1:cpus=1,p88-1:cpus=2",
        ] {
            let bad_env = env_of(&[("OPENRUNNER_REGISTRATION_LIMITS", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "registration_limits",
                        ..
                    })
                ),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn metrics_listen_reads_toml_env_and_refuses_invalid_values() {
        let (_dir, path) = config_file("metrics_listen = \"127.0.0.1:9090\"\n");
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid metrics_listen in toml");
        };
        assert_eq!(
            cfg.metrics_listen,
            "127.0.0.1:9090".parse::<SocketAddr>().ok()
        );

        let ipv6_env = env_of(&[("OPENRUNNER_METRICS_LISTEN", "[::1]:9100")]);
        let Ok(cfg_ipv6) = Config::load(&path, true, &ipv6_env) else {
            panic!("valid ipv6 metrics_listen in env");
        };
        assert_eq!(
            cfg_ipv6.metrics_listen,
            "[::1]:9100".parse::<SocketAddr>().ok()
        );

        let clear = env_of(&[("OPENRUNNER_METRICS_LISTEN", "")]);
        let Ok(cfg_clear) = Config::load(&path, true, &clear) else {
            panic!("empty env disables metrics_listen");
        };
        assert_eq!(cfg_clear.metrics_listen, None);

        for bad in [
            "localhost:9090",
            "127.0.0.1",
            "127.0.0.1:99999",
            " 127.0.0.1:9090",
            "127.0.0.1:9090\n",
            "not-an-address",
        ] {
            let bad_env = env_of(&[("OPENRUNNER_METRICS_LISTEN", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "metrics_listen",
                        ..
                    })
                ),
                "expected refusal for {bad:?}"
            );
        }
    }

    /// Computed with the PBKDF2 of the Python standard library.
    const HASH: &str = "pbkdf2-sha256:600000:AAECAwQFBgcICQoLDA0ODw==:7xdxRO7JQgy8EJPSqLNEqSvFBtDU7JwCjdGfgyTYweY=";

    const TOKEN_HASH: &str = "sha256:mZ9kKANZb0mFgvcd4q50/9IzoPTEwkJm0PwjrJn8l/c=";

    #[test]
    fn the_web_settings_come_from_the_file_or_the_environment() {
        let (_dir, path) = config_file(&format!(
            "web_listen = \"127.0.0.1:8090\"\nweb_url = \"https://Runner.example.com:443/\"\nweb_admin_user = \"admin\"\nweb_admin_password_hash = \"{HASH}\"\n",
        ));
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.web_listen, "127.0.0.1:8090".parse().ok());
        assert_eq!(
            config.web_url.as_deref(),
            Some("https://runner.example.com")
        );
        let credentials = config.credentials().unwrap();
        assert_eq!(credentials.user, "admin");
        assert_eq!(credentials.password.to_string(), HASH);
        config.check_serving().unwrap();

        let env = env_of(&[
            ("OPENRUNNER_WEB_LISTEN", "[::1]:8091"),
            ("OPENRUNNER_WEB_URL", "https://runner.example.com:8443"),
            ("OPENRUNNER_WEB_ADMIN_USER", "owner"),
            ("OPENRUNNER_WEB_ADMIN_PASSWORD_HASH", ""),
        ]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.web_listen, "[::1]:8091".parse().ok());
        assert_eq!(
            config.web_url.as_deref(),
            Some("https://runner.example.com:8443")
        );
        assert_eq!(config.web_admin_user.as_deref(), Some("owner"));
        assert_eq!(config.web_admin_password_hash, None);
    }

    #[test]
    fn a_web_setting_that_opens_the_host_or_is_no_address_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (name, value) in [
            ("OPENRUNNER_WEB_LISTEN", "0.0.0.0:8090"),
            ("OPENRUNNER_WEB_LISTEN", "192.0.2.1:8090"),
            ("OPENRUNNER_WEB_LISTEN", "[::]:8090"),
            ("OPENRUNNER_WEB_LISTEN", "localhost:8090"),
            ("OPENRUNNER_WEB_LISTEN", "127.0.0.1"),
            ("OPENRUNNER_WEB_URL", "http://runner.example.com"),
            ("OPENRUNNER_WEB_URL", "runner.example.com"),
            ("OPENRUNNER_WEB_URL", "https://runner.example.com/ui"),
            ("OPENRUNNER_WEB_URL", "https://runner.example.com?x=1"),
            ("OPENRUNNER_WEB_URL", "https://runner.example.com/#x"),
            ("OPENRUNNER_WEB_URL", "https://user@runner.example.com"),
            ("OPENRUNNER_WEB_ADMIN_USER", "ad\nmin"),
            ("OPENRUNNER_WEB_ADMIN_PASSWORD_HASH", "a plain password"),
            ("OPENRUNNER_WEB_ADMIN_PASSWORD_HASH", TOKEN_HASH),
            ("OPENRUNNER_MCP_TOKEN_HASH", "a plain password"),
            ("OPENRUNNER_MCP_TOKEN_HASH", HASH),
        ] {
            let env = env_of(&[(name, value)]);
            let error = Config::load(&dir.path().join("config.toml"), false, &env).unwrap_err();
            assert!(error.to_string().contains(name), "{value}: {error}");
            assert!(!error.to_string().contains("plain password"), "{error}");
        }
    }

    #[test]
    fn the_hash_of_the_mcp_token_comes_from_the_file_or_the_environment() {
        let (_dir, path) = config_file(&format!("mcp_token_hash = \"{TOKEN_HASH}\"\n"));
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.mcp_token_hash.unwrap().to_string(), TOKEN_HASH);
        let env = env_of(&[("OPENRUNNER_MCP_TOKEN_HASH", "")]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.mcp_token_hash, None);
    }

    /// The hashes are made by commands that read no settings, but the others
    /// must not stop either while a hash is still missing.
    #[test]
    fn an_address_without_a_login_and_a_token_stops_only_a_process_that_serves() {
        let dir = tempfile::tempdir().unwrap();
        let load = |pairs: &[(&str, &str)]| {
            Config::load(&dir.path().join("config.toml"), false, &env_of(pairs)).unwrap()
        };
        let listen = ("OPENRUNNER_WEB_LISTEN", "127.0.0.1:8090");
        let user = ("OPENRUNNER_WEB_ADMIN_USER", "admin");
        let hash = ("OPENRUNNER_WEB_ADMIN_PASSWORD_HASH", HASH);
        for incomplete in [vec![listen], vec![listen, user], vec![listen, hash]] {
            let error = load(&incomplete).check_serving().unwrap_err();
            assert!(matches!(error, ConfigError::NoLogin), "{incomplete:?}");
        }
        let token = ("OPENRUNNER_MCP_TOKEN_HASH", TOKEN_HASH);
        for complete in [
            vec![],
            vec![user],
            vec![hash],
            vec![listen, user, hash],
            vec![listen, token],
            vec![listen, user, token],
        ] {
            load(&complete).check_serving().unwrap();
        }
    }

    #[test]
    fn update_url_and_bin_link_read_toml_env_and_refuse_invalid_values() {
        let (in_file, in_env) = (absolute("/opt/bin/openrunner"), absolute("/srv/bin/or"));
        let (_dir, path) = config_file(&format!(
            "update_url = \"https://example.test/releases/\"\nbin_link = \"{in_file}\"\n"
        ));
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid update settings");
        };
        assert_eq!(cfg.update_url, "https://example.test/releases");
        assert_eq!(cfg.bin_link, PathBuf::from(in_file));

        let env = env_of(&[
            ("OPENRUNNER_UPDATE_URL", "https://mirror.example/rel"),
            ("OPENRUNNER_BIN_LINK", &in_env),
        ]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env update settings");
        };
        assert_eq!(cfg_env.update_url, "https://mirror.example/rel");
        assert_eq!(cfg_env.bin_link, PathBuf::from(in_env));

        for bad_url in [
            "",
            "http://example.test/releases",
            " https://example.test/releases",
            "https://example.test/releases?x=1",
            "https://example.test/releases#frag",
            "not-a-url",
        ] {
            let bad = env_of(&[("OPENRUNNER_UPDATE_URL", bad_url)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad),
                    Err(ConfigError::Invalid {
                        key: "update_url",
                        ..
                    })
                ),
                "{bad_url:?}"
            );
        }

        for bad_link in ["", "/", "relative/openrunner", "/usr/local/bin/", "/a\nb"] {
            let bad = env_of(&[("OPENRUNNER_BIN_LINK", bad_link)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad),
                    Err(ConfigError::Invalid {
                        key: "bin_link",
                        ..
                    })
                ),
                "{bad_link:?}"
            );
        }
    }

    #[test]
    fn execution_mode_reads_toml_env_and_refuses_invalid_values() {
        let (_dir, path) = config_file("execution_mode = \"container\"\n");
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid toml execution_mode");
        };
        assert_eq!(cfg.execution_mode, ExecutionPolicy::Container);

        let env = env_of(&[("OPENRUNNER_EXECUTION_MODE", "host")]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env execution_mode");
        };
        assert_eq!(cfg_env.execution_mode, ExecutionPolicy::Host);

        for bad in ["", "AUTO", "docker", "native"] {
            let bad_env = env_of(&[("OPENRUNNER_EXECUTION_MODE", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "execution_mode",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn registration_execution_modes_reads_toml_env_and_refuses_invalid_values() {
        let (_dir, path) = config_file(
            "[registrations.mac-host]\nexecution_mode = \"host\"\n[registrations.mac-ctr]\ncpus = 2\nexecution_mode = \"container\"\n",
        );
        let Ok(cfg) = Config::load(&path, true, &no_env) else {
            panic!("valid per-registration execution_mode");
        };
        assert_eq!(
            cfg.registration_execution_modes.get("mac-host"),
            Some(&ExecutionPolicy::Host)
        );
        assert_eq!(
            cfg.registration_execution_modes.get("mac-ctr"),
            Some(&ExecutionPolicy::Container)
        );
        assert_eq!(
            cfg.registration_limits
                .get("mac-ctr")
                .and_then(|l| l.cpus.as_deref()),
            Some("2")
        );

        let env = env_of(&[(
            "OPENRUNNER_REGISTRATION_EXECUTION_MODES",
            "mac-host=auto,other=container",
        )]);
        let Ok(cfg_env) = Config::load(&path, true, &env) else {
            panic!("valid env registration execution modes");
        };
        assert_eq!(cfg_env.registration_execution_modes.len(), 2);
        assert_eq!(
            cfg_env.registration_execution_modes.get("mac-host"),
            Some(&ExecutionPolicy::Auto)
        );
        assert_eq!(
            cfg_env.registration_execution_modes.get("other"),
            Some(&ExecutionPolicy::Container)
        );

        let clear = env_of(&[("OPENRUNNER_REGISTRATION_EXECUTION_MODES", "")]);
        let Ok(cfg_clear) = Config::load(&path, true, &clear) else {
            panic!("empty env clears registration execution modes");
        };
        assert!(cfg_clear.registration_execution_modes.is_empty());

        for bad in [
            "mac-host",
            "../x=host",
            "mac-host=native",
            "mac-host=host,mac-host=auto",
        ] {
            let bad_env = env_of(&[("OPENRUNNER_REGISTRATION_EXECUTION_MODES", bad)]);
            assert!(
                matches!(
                    Config::load(&path, true, &bad_env),
                    Err(ConfigError::Invalid {
                        key: "registration_execution_modes",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_variables_of_a_registration_come_from_the_file_or_the_environment() {
        const NAME: &str = "OPENRUNNER_REGISTRATION_EXTRA_ENV";
        let read = |text: &str, env: &[(&str, &str)]| {
            Config::parse(text, Path::new("config.toml"), &env_of(env))
        };
        let file = "[registrations.repo-a]\ncpus = 1\n[registrations.repo-a.extra_env]\nPATHS = \"/a:/b,c;d=e\"\nLANG = \"\"\n[registrations.repo-b.extra_env]\n";
        let pairs = [("LANG", ""), ("PATHS", "/a:/b,c;d=e")];
        let pairs = pairs.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let expected = BTreeMap::from([("repo-a".to_owned(), BTreeMap::from(pairs))]);
        let config = read(file, &[]).unwrap();
        assert_eq!(config.registration_extra_env, expected);

        let json = r#"{"repo-a":{"PATHS":"/a:/b,c;d=e","LANG":""},"repo-b":{}}"#;
        let config = read("", &[(NAME, json)]).unwrap();
        assert_eq!(config.registration_extra_env, expected);
        // The variable replaces what the file has.
        let config = read(file, &[(NAME, "")]).unwrap();
        assert_eq!(config.registration_extra_env, BTreeMap::new());

        for bad in [
            "s3cret",
            r#"["s3cret"]"#,
            r#"{"a":{"X":["s3cret"]}}"#,
            r#"{"../a":{"X":"s3cret"}}"#,
            r#"{"a":{"":"s3cret"}}"#,
            r#"{"a":{"X=Y":"s3cret"}}"#,
            r#"{"a":{"X\u0000":"s3cret"}}"#,
            r#"{"a":{"X":"s3cret\u0000"}}"#,
            r#"{"a":{"X":"s3cret\nY=1"}}"#,
        ] {
            let error = read("", &[(NAME, bad)]).unwrap_err();
            assert_eq!(error.key(), Some("registration_extra_env"), "{bad}");
            assert!(!error.to_string().contains("s3cret"), "{error}");
        }
        for bad in ["X = [\"s3cret\"]", "\"X=Y\" = \"s3cret\"", "X = 7531"] {
            let text = format!("[registrations.a.extra_env]\n{bad}\n");
            let error = read(&text, &[]).unwrap_err().to_string();
            assert!(!error.contains("s3cret"), "{error}");
            assert!(!error.contains("7531"), "{error}");
        }
    }

    #[test]
    fn the_cache_server_of_a_registration_comes_from_the_file_or_the_environment() {
        const NAME: &str = "OPENRUNNER_REGISTRATION_CACHE_SERVERS";
        let read = |text: &str, env: &[(&str, &str)]| {
            Config::parse(text, Path::new("config.toml"), &env_of(env))
        };
        let file = "cache_server = true\n[registrations.repo-a]\ncache_server = false\n[registrations.repo-b]\ncpus = 1\n";
        let own = |entries: &[(&str, bool)]| -> BTreeMap<String, bool> {
            let entries = entries.iter();
            entries
                .map(|(name, is_on)| ((*name).to_owned(), *is_on))
                .collect()
        };
        let config = read(file, &[]).unwrap();
        assert!(config.cache_server);
        assert_eq!(config.registration_cache_servers, own(&[("repo-a", false)]));
        let env = [
            (NAME, "repo-b=true,repo-c=false"),
            ("OPENRUNNER_CACHE_SERVER", "false"),
            ("OPENRUNNER_CACHE_SERVER_MAX_SIZE", "1GB"),
        ];
        let config = read(file, &env).unwrap();
        assert!(!config.cache_server);
        assert_eq!(config.cache_server_max_size, 1024 * 1024 * 1024);
        let expected = own(&[("repo-b", true), ("repo-c", false)]);
        assert_eq!(config.registration_cache_servers, expected);
        let config = read(file, &[(NAME, "")]).unwrap();
        assert_eq!(config.registration_cache_servers, own(&[]));
        for bad in ["repo-a", "../x=true", "repo-a=yes", "a=true,a=false"] {
            let error = read(file, &[(NAME, bad)]).unwrap_err();
            assert_eq!(error.key(), Some("registration_cache_servers"), "{bad}");
        }
        for (key, bad) in [
            ("OPENRUNNER_CACHE_SERVER", "maybe"),
            ("OPENRUNNER_CACHE_SERVER_MAX_SIZE", "-1"),
        ] {
            assert!(read(file, &[(key, bad)]).is_err(), "{key}");
        }
    }
}
