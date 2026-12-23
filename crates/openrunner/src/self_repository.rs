//! References that start with `$/`. They name an action at a path of the
//! repository that holds the file with the reference, at the same commit.

use std::borrow::Cow;

use openrunner_protocol::job_message::{JobBody, StepReference};
use openrunner_protocol::launch::ActionReference;

use crate::contexts;
use crate::setup::context_field;

/// The job variable that allows these references.
const ALLOWED: &str = "actions_self_repository";
/// The repository type of a workflow step with such a reference.
const REPOSITORY_TYPE: &str = "selfRepository";
const PREFIX: &str = "$/";
pub(crate) const UNRESOLVED: &str = "Unable to resolve self-reference '$/'. This can occur when the server does not support this syntax, the feature flag is disabled, or the workflow context (repository/SHA) is unavailable.";

/// How the references of one job resolve; the default resolves none.
#[derive(Default)]
pub(crate) struct SelfRepository {
    allowed: bool,
    /// The repository and the commit of the workflow file.
    workflow: Option<(String, String)>,
}

impl SelfRepository {
    pub(crate) fn of(body: &JobBody) -> Self {
        let job = |field| context_field(body, "job", field).filter(|text| !text.is_empty());
        let workflow = job("workflow_repository").zip(job("workflow_sha"));
        Self {
            allowed: contexts::variable(body, ALLOWED).is_some_and(contexts::is_true),
            workflow: workflow.map(|(name, sha)| (name.to_owned(), sha.to_owned())),
        }
    }

    /// The action at `path` of `holder`, the repository and the ref of the
    /// file with the reference. Without a holder the file is the workflow, or
    /// an action in the workspace, which counts as part of its repository.
    ///
    /// # Errors
    ///
    /// Fails when the job does not allow the reference or does not tell the
    /// repository of the workflow.
    pub(crate) fn resolve(
        &self,
        path: &str,
        holder: Option<(&str, &str)>,
    ) -> Result<ActionReference, String> {
        let workflow = self.workflow.as_ref();
        holder
            .or(workflow.map(|(name, sha)| (name.as_str(), sha.as_str())))
            .filter(|_| self.allowed)
            .map(|(name, git_ref)| ActionReference {
                name_with_owner: name.to_owned(),
                git_ref: git_ref.to_owned(),
                path: Some(path.to_owned()),
            })
            .ok_or_else(|| UNRESOLVED.to_owned())
    }
}

/// The path that `uses` names in its own repository, if it is such a
/// reference; it is empty for the top directory.
pub(crate) fn path_of(uses: &str) -> Option<&str> {
    Some(uses.strip_prefix(PREFIX)?.trim_start_matches('/'))
}

pub(crate) fn is_type(repository_type: &str) -> bool {
    repository_type.eq_ignore_ascii_case(REPOSITORY_TYPE)
}

/// The debug line for a reference that resolved to `action`.
pub(crate) fn note(action: &ActionReference) -> String {
    let path = action.path.as_deref().unwrap_or_default();
    let (name, git_ref) = (&action.name_with_owner, &action.git_ref);
    format!("Resolving {PREFIX}{path} → {name}/{path}@{git_ref}")
}

/// The job with the references of its steps resolved, and a debug line for
/// each. A reference that cannot be resolved stays as it is.
pub(crate) fn resolve_steps(body: &JobBody) -> (Cow<'_, JobBody>, Vec<String>) {
    let repositories = SelfRepository::of(body);
    let mut resolved = Cow::Borrowed(body);
    let mut notes = Vec::new();
    for (index, step) in body.steps.iter().enumerate() {
        let StepReference::Repository {
            repository_type: Some(kind),
            path,
            ..
        } = &step.reference
        else {
            continue;
        };
        if !is_type(kind) {
            continue;
        }
        let path = path.as_deref().unwrap_or_default();
        if let Ok(action) = repositories.resolve(path, None) {
            notes.push(note(&action));
            resolved.to_mut().steps[index].reference = remote(action);
        }
    }
    (resolved, notes)
}

/// The step reference to an action of a repository.
pub(crate) fn remote(action: ActionReference) -> StepReference {
    StepReference::Repository {
        name: Some(action.name_with_owner),
        git_ref: Some(action.git_ref),
        repository_type: Some("GitHub".to_owned()),
        path: action.path,
    }
}
