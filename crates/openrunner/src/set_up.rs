//! What "Set up job" prepares for the job container, in this order: the work
//! directory and the workspace, the job container of the message, then the
//! docker path and the instance label, which the container steps need.
//!
//! Each failure is the text "Set up job" writes as its error. A text never
//! quotes a value from the job message or the registration.

use std::path::PathBuf;

use openrunner_protocol::job_message::{ContextData, JobBody, StepReference, Token, TokenValue};
use openrunner_worker::container::{Directories, JobContainer, Names, Spec};
use openrunner_worker::prepare;
use openrunner_worker::which;

use crate::registrations;
use crate::setup::JobSettings;

/// The work directory of a registration is named after it; a name that is
/// not one plain directory name is refused.
pub const WORK_NAME: &str = "The registration name is not one plain directory name: it must hold only letters, digits, '-', '_' and '.', and not be '.' or '..'.";

/// A job with `container:` or `services:` (stage 5).
pub const CONTAINERS: &str = "OpenRunner does not run jobs with a container or services yet.";

/// A job with non-script (`uses:`) steps (stage 4).
pub const NON_SCRIPT: &str = "OpenRunner does not run action steps yet.";

/// A fork pull request job whose registration disables fork pull requests.
pub const FORK_PULL_REQUEST: &str = "Fork pull request jobs are disabled for this registration.";

/// What the container steps of a job that was set up start from.
pub struct Prepared {
    /// The docker path that is printed.
    pub docker: String,
    /// The pipeline directory on the host (`{work}/{repo}`).
    pub pipeline_dir: PathBuf,
    /// The workspace on the host, where the docker commands run.
    pub workspace: PathBuf,
    pub container: JobContainer,
    pub directories: Directories,
}

/// What a registration gives the set up of its job.
pub struct Registered<'a> {
    /// The name of its work directory.
    pub work_name: &'a str,
    /// The instance label, or why `.runner` could not be read.
    pub label: &'a Result<String, String>,
}

/// Prepares the job container of `body`.
///
/// # Errors
///
/// The text "Set up job" writes as its error.
pub fn prepare(
    settings: &JobSettings,
    registered: &Registered<'_>,
    body: &JobBody,
) -> Result<Prepared, String> {
    registrations::check_name(registered.work_name).map_err(|_| WORK_NAME.to_owned())?;
    check_fork_allowed(settings, registered.work_name, body)?;
    let variable = |name: &str| settings.variable(name);
    let directories = Directories::with_tools(
        settings.work.join(registered.work_name),
        settings.externals.clone(),
        settings.cache.tools_dir(),
        &variable,
    );
    let name = prepare::workspace_name(repository(body).unwrap_or_default())
        .map_err(|error| error.to_string())?;
    let pipeline_dir = directories.work.join(name);
    let workspace = prepare::set_up(&directories, name).map_err(|error| error.to_string())?;
    check_supported_job(body)?;
    let docker = which::find_docker(
        settings.variable("PATH").as_deref(),
        &settings.cwd,
        &variable,
    )
    .map_err(|error| error.to_string())?;
    let label = registered.label.as_deref().map_err(Clone::clone)?;
    let names = Names::new(&settings.image).map_err(|error| error.to_string())?;
    let container = JobContainer::new(&Spec {
        image: &settings.image,
        label,
        names: &names,
        directories: &directories,
        workspace: &workspace,
        proxies: &settings.proxies,
    });
    Ok(Prepared {
        docker,
        pipeline_dir,
        workspace,
        container,
        directories,
    })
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

fn check_supported_job(body: &JobBody) -> Result<(), String> {
    if has_token(body.job_container.as_ref()) || has_token(body.service_containers.as_ref()) {
        return Err(CONTAINERS.to_owned());
    }
    if body
        .steps
        .iter()
        .any(|step| !matches!(step.reference, StepReference::Script))
    {
        return Err(NON_SCRIPT.to_owned());
    }
    Ok(())
}

/// The `repository` of the github context: the member `github` of the
/// context data, its pairs copied in order into the github context, so the
/// last `repository` wins; both names compare without case. Only a string
/// is taken: any other value is no repository name.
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

fn has_token(token: Option<&Token>) -> bool {
    token.is_some_and(|t| !matches!(t.value, TokenValue::Null))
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
