//! The job container as the runner builds it (actions/runner d1eb12d4,
//! `ContainerInfo.cs`, `ContainerOperationProvider.cs:293-327`,
//! `DockerCommandManager.cs:110-192`): its name, label, network, mounts,
//! environment and entry point. The measured `docker create` line of the
//! official container job gives the order of the mounts and variables.
//!
//! `OpenRunner` deviation (not runner behaviour): the runner uses a container
//! only for a job with `container:`; `OpenRunner` runs every job in one, and a
//! job without `container:` gets the configured default image.

use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::proxy::Proxies;

/// The Docker socket every job container gets (`ContainerInfo.cs:57-60`).
pub const DOCKER_SOCKET: &str = "/var/run/docker.sock";
/// The entry point that keeps a job container running
/// (`ContainerOperationProvider.cs:322-326`).
pub const ENTRY_POINT: &str = "tail";
/// The arguments of [`ENTRY_POINT`].
pub const ENTRY_POINT_ARGS: [&str; 2] = ["-f", "/dev/null"];

/// Lower-case hex digits.
const HEX: &[u8; 16] = b"0123456789abcdef";

/// The directory names under the work directory (`Constants.cs:285-295`).
const TEMP: &str = "_temp";
const ACTIONS: &str = "_actions";
const TOOLS: &str = "_tool";
/// The variables that name the tool cache, in the order the runner reads
/// them (`HostContext.cs:409-419`).
const TOOL_CACHE_VARIABLES: [&str; 4] = [
    "RUNNER_TOOL_CACHE",
    "RUNNER_TOOLSDIRECTORY",
    "AGENT_TOOLSDIRECTORY",
    "agent.ToolsDirectory",
];

/// The label that marks the containers and networks of one registration:
/// the first six hex digits of the SHA-256 of its `.runner` text, lower-cased
/// first (`DockerCommandManager.cs:50-52`, `IOUtil.cs:60-75`). Each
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

/// The characters Rust lower-cases and the runner's .NET does not: its ICU
/// has older Unicode data (`tests/fixtures/unicode/lower-invariant.txt`).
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

/// `string.ToLowerInvariant` as the runner's .NET gives it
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

/// `NameValidation.Sanitize` without hyphens: ASCII letters and `_`, and
/// digits after the first kept character (`NameValidation.cs:35-57`).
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
    /// `{alias}_{sanitized image}_{six hex digits}` (`ContainerInfo.cs:37`);
    /// the alias is a new GUID (`JobContainer.cs:13`).
    pub container: String,
    /// `github_network_{GUID}` (`ContainerOperationProvider.cs:96`).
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

    pub(crate) fn from_ids(image: &str, alias: &str, suffix: &str, network: &str) -> Self {
        Self {
            container: format!("{alias}_{}_{suffix}", sanitize(image)),
            network: format!("github_network_{network}"),
        }
    }
}

/// The host directories of a registration the runner knows by name
/// (`HostContext.cs:375-425`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directories {
    /// The work directory, `/__w` in the container.
    pub work: PathBuf,
    /// The runner's externals, `/__e` in the container, read only.
    pub externals: PathBuf,
    /// The tool cache.
    pub tools: PathBuf,
}

impl Directories {
    /// The directories of `work` and `externals`, with the tool cache from
    /// the first tool cache variable that is set, or `work/_tool` when that
    /// one is empty or none is set (`HostContext.cs:409-419`).
    pub fn new(
        work: PathBuf,
        externals: PathBuf,
        variable: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let named = TOOL_CACHE_VARIABLES.iter().find_map(|name| variable(name));
        let tools = match named {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => work.join(TOOLS),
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

    /// Every directory a job container mounts from the host, which must
    /// exist before the container is created: Docker would make a missing
    /// one owned by root.
    #[must_use]
    pub fn mounted(&self) -> [PathBuf; 7] {
        [
            self.work.clone(),
            self.externals.clone(),
            self.temp(),
            self.actions(),
            self.tools.clone(),
            self.github_home(),
            self.github_workflow(),
        ]
    }
}

/// A bind mount: a host path and the path in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

impl Mount {
    /// The `HostConfig.Binds` entry `docker create -v` makes of this mount:
    /// `source:target`, then `ro` when it is read only
    /// (`DockerCommandManager.cs:155-174`).
    ///
    /// `OpenRunner` deviation (not runner behaviour): when `SELinux` enforces,
    /// `z` relabels the host path so the container can use it.
    #[must_use]
    pub fn bind(&self, selinux: bool) -> String {
        let options: Vec<&str> = [(self.read_only, "ro"), (selinux, "z")]
            .into_iter()
            .filter_map(|(on, option)| on.then_some(option))
            .collect();
        let mut bind = format!("{}:{}", self.source, self.target);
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
    /// The working directory in the container.
    pub workdir: String,
    /// `NAME=value` entries in the order `docker create` gets them.
    pub env: Vec<String>,
    pub mounts: Vec<Mount>,
    /// Host paths and the container paths they map to, the first match
    /// winning (`ContainerInfo.cs:54-56`, `:248-251`).
    translations: Vec<(PathBuf, String)>,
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

impl JobContainer {
    /// The job container `spec` describes, with the mounts, variables and
    /// working directory `MountWellKnownDirectories` gives it
    /// (`ContainerOperationProvider.cs:293-327`).
    #[must_use]
    pub fn new(spec: &Spec<'_>) -> Self {
        let dirs = spec.directories;
        let translations = vec![
            (dirs.github_workflow(), "/github/workflow".to_owned()),
            (dirs.github_home(), "/github/home".to_owned()),
            (dirs.work.clone(), "/__w".to_owned()),
            (dirs.tools.clone(), "/__t".to_owned()),
            (dirs.externals.clone(), "/__e".to_owned()),
        ];
        let mut container = Self {
            name: spec.names.container.clone(),
            image: spec.image.to_owned(),
            label: spec.label.to_owned(),
            network: spec.names.network.clone(),
            workdir: String::new(),
            env: Vec::new(),
            mounts: Vec::new(),
            translations,
            variables: 0,
        };
        container.workdir = container.translate(spec.workspace);
        container.env = variables(spec.proxies);
        container.variables = container.env.len();
        container.env.extend(WATERMARK.map(str::to_owned));
        container.mounts = container.well_known_mounts(dirs);
        container
    }

    /// The `env` entries from `ContainerEnvironmentVariables`, which
    /// `docker create` gets quoted, and the watermark after them, which it
    /// gets as it is (`DockerCommandManager.cs:133-153`).
    #[must_use]
    pub fn split_env(&self) -> (&[String], &[String]) {
        self.env.split_at(self.variables.min(self.env.len()))
    }

    /// `TranslateToContainerPath` (`ContainerInfo.cs:164-196`): the path in
    /// the container of a host path under a mapped directory, else the path
    /// itself.
    #[must_use]
    pub fn translate(&self, path: &Path) -> String {
        for (host, container) in &self.translations {
            if let Ok(rest) = path.strip_prefix(host) {
                return join_container(container, rest);
            }
        }
        path.to_string_lossy().into_owned()
    }

    /// The Docker socket, then the work, externals, temp, actions and tool
    /// directories, then `HOME` and the workflow directory, each at its
    /// translated path (`ContainerInfo.cs:57-60`,
    /// `ContainerOperationProvider.cs:300-319`).
    fn well_known_mounts(&self, dirs: &Directories) -> Vec<Mount> {
        let host = |path: &Path| path.to_string_lossy().into_owned();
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
                target: self.translate(path),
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

/// The watermark `docker create` adds after the container's variables. `CI`
/// comes only when the variables lack it, and the job container's never
/// hold it (`DockerCommandManager.cs:142-150`).
const WATERMARK: [&str; 2] = ["GITHUB_ACTIONS=true", "CI=true"];

/// The proxy variables, then `HOME` (`ContainerInfo.cs:253-271`,
/// `ContainerOperationProvider.cs:314`).
fn variables(proxies: &Proxies) -> Vec<String> {
    let mut env: Vec<String> = proxies
        .container_env()
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    env.push("HOME=/github/home".to_owned());
    env
}

/// `mapping.ContainerPath + path.Remove(0, mapping.HostPath.Length)`.
fn join_container(container: &str, rest: &Path) -> String {
    let rest = rest.to_string_lossy();
    if rest.is_empty() {
        container.to_owned()
    } else {
        format!("{container}/{rest}")
    }
}

#[cfg(test)]
#[path = "container_tests.rs"]
mod tests;
