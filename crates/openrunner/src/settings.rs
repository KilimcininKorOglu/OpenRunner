//! The settings of the config file as data: when a change of each one holds,
//! and how the admin of a serving process reads and changes them. A change
//! keeps the comments and the order of the file, and it is written only when
//! the service could start with it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, oneshot};
use toml_edit::{Array, DocumentMut, Item, RawString, Table, TableLike, Value};

use crate::app::lookup;
use crate::config::{
    Config, ConfigError, ExecutionPolicy, LogFormat, LogLevel, Variables, env_name, read_file,
};
use crate::files::{self, FileError, MAX_FILE_BYTES};
use crate::restart::{StartCheck, StartError};

/// How long an answer waits for the change to be in use. The process takes
/// it later too.
const RELOAD_LIMIT: Duration = Duration::from_secs(5);

/// When a changed setting holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Applies {
    /// For the jobs that start after the change.
    NewJobs,
    AtOnce,
    /// After a restart of the service.
    Restart,
    /// For the next command that reads it.
    NextCommand,
}

/// What a setting holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    /// One of these texts.
    Choice(&'static [&'static str]),
    /// A byte count with a unit.
    Size,
    /// A whole number of days.
    Days,
    /// A whole number; zero is no limit.
    Count,
    /// On or off.
    Switch,
    /// Names of registrations.
    Names,
}

impl Kind {
    /// `value` as the file holds it; none for a value of another type.
    fn written(self, value: &Json) -> Option<Value> {
        match self {
            Self::Text | Self::Choice(_) | Self::Size => value.as_str().map(Value::from),
            Self::Days | Self::Count => value.as_i64().map(Value::from),
            Self::Switch => value.as_bool().map(Value::from),
            Self::Names => {
                let names = value.as_array()?.iter().map(Json::as_str);
                names.collect::<Option<Array>>().map(Value::from)
            }
        }
    }

    /// The value that `text` stands for on a command line; names have a
    /// comma between them. None for a text of another type.
    fn of_text(self, text: &str) -> Option<Json> {
        match self {
            Self::Text | Self::Choice(_) | Self::Size => Some(json!(text)),
            Self::Days | Self::Count => text.parse::<i64>().ok().map(Json::from),
            Self::Switch => text.parse::<bool>().ok().map(Json::from),
            Self::Names if text.is_empty() => Some(json!([])),
            Self::Names => Some(text.split(',').collect()),
        }
    }
}

/// How the admin sees a setting.
struct Form {
    kind: Kind,
    show: fn(&Config) -> Json,
}

/// One setting of the file.
pub struct Setting {
    pub key: &'static str,
    applies: Applies,
    /// None for a setting that only an edit of the file changes, and for the
    /// registrations, which have more than one value each.
    form: Option<Form>,
    differs: fn(&Config, &Config) -> bool,
}

const fn shown(
    key: &'static str,
    applies: Applies,
    kind: Kind,
    show: fn(&Config) -> Json,
    differs: fn(&Config, &Config) -> bool,
) -> Setting {
    Setting {
        key,
        applies,
        form: Some(Form { kind, show }),
        differs,
    }
}

const fn hidden(
    key: &'static str,
    applies: Applies,
    differs: fn(&Config, &Config) -> bool,
) -> Setting {
    Setting {
        key,
        applies,
        form: None,
        differs,
    }
}

/// Every setting.
pub const SETTINGS: [Setting; 26] = [
    shown(
        "default_image",
        Applies::NewJobs,
        Kind::Text,
        |config| json!(config.default_image),
        |old, new| old.default_image != new.default_image,
    ),
    shown(
        "execution_mode",
        Applies::NewJobs,
        Kind::Choice(&ExecutionPolicy::NAMES),
        |config| json!(config.execution_mode.name()),
        |old, new| old.execution_mode != new.execution_mode,
    ),
    shown(
        FORK_PULL_REQUESTS,
        Applies::NewJobs,
        Kind::Names,
        |config| json!(config.fork_pull_requests_disabled),
        |old, new| old.fork_pull_requests_disabled != new.fork_pull_requests_disabled,
    ),
    shown(
        "cache_max_size",
        Applies::NewJobs,
        Kind::Size,
        |config| json!(size_text(config.cache_max_size)),
        |old, new| old.cache_max_size != new.cache_max_size,
    ),
    shown(
        "cache_server",
        Applies::NewJobs,
        Kind::Switch,
        |config| json!(config.cache_server),
        |old, new| old.cache_server != new.cache_server,
    ),
    shown(
        "cache_server_max_size",
        Applies::AtOnce,
        Kind::Size,
        |config| json!(size_text(config.cache_server_max_size)),
        |old, new| old.cache_server_max_size != new.cache_server_max_size,
    ),
    shown(
        "history_max_days",
        Applies::NewJobs,
        Kind::Days,
        |config| json!(config.history.max_age.as_secs() / Duration::from_hours(24).as_secs()),
        |old, new| old.history.max_age != new.history.max_age,
    ),
    shown(
        "history_max_size",
        Applies::NewJobs,
        Kind::Size,
        |config| json!(size_text(config.history.max_bytes)),
        |old, new| old.history.max_bytes != new.history.max_bytes,
    ),
    hidden(REGISTRATIONS, Applies::NewJobs, |old, new| {
        old.registration_limits != new.registration_limits
            || old.registration_execution_modes != new.registration_execution_modes
            || old.registration_cache_servers != new.registration_cache_servers
            || old.registration_extra_env != new.registration_extra_env
    }),
    shown(
        "max_concurrent_jobs",
        Applies::AtOnce,
        Kind::Count,
        |config| json!(config.gate.max_jobs),
        |old, new| old.gate.max_jobs != new.gate.max_jobs,
    ),
    shown(
        "min_free_disk",
        Applies::AtOnce,
        Kind::Size,
        |config| json!(size_text(config.gate.min_free_disk)),
        |old, new| old.gate.min_free_disk != new.gate.min_free_disk,
    ),
    shown(
        "log_level",
        Applies::AtOnce,
        Kind::Choice(&LogLevel::NAMES),
        |config| json!(config.log_level.name()),
        |old, new| old.log_level != new.log_level,
    ),
    shown(
        "log_format",
        Applies::AtOnce,
        Kind::Choice(&LogFormat::NAMES),
        |config| json!(config.log_format.name()),
        |old, new| old.log_format != new.log_format,
    ),
    shown(
        "web_url",
        Applies::AtOnce,
        Kind::Text,
        |config| json!(config.web_url.as_deref().unwrap_or_default()),
        |old, new| old.web_url != new.web_url,
    ),
    hidden("web_admin_user", Applies::AtOnce, |old, new| {
        old.web_admin_user != new.web_admin_user
    }),
    hidden("web_admin_password_hash", Applies::AtOnce, |old, new| {
        old.web_admin_password_hash != new.web_admin_password_hash
    }),
    hidden("mcp_token_hash", Applies::AtOnce, |old, new| {
        old.mcp_token_hash != new.mcp_token_hash
    }),
    shown(
        "data_dir",
        Applies::Restart,
        Kind::Text,
        |config| json!(config.data_dir.to_string_lossy()),
        |old, new| old.data_dir != new.data_dir,
    ),
    shown(
        "bin_link",
        Applies::Restart,
        Kind::Text,
        |config| json!(config.bin_link.to_string_lossy()),
        |old, new| old.bin_link != new.bin_link,
    ),
    shown(
        "metrics_listen",
        Applies::Restart,
        Kind::Text,
        |config| json!(address_text(config.metrics_listen)),
        |old, new| old.metrics_listen != new.metrics_listen,
    ),
    shown(
        "web_listen",
        Applies::Restart,
        Kind::Text,
        |config| json!(address_text(config.web_listen)),
        |old, new| old.web_listen != new.web_listen,
    ),
    shown(
        "reported_version",
        Applies::Restart,
        Kind::Text,
        |config| json!(config.reported_version),
        |old, new| old.reported_version != new.reported_version,
    ),
    shown(
        "label",
        Applies::NextCommand,
        Kind::Text,
        |config| json!(config.label),
        |old, new| old.label != new.label,
    ),
    shown(
        "auto_update",
        Applies::AtOnce,
        Kind::Switch,
        |config| json!(config.auto_update),
        |old, new| old.auto_update != new.auto_update,
    ),
    shown(
        "github_app_sync",
        Applies::AtOnce,
        Kind::Switch,
        |config| json!(config.github_app_sync),
        |old, new| old.github_app_sync != new.github_app_sync,
    ),
    shown(
        "update_url",
        Applies::AtOnce,
        Kind::Text,
        |config| json!(config.update_url),
        |old, new| old.update_url != new.update_url,
    ),
];

/// The table of the file with a table for each registration.
const REGISTRATIONS: &str = "registrations";

/// The setting with the names of the registrations that take no job of a
/// pull request from a fork.
const FORK_PULL_REQUESTS: &str = "fork_pull_requests_disabled";

/// The values a registration can have in the file, each with the setting
/// whose environment variable replaces it.
const REGISTRATION_FIELDS: [(&str, &str); 5] = [
    ("cpus", "registration_limits"),
    ("memory", "registration_limits"),
    ("execution_mode", "registration_execution_modes"),
    (CACHE_SERVER, "registration_cache_servers"),
    (EXTRA_ENV, "registration_extra_env"),
];

/// The one of them that is true or false in the file.
const CACHE_SERVER: &str = "cache_server";

/// The one of them that is a table in the file: environment variables. A
/// change and the view have it as text with a line `NAME=value` for each.
const EXTRA_ENV: &str = "extra_env";

fn address_text(address: Option<std::net::SocketAddr>) -> String {
    address.map_or_default(|address| address.to_string())
}

/// `bytes` in the largest unit that holds them as a whole number.
fn size_text(bytes: u64) -> String {
    let mut count = bytes;
    let mut units = ["B", "KB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    while count != 0 && count.is_multiple_of(1024) {
        let Some(larger) = units.next() else {
            break;
        };
        unit = larger;
        count /= 1024;
    }
    format!("{count}{unit}")
}

/// The settings that differ between `old` and `new` and hold when `applies`
/// tells.
#[must_use]
pub fn changed(old: &Config, new: &Config, applies: Applies) -> Vec<&'static str> {
    SETTINGS
        .iter()
        .filter(|setting| setting.applies == applies && (setting.differs)(old, new))
        .map(|setting| setting.key)
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("the config file cannot be used: {0}")]
    Unusable(ConfigError),
    #[error("the config file changed in between")]
    Changed,
    #[error("the directory of the config file cannot be written to")]
    ReadOnly,
    #[error("no such setting")]
    Unknown,
    #[error("{0}: an environment variable sets it")]
    Locked(&'static str),
    #[error("{0}: a value of another type is needed")]
    Type(&'static str),
    #[error(transparent)]
    Invalid(ConfigError),
    #[error("the service could not start with the change: {0}")]
    Start(#[from] StartError),
    #[error("the config file would be larger than {MAX_FILE_BYTES} bytes")]
    TooLarge,
    #[error(transparent)]
    File(#[from] FileError),
}

/// One setting as the admin sees it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingView {
    pub key: &'static str,
    pub kind: Kind,
    pub applies: Applies,
    pub value: Json,
    /// Whether an environment variable sets it, so that the file does not.
    pub locked: bool,
}

/// The values of one registration; one without a value has none of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RegistrationView {
    pub name: String,
    pub cpus: Option<String>,
    pub memory: Option<String>,
    pub execution_mode: Option<&'static str>,
    pub cache_server: Option<&'static str>,
    pub extra_env: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsView {
    /// Tells this content of the file from any other.
    pub revision: String,
    /// Whether the service can write the file.
    pub writable: bool,
    pub settings: Vec<SettingView>,
    pub registrations: Vec<RegistrationView>,
    /// The values of the registrations that an environment variable sets.
    pub registrations_locked: Vec<&'static str>,
    /// The settings whose values are in use only after a restart.
    pub needs_restart: Vec<&'static str>,
}

/// What the admin changes. What it does not name stays as it is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    /// The revision the change was made on.
    revision: String,
    #[serde(default)]
    settings: BTreeMap<String, Json>,
    /// For each registration its new values; none removes a value.
    #[serde(default)]
    registrations: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

/// The config file of a serving process, or of a command.
pub struct SettingsStore {
    path: PathBuf,
    /// Whether the process started with the file. Its loss is an error then,
    /// not a file without settings.
    from_file: bool,
    env: Vec<(String, String)>,
    /// The settings the process started with.
    started: Config,
    check: StartCheck,
    reload: mpsc::Sender<oneshot::Sender<()>>,
    save: fn(&Path, &[u8]) -> Result<(), FileError>,
}

impl SettingsStore {
    /// The file at `path` for a command that read `config` from it and from
    /// `env`. The file keeps its owner, since root may run the command.
    #[must_use]
    pub fn for_command(path: &Path, env: &[(String, String)], config: &Config) -> Self {
        let from_file = path.exists();
        let check = StartCheck::new(path, from_file, config, env);
        // The process that serves is another one.
        let (reload, _) = mpsc::channel(1);
        Self {
            save: files::write_private_for_owner,
            ..Self::new(path, from_file, env, config.clone(), check, reload)
        }
    }

    /// The file at `path` for the process that started with `started`, which
    /// it read from the file when `from_file` is true, and `env`. A change
    /// must pass `check`, and `reload` puts it in use.
    #[must_use]
    pub fn new(
        path: &Path,
        from_file: bool,
        env: &[(String, String)],
        started: Config,
        check: StartCheck,
        reload: mpsc::Sender<oneshot::Sender<()>>,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            from_file,
            env: env.to_vec(),
            started,
            check,
            reload,
            save: files::write_private,
        }
    }

    /// The settings of the file, with the registrations `names` beside the
    /// ones it has values for.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds a wrong value.
    pub fn view(&self, names: Vec<String>) -> Result<SettingsView, SettingsError> {
        let path = self.file();
        let text = self.read(&path)?;
        let config = self.parse(&text).map_err(SettingsError::Unusable)?;
        let locked = REGISTRATION_FIELDS
            .iter()
            .filter(|(_, setting)| self.is_locked(setting))
            .map(|(field, _)| *field)
            .collect();
        Ok(SettingsView {
            revision: revision(&text),
            writable: is_writable(&path),
            settings: self.settings_of(&config),
            registrations: registrations_of(&config, names),
            registrations_locked: locked,
            needs_restart: changed(&self.started, &config, Applies::Restart),
        })
    }

    /// What the file and the environment set now.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds a wrong value.
    pub fn current(&self) -> Result<Config, SettingsError> {
        let text = self.read(&self.file())?;
        self.parse(&text).map_err(SettingsError::Unusable)
    }

    /// Sets `key` to the value that `text` stands for, for the registration
    /// named or else for the process, and writes the file. An empty text
    /// removes the own value of a registration.
    ///
    /// # Errors
    ///
    /// Fails as [`SettingsStore::change`] does.
    pub fn set(
        &self,
        key: &str,
        text: &str,
        registration: Option<&str>,
    ) -> Result<(), SettingsError> {
        let mut change = SettingsChange {
            revision: revision(&self.read(&self.file())?),
            settings: BTreeMap::new(),
            registrations: BTreeMap::new(),
        };
        if let Some(name) = registration {
            let value = Some(text.to_owned()).filter(|text| !text.is_empty());
            let values = BTreeMap::from([(key.to_owned(), value)]);
            change.registrations.insert(name.to_owned(), values);
        } else {
            let (key, _, form) = shown_setting(key)?;
            let value = form.kind.of_text(text).ok_or(SettingsError::Type(key))?;
            change.settings.insert(key.to_owned(), value);
        }
        self.write(&change)
    }

    /// Writes `change` to the file and puts it in use.
    ///
    /// # Errors
    ///
    /// Fails when the change is not allowed, the service could not start
    /// with it or the file cannot be written; the file is unchanged then.
    pub async fn change(&self, change: &SettingsChange) -> Result<(), SettingsError> {
        self.write(change)?;
        self.reload().await;
        Ok(())
    }

    /// Puts what changed on disk in use, the registrations too. A reload
    /// that takes longer goes on without this request, and the process takes
    /// a change without a request too.
    pub async fn reload(&self) {
        let reloaded = async {
            let (done, reloaded) = oneshot::channel();
            if self.reload.send(done).await.is_ok() {
                reloaded.await.ok();
            }
        };
        tokio::time::timeout(RELOAD_LIMIT, reloaded).await.ok();
    }

    /// Removes the values of the registration `name` from the file and tells
    /// whether it had any. The rest of the file stays, and so does what an
    /// environment variable sets.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be used or written; it is unchanged then.
    pub fn forget(&self, name: &str) -> Result<bool, SettingsError> {
        let path = self.file();
        let text = self.read(&path)?;
        self.parse(&text).map_err(SettingsError::Unusable)?;
        let mut document = document(&text)?;
        let had_values = remove_registration(&mut document, name);
        let was_listed = document
            .get_mut(FORK_PULL_REQUESTS)
            .and_then(Item::as_array_mut)
            .is_some_and(|names| remove_name(names, name));
        if !had_values && !was_listed {
            return Ok(false);
        }
        if !is_writable(&path) {
            return Err(SettingsError::ReadOnly);
        }
        (self.save)(&path, document.to_string().as_bytes())?;
        Ok(true)
    }

    /// Has no point where another change could come between the read and the
    /// write.
    fn write(&self, change: &SettingsChange) -> Result<(), SettingsError> {
        let path = self.file();
        let text = self.read(&path)?;
        if revision(&text) != change.revision {
            return Err(SettingsError::Changed);
        }
        if !is_writable(&path) {
            return Err(SettingsError::ReadOnly);
        }
        let next = self.edited(&text, change)?;
        if next.len() as u64 > MAX_FILE_BYTES {
            return Err(SettingsError::TooLarge);
        }
        let config = self.parse(&next).map_err(SettingsError::Invalid)?;
        self.check.settings(&config)?;
        Ok((self.save)(&path, next.as_bytes())?)
    }

    /// The file itself, so that a write does not replace a link to it. A
    /// path that leads to no file is the one of the new file.
    fn file(&self) -> PathBuf {
        fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone())
    }

    fn read(&self, path: &Path) -> Result<String, SettingsError> {
        read_file(path, self.from_file).map_err(|error| SettingsError::Unusable(error.into()))
    }

    fn parse(&self, text: &str) -> Result<Config, ConfigError> {
        Config::parse(text, &self.path, &|name| lookup(&self.env, name))
    }

    fn is_locked(&self, setting: &str) -> bool {
        lookup(&self.env, &env_name(setting)).is_some()
    }

    fn settings_of(&self, config: &Config) -> Vec<SettingView> {
        let shown = SETTINGS
            .iter()
            .filter_map(|setting| Some((setting, setting.form.as_ref()?)));
        shown
            .map(|(setting, form)| SettingView {
                key: setting.key,
                kind: form.kind,
                applies: setting.applies,
                value: (form.show)(config),
                locked: self.is_locked(setting.key),
            })
            .collect()
    }

    /// `text` with `change`.
    fn edited(&self, text: &str, change: &SettingsChange) -> Result<String, SettingsError> {
        let mut document = document(text)?;
        for (key, value) in &change.settings {
            let (key, value) = self.checked(key, value)?;
            put(document.as_table_mut(), key, value);
        }
        for (name, values) in &change.registrations {
            for (field, value) in values {
                self.check_field(field)?;
                edit_registration(document.as_table_mut(), name, field, value.as_deref())?;
            }
        }
        Ok(document.to_string())
    }

    /// The setting `key` and its new value for the file.
    fn checked(&self, key: &str, value: &Json) -> Result<(&'static str, Value), SettingsError> {
        let (key, _, form) = shown_setting(key)?;
        if self.is_locked(key) {
            return Err(SettingsError::Locked(key));
        }
        let value = form.kind.written(value).ok_or(SettingsError::Type(key))?;
        Ok((key, value))
    }

    fn check_field(&self, field: &str) -> Result<(), SettingsError> {
        let known = REGISTRATION_FIELDS.iter().find(|(name, _)| *name == field);
        let (field, setting) = known.ok_or(SettingsError::Unknown)?;
        if self.is_locked(setting) {
            return Err(SettingsError::Locked(field));
        }
        Ok(())
    }
}

/// The setting `key` that the admin sees.
fn shown_setting(key: &str) -> Result<(&'static str, Applies, &'static Form), SettingsError> {
    let setting = SETTINGS.iter().find(|setting| setting.key == key);
    setting
        .and_then(|setting| Some((setting.key, setting.applies, setting.form.as_ref()?)))
        .ok_or(SettingsError::Unknown)
}

/// `text`, which was read as settings before, for an edit.
fn document(text: &str) -> Result<DocumentMut, SettingsError> {
    text.parse().map_err(|_| SettingsError::Changed)
}

fn revision(text: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, text.as_bytes()))
}

/// Whether a new file can take the place of `path`.
fn is_writable(path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| files::can_make_files(dir).is_ok())
}

fn registrations_of(config: &Config, names: Vec<String>) -> Vec<RegistrationView> {
    let limited = config.registration_limits.keys();
    let names: BTreeSet<String> = limited
        .chain(config.registration_execution_modes.keys())
        .chain(config.registration_cache_servers.keys())
        .chain(config.registration_extra_env.keys())
        .chain(&config.fork_pull_requests_disabled)
        .cloned()
        .chain(names)
        .collect();
    names
        .into_iter()
        .map(|name| {
            let limits = config.registration_limits.get(&name);
            let mode = config.registration_execution_modes.get(&name);
            let cache_server = config.registration_cache_servers.get(&name);
            RegistrationView {
                cpus: limits.and_then(|limits| limits.cpus.clone()),
                memory: limits.and_then(|limits| limits.memory.clone()),
                execution_mode: mode.map(|mode| mode.name()),
                cache_server: cache_server.map(|is_on| if *is_on { "true" } else { "false" }),
                extra_env: config.registration_extra_env.get(&name).map(lines_of),
                name,
            }
        })
        .collect()
}

/// Sets `key` of `table`. A key that is there keeps its place and the
/// comments around it.
fn put(table: &mut dyn TableLike, key: &str, mut value: Value) {
    let Some(item) = table.get_mut(key) else {
        table.insert(key, Item::Value(value));
        return;
    };
    if let Some(old) = item.as_value() {
        *value.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(value);
}

/// `text` as the file has the value of `field` of a registration.
fn field_value(field: &str, text: &str) -> Result<Value, SettingsError> {
    if field != CACHE_SERVER {
        return Ok(text.into());
    }
    let is_on = text.parse::<bool>();
    is_on
        .map(Value::from)
        .map_err(|_| SettingsError::Type(CACHE_SERVER))
}

fn edit_registration(
    root: &mut dyn TableLike,
    name: &str,
    field: &str,
    value: Option<&str>,
) -> Result<(), SettingsError> {
    if value.is_none() && !has_registration(root, name) {
        return Ok(());
    }
    let mut all = Table::new();
    // It has no header of its own beside those of the registrations.
    all.set_implicit(true);
    let registration = child(child(root, REGISTRATIONS, all)?, name, Table::new())?;
    match value {
        Some(text) if field == EXTRA_ENV => edit_variables(registration, text)?,
        Some(text) => put(registration, field, field_value(field, text)?),
        None => {
            registration.remove(field);
        }
    }
    Ok(())
}

/// Gives `registration` the environment variables of `text` and no others. A
/// variable that is there keeps its place and the comments around it.
fn edit_variables(registration: &mut dyn TableLike, text: &str) -> Result<(), SettingsError> {
    let lines = text.lines().filter(|line| !line.is_empty());
    let variables = lines
        .map(|line| line.split_once('='))
        .collect::<Option<BTreeMap<_, _>>>()
        .ok_or(SettingsError::Type(EXTRA_ENV))?;
    if variables.is_empty() {
        registration.remove(EXTRA_ENV);
        return Ok(());
    }
    let table = child(registration, EXTRA_ENV, Table::new())?;
    let names: Vec<_> = table.iter().map(|(name, _)| name.to_owned()).collect();
    for name in names {
        if !variables.contains_key(name.as_str()) {
            table.remove(&name);
        }
    }
    for (name, value) in variables {
        put(table, name, value.into());
    }
    Ok(())
}

/// `variables` with a line `NAME=value` for each.
fn lines_of(variables: &Variables) -> String {
    let lines = variables.iter();
    let lines: Vec<_> = lines
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    lines.join("\n")
}

fn has_registration(root: &dyn TableLike, name: &str) -> bool {
    root.get(REGISTRATIONS)
        .and_then(Item::as_table_like)
        .is_some_and(|all| all.contains_key(name))
}

/// Removes the table of the registration `name` with the comment right above
/// it and tells whether it was there. A comment that a blank line parts from
/// the table stays: it moves to the next table or to the end.
fn remove_registration(document: &mut DocumentMut, name: &str) -> bool {
    let removed = document
        .get_mut(REGISTRATIONS)
        .and_then(Item::as_table_like_mut)
        .and_then(|all| all.remove(name));
    let Some(removed) = removed else {
        return false;
    };
    let Some(table) = removed.as_table() else {
        return true;
    };
    let above = raw_text(table.decor().prefix());
    let kept = parted_comment(above);
    if kept.contains('#') {
        let next = table
            .position()
            .and_then(|position| position_after(document.as_table(), position));
        let next = next.and_then(|position| table_at(document.as_table_mut(), position));
        if let Some(next) = next {
            let joined = format!("{kept}{}", raw_text(next.decor().prefix()));
            next.decor_mut().set_prefix(joined);
        } else {
            let joined = format!("{kept}{}", raw_text(Some(document.trailing())));
            document.set_trailing(joined);
        }
    }
    true
}

fn raw_text(text: Option<&RawString>) -> &str {
    text.and_then(RawString::as_str).unwrap_or_default()
}

/// What stands before the last blank line of `above`.
fn parted_comment(above: &str) -> &str {
    let mut end = 0;
    let mut start = 0;
    for line in above.split_inclusive('\n') {
        if line.trim().is_empty() {
            end = start;
        }
        start += line.len();
    }
    &above[..end]
}

/// The place in the file of the first table under `table` that comes after
/// `position`.
fn position_after(table: &Table, position: isize) -> Option<isize> {
    let below = table.iter().filter_map(|(_, item)| item.as_table());
    below
        .flat_map(|table| {
            let own = table.position().filter(|own| *own > position);
            own.into_iter().chain(position_after(table, position))
        })
        .min()
}

fn table_at(table: &mut Table, position: isize) -> Option<&mut Table> {
    let mut below = table.iter_mut().filter_map(|(_, item)| item.as_table_mut());
    below.find_map(|table| {
        if table.position() == Some(position) {
            Some(table)
        } else {
            table_at(table, position)
        }
    })
}

/// Removes `name` from `names` and tells whether it was there. A comment
/// before it may be about its neighbor and stays.
fn remove_name(names: &mut Array, name: &str) -> bool {
    let mut found = false;
    // From the end, so that a removal moves none of the names still to see.
    for index in (0..names.len()).rev() {
        if names.get(index).and_then(Value::as_str) != Some(name) {
            continue;
        }
        found = true;
        let removed = names.remove(index);
        let before = raw_text(removed.decor().prefix());
        if !before.contains('#') {
            continue;
        }
        if let Some(next) = names.get_mut(index) {
            let joined = format!("{before}{}", raw_text(next.decor().prefix()));
            next.decor_mut().set_prefix(joined);
        } else {
            let joined = format!("{before}{}", raw_text(Some(names.trailing())));
            names.set_trailing(joined);
        }
    }
    found
}

/// The table `key` of `parent`, which becomes `missing` when it is not
/// there.
fn child<'a>(
    parent: &'a mut dyn TableLike,
    key: &str,
    missing: Table,
) -> Result<&'a mut dyn TableLike, SettingsError> {
    if !parent.contains_key(key) {
        parent.insert(key, Item::Table(missing));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or(SettingsError::Type(REGISTRATIONS))
}

#[cfg(test)]
#[path = "settings_tests.rs"]
pub(crate) mod tests;
