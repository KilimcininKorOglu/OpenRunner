//! What "Set up job" prepares for the job container, in this order: the work
//! directory and the workspace, the job container of the message, then the
//! docker path and the instance label, which the container steps need.
//!
//! Each failure is the text "Set up job" writes as its error. A text never
//! quotes a value from the job message or the registration.

use std::path::{Path, PathBuf};

use openrunner_protocol::job_message::{ContextData, JobBody};
use openrunner_worker::container::{ContainerOptions, Directories, JobContainer, Names, Spec};
use openrunner_worker::prepare;
use openrunner_worker::which;

use crate::config::ExecutionPolicy;
use crate::registrations;
use crate::setup::JobSettings;

/// The work directory of a registration is named after it; a name that is
/// not one plain directory name is refused.
pub const WORK_NAME: &str = "The registration name is not one plain directory name: it must hold only letters, digits, '-', '_' and '.', and not be '.' or '..'.";

/// A fork pull request job whose registration disables fork pull requests.
pub const FORK_PULL_REQUEST: &str = "Fork pull request jobs are disabled for this registration.";

/// Why a job that may not start containers cannot have the ones it asks for.
#[must_use]
pub const fn container_refusal(is_linux: bool) -> &'static str {
    if is_linux {
        "Container operations are disabled in host execution mode"
    } else {
        "Container operations are only supported on Linux runners"
    }
}

/// How a prepared job executes its steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    Container,
    Host,
}

impl ExecutionMode {
    /// Selects the initial execution mode from `policy`.
    #[must_use]
    pub const fn for_policy(policy: ExecutionPolicy) -> Self {
        match policy {
            ExecutionPolicy::Container => Self::Container,
            ExecutionPolicy::Auto | ExecutionPolicy::Host => Self::Host,
        }
    }
}

/// What the steps of a job that was set up start from.
pub struct Prepared {
    pub mode: ExecutionMode,
    /// Whether the target runner OS is `Linux`.
    pub is_linux: bool,
    /// The docker path that is printed (empty in host mode).
    pub docker: String,
    /// The pipeline directory on the host (`{work}/{repo}`).
    pub pipeline_dir: PathBuf,
    /// The workspace on the host, where commands run.
    pub workspace: PathBuf,
    pub label: String,
    pub container: Option<JobContainer>,
    pub services: Vec<JobContainer>,
    pub directories: Directories,
    /// Whether Docker/Dockerfile actions are allowed inside a host job.
    pub allow_docker_actions: bool,
    /// Why the containers that the job asks for do not start.
    pub refusal: Option<&'static str>,
}

/// What a registration gives the set up of its job.
pub struct Registered<'a> {
    /// The name of its work directory.
    pub work_name: &'a str,
    /// The instance label, or why `.runner` could not be read.
    pub label: &'a Result<String, String>,
}

/// Prepares the job of `body` on Linux.
///
/// # Errors
///
/// The text "Set up job" writes as its error.
pub fn prepare(
    settings: &JobSettings,
    registered: &Registered<'_>,
    body: &JobBody,
) -> Result<Prepared, String> {
    prepare_for_os(settings, registered, body, "Linux")
}

/// Prepares the job of `body` on `os`. The execution policy of the
/// registration, not `os`, picks host or container execution. On Windows no
/// container starts under any policy.
///
/// # Errors
///
/// The text "Set up job" writes as its error.
pub fn prepare_for_os(
    settings: &JobSettings,
    registered: &Registered<'_>,
    body: &JobBody,
    os: &str,
) -> Result<Prepared, String> {
    let policy = settings.execution_policy(registered.work_name);
    let mode = ExecutionMode::for_policy(policy);
    let is_linux = os.eq_ignore_ascii_case("Linux");
    let allow_docker_actions =
        policy != ExecutionPolicy::Host && !os.eq_ignore_ascii_case("Windows");
    registrations::check_name(registered.work_name).map_err(|_| WORK_NAME.to_owned())?;
    check_fork_allowed(settings, registered.work_name, body)?;
    let variable = |name: &str| settings.variable(name);
    let mut directories = Directories::with_tools(
        settings.work.join(registered.work_name),
        settings.externals.clone(),
        settings.cache.tools_dir(),
        &variable,
    );
    let name = prepare::workspace_name(repository(body).unwrap_or_default())
        .map_err(|error| error.to_string())?;
    let mut pipeline_dir = directories.work.join(name);
    let mut workspace = prepare::set_up(&directories, name).map_err(|error| error.to_string())?;
    if mode == ExecutionMode::Host || !is_linux {
        canonicalize_host_paths(&mut directories, &mut pipeline_dir, &mut workspace);
    }
    prepare_with_mode(
        settings,
        registered,
        (mode, is_linux, allow_docker_actions),
        directories,
        pipeline_dir,
        workspace,
    )
}

fn prepare_with_mode(
    settings: &JobSettings,
    registered: &Registered<'_>,
    (mode, is_linux, allow_docker_actions): (ExecutionMode, bool, bool),
    directories: Directories,
    pipeline_dir: PathBuf,
    workspace: PathBuf,
) -> Result<Prepared, String> {
    if mode == ExecutionMode::Host || !allow_docker_actions {
        let label = resolve_label(registered)?;
        return Ok(Prepared {
            mode,
            is_linux,
            docker: String::new(),
            pipeline_dir,
            workspace,
            label,
            container: None,
            services: Vec::new(),
            directories,
            allow_docker_actions,
            refusal: (mode == ExecutionMode::Container).then(|| container_refusal(is_linux)),
        });
    }
    let docker = find_docker_path(settings)?;
    let label = resolve_label(registered)?;
    let options =
        with_registration_limits(ContainerOptions::default(), settings, registered.work_name);
    let container = build_job_container(
        &settings.image,
        &label,
        &directories,
        &workspace,
        settings,
        options,
    )?;
    Ok(Prepared {
        mode,
        is_linux,
        docker,
        pipeline_dir,
        workspace,
        label,
        container: Some(container),
        services: Vec::new(),
        directories,
        allow_docker_actions,
        refusal: None,
    })
}

fn resolve_label(registered: &Registered<'_>) -> Result<String, String> {
    registered
        .label
        .as_deref()
        .map_err(Clone::clone)
        .map(str::to_owned)
}

/// Promotes `prepared` from host execution to Docker container execution.
///
/// # Errors
///
/// Returns the Docker lookup or container name validation error text.
pub(crate) fn promote_to_container(
    prepared: &mut Prepared,
    settings: &JobSettings,
    work_name: &str,
    primary: Option<(&str, ContainerOptions)>,
) -> Result<(), String> {
    if prepared.docker.is_empty() {
        prepared.docker = find_docker_path(settings)?;
    }
    prepared.mode = ExecutionMode::Container;
    if let Some((image, options)) = primary {
        prepared.container = Some(build_job_container(
            image,
            &prepared.label,
            &prepared.directories,
            &prepared.workspace,
            settings,
            options,
        )?);
    } else if prepared.container.is_none() {
        let options = with_registration_limits(ContainerOptions::default(), settings, work_name);
        prepared.container = Some(build_job_container(
            &settings.image,
            &prepared.label,
            &prepared.directories,
            &prepared.workspace,
            settings,
            options,
        )?);
    }
    Ok(())
}

fn find_docker_path(settings: &JobSettings) -> Result<String, String> {
    which::find_docker(
        settings.variable("PATH").as_deref(),
        &settings.cwd,
        &|name| settings.variable(name),
    )
    .map_err(|error| error.to_string())
}

fn with_registration_limits(
    mut options: ContainerOptions,
    settings: &JobSettings,
    work_name: &str,
) -> ContainerOptions {
    if let Some(limits) = settings.registration_limits.get(work_name) {
        options.cpus.clone_from(&limits.cpus);
        options.memory.clone_from(&limits.memory);
    }
    options
}

fn build_job_container(
    image: &str,
    label: &str,
    directories: &Directories,
    workspace: &PathBuf,
    settings: &JobSettings,
    options: ContainerOptions,
) -> Result<JobContainer, String> {
    let names = Names::new(image).map_err(|error| error.to_string())?;
    Ok(JobContainer::with_options(
        &Spec {
            image,
            label,
            names: &names,
            directories,
            workspace,
            proxies: &settings.proxies,
        },
        options,
    ))
}

fn canonicalize_dir(path: &mut PathBuf) {
    if let Some(canonical) = real_path(path) {
        *path = canonical;
    }
}

/// `path` with every link resolved, in a form that every program can open.
pub(crate) fn real_path(path: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    if cfg!(windows) {
        drive_path(canonical.to_str()?).map(PathBuf::from)
    } else {
        Some(canonical)
    }
}

/// The part of `path` after `\\?\` when it starts with a drive. `cmd` and
/// many other programs refuse a path with that prefix.
fn drive_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let drive = rest.as_bytes().first()?;
    let rooted = rest.get(1..)?.starts_with(r":\");
    (drive.is_ascii_alphabetic() && rooted).then_some(rest)
}

fn canonicalize_host_paths(
    directories: &mut Directories,
    pipeline_dir: &mut PathBuf,
    workspace: &mut PathBuf,
) {
    canonicalize_dir(&mut directories.work);
    canonicalize_dir(&mut directories.externals);
    canonicalize_dir(&mut directories.tools);
    canonicalize_dir(pipeline_dir);
    canonicalize_dir(workspace);
}

fn check_fork_allowed(
    settings: &JobSettings,
    work_name: &str,
    body: &JobBody,
) -> Result<(), String> {
    let fork_disabled = settings
        .fork_pull_requests_disabled
        .iter()
        .any(|name| name == work_name);
    if fork_disabled && is_fork_pull_request(body) {
        return Err(FORK_PULL_REQUEST.to_owned());
    }
    Ok(())
}

fn repository(body: &JobBody) -> Option<&str> {
    let github = body
        .context_data
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("github"))
        .and_then(|(_, value)| value.as_ref())?;
    let (ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) = github
    else {
        return None;
    };
    match pairs
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case("repository"))?
    {
        (_, Some(ContextData::String(name))) => Some(name),
        _ => None,
    }
}

fn dict_lookup<'a>(
    pairs: &'a [(String, Option<ContextData>)],
    key: &str,
) -> Option<&'a ContextData> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, value)| value.as_ref())
}

fn dict_pairs(data: &ContextData) -> Option<&[(String, Option<ContextData>)]> {
    match data {
        ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs) => Some(pairs),
        _ => None,
    }
}

/// Whether `github.event.pull_request.head.repo.fork` is boolean `true`.
#[must_use]
pub fn is_fork_pull_request(body: &JobBody) -> bool {
    let mut pairs = body.context_data.as_slice();
    for key in ["github", "event", "pull_request", "head", "repo"] {
        let Some(next) = dict_lookup(pairs, key).and_then(dict_pairs) else {
            return false;
        };
        pairs = next;
    }
    matches!(dict_lookup(pairs, "fork"), Some(ContextData::Boolean(true)))
}

#[cfg(test)]
#[path = "set_up_tests.rs"]
mod tests;
