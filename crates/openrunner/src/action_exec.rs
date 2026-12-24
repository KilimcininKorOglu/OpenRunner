//! Executes action steps (`node*`, `docker`, and `composite`) in the job lifecycle.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::job_message::{ContextData, JobBody, Step, StepReference};
use openrunner_template::{ActionRuns, Contexts, Functions, NodeRuns, Templates};
use openrunner_worker::container::{Directories, JobContainer};
use openrunner_worker::node::{
    ContainerLibc, NodeArch, NodeLocks, detect_container_libc, ensure_node, host_bundle_spec,
    host_libc,
};
use openrunner_worker::process::Cancel;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::actions::{ActionStore, LoadedAction, MAX_COMPOSITE_DEPTH, too_deep};
use crate::composite;
use crate::contexts::{self, JobContexts};
use crate::expression_log::ExpressionLog;
use crate::job::Stop;
use crate::script::{
    ContainerExecSpec, FileRunner, Host as ScriptHost, Job as ScriptJob, Outcome, Ran as ScriptRan,
    Sink as ScriptSink, env_context, error, github_text, id_token, initialize_files,
    orchestration_id, run_container_command, set, system_connection, write_event,
};
use crate::setup::JobSettings;

const NODE_DISABLE_MAGLEV: &str = "ACTIONS_RUNNER_DISABLE_NODE_MAGLEV";
const PIPELINES_URL: &str = "PipelinesServiceUrl";
const CACHE_URL: &str = "CacheServerUrl";
const RESULTS_URL: &str = "ResultsServiceUrl";
const ACCESS_TOKEN: &str = "AccessToken";
const CACHE_SERVICE_V2: &str = "actions_uses_cache_service_v2";
const CACHE_MODE: &str = "actions_cache_mode";
/// Tells a cache client to speak the second version of the protocol.
const CACHE_SERVICE_V2_VARIABLE: &str = "ACTIONS_CACHE_SERVICE_V2";
/// The variables that lead a request over a proxy.
const PROXY_VARIABLES: [&str; 4] = ["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY"];

/// Execution stage for an action invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Pre,
    Main,
    Post,
}

/// Host parameters needed when executing an action step inside the job container.
#[derive(Clone, Copy)]
pub struct ActionHost<'a> {
    pub docker: &'a str,
    pub label: &'a str,
    pub directories: &'a Directories,
    pub container: Option<&'a JobContainer>,
    pub container_id: Option<&'a str>,
    pub runtime_path: Option<&'a str>,
    pub host_env: &'a [(String, String)],
    pub waits: openrunner_worker::process::Waits,
    pub node_locks: &'a NodeLocks,
    pub http_client: &'a reqwest::Client,
    pub pause: fn(Duration) -> Duration,
    pub settings: &'a JobSettings,
    pub plan_id: &'a str,
    pub job_id: &'a str,
    pub selinux: bool,
    pub allow_docker_actions: bool,
    pub is_macos: bool,
    /// The stop of the job, which each child of a composite action follows
    /// by itself.
    pub stop: &'a watch::Receiver<Stop>,
    /// When the timeout of the workflow step ends, for all children of it.
    pub deadline: Option<Instant>,
}

/// Returns the refusal error message when Docker container actions are disabled on host.
#[must_use]
pub(crate) const fn docker_action_refusal(is_macos: bool) -> &'static str {
    if is_macos {
        "Container action is only supported on Linux"
    } else {
        "Container action is disabled in host execution mode"
    }
}

/// Post-execution lifecycle step synthesized when an action with a `post` hook runs.
#[derive(Clone, Debug)]
pub struct PostStepPlan {
    pub record_id: String,
    pub parent_step_id: String,
    pub step: Step,
    pub display_name: String,
    pub condition: String,
}

/// Result from executing one action stage plus any post step to schedule in LIFO order.
pub struct ActionRan {
    pub ran: ScriptRan,
    pub register_post: Option<PostStepPlan>,
    pub telemetry_type: Option<String>,
    pub telemetry_action: Option<String>,
}

/// Context identifying the step timeline record, state storage key, and base display name.
pub struct StepIds<'a> {
    pub record_id: &'a str,
    pub state_id: &'a str,
    pub base_display_name: &'a str,
}

/// The composite actions around an action.
#[derive(Clone, Copy)]
pub(crate) struct Nesting<'a> {
    pub depth: usize,
    /// The workflow step the composite actions run in; `None` for the action
    /// of that step itself.
    pub root: Option<Root<'a>>,
    /// The ids of the steps around the action, joined with dots; `None` for
    /// the action of a workflow step and in a job that does not log them.
    pub scope: Option<&'a str>,
}

/// The workflow step around composite actions.
#[derive(Clone, Copy)]
pub(crate) struct Root<'a> {
    pub reference: &'a StepReference,
    pub record_id: &'a str,
}

impl<'a> Nesting<'a> {
    /// The place of an action that a step of the workflow runs.
    pub(crate) const WORKFLOW: Self = Self {
        depth: 0,
        root: None,
        scope: None,
    };

    /// The place of the children of the composite action that `step` runs here
    /// as `record_id`; their ids start with `scope`.
    pub(crate) fn inside(self, step: &'a Step, record_id: &'a str, scope: Option<&'a str>) -> Self {
        Self {
            depth: self.depth + 1,
            root: Some(self.root.unwrap_or(Root {
                reference: &step.reference,
                record_id,
            })),
            scope,
        }
    }
}

/// Executes a single action stage (`Pre`, `Main`, or `Post`).
#[expect(clippy::too_many_arguments, reason = "action stage execution context")]
pub async fn run_action(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: StepIds<'_>,
    loaded: &LoadedAction,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> ActionRan {
    run_nested_action(
        host,
        job,
        actions,
        contexts,
        step,
        stage,
        ids,
        loaded,
        container_libc,
        cancel,
        log,
        Nesting::WORKFLOW,
    )
    .await
}

/// Executes a single action stage inside the composite actions of `nesting`.
#[expect(clippy::too_many_arguments, reason = "recursive action stage context")]
pub(crate) async fn run_nested_action(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: StepIds<'_>,
    loaded: &LoadedAction,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
) -> ActionRan {
    let mut telemetry_type = None;
    let telemetry_action = action_telemetry_name(step);
    let register_post =
        match before_stage(host, job, actions, step, stage, &ids, loaded, log, nesting).await {
            Ok(register_post) => register_post,
            Err(message) => {
                return ActionRan {
                    ran: ScriptRan {
                        outcome: Outcome::Error(message),
                        shell: None,
                        entered_handler: false,
                        command_failed: false,
                    },
                    register_post: None,
                    telemetry_type,
                    telemetry_action,
                };
            }
        };

    let outcome = match Box::pin(execute_stage(
        host,
        job,
        actions,
        contexts,
        step,
        stage,
        &ids,
        loaded,
        container_libc,
        cancel,
        log,
        nesting,
        &mut telemetry_type,
    ))
    .await
    {
        Ok((ran, ttype)) => {
            if ttype.is_some() {
                telemetry_type = ttype;
            }
            ran
        }
        Err(err_ran) => err_ran,
    };

    ActionRan {
        ran: outcome,
        register_post,
        telemetry_type,
        telemetry_action,
    }
}

/// Gets the children of a composite action ready and gives the post step
/// that the action needs. It keeps that step however its stage ends.
#[expect(clippy::too_many_arguments, reason = "action stage preparation")]
async fn before_stage(
    host: &ActionHost<'_>,
    job: &ScriptJob<'_>,
    actions: &mut ActionStore,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
) -> Result<Option<PostStepPlan>, String> {
    if let ActionRuns::Composite(comp) = &loaded.manifest.runs {
        if nesting.depth >= MAX_COMPOSITE_DEPTH {
            return Err(too_deep());
        }
        if stage == Stage::Main {
            composite::prepare_local_jit_uses(host, job, actions, loaded, comp, log).await?;
        }
    }
    let hooks = actions.hooks(loaded)?;
    if loaded.is_local && hooks.pre.is_some() {
        let rel = local_path_label(step);
        log.warning(&format!(
            "`pre` execution is not supported for local action from '{rel}'"
        ));
    }
    match hooks.post {
        Some(condition) if stage != Stage::Post => {
            log.debug(&format!(
                "Register post job cleanup for action: {}",
                reference_text(&step.reference)
            ));
            build_post_plan(step, condition, ids.base_display_name)
                .map(Some)
                .map_err(|err| err.to_string())
        }
        _ => Ok(None),
    }
}

/// `owner/repo/path@ref`, without the parts that `reference` does not have.
fn reference_text(reference: &StepReference) -> String {
    let StepReference::Repository {
        name,
        git_ref,
        path,
        ..
    } = reference
    else {
        return String::new();
    };
    let part = |prefix: &str, value: &Option<String>| match value.as_deref() {
        None | Some("") => String::new(),
        Some(value) => format!("{prefix}{value}"),
    };
    part("", name) + &part("/", path) + &part("@", git_ref)
}

#[expect(clippy::too_many_arguments, reason = "stage dispatcher")]
async fn execute_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
    telemetry_type: &mut Option<String>,
) -> Result<(ScriptRan, Option<String>), ScriptRan> {
    if let ActionRuns::Composite(comp) = &loaded.manifest.runs {
        return execute_composite_stage(
            host,
            job,
            actions,
            contexts,
            step,
            stage,
            ids,
            loaded,
            comp,
            container_libc,
            cancel,
            log,
            nesting,
            telemetry_type,
        )
        .await;
    }

    execute_non_composite_stage(
        host,
        job,
        actions,
        contexts,
        step,
        stage,
        ids,
        loaded,
        container_libc,
        cancel,
        log,
        nesting,
        telemetry_type,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "node and container stage executor"
)]
async fn execute_non_composite_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
    telemetry_type: &mut Option<String>,
) -> Result<(ScriptRan, Option<String>), ScriptRan> {
    let err_ran = |outcome: Outcome, entered_handler: bool, command_failed: bool| ScriptRan {
        outcome,
        shell: None,
        entered_handler,
        command_failed,
    };

    if let Err(outcome) = write_event(host.directories, contexts) {
        return Err(err_ran(outcome, false, false));
    }
    set_action_reference(contexts, &step.reference);
    job.command_state.set_echo(contexts.step_debug());
    if let Err(io_err) = initialize_files(host.directories, contexts) {
        return Err(err_ran(error(&io_err), false, false));
    }

    log.debug("Loading inputs");
    let inputs = resolve_inputs(host, job.body, contexts, step, loaded, log)
        .map_err(|outcome| err_ran(outcome, false, false))?;
    log.debug("Loading env");
    let context_env = env_context(contexts);
    print_action_details(step, stage, &inputs, &context_env, log);

    let mut action_env = build_action_env(
        job,
        contexts,
        (host, &loaded.manifest.runs),
        ids.state_id,
        &inputs,
        context_env,
    )
    .map_err(|outcome| err_ran(outcome, true, false))?;

    let mut command_failed = false;
    let outcome = match &loaded.manifest.runs {
        ActionRuns::Node(node) => {
            execute_node_stage(
                host,
                job,
                contexts,
                step,
                stage,
                ids,
                loaded,
                node,
                &mut action_env,
                container_libc,
                cancel,
                log,
                telemetry_type,
                &mut command_failed,
            )
            .await
        }
        ActionRuns::Composite(_) => Outcome::Succeeded,
        ActionRuns::Docker(docker_runs) => {
            if host.allow_docker_actions {
                // The container has the name of the workflow step's record.
                let ids = &StepIds {
                    record_id: nesting.root.map_or(ids.record_id, |root| root.record_id),
                    ..*ids
                };
                crate::docker_action::run_docker_stage(
                    host,
                    job,
                    actions,
                    contexts,
                    step,
                    stage,
                    ids,
                    loaded,
                    docker_runs,
                    &inputs,
                    &mut action_env,
                    cancel,
                    log,
                    telemetry_type,
                    &mut command_failed,
                )
                .await
            } else {
                Outcome::Error(docker_action_refusal(host.is_macos).to_owned())
            }
        }
        ActionRuns::Plugin(name) => Outcome::Error(format!("Unsupported action plugin '{name}'")),
    };

    let step_name = step.context_name.as_deref().unwrap_or_default();
    FileRunner { job, contexts, log }.process_files(
        ids.record_id,
        ids.state_id,
        step_name,
        &mut command_failed,
    );

    Ok((
        ScriptRan {
            outcome,
            shell: None,
            entered_handler: true,
            command_failed,
        },
        None,
    ))
}

#[expect(clippy::too_many_arguments, reason = "composite stage dispatcher")]
async fn execute_composite_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    comp: &openrunner_template::CompositeRuns,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
    telemetry_type: &mut Option<String>,
) -> Result<(ScriptRan, Option<String>), ScriptRan> {
    let err_ran = |outcome: Outcome| ScriptRan {
        outcome,
        shell: None,
        entered_handler: false,
        command_failed: false,
    };
    *telemetry_type = Some("composite".to_owned());
    set_action_reference(contexts, &step.reference);
    log.debug("Loading inputs");
    let inputs = resolve_inputs(host, job.body, contexts, step, loaded, log).map_err(err_ran)?;
    log.debug("Loading env");
    let context_env = env_context(contexts);
    print_action_details(step, stage, &inputs, &context_env, log);
    let outcome = composite::run_composite_stage(
        host,
        job,
        actions,
        contexts,
        step,
        stage,
        ids,
        loaded,
        comp,
        &inputs,
        container_libc,
        cancel,
        log,
        nesting,
    )
    .await;
    Ok((
        ScriptRan {
            outcome,
            shell: None,
            entered_handler: true,
            command_failed: false,
        },
        None,
    ))
}

#[expect(clippy::too_many_arguments, reason = "node action execution")]
async fn execute_node_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    node: &NodeRuns,
    action_env: &mut Vec<(String, String)>,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    telemetry_type: &mut Option<String>,
    command_failed: &mut bool,
) -> Outcome {
    let Some(rel_script) = target_node_script(node, stage) else {
        return Outcome::Error("Missing script path for Node.js action".to_owned());
    };
    let host_script = match resolve_node_script_path(&loaded.action_dir, rel_script) {
        Ok(path) => path,
        Err(msg) => return Outcome::Error(msg),
    };
    let libc = if host.container.is_some() {
        Some(ensure_container_libc(host, container_libc, cancel).await)
    } else {
        host_libc()
    };
    let spec = match NodeArch::host().and_then(|arch| host_bundle_spec(arch, libc)) {
        Ok(spec) => spec,
        Err(err) => return Outcome::Error(err.to_string()),
    };
    let runtime = libc.map_or("node24", |_| spec.dir_name);
    *telemetry_type = Some(runtime.to_owned());
    let node_bin = match ensure_node(
        &host.directories.externals,
        spec,
        host.http_client,
        host.node_locks,
        host.pause,
    )
    .await
    {
        Ok(path) => path,
        Err(err) => return Outcome::Error(err.to_string()),
    };

    run_node_process(
        host,
        job,
        contexts,
        step,
        ids,
        (&node_bin, &host_script),
        action_env,
        cancel,
        log,
        command_failed,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "runs node binary inside container"
)]
async fn run_node_process(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    contexts: &mut JobContexts,
    step: &Step,
    ids: &StepIds<'_>,
    (node_bin, host_script): (&Path, &Path),
    action_env: &mut Vec<(String, String)>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    command_failed: &mut bool,
) -> Outcome {
    action_env.retain(|(k, _)| !k.eq_ignore_ascii_case("NODE_ICU_DATA"));
    apply_node_extra_lib_env(host.container, node_bin, action_env);
    let resolve = |p: &str| {
        host.container
            .map_or_else(|| p.to_owned(), |c| c.resolve(p))
    };
    let target_node = resolve(&node_bin.to_string_lossy());
    let target_script = resolve(&host_script.to_string_lossy());
    let mut arguments = format!("\"{}\"", target_script.replace('"', "\\\""));
    if disable_maglev(host.host_env, action_env) {
        arguments = format!("--no-maglev {arguments}");
    }
    let workdir_host = github_text(contexts, "workspace")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host.directories.work.to_string_lossy().into_owned());
    let target_workdir = resolve(&workdir_host);
    let script_host = ScriptHost {
        docker: host.docker,
        directories: host.directories,
        container: host.container,
        id: host.container_id,
        runtime_path: host.runtime_path,
        cwd: &host.settings.cwd,
        env: host.host_env,
        waits: host.waits,
    };
    let step_name = step.context_name.as_deref().unwrap_or_default();
    match run_container_command(
        &script_host,
        job,
        contexts,
        cancel,
        log,
        ContainerExecSpec {
            program: &target_node,
            arguments: &arguments,
            workdir: &target_workdir,
            env: action_env,
            state_id: ids.state_id,
            step_name,
        },
        command_failed,
    )
    .await
    {
        Ok(outcome) | Err(outcome) => outcome,
    }
}

/// Adds the libraries that a runtime brings with it to `LD_LIBRARY_PATH`.
pub(crate) fn apply_node_extra_lib_env(
    container: Option<&JobContainer>,
    node_bin: &Path,
    action_env: &mut Vec<(String, String)>,
) {
    let Some(lib_dir) = node_bin
        .parent()
        .and_then(Path::parent)
        .map(|root| root.join("lib"))
    else {
        return;
    };
    if !lib_dir.join("libgcc_s.so.1").is_file() {
        return;
    }
    let host_lib = lib_dir.to_string_lossy();
    let target_lib = match container {
        Some(c) => c.resolve(&host_lib),
        None => host_lib.into_owned(),
    };
    let fallback = format!("/usr/lib:/lib:{target_lib}");
    if let Some((_, val)) = action_env
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("LD_LIBRARY_PATH"))
    {
        if val.is_empty() {
            *val = fallback;
        } else {
            *val = format!("{val}:{fallback}");
        }
    } else {
        action_env.push(("LD_LIBRARY_PATH".to_owned(), fallback));
    }
}

async fn ensure_container_libc(
    host: &ActionHost<'_>,
    cached: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
) -> ContainerLibc {
    if let Some(libc) = *cached {
        return libc;
    }
    let detected = detect_container_libc(
        host.docker,
        host.container_id.unwrap_or_default(),
        &host.directories.work,
        host.waits,
        Some(cancel),
    )
    .await;
    *cached = Some(detected);
    detected
}

/// Resolves `rel_script` inside `action_dir` and rejects paths escaping the action directory.
pub(crate) fn resolve_node_script_path(
    action_dir: &Path,
    rel_script: &str,
) -> Result<PathBuf, String> {
    if rel_script.is_empty() {
        return Err("Missing script path for Node.js action".to_owned());
    }
    resolve_action_file_path(action_dir, rel_script, "Node.js action script")
}

/// Resolves `rel_path` inside `action_dir` and rejects paths escaping the action directory.
pub(crate) fn resolve_action_file_path(
    action_dir: &Path,
    rel_path: &str,
    kind: &str,
) -> Result<PathBuf, String> {
    if rel_path.is_empty() {
        return Err(format!("Missing path for {kind}"));
    }
    let rel = Path::new(rel_path);
    if rel.components().any(|comp| {
        matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(format!("{kind} path '{rel_path}' escapes action directory"));
    }
    let candidate = action_dir.join(rel);
    if !candidate.is_file() {
        return Err(format!(
            "Can't find '{}' in action directory '{}'",
            rel_path,
            action_dir.display()
        ));
    }
    let canon_root = fs::canonicalize(action_dir).map_err(|e| {
        format!(
            "Failed to resolve action directory '{}': {e}",
            action_dir.display()
        )
    })?;
    let canon_file = fs::canonicalize(&candidate)
        .map_err(|e| format!("Failed to resolve {kind} '{}': {e}", candidate.display()))?;
    if !canon_file.starts_with(&canon_root) {
        return Err(format!(
            "{kind} path '{rel_path}' resolves outside action directory"
        ));
    }
    Ok(candidate)
}

fn target_node_script(node: &NodeRuns, stage: Stage) -> Option<&str> {
    match stage {
        Stage::Pre => node.pre.as_deref(),
        Stage::Main => Some(node.main.as_str()),
        Stage::Post => node.post.as_deref(),
    }
}

fn disable_maglev(host_env: &[(String, String)], step_env: &[(String, String)]) -> bool {
    let lookup = |pairs: &[(String, String)]| {
        pairs
            .iter()
            .rfind(|(k, _)| k.eq_ignore_ascii_case(NODE_DISABLE_MAGLEV))
            .is_some_and(|(_, v)| contexts::is_true(v))
    };
    lookup(host_env) || lookup(step_env)
}

/// Sets `github.action_repository` and `github.action_ref` to the repository
/// of `reference`; a local action, an image and a script have none.
pub(crate) fn set_action_reference(contexts: &mut JobContexts, reference: &StepReference) {
    if let StepReference::Repository {
        name,
        git_ref,
        repository_type,
        ..
    } = reference
        && !repository_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("self"))
    {
        contexts.set_github("action_repository", name.clone().map(ContextData::String));
        contexts.set_github("action_ref", git_ref.clone().map(ContextData::String));
    } else {
        contexts.set_github("action_repository", None);
        contexts.set_github("action_ref", None);
    }
}

fn resolve_inputs(
    host: &ActionHost<'_>,
    body: &JobBody,
    contexts: &JobContexts,
    step: &Step,
    loaded: &LoadedAction,
    log: &mut dyn ScriptSink,
) -> Result<Vec<(String, String)>, Outcome> {
    let use_container = contexts::variable(body, contexts::USE_CONTAINER_PATH_FOR_TEMPLATE)
        .is_some_and(contexts::is_true);
    let translated = host
        .container
        .and_then(|c| use_container.then(|| contexts.resolved_for_container(&|p| c.resolve(p))));
    let active = translated.as_ref().unwrap_or(contexts);
    let values = active.contexts();
    let templates = Templates::new(&body.file_table, &values, Functions::Step);
    let given = ExpressionLog::new(log);
    let templates = templates.with_trace(given.trace());
    let mut inputs = templates
        .step_inputs(step.inputs.as_ref())
        .map_err(|e| error(&e))?;

    let user_keys: Vec<String> = inputs.iter().map(|(k, _)| k.clone()).collect();
    warn_deprecated_inputs(&user_keys, loaded, log);
    let valid_keys = merge_default_inputs(body, &values, loaded, &mut inputs, log)?;
    warn_unexpected_inputs(&user_keys, &valid_keys, step, log);
    Ok(inputs)
}

fn warn_deprecated_inputs(user_keys: &[String], loaded: &LoadedAction, log: &mut dyn ScriptSink) {
    for key in user_keys {
        if let Some((_, def)) = loaded
            .manifest
            .inputs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            && let Some(msg) = &def.deprecation_message
        {
            log.warning(&format!(
                "Input '{key}' has been deprecated with message: {msg}"
            ));
        }
    }
}

fn merge_default_inputs(
    body: &JobBody,
    values: &Contexts<'_>,
    loaded: &LoadedAction,
    inputs: &mut Vec<(String, String)>,
    log: &mut dyn ScriptSink,
) -> Result<Vec<String>, Outcome> {
    let log = ExpressionLog::new(log);
    let templates =
        Templates::new(&body.file_table, values, Functions::Step).with_trace(log.trace());
    let mut valid_keys = Vec::new();
    if matches!(loaded.manifest.runs, ActionRuns::Docker(_)) {
        valid_keys.push("entryPoint".to_owned());
        valid_keys.push("args".to_owned());
    }
    for (key, def) in &loaded.manifest.inputs {
        if !valid_keys.iter().any(|k| k.eq_ignore_ascii_case(key)) {
            valid_keys.push(key.clone());
        }
        if !inputs.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
            let val = templates
                .default_input(def.default.as_ref())
                .map_err(|e| error(&e))?;
            inputs.push((key.clone(), val));
        }
    }
    Ok(valid_keys)
}

fn warn_unexpected_inputs(
    user_keys: &[String],
    valid_keys: &[String],
    step: &Step,
    log: &mut dyn ScriptSink,
) {
    if !matches!(step.reference, StepReference::Repository { .. }) {
        return;
    }
    let unexpected: Vec<String> = user_keys
        .iter()
        .filter(|k| !valid_keys.iter().any(|v| v.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    if !unexpected.is_empty() {
        log.warning(&format_unexpected_inputs(&unexpected, valid_keys));
    }
}

pub(crate) fn format_unexpected_inputs(unexpected: &[String], valid_keys: &[String]) -> String {
    let valid_part = if valid_keys.is_empty() {
        "[]".to_owned()
    } else {
        format!("['{}']", valid_keys.join("', '"))
    };
    format!(
        "Unexpected input(s) '{}', valid inputs are {valid_part}",
        unexpected.join("', '"),
    )
}

fn print_action_details(
    step: &Step,
    stage: Stage,
    inputs: &[(String, String)],
    env: &[(String, String)],
    log: &mut dyn ScriptSink,
) {
    if stage == Stage::Post {
        log.output("Post job cleanup.");
        return;
    }
    let group_name = match &step.reference {
        StepReference::ContainerRegistry { image } => {
            format!("Run docker://{}", image.as_deref().unwrap_or_default())
        }
        StepReference::Repository {
            name,
            git_ref,
            repository_type,
            path,
        } => {
            if repository_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("self"))
            {
                format!("Run {}", path.as_deref().unwrap_or_default())
            } else {
                let n = name.as_deref().unwrap_or_default();
                let r = git_ref.as_deref().unwrap_or_default();
                let p = path
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .map_or_else(String::new, |p| format!("/{p}"));
                if r.is_empty() {
                    format!("Run {n}{p}")
                } else {
                    format!("Run {n}{p}@{r}")
                }
            }
        }
        StepReference::Script => "Action details".to_owned(),
    };
    log.output(&format!("##[group]{group_name}"));
    let non_empty: Vec<_> = inputs.iter().filter(|(_, v)| !v.is_empty()).collect();
    if !non_empty.is_empty() {
        log.output("with:");
        for (k, v) in non_empty {
            log.output(&format!("  {k}: {v}"));
        }
    }
    if !env.is_empty() {
        log.output("env:");
        for (k, v) in env {
            log.output(&format!("  {k}: {v}"));
        }
    }
    log.output("##[endgroup]");
}

/// Leads the cache clients of the action to the local cache server, when the
/// job uses it and the action can reach it.
fn use_cache_server(settings: &JobSettings, in_container: bool, env: &mut Vec<(String, String)>) {
    let Some(lease) = &settings.cache_server.lease else {
        return;
    };
    let Some(host) = lease.host(in_container) else {
        return;
    };
    set(env, "ACTIONS_CACHE_URL".to_owned(), lease.url(&host));
    // The server speaks the first version of the protocol.
    env.retain(|(name, _)| name != CACHE_SERVICE_V2_VARIABLE);
    let held = |name: &str| {
        let mut variables = env.iter().chain(&settings.env);
        let found = variables.find(|(key, value)| key == name && !value.is_empty());
        found.map(|(_, value)| value.clone())
    };
    if !PROXY_VARIABLES.iter().any(|name| held(name).is_some()) {
        return;
    }
    // A proxy does not reach the server, and must not see the token.
    let direct = held("no_proxy").or_else(|| held("NO_PROXY"));
    let direct = direct.map_or(host.clone(), |direct| format!("{direct},{host}"));
    set(env, "no_proxy".to_owned(), direct.clone());
    set(env, "NO_PROXY".to_owned(), direct);
}

fn build_action_env(
    job: &ScriptJob<'_>,
    contexts: &JobContexts,
    (host, runs): (&ActionHost<'_>, &ActionRuns),
    state_id: &str,
    inputs: &[(String, String)],
    mut env: Vec<(String, String)>,
) -> Result<Vec<(String, String)>, Outcome> {
    for (k, v) in inputs {
        let name = format!("INPUT_{}", k.replace(' ', "_").to_ascii_uppercase());
        set(&mut env, name, v.clone());
    }
    for (name, value) in contexts.step_variables() {
        set(&mut env, name, value);
    }
    add_runtime_server_env(job.body, &mut env)?;
    let in_container = host.container_id.is_some() || matches!(runs, ActionRuns::Docker(_));
    use_cache_server(host.settings, in_container, &mut env);
    if let Some(states) = job.step_states.get(state_id) {
        for (key, value) in states {
            set(&mut env, format!("STATE_{key}"), value.clone());
        }
    }
    Ok(env)
}

fn add_runtime_server_env(body: &JobBody, env: &mut Vec<(String, String)>) -> Result<(), Outcome> {
    let conn = system_connection(body)?;
    let endpoint_url = conn.url.as_deref().unwrap_or_default();
    let pipelines_url = conn_data(conn, PIPELINES_URL);
    let runtime_url = pipelines_url.unwrap_or(endpoint_url);
    let token = conn
        .parameters
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(ACCESS_TOKEN))
        .map_or_default(|(_, v)| v.expose());
    set(
        env,
        "ACTIONS_RUNTIME_URL".to_owned(),
        runtime_url.to_owned(),
    );
    set(env, "ACTIONS_RUNTIME_TOKEN".to_owned(), token.to_owned());
    if let Some(cache_url) = conn_data(conn, CACHE_URL) {
        set(env, "ACTIONS_CACHE_URL".to_owned(), cache_url.to_owned());
    }
    if let Some(results_url) = conn_data(conn, RESULTS_URL) {
        set(
            env,
            "ACTIONS_RESULTS_URL".to_owned(),
            results_url.to_owned(),
        );
    }
    id_token(body, env)?;
    if contexts::variable(body, CACHE_SERVICE_V2).is_some_and(contexts::is_true) {
        set(env, CACHE_SERVICE_V2_VARIABLE.to_owned(), "True".to_owned());
    }
    if let Some(mode) = contexts::variable(body, CACHE_MODE).filter(|s| !s.is_empty()) {
        set(env, "ACTIONS_CACHE_MODE".to_owned(), mode.to_owned());
    }
    orchestration_id(body, env);
    Ok(())
}

fn conn_data<'a>(
    conn: &'a openrunner_protocol::job_message::Endpoint,
    key: &str,
) -> Option<&'a str> {
    conn.data
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// `step` for its stage before or after the main one, whose outputs do not
/// reach the `steps` context.
pub(crate) fn without_outputs(step: &Step) -> Step {
    Step {
        context_name: None,
        ..step.clone()
    }
}

fn build_post_plan(
    step: &Step,
    condition: String,
    base_display_name: &str,
) -> Result<PostStepPlan, RandomError> {
    let trimmed = base_display_name
        .strip_prefix("Pre ")
        .unwrap_or(base_display_name);
    Ok(PostStepPlan {
        record_id: new_guid()?,
        parent_step_id: step.id.clone(),
        step: without_outputs(step),
        display_name: format!("Post {trimmed}"),
        condition,
    })
}

fn local_path_label(step: &Step) -> &str {
    match &step.reference {
        StepReference::Repository { path, .. } => path.as_deref().unwrap_or_default(),
        _ => "",
    }
}

fn action_telemetry_name(step: &Step) -> Option<String> {
    match &step.reference {
        StepReference::ContainerRegistry { image } => image.clone(),
        StepReference::Repository {
            name,
            repository_type,
            path,
            ..
        } => {
            if repository_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("self"))
            {
                path.clone()
            } else {
                match (name.as_deref(), path.as_deref().filter(|s| !s.is_empty())) {
                    (Some(n), Some(p)) => Some(format!("{n}/{p}")),
                    (Some(n), None) => Some(n.to_owned()),
                    (None, _) => None,
                }
            }
        }
        StepReference::Script => None,
    }
}

#[cfg(test)]
#[path = "action_exec_tests.rs"]
mod tests;
