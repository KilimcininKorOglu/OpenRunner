//! The checks and readings the runner makes around the docker engine before
//! the job container runs a step.
//!
//! `ContainerOperationProvider.cs:552-603` refuses a runner inside a docker
//! container and an engine whose API version is older than 1.35.
//! `DockerCommandManager.cs:55-89` reads that version from
//! `docker version`, and `DockerUtil.ParsePathFromConfigEnv`
//! (`DockerUtil.cs:39-51`) reads the container's `PATH` from
//! `docker inspect`. This crate asks the engine API for the same values and
//! hands them to these functions in the form the docker CLI prints them.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::output::LineReader;

/// The oldest engine API version the runner accepts on Linux
/// (`ContainerOperationProvider.cs:593`).
pub const MINIMUM_API_VERSION: ApiVersion = ApiVersion {
    major: 1,
    minor: 35,
    build: -1,
};

/// The message of the runner's refusal when it runs inside a container
/// (`ContainerOperationProvider.cs:555`).
pub const IN_CONTAINER: &str =
    "Container feature is not supported when runner is already running inside container.";

/// A .NET `System.Version` of two or three parts. A missing build part is -1
/// and sorts before every build, as .NET compares versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: i32,
    minor: i32,
    build: i32,
}

impl fmt::Display for ApiVersion {
    /// `Version.ToString`: the parts as numbers, so leading zeros go.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)?;
        if self.build >= 0 {
            write!(f, ".{}", self.build)?;
        }
        Ok(())
    }
}

/// Why the runner refuses the docker engine. Each text is the message of the
/// exception the runner throws.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    /// `docker version` printed no line (`ArgUtil.NotNullOrEmpty`,
    /// `DockerCommandManager.cs:58`).
    #[error("Value cannot be null. (Parameter 'Docker.Server.Version')")]
    NoServerVersion,
    /// The line holds no version that `Version.TryParse` reads
    /// (`ArgUtil.NotNull`, `ContainerOperationProvider.cs:587`).
    #[error("Value cannot be null. (Parameter 'ServerVersion')")]
    Unreadable,
    /// `ContainerOperationProvider.cs:596-599`; `docker` is the program the
    /// message names.
    #[error(
        "Min required docker engine API server version is '{MINIMUM_API_VERSION}', your docker ('{docker}') server version is '{found}'"
    )]
    TooOld { found: ApiVersion, docker: String },
    /// The version pattern did not compile; no runner text exists for it.
    #[error("the docker version pattern does not compile: {0}")]
    Pattern(String),
}

/// The lines the runner keeps from one output stream of a docker command
/// whose output it reads (`DockerCommandManager.cs:451-466`): the stream
/// reader's lines without the empty ones. The runner writes each of them to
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

/// What `docker version --format '{{.Server.APIVersion}}'` prints for the
/// runner. .NET passes the single quotes on to docker, so docker prints the
/// version between them (measured, `tests/fixtures/docker/commands.jsonl`).
#[must_use]
pub fn version_output(api_version: &str) -> String {
    format!("'{api_version}'\n")
}

/// The first kept line of `docker version`, which the runner requires before
/// it asks for the client version (`DockerCommandManager.cs:57-58`).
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

/// The log line for the engine's version (`DockerCommandManager.cs:59`).
#[must_use]
pub fn daemon_line(server: &str) -> String {
    format!("Docker daemon API version: {server}")
}

/// The log line for the client's version (`DockerCommandManager.cs:63`); a
/// missing line prints as empty text.
#[must_use]
pub fn client_line(client: Option<&str>) -> String {
    format!("Docker client API version: {}", client.unwrap_or_default())
}

/// Reads the server version line and refuses an engine older than
/// [`MINIMUM_API_VERSION`]. The runner also checks a client version, but it
/// reads that one from the server line too (`DockerCommandManager.cs:79`),
/// so that check can never fail on its own.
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

/// The first match of the runner's `\d+\.\d+(\.\d+)?`, read by
/// `Version.TryParse`. .NET matches UTF-16 units, so a digit outside the
/// basic plane is no `\d`; in the basic plane the two `\d` classes are the
/// same (measured, `tests/fixtures/masking/digit-characters.txt`).
/// `Version.TryParse` reads ASCII digits into an `Int32` only, so any other
/// digit or a part above `Int32::MAX` gives no version; `str::parse` reads
/// the same, and the pattern lets no sign through.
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
/// runner inside a docker container: a line holds `:/docker/` in any case
/// (`ContainerOperationProvider.cs:552-553`). `File.ReadLines` decodes the
/// file as the step output reader does. The text has no letter whose .NET
/// ordinal upper case comes from outside ASCII, so an ASCII case-blind
/// search is the same search.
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
/// the line end the CLI adds (measured).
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

/// `ParsePathFromConfigEnv`: the value of the first kept line whose text
/// before its first `=` is `PATH`, else empty text. A line end inside an
/// environment value splits it here as it does in the runner.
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
