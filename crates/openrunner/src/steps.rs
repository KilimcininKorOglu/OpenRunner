//! The container and script steps of a job that was set up:
//! "Initialize containers", every workflow script step in order, and the post
//! job step "Stop containers", run with the job's stop signal.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::pin::pin;
use std::time::SystemTime;

use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::{ContextData, JobBody, Step, Token, TokenValue};
use openrunner_protocol::run_service::{OutputValue, Telemetry};
use openrunner_template::{Functions, Templates};
use openrunner_worker::containers::{self, Cli, ContainerError, Start, State, StopOptions};
use openrunner_worker::log::LogError;
use openrunner_worker::mask;
use openrunner_worker::matcher::MatcherSet;
use openrunner_worker::prepare;
use openrunner_worker::process::Cancel;
use openrunner_worker::queue::{Sender, TaskResult};
use openrunner_worker::timeline::{COMPLETE_JOB, Issue, StepLog, StepRun, Timeline};
use openrunner_worker::workflow_commands::CommandState;
use openrunner_worker::zip;
use tokio::sync::watch;

use crate::contexts::{self, JobContexts, StepResult};
use crate::display_name::StepDisplayName;
use crate::job::{SHUTDOWN_SIGNAL, Stop, signalled};
use crate::script::{
    self, HookHost, HookSpec, HookStage, Host as ScriptHost, Job as ScriptJob,
    Outcome as ScriptOutcome, Ran as ScriptRan,
};
use crate::set_up::Prepared;
use crate::setup::{HookStep, JobSettings, PreparedJob, Reached};

/// The name of the pre-job hook step.
pub const SET_UP_RUNNER: &str = "Set up runner";
/// The name of the step that starts the job container.
pub const INITIALIZE: &str = "Initialize containers";
/// The name of the post job step that removes it.
pub const STOP: &str = "Stop containers";
/// The name of the post-job hook step.
pub const COMPLETE_RUNNER: &str = "Complete runner";
/// Environment variable naming the pre-job host hook script.
pub const HOOK_JOB_STARTED: &str = "ACTIONS_RUNNER_HOOK_JOB_STARTED";
/// Environment variable naming the post-job host hook script.
pub const HOOK_JOB_COMPLETED: &str = "ACTIONS_RUNNER_HOOK_JOB_COMPLETED";
/// The message a cut step writes.
pub const CANCELED: &str = "The operation was canceled.";

const CONTINUE_ON_ERROR_MSG: &str = "The step failed and an error occurred when attempting to determine whether to continue on error.";

/// What the container steps of a job start from.
pub struct ContainerJob<'a> {
    pub prepared: &'a Prepared,
    pub settings: &'a JobSettings,
    /// The id of the record of "Stop containers".
    pub stop_id: &'a str,
}

/// All prepared inputs needed to execute the steps of a job.
pub(crate) struct RunPlan<'a> {
    pub settings: &'a JobSettings,
    pub stop_id: &'a str,
    pub complete_id: &'a str,
    pub body: &'a JobBody,
    pub prepared: PreparedJob,
}

/// How the steps of a job ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Steps {
    pub reached: Reached,
    /// The stop when the last step record was completed.
    pub stop: Stop,
    pub job_outputs: BTreeMap<String, OutputValue>,
    pub telemetry: Vec<Telemetry>,
}

/// How "Initialize containers" ended.
enum Initialized {
    Started,
    Failed(String),
    /// The stop cut it.
    Cut(Stop),
}

enum CancelDecision {
    Continue,
    Cancel { error: Option<String> },
}

#[derive(Default)]
struct CancelNotes {
    debug: Vec<String>,
    errors: Vec<String>,
}

struct LoopState<'a> {
    contexts: JobContexts,
    job_env: Vec<(String, String)>,
    prepend_path: Vec<String>,
    step_states: HashMap<String, Vec<(String, String)>>,
    command_state: CommandState,
    matchers: MatcherSet,
    telemetry: Vec<Telemetry>,
    defaults_run: Option<Vec<(String, String)>>,
    container_state: State,
    selinux: bool,
    default_shell: Option<String>,
    job_result: Option<TaskResult>,
    stop: &'a watch::Receiver<Stop>,
    logged: &'a mut bool,
}

/// Merges a completed task result into the accumulated job result, keeping
/// the more severe outcome (`Succeeded < SucceededWithIssues < Failed < Canceled < Skipped < Abandoned`).
#[must_use]
pub(crate) fn merge_task_results(current: Option<TaskResult>, coming: TaskResult) -> TaskResult {
    let Some(current) = current else {
        return coming;
    };
    if rank(current) > rank(TaskResult::Failed) {
        return current;
    }
    if rank(coming) >= rank(current) {
        coming
    } else {
        current
    }
}

fn rank(result: TaskResult) -> u8 {
    match result {
        TaskResult::Succeeded => 0,
        TaskResult::SucceededWithIssues => 1,
        TaskResult::Failed => 2,
        TaskResult::Canceled => 3,
        TaskResult::Skipped => 4,
        TaskResult::Abandoned => 5,
    }
}

fn to_job_status(result: Option<TaskResult>) -> JobStatus {
    match result.unwrap_or(TaskResult::Succeeded) {
        TaskResult::Succeeded | TaskResult::SucceededWithIssues => JobStatus::Success,
        TaskResult::Failed | TaskResult::Abandoned => JobStatus::Failure,
        TaskResult::Canceled => JobStatus::Cancelled,
        TaskResult::Skipped => JobStatus::Skipped,
    }
}

fn to_step_result(result: TaskResult) -> StepResult {
    match result {
        TaskResult::Succeeded | TaskResult::SucceededWithIssues => StepResult::Success,
        TaskResult::Failed | TaskResult::Abandoned => StepResult::Failure,
        TaskResult::Canceled => StepResult::Cancelled,
        TaskResult::Skipped => StepResult::Skipped,
    }
}

fn set_job_result(
    job_result: &mut Option<TaskResult>,
    contexts: &mut JobContexts,
    coming: TaskResult,
) {
    let merged = merge_task_results(*job_result, coming);
    *job_result = Some(merged);
    contexts.set_job_status(to_job_status(Some(merged)));
}

/// Runs the container and workflow steps of `plan`; `logged` turns true once
/// the job log has the line of a shutdown.
///
/// # Errors
///
/// The first log write that failed. "Stop containers" runs whenever
/// "Initialize containers" started it, even if earlier steps failed.
pub(crate) async fn run<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    plan: RunPlan<'_>,
    stop: &watch::Receiver<Stop>,
    logged: &mut bool,
) -> Result<Steps, LogError> {
    let RunPlan {
        settings,
        stop_id,
        complete_id,
        body,
        prepared,
    } = plan;
    let container_job = ContainerJob {
        prepared: &prepared.prepared,
        settings,
        stop_id,
    };
    let mut state = LoopState {
        contexts: prepared.contexts,
        job_env: prepared.job_env,
        prepend_path: Vec::new(),
        step_states: HashMap::new(),
        command_state: CommandState::default(),
        matchers: MatcherSet::default(),
        telemetry: Vec::new(),
        defaults_run: prepared.defaults_run,
        container_state: State::default(),
        selinux: false,
        default_shell: None,
        job_result: None,
        stop,
        logged,
    };
    state.contexts.set_job_status(JobStatus::Success);
    maybe_run_hook(
        timeline,
        prepared.hook_started,
        HookStage::Pre,
        container_job.prepared,
        settings,
        body,
        &mut state,
    )
    .await?;
    let (started, post) =
        initialize_step(timeline, &container_job, prepared.initialize, &mut state).await?;
    run_workflow_steps(
        timeline,
        container_job.prepared,
        settings,
        body,
        prepared.steps,
        &mut state,
    )
    .await?;
    if let Some(post) = post {
        remove_step(timeline, post, &container_job, &mut state).await?;
    }
    maybe_run_hook(
        timeline,
        prepared.hook_completed,
        HookStage::Post,
        container_job.prepared,
        settings,
        body,
        &mut state,
    )
    .await?;
    let job_outputs = complete_job_step(timeline, complete_id, body, settings, &mut state)?;
    let reached = if started {
        Reached::Completed(state.job_result.unwrap_or(TaskResult::Succeeded))
    } else {
        Reached::NotStarted
    };
    Ok(Steps {
        reached,
        stop: *stop.borrow(),
        job_outputs,
        telemetry: state.telemetry,
    })
}

fn complete_job_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    complete_id: &str,
    body: &JobBody,
    settings: &JobSettings,
    state: &mut LoopState<'_>,
) -> Result<BTreeMap<String, OutputValue>, LogError> {
    let mut complete = timeline.step(complete_id, COMPLETE_JOB)?;
    complete.set_telemetry("runner", Some("complete_job".to_owned()));
    timeline.start(&mut complete);
    timeline.debug(&mut complete, "Starting: Complete job")?;
    state.contexts.open_steps();
    state.contexts.clear_env();
    for (key, value) in &state.job_env {
        state.contexts.set_env(key, value);
    }
    let mut job_outputs = BTreeMap::new();
    let mut complete_result = TaskResult::Succeeded;
    if let Some(token) = body
        .job_outputs
        .as_ref()
        .filter(|t| !matches!(t.value, TokenValue::Null))
    {
        evaluate_job_outputs(
            timeline,
            &mut complete,
            body,
            token,
            state,
            (&mut job_outputs, &mut complete_result),
        )?;
    }
    upload_diag_logs(timeline, &mut complete, body, (settings.clock)())?;
    timeline.debug(&mut complete, "Finishing: Complete job")?;
    timeline.complete(complete, complete_result)?;
    Ok(job_outputs)
}

fn evaluate_job_outputs<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    complete: &mut StepRun,
    body: &JobBody,
    token: &Token,
    state: &mut LoopState<'_>,
    (job_outputs, complete_result): (&mut BTreeMap<String, OutputValue>, &mut TaskResult),
) -> Result<(), LogError> {
    timeline.output(complete, "Evaluate and set job outputs")?;
    let evaluated = {
        let values = state.contexts.contexts();
        Templates::new(&body.file_table, &values, Functions::Job).job_outputs(Some(token))
    };
    match evaluated {
        Ok(outputs) => {
            for (key, value) in outputs {
                record_one_output(timeline, complete, job_outputs, key, value)?;
            }
        }
        Err(err) => {
            *complete_result = TaskResult::Failed;
            timeline.error(complete, "Fail to evaluate job outputs")?;
            timeline.error(complete, &err.to_string())?;
            set_job_result(
                &mut state.job_result,
                &mut state.contexts,
                TaskResult::Failed,
            );
        }
    }
    Ok(())
}

fn record_one_output<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    complete: &mut StepRun,
    job_outputs: &mut BTreeMap<String, OutputValue>,
    key: String,
    value: String,
) -> Result<(), LogError> {
    if value.is_empty() {
        timeline.debug(complete, &format!("Skip output '{key}' since it's empty"))?;
    } else if timeline.mask(&value) != value {
        timeline.warning(
            complete,
            &format!("Skip output '{key}' since it may contain secret."),
        )?;
    } else {
        timeline.output(complete, &format!("Set output '{key}'"))?;
        job_outputs.insert(
            key,
            OutputValue {
                value,
                is_secret: false,
            },
        );
    }
    Ok(())
}

fn upload_diag_logs<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    complete: &mut StepRun,
    body: &JobBody,
    now: SystemTime,
) -> Result<(), LogError> {
    if !contexts::variable(body, contexts::RUNNER_DEBUG).is_some_and(contexts::is_true) {
        return Ok(());
    }
    timeline.output(complete, "Uploading runner diagnostic logs")?;
    match write_diag_zip(timeline, now) {
        Ok(zip_path) => {
            timeline.queue_diag(zip_path);
            timeline.output(complete, "Completed runner diagnostic log upload")?;
        }
        Err(_) => {
            timeline.output(complete, "Error uploading runner diagnostic logs")?;
        }
    }
    Ok(())
}

fn diag_entry_name(now: SystemTime) -> String {
    let iso = openrunner_protocol::timestamp::round_trip_utc(now);
    if iso.len() >= 19 {
        let (y, m, d) = (&iso[0..4], &iso[5..7], &iso[8..10]);
        let (hh, mm, ss) = (&iso[11..13], &iso[14..16], &iso[17..19]);
        return format!("Worker_{y}{m}{d}-{hh}{mm}{ss}-utc.log");
    }
    "Worker_19700101-000000-utc.log".to_owned()
}

fn write_diag_zip<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    now: SystemTime,
) -> Result<PathBuf, String> {
    let bytes = timeline.take_diag_bytes();
    let name = diag_entry_name(now);
    let entry = zip::ZipEntry {
        name: &name,
        data: &bytes,
        modified: now,
    };
    let archive = zip::build_stored_zip(&[entry]).map_err(|err| err.to_string())?;
    let zip_path = timeline.dir().join("diag.zip");
    fs::write(&zip_path, archive).map_err(|err| err.to_string())?;
    Ok(zip_path)
}

async fn maybe_run_hook<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    hook: Option<HookStep>,
    phase: HookStage,
    prepared: &Prepared,
    settings: &JobSettings,
    body: &JobBody,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    let Some(hook) = hook else {
        return Ok(());
    };
    Box::pin(run_hook_step(
        timeline, hook, phase, prepared, settings, body, state,
    ))
    .await
}

async fn run_hook_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    hook: HookStep,
    phase: HookStage,
    prepared: &Prepared,
    settings: &JobSettings,
    body: &JobBody,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    let mut record = hook.record;
    let (display, action) = match phase {
        HookStage::Pre => (SET_UP_RUNNER, "set_up_runner"),
        HookStage::Post => (COMPLETE_RUNNER, "complete_runner"),
    };
    record.set_telemetry("runner", Some(action.to_owned()));
    timeline.start(&mut record);
    let current = sync_stop_state(timeline, state)?;
    if matches!(current, Stop::Shutdown | Stop::CancelTimeout) {
        return timeline.complete(record, TaskResult::Skipped).map(drop);
    }
    timeline.debug(&mut record, &format!("Starting: {display}"))?;
    let ran = execute_hook_step(
        timeline,
        &mut record,
        phase,
        &hook.path,
        prepared,
        settings,
        body,
        state,
    )
    .await?;
    finish_hook_step(timeline, record, display, &ran, state)
}

#[expect(clippy::too_many_arguments, reason = "internal hook executor")]
async fn execute_hook_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    phase: HookStage,
    path: &str,
    prepared: &Prepared,
    settings: &JobSettings,
    body: &JobBody,
    state: &mut LoopState<'_>,
) -> Result<ScriptRan, LogError> {
    let host = HookHost {
        directories: &prepared.directories,
        cwd: &settings.cwd,
        env: &settings.env,
        waits: settings.docker_waits,
    };
    let step_id = record.id().to_owned();
    let defaults = state.defaults_run.clone();
    let mut script_job = take_script_job(body, defaults.as_deref(), state);
    let ran = {
        let mut log = ScriptSink::new(timeline, record);
        let shut_down = pin!(until_shutdown(state.stop));
        let mut cancel = Cancel::new(shut_down);
        let ran = script::run_hook(
            &host,
            &mut script_job,
            HookSpec {
                stage: phase,
                path,
                step_id: &step_id,
            },
            &mut state.contexts,
            &mut cancel,
            &mut log,
        )
        .await;
        log.finish().map(|()| ran)
    }?;
    restore_script_job(script_job, state);
    Ok(ran)
}

fn finish_hook_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut record: StepRun,
    display: &str,
    ran: &ScriptRan,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    let _ = sync_stop_state(timeline, state)?;
    let mut result = record_script_outcome(timeline, &mut record, &ran.outcome)?;
    if ran.command_failed {
        result = merge_task_results(Some(result), TaskResult::Failed);
    }
    timeline.debug(&mut record, &format!("Finishing: {display}"))?;
    timeline.complete(record, result)?;
    if result == TaskResult::Failed {
        set_job_result(
            &mut state.job_result,
            &mut state.contexts,
            TaskResult::Failed,
        );
    }
    Ok(())
}

fn take_script_job<'a>(
    body: &'a JobBody,
    defaults: Option<&'a [(String, String)]>,
    state: &mut LoopState<'_>,
) -> ScriptJob<'a> {
    ScriptJob {
        body,
        defaults,
        default_shell: state.default_shell.take(),
        env: std::mem::take(&mut state.job_env),
        prepend_path: std::mem::take(&mut state.prepend_path),
        step_states: std::mem::take(&mut state.step_states),
        command_state: std::mem::take(&mut state.command_state),
        matchers: std::mem::take(&mut state.matchers),
        telemetry: std::mem::take(&mut state.telemetry),
    }
}

fn restore_script_job(script_job: ScriptJob<'_>, state: &mut LoopState<'_>) {
    state.default_shell = script_job.default_shell;
    state.job_env = script_job.env;
    state.prepend_path = script_job.prepend_path;
    state.step_states = script_job.step_states;
    state.command_state = script_job.command_state;
    state.matchers = script_job.matchers;
    state.telemetry = script_job.telemetry;
}

async fn initialize_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    job: &ContainerJob<'_>,
    mut initialize: StepRun,
    state: &mut LoopState<'_>,
) -> Result<(bool, Option<StepRun>), LogError> {
    initialize.set_telemetry("runner", Some("initialize_containers".to_owned()));
    timeline.start(&mut initialize);
    let before = *state.stop.borrow();
    if before != Stop::Run || to_job_status(state.job_result) != JobStatus::Success {
        if before != Stop::Run {
            record_stop(
                timeline,
                before,
                state.logged,
                &mut state.job_result,
                &mut state.contexts,
            )?;
        }
        timeline.complete(initialize, TaskResult::Skipped)?;
        return Ok((false, None));
    }
    let mut post = timeline.post_step(job.stop_id, STOP)?;
    post.set_telemetry("runner", Some("stop_containers".to_owned()));
    let initialized = {
        let mut log = StepLog::new(timeline, &mut initialize);
        let stopped = pin!(until_stopped(state.stop));
        let mut cancel = Cancel::new(stopped);
        let outcome = start(
            job,
            &mut cancel,
            &mut state.container_state,
            &mut state.selinux,
            &mut log,
        )
        .await;
        let outcome = match outcome {
            Err(ContainerError::Canceled) => Initialized::Cut(*state.stop.borrow()),
            Err(error) => Initialized::Failed(error.to_string()),
            Ok(()) => Initialized::Started,
        };
        log.finish().map(|()| outcome)
    };
    let started = complete_initialize(timeline, initialize, initialized, state)?;
    Ok((started, Some(post)))
}

struct StepEnv<'a> {
    prepared: &'a Prepared,
    settings: &'a JobSettings,
    body: &'a JobBody,
}

async fn run_workflow_steps<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    prepared: &Prepared,
    settings: &JobSettings,
    body: &JobBody,
    steps: Vec<(StepRun, StepDisplayName)>,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    let env = StepEnv {
        prepared,
        settings,
        body,
    };
    for (step, (record, display)) in body.steps.iter().zip(steps) {
        run_one_step(timeline, &env, step, record, display, state).await?;
    }
    Ok(())
}

async fn run_one_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    env: &StepEnv<'_>,
    step: &Step,
    mut record: StepRun,
    display: StepDisplayName,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    timeline.start(&mut record);
    if let Err(error) = prepare_step_context(step, env.body, &state.job_env, &mut state.contexts) {
        timeline.error(&mut record, &error)?;
        return finish_step(
            timeline,
            record,
            step,
            &mut state.contexts,
            TaskResult::Failed,
            TaskResult::Failed,
            &mut state.job_result,
        );
    }
    dispatch_step(timeline, env, step, record, display, state).await
}

async fn dispatch_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    env: &StepEnv<'_>,
    step: &Step,
    mut record: StepRun,
    mut display: StepDisplayName,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    let current_stop = sync_stop_state(timeline, state)?;
    let condition_msg = format!("Evaluating condition for step: '{}'", display.name());
    timeline.debug(&mut record, &condition_msg)?;
    if matches!(current_stop, Stop::Shutdown | Stop::CancelTimeout) {
        if current_stop == Stop::Shutdown {
            timeline.debug(&mut record, "Skip evaluate condition on runner shutdown.")?;
        }
        return finish_step(
            timeline,
            record,
            step,
            &mut state.contexts,
            TaskResult::Skipped,
            TaskResult::Skipped,
            &mut state.job_result,
        );
    }
    match evaluate_condition(timeline, &mut record, step, env.body, &mut display, state)? {
        Ok(true) => {
            execute_and_complete_step(timeline, env, step, record, &display, current_stop, state)
                .await
        }
        Ok(false) => finish_step(
            timeline,
            record,
            step,
            &mut state.contexts,
            TaskResult::Skipped,
            TaskResult::Skipped,
            &mut state.job_result,
        ),
        Err(error) => {
            timeline.error(&mut record, &error)?;
            finish_step(
                timeline,
                record,
                step,
                &mut state.contexts,
                TaskResult::Failed,
                TaskResult::Failed,
                &mut state.job_result,
            )
        }
    }
}

fn prepare_step_context(
    step: &Step,
    body: &JobBody,
    job_env: &[(String, String)],
    contexts: &mut JobContexts,
) -> Result<(), String> {
    contexts.open_steps();
    contexts.clear_env();
    for (key, value) in job_env {
        contexts.set_env(key, value);
    }
    contexts.set_github("action", step.name.clone().map(ContextData::String));
    let values = contexts.contexts();
    let templates = Templates::new(&body.file_table, &values, Functions::Step);
    let pairs = templates
        .step_env(step.environment.as_ref())
        .map_err(|error| error.to_string())?;
    for (key, value) in pairs {
        contexts.set_env(&key, &value);
    }
    Ok(())
}

fn evaluate_condition<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    step: &Step,
    body: &JobBody,
    display: &mut StepDisplayName,
    state: &LoopState<'_>,
) -> Result<Result<bool, String>, LogError> {
    let values = state.contexts.contexts();
    let templates = Templates::new(&body.file_table, &values, Functions::Step);
    let _ = display.try_update(step, &templates, timeline, record)?;
    let token = Token::new(TokenValue::Expression(step.condition.clone()));
    Ok(templates
        .step_if(Some(&token), to_job_status(state.job_result))
        .map_err(|error| error.to_string()))
}

async fn execute_and_complete_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    env: &StepEnv<'_>,
    step: &Step,
    mut record: StepRun,
    display: &StepDisplayName,
    started_stop: Stop,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    timeline.debug(&mut record, &format!("Starting: {}", display.name()))?;
    let ran = run_script_step(
        timeline,
        &mut record,
        env,
        step,
        display.name(),
        started_stop,
        state,
    )
    .await?;
    if ran.entered_handler {
        record.set_telemetry("run", ran.shell);
    }
    let mut raw_result = record_script_outcome(timeline, &mut record, &ran.outcome)?;
    if ran.command_failed {
        raw_result = merge_task_results(Some(raw_result), TaskResult::Failed);
    }
    let (outcome_result, conclusion) = apply_continue_on_error(
        timeline,
        &mut record,
        step,
        env.body,
        &state.contexts,
        raw_result,
    )?;
    timeline.debug(&mut record, &format!("Finishing: {}", display.name()))?;
    finish_step(
        timeline,
        record,
        step,
        &mut state.contexts,
        outcome_result,
        conclusion,
        &mut state.job_result,
    )
}

async fn run_script_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    env: &StepEnv<'_>,
    step: &Step,
    display_name: &str,
    started_stop: Stop,
    state: &mut LoopState<'_>,
) -> Result<ScriptRan, LogError> {
    let Some(container_id) = state.container_state.id.as_deref() else {
        return Ok(ScriptRan {
            outcome: ScriptOutcome::Error(ContainerError::NoContainerId.to_string()),
            shell: None,
            entered_handler: false,
            command_failed: false,
        });
    };
    let host = ScriptHost {
        docker: &env.prepared.docker,
        directories: &env.prepared.directories,
        container: &env.prepared.container,
        id: container_id,
        runtime_path: state.container_state.path.as_deref(),
        env: &env.settings.env,
        waits: env.settings.docker_waits,
    };
    let mut script_job = ScriptJob {
        body: env.body,
        defaults: state.defaults_run.as_deref(),
        default_shell: state.default_shell.take(),
        env: std::mem::take(&mut state.job_env),
        prepend_path: std::mem::take(&mut state.prepend_path),
        step_states: std::mem::take(&mut state.step_states),
        command_state: std::mem::take(&mut state.command_state),
        matchers: std::mem::take(&mut state.matchers),
        telemetry: std::mem::take(&mut state.telemetry),
    };
    let cancel_ctx = (started_stop == Stop::Run).then(|| {
        let mut copy = state.contexts.clone();
        copy.set_job_status(JobStatus::Cancelled);
        copy
    });
    let notes = RefCell::new(CancelNotes::default());
    let mut stop_rx = state.stop.clone();
    let outcome = {
        let mut log = ScriptSink::new(timeline, record);
        let cancel_fut = pin!(watch_step_cancel(
            &mut stop_rx,
            started_stop,
            &step.condition,
            display_name,
            cancel_ctx.as_ref(),
            &env.body.file_table,
            &notes,
        ));
        let mut cancel = Cancel::new(cancel_fut);
        let ran = script::run(
            &host,
            &mut script_job,
            step,
            &mut state.contexts,
            &mut cancel,
            &mut log,
        )
        .await;
        log.finish().map(|()| ran)
    }?;
    state.default_shell = script_job.default_shell;
    state.job_env = script_job.env;
    state.prepend_path = script_job.prepend_path;
    state.step_states = script_job.step_states;
    state.command_state = script_job.command_state;
    state.matchers = script_job.matchers;
    state.telemetry = script_job.telemetry;
    flush_cancel_notes(timeline, record, notes.into_inner(), state)?;
    Ok(outcome)
}

struct ScriptSink<'t, 'q, S> {
    timeline: &'t mut Timeline<'q, S>,
    step: &'t mut StepRun,
    failure: Option<LogError>,
}

impl<'t, 'q, S: Sender> ScriptSink<'t, 'q, S> {
    fn new(timeline: &'t mut Timeline<'q, S>, step: &'t mut StepRun) -> Self {
        Self {
            timeline,
            step,
            failure: None,
        }
    }

    fn finish(self) -> Result<(), LogError> {
        self.failure.map_or(Ok(()), Err)
    }

    fn keep<T>(
        &mut self,
        write: impl FnOnce(&mut Timeline<'q, S>, &mut StepRun) -> Result<T, LogError>,
    ) {
        if self.failure.is_none()
            && let Err(error) = write(self.timeline, self.step)
        {
            self.failure = Some(error);
        }
    }
}

impl<S: Sender> script::Sink for ScriptSink<'_, '_, S> {
    fn command(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.command(step, text));
    }

    fn output(&mut self, line: &str) {
        self.keep(|timeline, step| timeline.output(step, line));
    }

    fn error(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.error(step, text));
    }

    fn warning(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.warning(step, text));
    }

    fn debug(&mut self, text: &str) {
        self.keep(|timeline, step| timeline.debug(step, text));
    }

    fn issue(&mut self, issue: Issue) {
        self.keep(|timeline, step| timeline.issue(step, issue));
    }

    fn mask(&self, text: &str) -> String {
        self.timeline.mask(text)
    }

    fn add_mask(&mut self, value: &str) -> Result<bool, mask::Error> {
        self.timeline.add_mask(value)
    }

    fn queue_summary(&mut self, step_id: &str, path: PathBuf) {
        self.timeline.queue_summary(step_id, path);
    }
}

async fn watch_step_cancel(
    stop_rx: &mut watch::Receiver<Stop>,
    started_stop: Stop,
    condition: &str,
    step_name: &str,
    cancel_ctx: Option<&JobContexts>,
    file_table: &[String],
    notes: &RefCell<CancelNotes>,
) {
    if started_stop != Stop::Run {
        until_shutdown(stop_rx).await;
        return;
    }
    loop {
        signalled(stop_rx).await;
        match *stop_rx.borrow() {
            Stop::Run => {}
            Stop::CancelTimeout => return,
            Stop::Shutdown => {
                let mut guard = notes.borrow_mut();
                guard.debug.push(format!(
                    "Re-evaluate condition on job cancellation for step: '{step_name}'."
                ));
                guard
                    .debug
                    .push("Skip Re-evaluate condition on runner shutdown.".to_owned());
                return;
            }
            Stop::Cancel => {
                notes.borrow_mut().debug.push(format!(
                    "Re-evaluate condition on job cancellation for step: '{step_name}'."
                ));
                match reevaluate_on_cancel(condition, cancel_ctx, file_table) {
                    CancelDecision::Continue => {
                        until_shutdown(stop_rx).await;
                        return;
                    }
                    CancelDecision::Cancel { error } => {
                        if let Some(error) = error {
                            notes.borrow_mut().errors.push(error);
                        }
                        return;
                    }
                }
            }
        }
    }
}

fn reevaluate_on_cancel(
    condition: &str,
    cancel_ctx: Option<&JobContexts>,
    file_table: &[String],
) -> CancelDecision {
    let Some(contexts) = cancel_ctx else {
        return CancelDecision::Cancel { error: None };
    };
    let values = contexts.contexts();
    let templates = Templates::new(file_table, &values, Functions::Step);
    let token = Token::new(TokenValue::Expression(condition.to_owned()));
    match templates.step_if(Some(&token), JobStatus::Cancelled) {
        Ok(true) => CancelDecision::Continue,
        Ok(false) => CancelDecision::Cancel { error: None },
        Err(error) => CancelDecision::Cancel {
            error: Some(error.to_string()),
        },
    }
}

fn flush_cancel_notes<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    notes: CancelNotes,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    for line in notes.debug {
        timeline.debug(record, &line)?;
    }
    for line in notes.errors {
        timeline.error(record, &line)?;
    }
    let _ = sync_stop_state(timeline, state)?;
    Ok(())
}

fn sync_stop_state<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    state: &mut LoopState<'_>,
) -> Result<Stop, LogError> {
    let current = *state.stop.borrow();
    if current != Stop::Run {
        record_stop(
            timeline,
            current,
            state.logged,
            &mut state.job_result,
            &mut state.contexts,
        )?;
    }
    Ok(current)
}

fn record_stop<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    stop: Stop,
    logged: &mut bool,
    job_result: &mut Option<TaskResult>,
    contexts: &mut JobContexts,
) -> Result<(), LogError> {
    if stop == Stop::Shutdown {
        log_shutdown(timeline, logged)?;
    }
    if *job_result != Some(TaskResult::Canceled) {
        let coming = if stop == Stop::Shutdown {
            TaskResult::Failed
        } else {
            TaskResult::Canceled
        };
        set_job_result(job_result, contexts, coming);
    }
    Ok(())
}

fn record_script_outcome<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    outcome: &ScriptOutcome,
) -> Result<TaskResult, LogError> {
    Ok(match outcome {
        ScriptOutcome::Succeeded => TaskResult::Succeeded,
        ScriptOutcome::Failed(code) => {
            timeline.error(record, &format!("Process completed with exit code {code}."))?;
            TaskResult::Failed
        }
        ScriptOutcome::Error(message) => {
            timeline.error(record, message)?;
            TaskResult::Failed
        }
        ScriptOutcome::Canceled => {
            timeline.error(record, CANCELED)?;
            TaskResult::Canceled
        }
    })
}

fn apply_continue_on_error<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    step: &Step,
    body: &JobBody,
    contexts: &JobContexts,
    raw: TaskResult,
) -> Result<(TaskResult, TaskResult), LogError> {
    if raw != TaskResult::Failed || step.continue_on_error.is_none() {
        return Ok((raw, raw));
    }
    let values = contexts.contexts();
    let templates = Templates::new(&body.file_table, &values, Functions::Step);
    match templates.step_continue_on_error(step.continue_on_error.as_ref()) {
        Ok(true) => Ok((TaskResult::Failed, TaskResult::Succeeded)),
        Ok(false) => Ok((TaskResult::Failed, TaskResult::Failed)),
        Err(error) => {
            timeline.error(record, CONTINUE_ON_ERROR_MSG)?;
            timeline.error(record, &error.to_string())?;
            Ok((TaskResult::Failed, TaskResult::Failed))
        }
    }
}

fn finish_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: StepRun,
    step: &Step,
    contexts: &mut JobContexts,
    outcome: TaskResult,
    conclusion: TaskResult,
    job_result: &mut Option<TaskResult>,
) -> Result<(), LogError> {
    timeline.complete(record, conclusion)?;
    let context_name = step.context_name.as_deref().unwrap_or_default();
    contexts.set_step_result(
        context_name,
        to_step_result(outcome),
        to_step_result(conclusion),
    );
    if conclusion == TaskResult::Failed {
        set_job_result(job_result, contexts, TaskResult::Failed);
    }
    Ok(())
}

/// Writes the line of a shutdown to the job log, once.
///
/// # Errors
///
/// The write that failed.
pub fn log_shutdown<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    logged: &mut bool,
) -> Result<(), LogError> {
    if !*logged {
        timeline.job_error(SHUTDOWN_SIGNAL)?;
        *logged = true;
    }
    Ok(())
}

/// Waits until the job is told to stop.
async fn until_stopped(stop: &watch::Receiver<Stop>) {
    signalled(&mut stop.clone()).await;
}

/// Waits until the job is told to shut down or exceeds its cancel deadline.
async fn until_shutdown(stop: &watch::Receiver<Stop>) {
    if stop
        .clone()
        .wait_for(|stop| matches!(*stop, Stop::Shutdown | Stop::CancelTimeout))
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}

/// The docker program of `job`, run in its workspace with the process
/// environment and stopped by `cancel`.
fn cli<'a, 'c>(job: &'a ContainerJob<'_>, cancel: &'a mut Cancel<'c>) -> Cli<'a, 'c> {
    Cli {
        docker: &job.prepared.docker,
        directory: &job.prepared.workspace,
        env: &job.settings.env,
        waits: job.settings.docker_waits,
        cancel,
    }
}

/// What "Initialize containers" runs: the files it reads, then
/// [`containers::start`]. What the step made goes to `state`, so "Stop
/// containers" has it however far it came.
async fn start(
    job: &ContainerJob<'_>,
    cancel: &mut Cancel<'_>,
    state: &mut State,
    selinux_out: &mut bool,
    log: &mut dyn containers::Log,
) -> Result<(), ContainerError> {
    let settings = job.settings;
    let read = |error: prepare::PrepareError| ContainerError::Mount(error.to_string());
    let cgroup = prepare::cgroup(fs::read(&settings.cgroup)).map_err(read)?;
    let selinux = prepare::enforces(fs::read(&settings.selinux_enforce)).map_err(read)?;
    *selinux_out = selinux;
    let prepared = job.prepared;
    let mut backoff = settings.backoff;
    let mut mount = || prepare::mount(&prepared.directories).map_err(|error| error.to_string());
    let mut start = Start {
        cgroup: &cgroup,
        container: &prepared.container,
        selinux,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    containers::start(&mut cli(job, cancel), &mut start, state, log).await
}

/// Completes "Initialize containers" as it ended.
fn complete_initialize<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut initialize: StepRun,
    initialized: Result<Initialized, LogError>,
    state: &mut LoopState<'_>,
) -> Result<bool, LogError> {
    let (result, started) = match initialized? {
        Initialized::Started => (TaskResult::Succeeded, true),
        Initialized::Failed(error) => {
            timeline.error(&mut initialize, &error)?;
            set_job_result(
                &mut state.job_result,
                &mut state.contexts,
                TaskResult::Failed,
            );
            (TaskResult::Failed, false)
        }
        Initialized::Cut(by) => {
            cut(timeline, &mut initialize, by, state.logged)?;
            let stop_res = if by == Stop::Shutdown {
                TaskResult::Failed
            } else {
                TaskResult::Canceled
            };
            set_job_result(&mut state.job_result, &mut state.contexts, stop_res);
            (TaskResult::Canceled, false)
        }
    };
    timeline.complete(initialize, result)?;
    Ok(started)
}

/// The lines of a step that the stop `by` cut. The job's shutdown line comes
/// first.
fn cut<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    record: &mut StepRun,
    by: Stop,
    logged: &mut bool,
) -> Result<(), LogError> {
    if by == Stop::Shutdown {
        log_shutdown(timeline, logged)?;
    }
    timeline.error(record, CANCELED).map(drop)
}

/// "Stop containers": skipped on shutdown or cancel timeout, and its commands
/// stopped by shutdown or cancel timeout while it runs.
async fn remove_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut post: StepRun,
    job: &ContainerJob<'_>,
    state: &mut LoopState<'_>,
) -> Result<(), LogError> {
    timeline.start(&mut post);
    let current = *state.stop.borrow();
    if matches!(current, Stop::Shutdown | Stop::CancelTimeout) {
        record_stop(
            timeline,
            current,
            state.logged,
            &mut state.job_result,
            &mut state.contexts,
        )?;
        timeline.complete(post, TaskResult::Skipped)?;
        return Ok(());
    }
    if current == Stop::Cancel {
        set_job_result(
            &mut state.job_result,
            &mut state.contexts,
            TaskResult::Canceled,
        );
    }
    let result = run_remove_container(timeline, &mut post, job, state).await?;
    timeline.complete(post, result)?;
    let _ = sync_stop_state(timeline, state)?;
    if result == TaskResult::Failed {
        set_job_result(
            &mut state.job_result,
            &mut state.contexts,
            TaskResult::Failed,
        );
    }
    Ok(())
}

async fn run_remove_container<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    post: &mut StepRun,
    job: &ContainerJob<'_>,
    state: &mut LoopState<'_>,
) -> Result<TaskResult, LogError> {
    let removed = {
        let mut log = StepLog::new(timeline, post);
        let shut_down = pin!(until_shutdown(state.stop));
        let mut cancel = Cancel::new(shut_down);
        let container = &job.prepared.container;
        let removed = containers::stop(
            &mut cli(job, &mut cancel),
            container,
            &state.container_state,
            StopOptions {
                workspace: &job.prepared.workspace,
                selinux: state.selinux,
            },
            &mut log,
        )
        .await;
        log.finish().map(|()| removed)
    }?;
    Ok(match removed {
        Ok(()) => TaskResult::Succeeded,
        Err(ContainerError::Canceled) => {
            cut(timeline, post, *state.stop.borrow(), state.logged)?;
            TaskResult::Canceled
        }
        Err(error) => {
            timeline.error(post, &error.to_string())?;
            TaskResult::Failed
        }
    })
}

#[cfg(test)]
#[path = "steps_tests.rs"]
pub(crate) mod tests;
