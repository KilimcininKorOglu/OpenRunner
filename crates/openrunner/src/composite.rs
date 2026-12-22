//! Executes `using: composite` actions with isolated `steps` and `inputs` scopes.

use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::{ContextData, Step, StepReference, Token, TokenValue};
use openrunner_template::{CompositeRuns, CompositeStep, CompositeStepKind, Functions, Templates};
use openrunner_worker::node::ContainerLibc;
use openrunner_worker::process::Cancel;

use crate::action_exec::{
    self, ActionHost, Nesting, PostStepPlan, Stage, StepIds, set_action_reference,
};
use crate::actions::{
    self, ActionStore, LoadedAction, MAX_COMPOSITE_DEPTH, resolve_composite_uses,
};
use crate::contexts::{EnvScope, JobContexts, StepResult};
use crate::script::{self, Host as ScriptHost, Job as ScriptJob, Outcome, Sink as ScriptSink};
use crate::steps::CONTINUE_ON_ERROR_MSG;

/// The `github` values that each child gets from its composite action.
const CHILD_GITHUB_KEYS: &[&str] = &["action_path", "action_status"];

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
    child_posts: Vec<PostStepPlan>,
}

impl CompRunState {
    fn new() -> Self {
        Self {
            status: JobStatus::Success,
            ended: false,
            child_posts: Vec::new(),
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

    /// How the composite action ended; its children wrote their errors.
    fn outcome(&self) -> Outcome {
        match self.status {
            JobStatus::Success | JobStatus::Skipped => Outcome::Succeeded,
            JobStatus::Failure => Outcome::Reported,
            JobStatus::Cancelled => Outcome::Canceled,
        }
    }
}

/// Runs the `Main` stage of a composite action.
#[expect(clippy::too_many_arguments, reason = "composite execution context")]
pub(crate) async fn run_composite_main(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    comp: &CompositeRuns,
    inputs: &[(String, String)],
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
) -> (Outcome, Vec<PostStepPlan>) {
    if nesting.depth >= MAX_COMPOSITE_DEPTH {
        return (
            Outcome::Error(format!(
                "Composite action recursion limit ({MAX_COMPOSITE_DEPTH}) exceeded"
            )),
            Vec::new(),
        );
    }

    let saved = enter_composite_scope(contexts, inputs);
    let mut state = CompRunState::new();

    if let Err(err) = prepare_local_jit_uses(host, job, actions, loaded, comp, log).await {
        leave_composite_scope(contexts, saved.steps, saved.inputs);
        return (Outcome::Error(err), state.child_posts);
    }

    let workspace = script::github_text(contexts, "workspace").unwrap_or_default();
    let family = Family {
        loaded,
        state_id: ids.state_id,
        inputs,
        step_env: step_env(contexts),
        workspace: &workspace,
        origin: nesting.root.unwrap_or(&step.reference),
        nesting: nesting.inside(step),
    };
    for (idx, cstep) in comp.steps.iter().enumerate() {
        run_composite_child(
            host,
            job,
            actions,
            contexts,
            &family,
            cstep,
            idx,
            container_libc,
            cancel,
            log,
            &mut state,
        )
        .await;
        if state.ended {
            break;
        }
    }

    set_action_reference(contexts, &step.reference);
    contexts.restore_github(saved.github);
    contexts.restore_env(saved.env);
    let outputs = evaluate_outputs(job, contexts, loaded, inputs, log, &mut state);
    leave_composite_scope(contexts, saved.steps, saved.inputs);
    if let Some(parent_ctx) = step.context_name.as_deref() {
        for (key, value) in outputs {
            contexts.set_step_output(parent_ctx, &key, &value);
        }
    }
    (state.outcome(), state.child_posts)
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

async fn prepare_local_jit_uses(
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
    let mut refs = Vec::new();
    for cstep in &comp.steps {
        if let CompositeStepKind::Uses { uses, .. } = &cstep.kind
            && let Some(parsed) = actions::parse_uses_reference(uses)?
        {
            refs.push(parsed);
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
    cstep: &CompositeStep,
    idx: usize,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    state: &mut CompRunState,
) {
    contexts.set_inputs(family.inputs);
    set_child_github(contexts, family, state.status);
    // A child whose `env` cannot be read runs without it and fails.
    let env = rebuild_child_env(job, contexts, &family.step_env, cstep.env.as_ref());
    if let Err(err) = &env {
        log.error(err);
    }
    match eval_child_if(job, contexts, &cstep.if_condition, state.status) {
        Ok(true) => {}
        Ok(false) => {
            contexts.set_step_result(&cstep.id, StepResult::Skipped, StepResult::Skipped);
            return;
        }
        Err(err) => {
            log.error(&err);
            contexts.set_step_result(&cstep.id, StepResult::Failure, StepResult::Failure);
            state.status = JobStatus::Failure;
            state.ended = true;
            return;
        }
    }
    let mut outcome = match (actions.child_id(family.state_id, idx), &cstep.kind) {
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
                cstep,
                (&id, uses, with.as_ref()),
                family,
                container_libc,
                cancel,
                log,
                state,
            )
            .await
        }
    };
    if env.is_err() && outcome == Outcome::Succeeded {
        outcome = Outcome::Reported;
    }
    finish_composite_child(job, contexts, cstep, &outcome, log, state);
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
    status: JobStatus,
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
    cstep: &CompositeStep,
    (child_guid, uses, with): (&str, &str, Option<&Token>),
    family: &Family<'_>,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    state: &mut CompRunState,
) -> Outcome {
    let step_ref = match resolve_composite_uses(uses, family.loaded) {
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
        Stage::Main,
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
    if let Some(post_plan) = ran.register_post {
        state.child_posts.push(post_plan);
    }
    ran.ran.merged()
}

fn finish_composite_child(
    job: &ScriptJob<'_>,
    contexts: &mut JobContexts,
    cstep: &CompositeStep,
    outcome: &Outcome,
    log: &mut dyn ScriptSink,
    state: &mut CompRunState,
) {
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
    contexts.set_step_result(&cstep.id, raw, conclusion);
    state.merge(conclusion);
}

/// Writes the error of a child, if any, and gives its result.
fn report_child(outcome: &Outcome, log: &mut dyn ScriptSink) -> StepResult {
    if let Some(line) = outcome.error() {
        log.error(&line);
    }
    match outcome {
        Outcome::Succeeded => StepResult::Success,
        Outcome::Canceled => StepResult::Cancelled,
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
            state.merge(StepResult::Failure);
            Vec::new()
        }
    }
}

/// Runs deferred `Post` hooks registered by steps inside a composite action in LIFO order.
/// `nesting` is the place of these steps.
#[expect(clippy::too_many_arguments, reason = "composite post cleanup context")]
pub(crate) async fn run_composite_post(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    parent_state_id: &str,
    container_libc: &mut Option<ContainerLibc>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    nesting: Nesting<'_>,
) -> Outcome {
    let Some(mut children) = actions.composite_posts.remove(parent_state_id) else {
        return Outcome::Succeeded;
    };
    let workspace = script::github_text(contexts, "workspace").unwrap_or_default();
    let mut state = CompRunState::new();

    while let Some(plan) = children.pop() {
        let should_run = eval_post_condition(job, contexts, &plan.condition);
        if !should_run {
            continue;
        }
        let Ok(child_loaded) = actions::load_action(
            actions,
            &plan.step.reference,
            std::path::Path::new(&workspace),
        ) else {
            log.error(&format!("Failed to load post step '{}'", plan.display_name));
            state.merge(StepResult::Failure);
            continue;
        };
        let ran = Box::pin(action_exec::run_nested_action(
            host,
            job,
            actions,
            contexts,
            &plan.step,
            Stage::Post,
            StepIds {
                record_id: &plan.record_id,
                state_id: &plan.parent_step_id,
                base_display_name: &plan.display_name,
            },
            &child_loaded,
            container_libc,
            cancel,
            log,
            nesting,
        ))
        .await;
        state.merge(report_child(&ran.ran.merged(), log));
    }
    state.outcome()
}

fn eval_post_condition(job: &ScriptJob<'_>, contexts: &JobContexts, condition: &str) -> bool {
    let values = contexts.contexts();
    let templates = Templates::new(&job.body.file_table, &values, Functions::Step);
    let token = Token::new(TokenValue::Expression(condition.to_owned()));
    let job_status = match contexts.get("job") {
        Some(ContextData::Dictionary(pairs)) => match pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("status"))
            .and_then(|(_, v)| v.as_ref())
        {
            Some(ContextData::String(s)) if s.eq_ignore_ascii_case("failure") => JobStatus::Failure,
            Some(ContextData::String(s)) if s.eq_ignore_ascii_case("cancelled") => {
                JobStatus::Cancelled
            }
            _ => JobStatus::Success,
        },
        _ => JobStatus::Success,
    };
    templates.step_if(Some(&token), job_status).unwrap_or(true)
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
