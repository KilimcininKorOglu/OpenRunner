//! The checks and readings around the docker engine before the job
//! container runs a step.
//!
//! A job is refused inside a docker container and on an engine whose API
//! version is older than 1.35. The version comes from `docker version`, the
//! container's `PATH` from `docker inspect`; these functions read the
//! printed text of those commands.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::output::LineReader;

/// The oldest engine API version accepted on Linux.
pub const MINIMUM_API_VERSION: ApiVersion = ApiVersion {
    major: 1,
    minor: 35,
    build: -1,
};

/// The refusal message when this process runs inside a container.
pub const IN_CONTAINER: &str =
    "Container feature is not supported when runner is already running inside container.";

/// A version of two or three parts. A missing build part is -1 and sorts
/// before every build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: i32,
    minor: i32,
    build: i32,
}

impl fmt::Display for ApiVersion {
    /// The version text: the parts as numbers, so leading zeros go.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)?;
        if self.build >= 0 {
            write!(f, ".{}", self.build)?;
        }
        Ok(())
    }
}

/// Why the docker engine is refused. Each text is the step's error
/// message.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    /// `docker version` printed no line.
    #[error("Value cannot be null. (Parameter 'Docker.Server.Version')")]
    NoServerVersion,
    /// The line holds no version that can be read.
    #[error("Value cannot be null. (Parameter 'ServerVersion')")]
    Unreadable,
    /// The refusal of an old engine; `docker` is the program the message
    /// names.
    #[error(
        "Min required docker engine API server version is '{MINIMUM_API_VERSION}', your docker ('{docker}') server version is '{found}'"
    )]
    TooOld { found: ApiVersion, docker: String },
    /// The version pattern did not compile.
    #[error("the docker version pattern does not compile: {0}")]
    Pattern(String),
}

/// The lines kept from one output stream of a docker command whose output
/// is read: the stream's lines without the empty ones. Each of them goes to
/// the step log.
#[must_use]
pub fn kept_lines(output: &str) -> Vec<String> {
    let mut reader = LineReader::default();
    let mut lines = Vec::new();
    reader.read(output.as_bytes(), &mut lines);
    reader.finish(&mut lines);
    lines.retain(|line| !line.is_empty());
    lines
}

/// What `docker version --format '{{.Server.APIVersion}}'` prints. The
/// single quotes are part of the template, so the version is printed
/// between them (`tests/fixtures/docker/commands.jsonl`).
#[must_use]
pub fn version_output(api_version: &str) -> String {
    format!("'{api_version}'\n")
}

/// The first kept line of `docker version`, which is required before the
/// client version is asked for.
///
/// # Errors
///
/// [`VersionError::NoServerVersion`] when there is no line.
pub fn server_line(lines: &[String]) -> Result<&str, VersionError> {
    lines
        .first()
        .map(String::as_str)
        .ok_or(VersionError::NoServerVersion)
}

/// The log line for the engine's version.
#[must_use]
pub fn daemon_line(server: &str) -> String {
    format!("Docker daemon API version: {server}")
}

/// The log line for the client's version; a
/// missing line prints as empty text.
#[must_use]
pub fn client_line(client: Option<&str>) -> String {
    format!("Docker client API version: {}", client.unwrap_or_default())
}

/// Reads the server version line and refuses an engine older than
/// [`MINIMUM_API_VERSION`]. The client version is read from the server
/// line too, so a separate client check could never fail on its own and is
/// left out.
///
/// # Errors
///
/// [`VersionError::Unreadable`] or [`VersionError::TooOld`].
pub fn check_version(server: &str, docker: &str) -> Result<ApiVersion, VersionError> {
    let found = parse_version(server)?.ok_or(VersionError::Unreadable)?;
    if found < MINIMUM_API_VERSION {
        return Err(VersionError::TooOld {
            found,
            docker: docker.to_owned(),
        });
    }
    Ok(found)
}

/// The first match of `\d+\.\d+(\.\d+)?`, read as a version. The match
/// runs on UTF-16 units, so a digit outside the basic plane is no `\d`
/// (`tests/fixtures/masking/digit-characters.txt`). A part is read as a
/// 32-bit signed integer of ASCII digits only, so any other digit or a
/// part above `i32::MAX` gives no version; the pattern lets no sign
/// through.
fn parse_version(text: &str) -> Result<Option<ApiVersion>, VersionError> {
    static PATTERN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(r"[\d&&\x{0}-\x{FFFF}]+\.[\d&&\x{0}-\x{FFFF}]+(?:\.[\d&&\x{0}-\x{FFFF}]+)?")
    });
    let pattern = PATTERN
        .as_ref()
        .map_err(|error| VersionError::Pattern(error.to_string()))?;
    Ok(pattern.find(text).and_then(|found| {
        let mut parts = found.as_str().split('.').map(|part| part.parse().ok());
        let major = parts.next()??;
        let minor = parts.next()??;
        let build = parts.next().unwrap_or(Some(-1))?;
        Some(ApiVersion {
            major,
            minor,
            build,
        })
    }))
}

/// Whether the cgroup file of the init process (`/proc/1/cgroup`) shows a
/// process inside a docker container: a line holds `:/docker/` in any
/// case. The file is decoded as step output is. The text has no letter
/// whose ordinal upper case comes from outside ASCII, so an ASCII
/// case-blind search is enough.
#[must_use]
pub fn runs_in_container(cgroup: &[u8]) -> bool {
    let mut reader = LineReader::default();
    let mut lines = Vec::new();
    reader.read(cgroup, &mut lines);
    reader.finish(&mut lines);
    lines
        .iter()
        .any(|line| line.to_ascii_lowercase().contains(":/docker/"))
}

/// What `docker inspect --format "{{range .Config.Env}}{{println .}}{{end}}"`
/// prints for the container's environment: each entry and a line end, then
/// one more line end.
#[must_use]
pub fn env_output(env: &[String]) -> String {
    let mut output = String::new();
    for entry in env {
        output.push_str(entry);
        output.push('\n');
    }
    output.push('\n');
    output
}

/// The container's `PATH`: the value of the first kept line whose text
/// before its first `=` is `PATH`, else empty text. A line end inside an
/// environment value splits it into two lines.
#[must_use]
pub fn path_from_env(lines: &[String]) -> &str {
    lines
        .iter()
        .find_map(|line| match line.split_once('=') {
            Some(("PATH", value)) => Some(value),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
