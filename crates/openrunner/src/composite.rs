//! Executes `using: composite` actions with isolated `steps` and `inputs` scopes.

use std::borrow::Cow;
use std::pin::pin;

use openrunner_expr::{JobStatus, StepStatus};
use openrunner_protocol::job_message::{ContextData, Step, StepReference, Token, TokenValue};
use openrunner_template::{CompositeRuns, CompositeStep, CompositeStepKind, Functions, Templates};
use openrunner_worker::node::ContainerLibc;
use openrunner_worker::process::Cancel;

use crate::action_exec::{self, ActionHost, Nesting, Stage, StepIds, set_action_reference};
use crate::actions::{self, ActionStore, LoadedAction};
use crate::composite_markers::{self, Started};
use crate::contexts::{self, EnvScope, JobContexts, StepResult};
use crate::display_name::FALLBACK;
use crate::job::Stop;
use crate::script::{self, Host as ScriptHost, Job as ScriptJob, Outcome, Sink as ScriptSink};
use crate::self_repository;
use crate::step_cancel::{StepCancel, once_cancelled};
use crate::steps::CONTINUE_ON_ERROR_MSG;

/// The error of a child that ran when the time of the workflow step was over.
const TIMED_OUT: &str = "The action has timed out.";

/// The `github` values that each child gets from its composite action.
const CHILD_GITHUB_KEYS: &[&str] = &["action_path", "action_status"];

/// The job variable that lets the children of a nested composite action start
/// with the repository of that action, not with the one of the workflow step.
const OWN_GITHUB: &str = "actions_fix_embedded_github_context";

/// The contexts of the composite action itself, which its children replace.
struct SavedScope {
    github: Vec<(String, Option<ContextData>)>,
    env: EnvScope,
    steps: Option<ContextData>,
    inputs: Option<ContextData>,
}

/// What the children of one composite action share.
struct Family<'a> {
    loaded: &'a LoadedAction,
    stage: Stage,
    /// The id of the composite action in the state of the job.
    state_id: &'a str,
    inputs: &'a [(String, String)],
    /// The `env` values that come from the composite action and the ones
    /// around it.
    step_env: Vec<(String, String)>,
    workspace: &'a str,
    /// The action whose repository each child starts with.
    origin: &'a StepReference,
    nesting: Nesting<'a>,
}

/// How the children of a composite action went so far.
struct CompRunState {
    status: JobStatus,
    /// True when no further child may run.
    ended: bool,
}

/// A child that takes part in a stage.
struct Child<'a> {
    index: usize,
    step: &'a CompositeStep,
    condition: Token,
}

impl CompRunState {
    fn new() -> Self {
        Self {
            status: JobStatus::Success,
            ended: false,
        }
    }

    /// Adds the conclusion of a child; a cancelled composite stays cancelled.
    fn merge(&mut self, conclusion: StepResult) {
        self.status = match (self.status, conclusion) {
            (JobStatus::Cancelled, _) | (_, StepResult::Cancelled) => JobStatus::Cancelled,
            (_, StepResult::Failure) => JobStatus::Failure,
            (status, StepResult::Success | StepResult::Skipped) => status,
        };
    }

    /// The statuses for the condition of a child in `stage`, which asks for
    /// the composite action only in the main stage.
    fn for_condition(&self, stage: Stage, job: JobStatus) -> StepStatus {
        match stage {
            Stage::Main => StepStatus {
                around: self.status,
                job,
            },
            Stage::Pre | Stage::Post => job.into(),
        }
    }

    /// How the composite action ended; its children wrote their errors.
    fn outcome(&self) -> Outcome {
        match self.status {
            JobStatus::Success | JobStatus::Skipped => Outcome::Succeeded,
            JobStatus::Failure => Outcome::Reported,
            JobStatus::Cancelled => Outcome::CanceledReported,
        }
    }
}

/// Runs one stage of a composite action.
#[expect(clippy::too_many_arguments, reason = "composite execution context")]
pub(crate) async fn run_composite_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    comp: &CompositeRuns,
    inputs: &[(String, String)],
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
) -> Outcome {
    let children = match children_of(stage, loaded, comp, actions, ids.state_id) {
        Ok(children) => children,
        Err(message) => return Outcome::Error(message),
    };
    let scope = composite_markers::wanted(job.body, host.settings)
        .then(|| composite_markers::scope(nesting, step, stage))
        .transpose();
    let scope = match scope {
        Ok(scope) => scope,
        Err(err) => return Outcome::Error(err.to_string()),
    };
    let saved = enter_composite_scope(contexts, inputs);
    let mut progress = CompRunState::new();
    let workspace = script::github_text(contexts, "workspace").unwrap_or_default();
    let own_github = contexts::variable(job.body, OWN_GITHUB).is_some_and(contexts::is_true);
    let family = Family {
        loaded,
        stage,
        state_id: ids.state_id,
        inputs,
        step_env: step_env(contexts),
        workspace: &workspace,
        origin: nesting
            .root
            .filter(|_| !own_github)
            .map_or(&step.reference, |root| root.reference),
        nesting: nesting.inside(step, ids.record_id, scope.as_deref()),
    };
    for child in children {
        run_composite_child(
            host,
            job,
            actions,
            contexts,
            &family,
            &child,
            container_libc,
            log,
            &mut progress,
        )
        .await;
        if progress.ended {
            break;
        }
    }
    // Each child followed the stop of the job by itself. The step around them
    // only notes it, after them.
    cancel.fired();
    match stage {
        Stage::Pre => {}
        Stage::Main => {
            actions.composite(ids.state_id).steps = contexts.get("steps").cloned();
        }
        Stage::Post => {
            contexts.push_empty_steps();
        }
    }

    set_action_reference(contexts, &step.reference);
    contexts.restore_github(saved.github);
    contexts.restore_env(saved.env);
    let outputs = evaluate_outputs(job, contexts, loaded, inputs, log, &mut progress);
    leave_composite_scope(contexts, saved.steps, saved.inputs);
    if let Some(parent_ctx) = step.context_name.as_deref() {
        for (key, value) in outputs {
            contexts.set_step_output(parent_ctx, &key, &value);
        }
    }
    progress.outcome()
}

/// The children that take part in `stage`, in the order they run.
fn children_of<'a>(
    stage: Stage,
    loaded: &LoadedAction,
    comp: &'a CompositeRuns,
    actions: &mut ActionStore,
    id: &str,
) -> Result<Vec<Child<'a>>, String> {
    let steps = comp.steps.iter().enumerate();
    let with = |(index, step): (usize, &'a CompositeStep), condition: String| Child {
        index,
        step,
        condition: Token::new(TokenValue::Expression(condition)),
    };
    Ok(match stage {
        Stage::Pre => steps
            .zip(actions.child_hooks(loaded, comp)?)
            .filter_map(|(step, hooks)| Some(with(step, hooks.pre?)))
            .collect(),
        Stage::Main => steps
            .map(|(index, step)| Child {
                index,
                step,
                condition: step.if_condition.clone(),
            })
            .collect(),
        Stage::Post => {
            let posts = &actions.composite(id).posts;
            steps
                .rev()
                .filter_map(|step| Some(with(step, posts.get(&step.0)?.clone())))
                .collect()
        }
    })
}

fn enter_composite_scope(contexts: &mut JobContexts, inputs: &[(String, String)]) -> SavedScope {
    SavedScope {
        github: contexts.snapshot_github(CHILD_GITHUB_KEYS),
        env: contexts.env_scope(),
        steps: contexts.push_empty_steps(),
        inputs: contexts.set_inputs(inputs),
    }
}

fn leave_composite_scope(
    contexts: &mut JobContexts,
    steps: Option<ContextData>,
    inputs: Option<ContextData>,
) {
    contexts.swap_context("steps", steps);
    contexts.swap_context("inputs", inputs);
}

/// The `env` values that come from the step itself.
fn step_env(contexts: &JobContexts) -> Vec<(String, String)> {
    let mut env = script::env_context(contexts);
    env.retain(|(name, _)| contexts.is_step_env(name));
    env
}

/// The `github` values a child starts with.
fn set_child_github(contexts: &mut JobContexts, family: &Family<'_>, status: JobStatus) {
    set_action_reference(contexts, family.origin);
    let path = family.loaded.action_dir.display().to_string();
    contexts.set_github("action_path", Some(ContextData::String(path)));
    let status = status_text(status).to_owned();
    contexts.set_github("action_status", Some(ContextData::String(status)));
}

/// Downloads the actions that a local composite action uses.
pub(crate) async fn prepare_local_jit_uses(
    host: &ActionHost<'_>,
    job: &ScriptJob<'_>,
    actions: &mut ActionStore,
    loaded: &LoadedAction,
    comp: &CompositeRuns,
    log: &mut dyn ScriptSink,
) -> Result<(), String> {
    if !loaded.is_local {
        return Ok(());
    }
    log.output(actions::PREPARE_ACTIONS);
    let mut refs = Vec::new();
    for cstep in &comp.steps {
        if let CompositeStepKind::Uses { uses, .. } = &cstep.kind
            && let Some(action) = actions.remote_use(uses, None)?
        {
            if self_repository::path_of(uses).is_some() {
                log.debug(&self_repository::note(&action));
            }
            refs.push(action);
        }
    }
    if refs.is_empty() {
        return Ok(());
    }
    actions::prepare_jit_uses(
        host.http_client,
        host.settings,
        host.plan_id,
        host.job_id,
        job.body,
        actions,
        &refs,
        log,
    )
    .await
}

#[expect(clippy::too_many_arguments, reason = "composite child step executor")]
async fn run_composite_child(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    family: &Family<'_>,
    child: &Child<'_>,
    container_libc: &mut Option<ContainerLibc>,
    log: &mut dyn ScriptSink,
    state: &mut CompRunState,
) {
    let cstep = child.step;
    if family.stage == Stage::Post {
        // What a child writes here does not reach the next one.
        let steps = actions.composite(family.state_id).steps.clone();
        contexts.push_empty_steps();
        if steps.is_some() {
            contexts.swap_context("steps", steps);
        }
    }
    contexts.set_inputs(family.inputs);
    set_child_github(contexts, family, state.status);
    // A child whose `env` cannot be read runs without it and fails.
    let env = rebuild_child_env(job, contexts, &family.step_env, cstep.env.as_ref());
    if let Err(err) = &env {
        log.error(err);
    }
    let mut name = Cow::Borrowed(FALLBACK);
    let started = family.nesting.scope.map(|scope| {
        let shown =
            composite_markers::child_name(job.body, contexts, actions, family.loaded, cstep, log);
        let started = Started::write(scope, &cstep.id, &shown, log);
        name = Cow::Owned(shown);
        started
    });
    let stop = see_stop_before_child(host, contexts);
    let status = state.for_condition(family.stage, contexts.job_status());
    log.debug(&format!("Evaluating condition for step: '{name}'"));
    let runs = match stop {
        Stop::Run | Stop::Cancel => eval_child_if(job, contexts, &child.condition, status),
        Stop::Shutdown => {
            log.debug("Skip evaluate condition on runner shutdown.");
            Ok(false)
        }
        Stop::CancelTimeout => Ok(false),
    };
    let (raw, conclusion) = match runs {
        Ok(true) => {
            log.debug(&format!("Starting: {name}"));
            let mut outcome = watch_child(
                host,
                job,
                actions,
                contexts,
                family,
                child,
                (stop, &name),
                container_libc,
                log,
            )
            .await;
            if env.is_err() && outcome == Outcome::Succeeded {
                outcome = Outcome::Reported;
            }
            let results = finish_composite_child(job, contexts, cstep, &outcome, log);
            log.debug(&format!("Finished: {name}"));
            results
        }
        Ok(false) => (StepResult::Skipped, StepResult::Skipped),
        Err(err) => {
            log.error(&err);
            state.ended = true;
            (StepResult::Failure, StepResult::Failure)
        }
    };
    contexts.set_step_result(&cstep.id, raw, conclusion);
    if state.ended {
        state.status = JobStatus::Failure;
    } else {
        state.merge(conclusion);
    }
    if let Some(started) = started {
        started.end(raw, conclusion, log);
    }
}

/// The stop of the job now. The contexts of a cancelled job say so.
fn see_stop(host: &ActionHost<'_>, contexts: &mut JobContexts) -> Stop {
    let stop = *host.stop.borrow();
    if matches!(stop, Stop::Cancel | Stop::CancelTimeout) {
        contexts.set_job_status(JobStatus::Cancelled);
    }
    stop
}

/// The stop of the job before a child. A job that shuts down while a child is
/// left is a cancelled one.
fn see_stop_before_child(host: &ActionHost<'_>, contexts: &mut JobContexts) -> Stop {
    let stop = see_stop(host, contexts);
    if stop == Stop::Shutdown {
        contexts.set_job_status(JobStatus::Cancelled);
    }
    stop
}

/// Runs a child until it ends, the stop of the job ends it, or the time of
/// the workflow step is over.
#[expect(clippy::too_many_arguments, reason = "composite child step executor")]
async fn watch_child(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    family: &Family<'_>,
    child: &Child<'_>,
    (stop, name): (Stop, &str),
    container_libc: &mut Option<ContainerLibc>,
    log: &mut dyn ScriptSink,
) -> Outcome {
    let after = once_cancelled(stop, contexts).map(|mut after| {
        let status = status_text(JobStatus::Cancelled).to_owned();
        after.set_github("action_status", Some(ContextData::String(status)));
        after
    });
    let file_table = &job.body.file_table;
    let watched = StepCancel::new(
        host.stop,
        &child.condition,
        name,
        file_table,
        after,
        host.deadline,
    );
    let outcome = {
        let signal = pin!(watched.fired());
        let mut cancel = Cancel::new(signal);
        execute_child(
            host,
            job,
            actions,
            contexts,
            family,
            child,
            container_libc,
            &mut cancel,
            log,
        )
        .await
    };
    let notes = watched.into_notes();
    for line in notes.debug {
        log.debug(&line);
    }
    for line in notes.errors {
        log.error(&line);
    }
    match (outcome, see_stop(host, contexts)) {
        (Outcome::Canceled, Stop::Run) => Outcome::Error(TIMED_OUT.to_owned()),
        (outcome, _) => outcome,
    }
}

/// Runs what the child is: a script or an action.
#[expect(clippy::too_many_arguments, reason = "composite child step executor")]
async fn execute_child(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    family: &Family<'_>,
    child: &Child<'_>,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Outcome {
    let cstep = child.step;
    match (actions.child_id(family.state_id, child.index), &cstep.kind) {
        (Err(err), _) => Outcome::Error(err.to_string()),
        (Ok(id), CompositeStepKind::Run { run, shell }) => {
            run_composite_script(host, job, contexts, cstep, &id, (run, shell), cancel, log).await
        }
        (Ok(id), CompositeStepKind::Uses { uses, with }) => {
            run_composite_uses(
                host,
                job,
                actions,
                contexts,
                child,
                (&id, uses, with.as_ref()),
                family,
                container_libc,
                cancel,
                log,
            )
            .await
        }
    }
}

fn rebuild_child_env(
    job: &ScriptJob<'_>,
    contexts: &mut JobContexts,
    parent_env: &[(String, String)],
    step_env: Option<&Token>,
) -> Result<(), String> {
    contexts.clear_env();
    for (k, v) in &job.env {
        contexts.set_env(k, v);
    }
    for (k, v) in parent_env {
        contexts.set_step_env(k, v);
    }
    let values = contexts.contexts();
    let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
    let pairs = templates
        .step_env(step_env)
        .map_err(|err| err.to_string())?;
    for (k, v) in pairs {
        contexts.set_step_env(&k, &v);
    }
    Ok(())
}

fn eval_child_if(
    job: &ScriptJob<'_>,
    contexts: &JobContexts,
    condition: &Token,
    status: StepStatus,
) -> Result<bool, String> {
    let values = contexts.contexts();
    let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
    templates
        .step_if(Some(condition), status)
        .map_err(|err| err.to_string())
}

#[expect(clippy::too_many_arguments, reason = "composite script step runner")]
async fn run_composite_script(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    contexts: &mut JobContexts,
    cstep: &CompositeStep,
    id: &str,
    tokens: (&Token, &Token),
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Outcome {
    set_action_reference(contexts, &StepReference::Script);
    let step = match build_script_step(host, job, contexts, cstep, id, tokens) {
        Ok(step) => step,
        Err(msg) => return Outcome::Error(msg),
    };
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
    let ran = Box::pin(script::run(&script_host, job, &step, contexts, cancel, log)).await;
    ran.merged()
}

fn build_script_step(
    host: &ActionHost<'_>,
    job: &ScriptJob<'_>,
    contexts: &JobContexts,
    cstep: &CompositeStep,
    id: &str,
    (run_token, shell_token): (&Token, &Token),
) -> Result<Step, String> {
    let use_container =
        crate::contexts::variable(job.body, crate::contexts::USE_CONTAINER_PATH_FOR_TEMPLATE)
            .is_some_and(crate::contexts::is_true);
    let translated = host
        .container
        .and_then(|c| use_container.then(|| contexts.resolved_for_container(&|p| c.resolve(p))));
    let active = translated.as_ref().unwrap_or(contexts);
    let values = active.contexts();
    let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
    let script_text = templates
        .step_scalar(Some(run_token), "composite run")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let shell_text = templates
        .step_scalar(Some(shell_token), "composite shell")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let workdir = templates
        .step_scalar(
            cstep.working_directory.as_ref(),
            "composite working-directory",
        )
        .map_err(|e| e.to_string())?;

    let mut map = vec![
        (
            Token::new(TokenValue::String("script".to_owned())),
            Token::new(TokenValue::String(script_text)),
        ),
        (
            Token::new(TokenValue::String("shell".to_owned())),
            Token::new(TokenValue::String(shell_text)),
        ),
    ];
    if let Some(dir) = workdir.filter(|d| !d.is_empty()) {
        map.push((
            Token::new(TokenValue::String("workingDirectory".to_owned())),
            Token::new(TokenValue::String(dir)),
        ));
    }

    Ok(Step {
        id: id.to_owned(),
        name: (!cstep.id.is_empty()).then(|| cstep.id.clone()),
        context_name: (!cstep.id.is_empty()).then(|| cstep.id.clone()),
        display_name: None,
        display_name_token: None,
        condition: "success()".to_owned(),
        continue_on_error: cstep.continue_on_error.clone(),
        timeout_in_minutes: None,
        reference: StepReference::Script,
        environment: None,
        inputs: Some(Token::new(TokenValue::Mapping(map))),
        background: false,
    })
}

#[expect(clippy::too_many_arguments, reason = "composite uses step runner")]
async fn run_composite_uses(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    child: &Child<'_>,
    (child_guid, uses, with): (&str, &str, Option<&Token>),
    family: &Family<'_>,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Outcome {
    let cstep = child.step;
    let step_ref = match actions.resolve_use(uses, family.loaded) {
        Ok(r) => r,
        Err(msg) => return Outcome::Error(msg),
    };
    let workspace = std::path::Path::new(family.workspace);
    let child_loaded = match actions::load_action(actions, &step_ref, workspace) {
        Ok(l) => l,
        Err(msg) => return Outcome::Error(msg),
    };
    let child_step = Step {
        id: child_guid.to_owned(),
        name: (!cstep.id.is_empty()).then(|| cstep.id.clone()),
        context_name: (!cstep.id.is_empty()).then(|| cstep.id.clone()),
        display_name: None,
        display_name_token: None,
        condition: "success()".to_owned(),
        continue_on_error: cstep.continue_on_error.clone(),
        timeout_in_minutes: None,
        reference: step_ref,
        environment: cstep.env.clone(),
        inputs: with.cloned(),
        background: false,
    };
    let ran = Box::pin(action_exec::run_nested_action(
        host,
        job,
        actions,
        contexts,
        &child_step,
        family.stage,
        StepIds {
            record_id: child_guid,
            state_id: child_guid,
            base_display_name: uses,
        },
        &child_loaded,
        container_libc,
        cancel,
        log,
        family.nesting,
    ))
    .await;
    if let Some(post) = ran.register_post {
        let posts = &mut actions.composite(family.state_id).posts;
        posts.entry(child.index).or_insert(post.condition);
    }
    ran.ran.merged()
}

/// The result of a child that ran, before and after its `continue-on-error`.
fn finish_composite_child(
    job: &ScriptJob<'_>,
    contexts: &JobContexts,
    cstep: &CompositeStep,
    outcome: &Outcome,
    log: &mut dyn ScriptSink,
) -> (StepResult, StepResult) {
    let raw = report_child(outcome, log);
    let mut conclusion = raw;
    if raw == StepResult::Failure
        && let Some(token) = &cstep.continue_on_error
    {
        let values = contexts.contexts();
        let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
        match templates.step_continue_on_error(Some(token)) {
            Ok(true) => conclusion = StepResult::Success,
            Ok(false) => {}
            Err(err) => {
                log.error(CONTINUE_ON_ERROR_MSG);
                log.error(&err.to_string());
            }
        }
    }
    (raw, conclusion)
}

/// Writes the error of a child, if any, and gives its result.
fn report_child(outcome: &Outcome, log: &mut dyn ScriptSink) -> StepResult {
    if let Some(line) = outcome.error() {
        log.error(&line);
    }
    match outcome {
        Outcome::Succeeded => StepResult::Success,
        Outcome::Canceled | Outcome::CanceledReported => StepResult::Cancelled,
        Outcome::Failed(_) | Outcome::Error(_) | Outcome::Reported => StepResult::Failure,
    }
}

fn evaluate_outputs(
    job: &ScriptJob<'_>,
    contexts: &mut JobContexts,
    loaded: &LoadedAction,
    inputs: &[(String, String)],
    log: &mut dyn ScriptSink,
    state: &mut CompRunState,
) -> Vec<(String, String)> {
    let Some(token) = &loaded.manifest.outputs else {
        return Vec::new();
    };
    contexts.set_inputs(inputs);
    let values = contexts.contexts();
    let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
    match templates.composite_outputs(Some(token)) {
        Ok(pairs) => pairs,
        Err(err) => {
            log.error(&err.to_string());
            state.status = JobStatus::Failure;
            Vec::new()
        }
    }
}

fn status_text(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Success => "success",
        JobStatus::Failure => "failure",
        JobStatus::Cancelled => "cancelled",
        JobStatus::Skipped => "skipped",
    }
}

#[cfg(test)]
#[path = "composite_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "composite_scope_tests.rs"]
mod scope_tests;

#[cfg(test)]
#[path = "composite_error_tests.rs"]
mod error_tests;

#[cfg(test)]
#[path = "composite_stage_tests.rs"]
mod stage_tests;

#[cfg(test)]
#[path = "composite_marker_tests.rs"]
mod marker_tests;
