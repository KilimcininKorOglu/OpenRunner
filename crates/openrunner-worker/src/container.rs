//! The job container: its name, label, network, mounts, environment and
//! entry point, with the mounts and variables in a fixed order.
//!
//! Every job runs in a container; a job without `container:` gets the
//! configured default image.

use std::fmt;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::proxy::Proxies;

/// The Docker socket every job container gets.
pub const DOCKER_SOCKET: &str = "/var/run/docker.sock";
/// The entry point that keeps a job container running.
pub const ENTRY_POINT: &str = "tail";
/// The arguments of [`ENTRY_POINT`].
pub const ENTRY_POINT_ARGS: [&str; 2] = ["-f", "/dev/null"];

/// Lower-case hex digits.
const HEX: &[u8; 16] = b"0123456789abcdef";

/// The directory names under the work directory.
const TEMP: &str = "_temp";
const ACTIONS: &str = "_actions";
const TOOLS: &str = "_tool";
/// The variables that name the tool cache, in the order they are read.
const TOOL_CACHE_VARIABLES: [&str; 4] = [
    "RUNNER_TOOL_CACHE",
    "RUNNER_TOOLSDIRECTORY",
    "AGENT_TOOLSDIRECTORY",
    "agent.ToolsDirectory",
];

/// The label that marks the containers and networks of one registration:
/// the first six hex digits of the SHA-256 of its `.runner` text, lower-cased
/// first. Each
/// registration has its own `.runner`, so a job's clean-up of stale
/// containers never touches another registration's job.
#[must_use]
pub fn instance_label(runner_file: &str) -> String {
    let hash = digest(&SHA256, lower_invariant(runner_file).as_bytes());
    hash.as_ref()[..3]
        .iter()
        .fold(String::with_capacity(6), |mut hex, byte| {
            hex.push(char::from(HEX[usize::from(byte >> 4)]));
            hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
            hex
        })
}

/// The characters Rust lower-cases and [`lower_invariant`] keeps
/// (`tests/fixtures/unicode/lower-invariant.txt`).
const KEPT_BY_THE_RUNNER: [(char, char); 27] = [
    ('\u{1C89}', '\u{1C89}'),
    ('\u{A7CB}', '\u{A7CC}'),
    ('\u{A7CE}', '\u{A7CE}'),
    ('\u{A7D2}', '\u{A7D2}'),
    ('\u{A7D4}', '\u{A7D4}'),
    ('\u{A7DA}', '\u{A7DA}'),
    ('\u{A7DC}', '\u{A7DD}'),
    ('\u{A7E2}', '\u{A7E2}'),
    ('\u{AB6C}', '\u{AB6D}'),
    ('\u{10D50}', '\u{10D65}'),
    ('\u{16EA0}', '\u{16EB8}'),
    ('\u{1DF40}', '\u{1DF40}'),
    ('\u{1DF48}', '\u{1DF48}'),
    ('\u{1DF4A}', '\u{1DF4A}'),
    ('\u{1DF4D}', '\u{1DF4D}'),
    ('\u{1DF51}', '\u{1DF51}'),
    ('\u{1DF68}', '\u{1DF68}'),
    ('\u{1DF6A}', '\u{1DF6A}'),
    ('\u{1DF6C}', '\u{1DF6C}'),
    ('\u{1DF6E}', '\u{1DF6E}'),
    ('\u{1DF72}', '\u{1DF72}'),
    ('\u{1DF74}', '\u{1DF74}'),
    ('\u{1DF76}', '\u{1DF76}'),
    ('\u{1DF78}', '\u{1DF78}'),
    ('\u{1DF7A}', '\u{1DF7A}'),
    ('\u{1DF7C}', '\u{1DF7C}'),
    ('\u{1DF7E}', '\u{1DF7E}'),
];

/// Invariant lower-casing
/// (`tests/fixtures/unicode/lower-invariant.txt`): each character maps to one,
/// a final sigma to `σ`, and `İ` (U+0130) stays, where Rust alone lower-cases
/// it to two characters.
fn lower_invariant(text: &str) -> String {
    let mut lowered = String::with_capacity(text.len());
    for c in text.chars() {
        let kept = c == '\u{130}'
            || KEPT_BY_THE_RUNNER
                .iter()
                .any(|&(first, last)| (first..=last).contains(&c));
        if kept {
            lowered.push(c);
        } else {
            lowered.extend(c.to_lowercase());
        }
    }
    lowered
}

/// Name sanitizing without hyphens: ASCII letters and `_`, and
/// digits after the first kept character.
#[must_use]
pub fn sanitize(name: &str) -> String {
    let mut kept = String::new();
    for c in name.chars() {
        let keep = c.is_ascii_alphabetic() || c == '_' || (c.is_ascii_digit() && !kept.is_empty());
        if keep {
            kept.push(c);
        }
    }
    kept
}

/// A new GUID in the `N` form: 32 lower-case hex digits.
fn guid_n() -> Result<String, RandomError> {
    Ok(new_guid()?.replace('-', ""))
}

/// The container and network names of one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// `{alias}_{sanitized image}_{six hex digits}`; the alias is a new
    /// GUID.
    pub container: String,
    /// `github_network_{GUID}`.
    pub network: String,
}

impl Names {
    /// New names for a container of `image`.
    ///
    /// # Errors
    ///
    /// Fails when the system random generator fails.
    pub fn new(image: &str) -> Result<Self, RandomError> {
        let (alias, suffix, network) = (guid_n()?, guid_n()?, guid_n()?);
        Ok(Self::from_ids(image, &alias, &suffix[..6], &network))
    }

    /// Generates a container name for `image` inside an existing `network`.
    ///
    /// # Errors
    ///
    /// Fails when the system random generator fails.
    pub fn for_service(image: &str, network: &str) -> Result<Self, RandomError> {
        let (alias, suffix) = (guid_n()?, guid_n()?);
        Ok(Self::from_ids(
            image,
            &alias,
            &suffix[..6],
            network.strip_prefix("github_network_").unwrap_or(network),
        ))
    }

    pub(crate) fn from_ids(image: &str, alias: &str, suffix: &str, network: &str) -> Self {
        Self {
            container: format!("{alias}_{}_{suffix}", sanitize(image)),
            network: format!("github_network_{network}"),
        }
    }
}

/// The named host directories of a registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The work directory, `/__w` in the container.
    pub work: PathBuf,
    /// The externals, `/__e` in the container, read only.
    pub externals: PathBuf,
    /// The tool cache.
    pub tools: PathBuf,
}

impl Directories {
    /// The directories of `work` and `externals`, with the tool cache from
    /// the first tool cache variable that is set, or `work/_tool` when that
    /// one is empty or none is set.
    pub fn new(
        work: PathBuf,
        externals: PathBuf,
        variable: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let default_tools = work.join(TOOLS);
        Self::with_tools(work, externals, default_tools, variable)
    }

    /// Creates directories defaulting `tools` to `default_tools` unless an env
    /// variable overrides it.
    pub fn with_tools(
        work: PathBuf,
        externals: PathBuf,
        default_tools: PathBuf,
        variable: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let named = TOOL_CACHE_VARIABLES.iter().find_map(|name| variable(name));
        let tools = match named {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => default_tools,
        };
        Self {
            work,
            externals,
            tools,
        }
    }

    /// `_temp`, `/__w/_temp` in the container.
    #[must_use]
    pub fn temp(&self) -> PathBuf {
        self.work.join(TEMP)
    }

    /// `_actions`, `/__w/_actions` in the container.
    #[must_use]
    pub fn actions(&self) -> PathBuf {
        self.work.join(ACTIONS)
    }

    /// `_temp/_github_home`, the container's `HOME`.
    #[must_use]
    pub fn github_home(&self) -> PathBuf {
        self.temp().join("_github_home")
    }

    /// `_temp/_github_workflow`.
    #[must_use]
    pub fn github_workflow(&self) -> PathBuf {
        self.temp().join("_github_workflow")
    }
}

/// Registry authentication credentials for private container images.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryCredentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for RegistryCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryCredentials")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Published port mapping parsed from `docker port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortMapping {
    pub host_port: String,
    pub container_port: String,
    pub protocol: String,
}

/// Parses the registry hostname from an image reference (empty string for Docker Hub).
#[must_use]
pub fn parse_registry_hostname(image: &str) -> &str {
    let Some((first, _)) = image.trim().split_once('/') else {
        return "";
    };
    if first.contains('.') || first.contains(':') || first == "localhost" {
        first
    } else {
        ""
    }
}

/// Parses `docker port` lines (`TARGET_PORT/PROTO -> HOST:HOST_PORT`).
#[must_use]
pub fn parse_docker_port(lines: &[String]) -> Vec<PortMapping> {
    lines
        .iter()
        .filter_map(|line| parse_port_line(line))
        .collect()
}

fn parse_port_line(line: &str) -> Option<PortMapping> {
    let (left, right) = line.trim().split_once(" -> ")?;
    let (container_port, protocol) = left.trim().split_once('/')?;
    let (_, host_port) = right.trim().rsplit_once(':')?;
    if container_port.is_empty()
        || protocol.is_empty()
        || host_port.is_empty()
        || !container_port.chars().all(|c| c.is_ascii_digit())
        || !host_port.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(PortMapping {
        host_port: host_port.to_owned(),
        container_port: container_port.to_owned(),
        protocol: protocol.to_owned(),
    })
}

/// A bind mount: a host path and the path in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

impl Mount {
    /// Parses a user volume specification (`target`, `target:ro`, `src:target`, `src:target:ro`).
    #[must_use]
    pub fn parse_volume(raw: &str) -> Self {
        let trimmed = raw.trim();
        let (rest, read_only) = if let Some(prefix) = trimmed.strip_suffix(":ro") {
            (prefix, true)
        } else if let Some(prefix) = trimmed.strip_suffix(":rw") {
            (prefix, false)
        } else {
            (trimmed, false)
        };
        let (source, target) = match rest.split_once(':') {
            Some((source, target)) => (source.to_owned(), target.to_owned()),
            None => (String::new(), rest.to_owned()),
        };
        Self {
            source,
            target,
            read_only,
        }
    }

    /// The `HostConfig.Binds` entry `docker create -v` makes of this mount:
    /// `source:target`, then `ro` when it is read only.
    ///
    /// When `SELinux` enforces, `z` relabels host bind paths so the container
    /// can use them.
    #[must_use]
    pub fn bind(&self, selinux: bool) -> String {
        let relabel = selinux && !self.source.is_empty() && self.source.starts_with('/');
        let options: Vec<&str> = [(self.read_only, "ro"), (relabel, "z")]
            .into_iter()
            .filter_map(|(on, option)| on.then_some(option))
            .collect();
        let mut bind = if self.source.is_empty() {
            self.target.clone()
        } else {
            format!("{}:{}", self.source, self.target)
        };
        if !options.is_empty() {
            bind.push(':');
            bind.push_str(&options.join(","));
        }
        bind
    }
}

/// The job container, as `docker create` gets it. Its `Debug` shows the
/// variable names only: the values hold proxy credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct JobContainer {
    pub name: String,
    pub image: String,
    pub label: String,
    pub network: String,
    /// Network alias when running as a job `services.<id>` container.
    pub network_alias: String,
    pub is_job_container: bool,
    /// The working directory in the container.
    pub workdir: String,
    /// `NAME=value` entries in the order `docker create` gets them.
    pub env: Vec<String>,
    pub mounts: Vec<Mount>,
    pub ports: Vec<String>,
    pub options: String,
    pub entrypoint: Option<String>,
    pub command_args: Option<String>,
    pub credentials: Option<RegistryCredentials>,
    pub cpus: Option<String>,
    pub memory: Option<String>,
    /// Host paths and the container paths they map to, the first match
    /// winning.
    translations: Vec<(String, String)>,
    /// How many entries at the start of `env` come from the container's
    /// variables; the watermark follows them.
    variables: usize,
}

impl std::fmt::Debug for JobContainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self
            .env
            .iter()
            .map(|entry| {
                entry
                    .split_once('=')
                    .map_or(entry.as_str(), |(name, _)| name)
            })
            .collect();
        f.debug_struct("JobContainer")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("label", &self.label)
            .field("network", &self.network)
            .field("workdir", &self.workdir)
            .field("env", &names)
            .field("mounts", &self.mounts)
            .finish_non_exhaustive()
    }
}

/// What a job container is made of.
pub struct Spec<'a> {
    pub image: &'a str,
    pub label: &'a str,
    pub names: &'a Names,
    pub directories: &'a Directories,
    /// The workspace on the host, under the work directory.
    pub workspace: &'a Path,
    pub proxies: &'a Proxies,
}

/// User-provided configuration for a container or service definition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerOptions {
    pub options: String,
    pub env: Vec<(String, String)>,
    pub ports: Vec<String>,
    pub volumes: Vec<String>,
    pub credentials: Option<RegistryCredentials>,
    pub cpus: Option<String>,
    pub memory: Option<String>,
}

/// What a service container is made of.
pub struct ServiceSpec<'a> {
    pub alias: &'a str,
    pub image: &'a str,
    pub label: &'a str,
    pub names: &'a Names,
    pub proxies: &'a Proxies,
    pub config: ContainerOptions,
    pub entrypoint: Option<String>,
    pub command_args: Option<String>,
}

impl JobContainer {
    /// The job container `spec` describes, with default options and the mounts,
    /// variables and working directory of its well-known directories.
    #[must_use]
    pub fn new(spec: &Spec<'_>) -> Self {
        Self::with_options(spec, ContainerOptions::default())
    }

    /// The job container `spec` describes with user-configured `config`.
    #[must_use]
    pub fn with_options(spec: &Spec<'_>, config: ContainerOptions) -> Self {
        let dirs = spec.directories;
        let translations = [
            (dirs.github_workflow(), "/github/workflow"),
            (dirs.github_home(), "/github/home"),
            (dirs.work.clone(), "/__w"),
            (dirs.tools.clone(), "/__t"),
            (dirs.externals.clone(), "/__e"),
        ]
        .into_iter()
        .map(|(host, container)| (text(&host), container.to_owned()))
        .collect();
        let mut container = Self {
            name: spec.names.container.clone(),
            image: spec.image.to_owned(),
            label: spec.label.to_owned(),
            network: spec.names.network.clone(),
            network_alias: String::new(),
            is_job_container: true,
            workdir: String::new(),
            env: Vec::new(),
            mounts: config
                .volumes
                .iter()
                .map(|v| Mount::parse_volume(v))
                .collect(),
            ports: config.ports,
            options: config.options,
            entrypoint: Some("tail".to_owned()),
            command_args: Some("\"-f\" \"/dev/null\"".to_owned()),
            credentials: config.credentials,
            cpus: config.cpus,
            memory: config.memory,
            translations,
            variables: 0,
        };
        container.workdir = container.translate(&text(spec.workspace));
        append_env(&mut container.env, &config.env, spec.proxies, true);
        container.variables = container.env.len();
        append_watermark(&mut container.env, container.variables);
        container.mounts.extend(container.well_known_mounts(dirs));
        container
    }

    /// Creates a service container joined to the job network with `alias`.
    #[must_use]
    pub fn service(spec: &ServiceSpec<'_>) -> Self {
        let mut container = Self {
            name: spec.names.container.clone(),
            image: spec.image.to_owned(),
            label: spec.label.to_owned(),
            network: spec.names.network.clone(),
            network_alias: spec.alias.to_owned(),
            is_job_container: false,
            workdir: String::new(),
            env: Vec::new(),
            mounts: spec
                .config
                .volumes
                .iter()
                .map(|v| Mount::parse_volume(v))
                .collect(),
            ports: spec.config.ports.clone(),
            options: spec.config.options.clone(),
            entrypoint: spec.entrypoint.clone(),
            command_args: spec.command_args.clone(),
            credentials: spec.config.credentials.clone(),
            cpus: spec.config.cpus.clone(),
            memory: spec.config.memory.clone(),
            translations: Vec::new(),
            variables: 0,
        };
        append_env(&mut container.env, &spec.config.env, spec.proxies, false);
        container.variables = container.env.len();
        append_watermark(&mut container.env, container.variables);
        container
    }

    /// Applies per-registration CPU and memory limits to this container.
    #[must_use]
    pub fn with_limits(mut self, cpus: Option<String>, memory: Option<String>) -> Self {
        self.cpus = cpus;
        self.memory = memory;
        self
    }

    /// The `env` entries from the container's variables, which
    /// `docker create` gets quoted, and the watermark after them, which it
    /// gets as it is.
    #[must_use]
    pub fn split_env(&self) -> (&[String], &[String]) {
        self.env.split_at(self.variables.min(self.env.len()))
    }

    /// The text `value` with the container path of the first mapped host
    /// directory that it equals or that it starts with, followed by `/`;
    /// any other text as it is. The rest after the host directory is kept
    /// as written.
    #[must_use]
    pub fn translate(&self, value: &str) -> String {
        for (host, container) in &self.translations {
            if value == host {
                return container.clone();
            }
            if let Some(rest) = value.strip_prefix(host.as_str())
                && rest.starts_with('/')
            {
                return format!("{container}{rest}");
            }
        }
        value.to_owned()
    }

    /// Translates a container path back to its mapped host path when matched,
    /// leaving unmatched values unchanged.
    #[must_use]
    pub fn translate_to_host(&self, value: &str) -> String {
        for (host, container) in &self.translations {
            if value == container {
                return host.clone();
            }
            if let Some(rest) = value.strip_prefix(container.as_str())
                && rest.starts_with('/')
            {
                return format!("{host}{rest}");
            }
        }
        value.to_owned()
    }

    /// Returns a clone whose path translation table is replaced with `translations`.
    #[must_use]
    pub fn with_translations(&self, translations: Vec<(String, String)>) -> Self {
        let mut copy = self.clone();
        copy.translations = translations;
        copy
    }

    /// Creates a lightweight container descriptor holding only host-to-container path translations.
    #[must_use]
    pub fn for_translations(translations: Vec<(String, String)>) -> Self {
        Self {
            name: String::new(),
            image: String::new(),
            label: String::new(),
            network: String::new(),
            network_alias: String::new(),
            is_job_container: false,
            workdir: String::new(),
            env: Vec::new(),
            mounts: Vec::new(),
            ports: Vec::new(),
            options: String::new(),
            entrypoint: None,
            command_args: None,
            credentials: None,
            cpus: None,
            memory: None,
            translations,
            variables: 0,
        }
    }

    /// The path a step uses in the container: `path` without the double
    /// quotes at its ends, translated.
    #[must_use]
    pub fn resolve(&self, path: &str) -> String {
        self.translate(path.trim_matches('"'))
    }

    /// The Docker socket, then the work, externals, temp, actions and tool
    /// directories, then `HOME` and the workflow directory, each at its
    /// translated path.
    fn well_known_mounts(&self, dirs: &Directories) -> Vec<Mount> {
        let host = text;
        let mut mounts = vec![Mount {
            source: DOCKER_SOCKET.to_owned(),
            target: DOCKER_SOCKET.to_owned(),
            read_only: false,
        }];
        let read_only = [false, true, false, false, false];
        let shared = [
            &dirs.work,
            &dirs.externals,
            &dirs.temp(),
            &dirs.actions(),
            &dirs.tools,
        ];
        for (path, read_only) in shared.into_iter().zip(read_only) {
            mounts.push(Mount {
                source: host(path),
                target: self.translate(&host(path)),
                read_only,
            });
        }
        for (path, target) in [
            (dirs.github_home(), "/github/home"),
            (dirs.github_workflow(), "/github/workflow"),
        ] {
            mounts.push(Mount {
                source: host(&path),
                target: target.to_owned(),
                read_only: false,
            });
        }
        mounts
    }
}

/// Appends user variables, then non-conflicting proxy variables, then `HOME`
/// for job containers.
fn append_env(
    env: &mut Vec<String>,
    user_env: &[(String, String)],
    proxies: &Proxies,
    job_home: bool,
) {
    for (name, value) in user_env {
        env.push(format!("{name}={value}"));
    }
    for (name, value) in proxies.container_env() {
        if !has_env_key(env, name) {
            env.push(format!("{name}={value}"));
        }
    }
    if job_home {
        if let Some(pos) = env.iter().position(|entry| key_of(entry) == "HOME") {
            "HOME=/github/home".clone_into(&mut env[pos]);
        } else {
            env.push("HOME=/github/home".to_owned());
        }
    }
}

fn append_watermark(env: &mut Vec<String>, variables_len: usize) {
    env.push("GITHUB_ACTIONS=true".to_owned());
    if !has_env_key(&env[..variables_len], "CI") {
        env.push("CI=true".to_owned());
    }
}

fn has_env_key(env: &[String], key: &str) -> bool {
    env.iter().any(|entry| key_of(entry) == key)
}

fn key_of(entry: &str) -> &str {
    entry.split_once('=').map_or(entry, |(name, _)| name)
}

/// The text of a host path.
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
#[cfg(unix)]
#[path = "container_tests.rs"]
mod tests;
