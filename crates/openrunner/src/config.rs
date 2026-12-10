//! `config.toml`: process-wide settings. Every key can also come from an
//! environment variable named `OPENRUNNER_<KEY>` in upper case, which wins over
//! the file.

use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use openrunner_worker::reference;
use serde::Deserialize;

use crate::files::{self, Access, FileError};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/openrunner/config.toml";
pub const DEFAULT_DATA_DIR: &str = "/var/lib/openrunner";
/// The runner version sent to GitHub. GitHub refuses runners it considers too old.
pub const DEFAULT_REPORTED_VERSION: &str = "3.0.0";
/// The system label that marks an `OpenRunner` runner.
pub const DEFAULT_LABEL: &str = "openrunner";
/// The image of a job that names no container.
pub const DEFAULT_IMAGE: &str = "ubuntu:24.04";
/// The longest label `config.sh` takes, in UTF-16 code units
/// (`Validators.LabelsValidator`, `Validators.cs:56`).
const MAX_LABEL_LENGTH: usize = 256;

const ENV_PREFIX: &str = "OPENRUNNER_";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error("{path}: {source}")]
    Toml {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{origin}: {key}: {reason}")]
    Invalid {
        origin: String,
        key: &'static str,
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Holds registrations, caches and work directories.
    pub data_dir: PathBuf,
    /// Sent as `runnerVersion` and `agent.version`.
    pub reported_version: String,
    pub log_level: LogLevel,
    /// The system label added to every registration.
    pub label: String,
    /// The image a job without a container runs in.
    pub default_image: String,
}

/// The keys of `config.toml`, all optional. Unknown keys are ignored, so a
/// file written for a newer `OpenRunner` still loads.
#[derive(Debug, Default, Deserialize)]
struct FileValues {
    data_dir: Option<String>,
    reported_version: Option<String>,
    log_level: Option<String>,
    label: Option<String>,
    default_image: Option<String>,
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
    /// Fails when the file cannot be read or parsed, has an unknown key, or a
    /// value from the file or the environment is invalid.
    pub fn load(
        path: &Path,
        must_exist: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let file = read_file(path, must_exist)?;
        let origin = path.display().to_string();
        let setting =
            |key: &'static str, file_value: Option<String>| pick(key, file_value, &origin, env);
        Ok(Self {
            data_dir: parse_data_dir(setting("data_dir", file.data_dir))?,
            reported_version: parse_version(setting("reported_version", file.reported_version))?,
            log_level: parse_log_level(setting("log_level", file.log_level))?,
            label: parse_label(setting("label", file.label))?,
            default_image: parse_image(setting("default_image", file.default_image))?,
        })
    }
}

fn read_file(path: &Path, must_exist: bool) -> Result<FileValues, ConfigError> {
    let text = match files::read_text(path, Access::Shared) {
        Ok(text) => text,
        Err(FileError::Io { source, .. })
            if !must_exist && source.kind() == io::ErrorKind::NotFound =>
        {
            return Ok(FileValues::default());
        }
        Err(err) => return Err(err.into()),
    };
    toml::from_str(&text).map_err(|source| ConfigError::Toml {
        path: path.to_path_buf(),
        source,
    })
}

fn pick(
    key: &'static str,
    file_value: Option<String>,
    file_origin: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> (&'static str, Raw) {
    let name = format!("{ENV_PREFIX}{}", key.to_ascii_uppercase());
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

fn parse_log_level((key, raw): (&'static str, Raw)) -> Result<LogLevel, ConfigError> {
    match &raw.value {
        None => Ok(LogLevel::Info),
        Some(value) => value
            .parse()
            .map_err(|reason: String| invalid(key, &raw, reason)),
    }
}

/// One label as `config.sh --labels` would keep it: the list is split at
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

/// An image `docker pull` takes, since the job container's image is pulled
/// first; the reason is the docker CLI's own text for one it refuses.
fn parse_image((key, raw): (&'static str, Raw)) -> Result<String, ConfigError> {
    let Some(value) = &raw.value else {
        return Ok(DEFAULT_IMAGE.to_owned());
    };
    reference::pull(value).map_err(|error| invalid(key, &raw, error.to_string()))?;
    Ok(value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn a_missing_optional_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(&dir.path().join("config.toml"), false, &no_env).unwrap();
        assert_eq!(
            config,
            Config {
                data_dir: PathBuf::from("/var/lib/openrunner"),
                reported_version: "3.0.0".to_owned(),
                log_level: LogLevel::Info,
                label: "openrunner".to_owned(),
                default_image: "ubuntu:24.04".to_owned(),
            }
        );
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

    /// The texts `docker pull` printed for these references
    /// (`tests/fixtures/docker/references.jsonl`). An image id is refused
    /// too: `docker create` would take it, but the pull comes first.
    #[test]
    fn a_default_image_docker_pull_refuses_is_refused_with_the_cli_text() {
        let id = "dbcc1c35ac38df41fd2f5e4130b32ffdb93ebae8b3dbe638c23575912276fc9c";
        let id_text =
            format!("invalid repository name ({id}), cannot specify 64-byte hexadecimal strings");
        let refused = [
            ("", "invalid reference format"),
            (" busybox", "invalid reference format"),
            ("busybox ", "invalid reference format"),
            ("busy box", "invalid reference format"),
            ("busybox\t", "invalid reference format"),
            (id, id_text.as_str()),
        ];
        for (image, text) in refused {
            let env = env_of(&[("OPENRUNNER_DEFAULT_IMAGE", image)]);
            let dir = tempfile::tempdir().unwrap();
            let err = Config::load(&dir.path().join("config.toml"), false, &env).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("environment variable OPENRUNNER_DEFAULT_IMAGE: default_image: {text}"),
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
        // units; an empty or padded value is not what config.sh keeps.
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
        let (_dir, path) = config_file(
            "data_dir = \"/srv/openrunner\"\nreported_version = \"3.1.0\"\nlog_level = \"debug\"\n",
        );
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/srv/openrunner"));
        assert_eq!(config.reported_version, "3.1.0");
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn environment_variables_win_over_the_file() {
        let (_dir, path) = config_file("data_dir = \"/srv/openrunner\"\nlog_level = \"debug\"\n");
        let env = env_of(&[
            ("OPENRUNNER_DATA_DIR", "/data/openrunner"),
            ("OPENRUNNER_REPORTED_VERSION", "3.2.0"),
        ]);
        let config = Config::load(&path, true, &env).unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/data/openrunner"));
        assert_eq!(config.reported_version, "3.2.0");
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn an_unknown_key_is_ignored() {
        let (_dir, path) = config_file("data_dri = \"/srv/openrunner\"\nlog_level = \"debug\"\n");
        let config = Config::load(&path, true, &no_env).unwrap();
        assert_eq!(config.data_dir, PathBuf::from("/var/lib/openrunner"));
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
}
