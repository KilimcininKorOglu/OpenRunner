//! The steps a job runs before `OpenRunner` closes it. Their records, their
//! logs and the job log go to the results service through the job queues.
//! "Set up job" fails with the reason the job cannot run.
//!
//! A results client starts only for a job message with a results endpoint
//! and an access token; without them the job closes without logs.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use openrunner_expr::eq_ignore_case;
use openrunner_protocol::feed::{Feed, FeedError, Wss, feed_url};
use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::job_message::{ContextData, JobBody, Token, TokenValue, VariableValue};
use openrunner_protocol::proxy::Proxies;
use openrunner_protocol::results::{Results, ResultsError};
use openrunner_protocol::run_service::{
    AcquiredJob, Annotation, OutputValue, StepResult, Telemetry,
};
use openrunner_protocol::vss;
use openrunner_template::{
    ContainerCredentials, Contexts, Functions, JobContainerSpec, Templates, Trace,
};
use openrunner_worker::cache::CacheManager;
use openrunner_worker::container::{
    ContainerOptions, Directories, JobContainer, Names, RegistryCredentials, ServiceSpec,
};
use openrunner_worker::env_names::EnvNames;
use openrunner_worker::log::LogError;
use openrunner_worker::mask::{self, SecretMasker};
use openrunner_worker::node::NodeLocks;
use openrunner_worker::orphans;
use openrunner_worker::prepare::{clean_temp, init_temp};
use openrunner_worker::process::Waits;
use openrunner_worker::queue::{QueueError, Queues, Sender, TaskResult};
use openrunner_worker::timeline::{RunnerLines, StepRun, Timeline, start_setup};
use openrunner_worker::upload::ResultsSender;
use reqwest::Client;
use serde::de::{Deserializer, MapAccess, Visitor};
use tokio::sync::watch;

use crate::actions::{self, ActionStore, PreStepSpec, PrepareActionError, PreparedActions};
use crate::cache_server::CacheServing;
use crate::config::{ExecutionPolicy, LogLevel, ResourceLimits, Variables};
use crate::contexts::{self, JobContexts, RunnerFacts};
use crate::display_name::StepDisplayName;
use crate::expression_log::{ExpressionLog, traced};
use crate::files::create_private_dir;
use crate::gate::Gate;
use crate::git_programs;
use crate::history::{History, Recorded, Recorder};
use crate::job::{JobInputs, Stop, printable};
use crate::job_images::JobImages;
use crate::listener::Output;
use crate::live::Live;
use crate::metrics::Metrics;
use crate::registrations;
use crate::self_repository;
use crate::set_up::{
    ExecutionMode, Prepared, Registered, container_refusal, prepare_for_os, promote_to_container,
};
use crate::steps::{self, RunPlan};

const RESULTS_ENDPOINT: &str = "system.github.results_endpoint";
const UPLOAD_WITH_SDK: &str = "system.github.results_upload_with_sdk";
const RUNNER_GROUP_NAME: &str = "system.runnerGroupName";
const TOKEN_PERMISSIONS: &str = "system.github.token.permissions";
const CACHE_MODE: &str = "actions_cache_mode";
const SEND_JOB_LEVEL_ANNOTATIONS: &str = "actions_send_job_level_annotations";
/// `false` keeps the processes a job left running.
const PROCESS_CLEAN: &str = "process.clean";
/// The name of the `SystemVssConnection` endpoint.
const SYSTEM_CONNECTION: &str = "SystemVssConnection";
const FEED_STREAM_URL: &str = "FeedStreamUrl";

/// The settings the next job starts with. A job keeps the ones it started
/// with when others are put in place.
#[derive(Clone)]
pub struct CurrentSettings(Rc<RefCell<Rc<JobSettings>>>);

impl CurrentSettings {
    #[must_use]
    pub fn new(settings: JobSettings) -> Self {
        Self(Rc::new(RefCell::new(Rc::new(settings))))
    }

    #[must_use]
    pub fn get(&self) -> Rc<JobSettings> {
        Rc::clone(&self.0.borrow())
    }

    pub fn replace(&self, settings: JobSettings) {
        self.0.replace(Rc::new(settings));
    }
}

/// What every job of the process shares.
#[derive(Clone)]
pub struct JobSettings {
    /// `<data_dir>/pages`: each job writes its log blocks to a directory of
    /// its own under it, named by the job id.
    pub pages: PathBuf,
    /// The client of the live feed: HTTP/1.1 only, as
    /// [`openrunner_protocol::http::upgrade_client`] builds it.
    pub feed_client: Client,
    /// The values every job's masker starts with: the proxy passwords.
    pub host_secrets: Vec<String>,
    /// The retries of the launch and results calls and the log uploads.
    pub policy: vss::Policy,
    pub pause: fn(Duration) -> Duration,
    /// The wait between two renews of a running job's lock:
    /// [`crate::job::RENEW_INTERVAL`] outside tests.
    pub renew_interval: Duration,
    /// The time of each log line and record, and of a renew's deadline.
    pub clock: fn() -> SystemTime,
    /// The machine name.
    pub machine_name: String,
    /// The image of every job container: `default_image`.
    pub image: String,
    /// The process environment: `PATH`, the variables a `%NAME%` in it
    /// names, and the tool cache variables.
    pub env: Vec<(String, String)>,
    /// The current directory, which a relative `PATH` part starts from.
    pub cwd: String,
    /// `<data_dir>/work`: each registration works in a directory under it.
    pub work: PathBuf,
    /// `<data_dir>/externals`, which the job container mounts read only.
    pub externals: PathBuf,
    /// The proxies the job container gets as variables.
    pub proxies: Proxies,
    /// The waits of a docker command the job's stop ends:
    /// [`Waits::default`] outside tests.
    pub docker_waits: Waits,
    /// `/proc/1/cgroup` outside tests.
    pub cgroup: PathBuf,
    /// `/sys/fs/selinux/enforce` outside tests.
    pub selinux_enforce: PathBuf,
    /// The wait before a pull is tried again, in milliseconds.
    pub backoff: fn() -> u64,
    /// Computes the cancel-kill grace deadline from a `JobCancellation` timeout.
    pub cancel_timeout: fn(Duration) -> Duration,
    /// Duration representing one unit of step `timeout-minutes` (`60s` outside tests).
    pub step_timeout_unit: Duration,
    /// Registration names whose fork pull request jobs are refused.
    pub fork_pull_requests_disabled: Vec<String>,
    /// Shared action and tool caches with LRU eviction.
    pub cache: CacheManager,
    /// Per-runtime locks coordinating Node.js externals downloads.
    pub node_locks: NodeLocks,
    /// Optional per-registration CPU and memory limits applied to containers.
    pub registration_limits: BTreeMap<String, ResourceLimits>,
    /// Default job execution mode (`auto`, `host`, or `container`).
    pub execution_mode: ExecutionPolicy,
    /// Optional per-registration execution mode overrides.
    pub registration_execution_modes: BTreeMap<String, ExecutionPolicy>,
    /// The registrations with environment variables of their own.
    pub registration_extra_env: BTreeMap<String, Variables>,
    /// Single-thread process metrics registry.
    pub metrics: Rc<Metrics>,
    /// What each registration does now.
    pub live: Rc<Live>,
    /// Whether the process takes a new job.
    pub gate: Rc<Gate>,
    /// Where the logs and records of the jobs stay; a job of a history that
    /// is on writes its log blocks there and not to `pages`.
    pub history: History,
    /// Which jobs keep their dependency caches on this machine.
    pub cache_server: CacheServing,
    /// The images that the jobs pulled, for the removal of old versions.
    pub images: JobImages,
}

impl JobSettings {
    /// Effective execution policy for registration `work_name`.
    #[must_use]
    pub fn execution_policy(&self, work_name: &str) -> ExecutionPolicy {
        self.registration_execution_modes
            .get(work_name)
            .copied()
            .unwrap_or(self.execution_mode)
    }

    /// `settings` with the environment that a job of the registration
    /// `work_name` starts from.
    #[must_use]
    pub fn for_registration(settings: Rc<Self>, work_name: &str) -> Rc<Self> {
        let settings = Self::with_extra_env(settings, work_name);
        let names = EnvNames::HOST;
        let path = cfg!(windows).then(|| git_programs::search_path(&settings.env, names));
        let Some(path) = path.flatten() else {
            return settings;
        };
        let mut own = Self::clone(&settings);
        names.set(&mut own.env, names.path().to_owned(), path);
        Rc::new(own)
    }

    /// `settings` with the environment variables of the registration
    /// `work_name` in place of those of the process.
    fn with_extra_env(settings: Rc<Self>, work_name: &str) -> Rc<Self> {
        let Some(variables) = settings.registration_extra_env.get(work_name) else {
            return settings;
        };
        let mut own = Self::clone(&settings);
        let names = EnvNames::HOST;
        own.env
            .retain(|(name, _)| !variables.keys().any(|key| names.same(key, name)));
        for (name, value) in variables.iter().filter(|(_, value)| !value.is_empty()) {
            names.set(&mut own.env, name.clone(), value.clone());
        }
        Rc::new(own)
    }

    /// The value of the process variable `name`.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(key, _)| EnvNames::HOST.same(key, name))
            .map(|(_, value)| value.clone())
    }

    /// These settings with `id` in the environment of every process of the
    /// job.
    fn tracked(&self, id: &str) -> Self {
        let mut settings = self.clone();
        settings
            .env
            .retain(|(name, _)| !EnvNames::HOST.same(name, orphans::VARIABLE));
        let variable = (orphans::VARIABLE.to_owned(), id.to_owned());
        settings.env.push(variable);
        settings
    }
}

/// How far a job came; its completion says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reached {
    /// The job message names no results service, and the job is closed
    /// without running.
    NoResults,
    /// "Set up job" failed or could not be sent.
    NotSetUp,
    /// "Set up job" succeeded, but "Initialize containers" did not start a
    /// container.
    NotStarted,
    /// The job steps finished with this result.
    Completed(TaskResult),
}

/// What the steps of a job leave for its completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub reached: Reached,
    /// The stop the steps acted on, read when the last step record was
    /// completed; `None` when no container step ran. A stop after the last
    /// step does not change the job's result.
    pub stop: Option<Stop>,
    pub step_results: Option<Vec<StepResult>>,
    pub job_annotations: Vec<Annotation>,
    /// The messages of the errors in the job log that are in no step log.
    pub job_errors: Vec<String>,
    pub job_outputs: BTreeMap<String, OutputValue>,
    pub telemetry: Vec<Telemetry>,
    /// The names of the images that the job pulled.
    pub images: BTreeSet<String>,
}

#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error(transparent)]
    Results(#[from] ResultsError),
    #[error("the log directory could not be created: {0}")]
    CreateDir(#[source] io::Error),
    #[error("the empty log directory could not be removed: {0}")]
    RemoveDir(#[source] io::Error),
    #[error("the secret masker could not be built: {0}")]
    Mask(#[from] mask::Error),
    #[error("the secret masker task did not finish")]
    Blocking,
    #[error(transparent)]
    Random(#[from] RandomError),
    #[error("the log could not be written: {0}")]
    Log(#[from] LogError),
}

/// Runs the steps of `job` and sends them, when the job message names a
/// results endpoint and gives an access token; returns how far the job
/// came. The steps read the job's stop from `stop`. Each failure is written
/// as an error line; the caller completes the job either way. The steps and
/// their logs also go to `recorder`.
///
/// # Errors
///
/// Fails when an error line cannot be written.
pub async fn run_steps<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    stop: &watch::Receiver<Stop>,
    recorder: Option<&Rc<Recorder>>,
) -> io::Result<Ran> {
    let ran = RefCell::new(Ran {
        reached: Reached::NoResults,
        stop: None,
        step_results: None,
        job_annotations: Vec::new(),
        job_errors: Vec::new(),
        job_outputs: BTreeMap::new(),
        telemetry: Vec::new(),
        images: BTreeSet::new(),
    });
    let Some(endpoint) = results_endpoint(job, body) else {
        return Ok(ran.into_inner());
    };
    ran.borrow_mut().reached = Reached::NotSetUp;
    let failures = Rc::new(RefCell::new(Vec::new()));
    let shared = Rc::clone(&inputs.settings);
    lease_cache(inputs, job, body, &failures).await;
    let sent = Box::pin(send(
        inputs,
        job,
        body,
        endpoint,
        &failures,
        (stop, &ran),
        recorder,
    ))
    .await;
    // The lease ends with the settings of the job.
    let used = std::mem::replace(&mut inputs.settings, shared);
    if let Some(lease) = &used.cache_server.lease {
        let told = lease.take_failures().into_iter();
        let told = told.map(|failure| (LogLevel::Error, format!("Cache server: {failure}")));
        failures.borrow_mut().extend(told);
    }
    drop(used);
    let output = &mut inputs.output;
    for (level, failure) in failures.take() {
        output.log(level, &printable(&failure))?;
    }
    if let Err(error) = sent {
        output.error(&format!(
            "The Set up job step could not be sent: {}",
            printable(&error.to_string())
        ))?;
    }
    Ok(ran.into_inner())
}

/// Gives the job settings of its own with the use of the local cache server,
/// when its registration uses that. Otherwise the job uses the cache that its
/// message names.
async fn lease_cache<O>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    failures: &RefCell<Failures>,
) {
    let shared = &inputs.settings;
    let Some(server) = shared.cache_server.server_for(&inputs.work_name) else {
        return;
    };
    let token = job.connection.token.expose();
    let opened = server.open(token, variable(body, CACHE_MODE), &shared.env);
    match opened.await {
        Ok(lease) => {
            let mut settings = JobSettings::clone(shared);
            settings.host_secrets.push(lease.secret().to_owned());
            settings.cache_server.lease = Some(Rc::new(lease));
            inputs.settings = Rc::new(settings);
        }
        Err(reason) => failures.borrow_mut().push((
            LogLevel::Warn,
            format!("The job does not use the local cache server: {reason}"),
        )),
    }
}

/// The results endpoint, when it and the access token are not empty.
fn results_endpoint<'a>(job: &AcquiredJob, body: &'a JobBody) -> Option<&'a str> {
    let endpoint = variable(body, RESULTS_ENDPOINT).filter(|value| !value.is_empty())?;
    (!job.connection.token.expose().is_empty()).then_some(endpoint)
}

/// The ids of the step records a job may make, and the one its processes
/// carry.
struct StepIds {
    tracking: String,
    set_up: String,
    hook_started: String,
    initialize: String,
    stop: String,
    hook_completed: String,
    complete: String,
}

impl StepIds {
    fn new() -> Result<Self, SetupError> {
        Ok(Self {
            tracking: format!("github_{}", new_guid()?),
            set_up: new_guid()?,
            hook_started: new_guid()?,
            initialize: new_guid()?,
            stop: new_guid()?,
            hook_completed: new_guid()?,
            complete: new_guid()?,
        })
    }
}

/// The queues serve the steps while they run, then drain; the job's
/// directory is removed when no block is left in it. `ran` follows how far
/// the steps came. A shutdown that came before the job log ends writes its
/// line there. The directory of `recorder` always holds the job record, so
/// it stays.
async fn send<O>(
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    endpoint: &str,
    failures: &Rc<RefCell<Failures>>,
    (stop, ran): (&watch::Receiver<Stop>, &RefCell<Ran>),
    recorder: Option<&Rc<Recorder>>,
) -> Result<(), SetupError> {
    let settings = &inputs.settings;
    let mut results = sender(inputs, job, body, endpoint, failures)?;
    results.keep_step_logs = recorder.is_some();
    let sender = Recorded {
        inner: results,
        recorder: recorder.cloned(),
    };
    let masker = masker(body, &settings.host_secrets).await?;
    let ids = StepIds::new()?;
    let dir = match recorder {
        Some(recorder) => recorder.dir().to_path_buf(),
        None => job_dir(&settings.pages, &new_guid()?)?,
    };
    let temp_dir = temp_directory(settings, &inputs.work_name);
    let queues = Queues::new(sender);
    let written = queues
        .serve(run_timeline(
            &queues,
            masker,
            &dir,
            temp_dir.as_deref(),
            &ids,
            inputs,
            job,
            body,
            stop,
            ran,
        ))
        .await;
    if written.is_err() {
        // The job ended before its last step, which ends its processes.
        let errors = steps::end_unlogged_orphans(&ids.tracking).await;
        let errors = errors.into_iter().map(|error| (LogLevel::Error, error));
        failures.borrow_mut().extend(errors);
    }
    if let Some(temp_dir) = &temp_dir {
        clean_temp(temp_dir);
    }
    let removed = remove_if_empty(&dir);
    written?;
    removed
}

#[expect(clippy::too_many_arguments, reason = "internal job timeline runner")]
async fn run_timeline<O, S: Sender>(
    queues: &Queues<S>,
    masker: SecretMasker,
    dir: &Path,
    temp_dir: Option<&Path>,
    ids: &StepIds,
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    stop: &watch::Receiver<Stop>,
    ran: &RefCell<Ran>,
) -> Result<(), LogError> {
    let settings = &inputs.settings;
    let runner = RunnerLines {
        version: &inputs.version,
        name: &inputs.agent_name,
        group: variable(body, RUNNER_GROUP_NAME),
        machine: &settings.machine_name,
    };
    let send_job_annotations = to_boolean(variable(body, SEND_JOB_LEVEL_ANNOTATIONS));
    let mut timeline = Timeline::new(queues, masker, dir, &job.job_id, settings.clock)?;
    timeline.set_debug(is_step_debug(body));
    timeline.set_live(settings.history.is_on());
    timeline.job_debug(&format!("Starting: {}", job.display_name))?;
    prepare_temp_directory(&mut timeline, temp_dir)?;
    let (body, notes) = self_repository::resolve_steps(body);
    let set_up = set_up(&mut timeline, ids, &runner, inputs, job, &body, &notes);
    let set_up = Box::pin(set_up).await?;
    after_set_up(&mut timeline, set_up, &body, (settings, ids), (stop, ran)).await?;
    evict_cache(&mut timeline, settings).await?;
    timeline.job_debug(&format!("Finishing: {}", job.display_name))?;
    let completed = timeline.end()?;
    let mut guard = ran.borrow_mut();
    guard.step_results = Some(completed.step_results);
    guard.job_errors = completed
        .job_annotations
        .iter()
        .map(|annotation| annotation.message.clone())
        .collect();
    if send_job_annotations {
        guard.job_annotations = completed.job_annotations;
    }
    Ok(())
}

/// Runs cache eviction and writes its error as a job debug line.
async fn evict_cache<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    settings: &JobSettings,
) -> Result<(), LogError> {
    if let Err(error) = settings.cache.evict_if_needed().await {
        timeline.job_debug(&error.to_string())?;
    }
    Ok(())
}

fn is_step_debug(body: &JobBody) -> bool {
    to_boolean(variable(body, contexts::STEP_DEBUG))
}

fn temp_directory(settings: &JobSettings, work_name: &str) -> Option<PathBuf> {
    if registrations::check_name(work_name).is_err() {
        return None;
    }
    Some(
        Directories::with_tools(
            settings.work.join(work_name),
            settings.externals.clone(),
            settings.cache.tools_dir(),
            &|name| settings.variable(name),
        )
        .temp(),
    )
}

fn prepare_temp_directory<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    temp_dir: Option<&Path>,
) -> Result<(), LogError> {
    if let Some(temp) = temp_dir {
        timeline.job_debug(&format!("Cleaning runner temp folder: {}", temp.display()))?;
        if let Err(error) = init_temp(temp) {
            timeline.job_debug(&format!("Failed to initialize runner temp folder: {error}"))?;
        }
    }
    Ok(())
}

pub(crate) struct HookStep {
    pub record: StepRun,
    pub path: String,
}

pub(crate) struct PreparedJob {
    pub plan_id: String,
    pub job_id: String,
    pub prepared: Prepared,
    pub contexts: JobContexts,
    pub job_env: Vec<(String, String)>,
    pub defaults_run: Option<Vec<(String, String)>>,
    pub actions: ActionStore,
    pub http_client: Client,
    pub hook_started: Option<HookStep>,
    pub initialize: Option<StepRun>,
    pub pre_steps: Vec<(StepRun, PreStepSpec)>,
    pub steps: Vec<(StepRun, StepDisplayName)>,
    pub hook_completed: Option<HookStep>,
}

/// The steps of a job that "Set up job" prepared, then the line of a
/// shutdown that came before the job log ends. `ran` follows how far the
/// steps came.
async fn after_set_up<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    set_up: Option<PreparedJob>,
    body: &JobBody,
    (settings, ids): (&JobSettings, &StepIds),
    (stop, ran): (&watch::Receiver<Stop>, &RefCell<Ran>),
) -> Result<(), LogError> {
    let mut logged = false;
    if let Some(prepared) = set_up {
        ran.borrow_mut().reached = Reached::NotStarted;
        let tracking = cleans_processes(body).then_some(ids.tracking.as_str());
        let tracked = tracking.map(|id| Box::new(settings.tracked(id)));
        let plan = RunPlan {
            settings: tracked.as_deref().unwrap_or(settings),
            tracking,
            stop_id: &ids.stop,
            complete_id: &ids.complete,
            body,
            prepared,
        };
        // The container commands and script execution make the steps' future
        // large; it lives on the heap only while the job's steps run.
        let mut steps = Box::pin(steps::run(timeline, plan, stop, &mut logged)).await?;
        for entry in &mut steps.telemetry {
            entry.message = timeline.mask(&entry.message);
        }
        let mut guard = ran.borrow_mut();
        guard.reached = steps.reached;
        guard.stop = Some(steps.stop);
        guard.job_outputs = steps.job_outputs;
        guard.telemetry = steps.telemetry;
        guard.images = steps.images;
    }
    if *stop.borrow() == Stop::Shutdown {
        steps::log_shutdown(timeline, &mut logged)?;
    }
    Ok(())
}

enum PrepareStepError {
    Step(String),
    Log(LogError),
}

impl From<LogError> for PrepareStepError {
    fn from(error: LogError) -> Self {
        Self::Log(error)
    }
}

struct PreparedState {
    plan_id: String,
    job_id: String,
    prepared: Prepared,
    contexts: JobContexts,
    job_env: Vec<(String, String)>,
    defaults_run: Option<Vec<(String, String)>>,
    display_names: Vec<StepDisplayName>,
    prepared_actions: PreparedActions,
    http_client: Client,
}

/// "Set up job": the process lines, then [`prepare`], job contexts, job env,
/// job defaults and initial step display names; a failure is written as the
/// step's error and fails the step. Once prepared, the records of
/// "Initialize containers" and every job step are made in `Pending` state
/// before "Set up job" completes. `notes` are the debug lines of the resolved
/// step references.
async fn set_up<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    ids: &StepIds,
    runner: &RunnerLines<'_>,
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    notes: &[String],
) -> Result<Option<PreparedJob>, LogError> {
    let mut step = start_setup(timeline, &ids.set_up, runner)?;
    write_setup_preamble(timeline, &mut step, inputs, body)?;
    match prepare_job_state(timeline, &mut step, inputs, job, body, notes).await {
        Ok(state) => finish_setup(timeline, step, ids, &inputs.settings, body, state).map(Some),
        Err(PrepareStepError::Step(error)) => {
            evict_cache(timeline, &inputs.settings).await?;
            timeline.error(&mut step, &error)?;
            timeline.debug(&mut step, "Finishing: Set up job")?;
            timeline.complete(step, TaskResult::Failed)?;
            Ok(None)
        }
        Err(PrepareStepError::Log(error)) => Err(error),
    }
}

fn finish_setup<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut step: StepRun,
    ids: &StepIds,
    settings: &JobSettings,
    body: &JobBody,
    state: PreparedState,
) -> Result<PreparedJob, LogError> {
    let hook_started = make_hook_step(
        timeline,
        settings,
        steps::HOOK_JOB_STARTED,
        (&ids.hook_started, steps::SET_UP_RUNNER, false),
    )?;
    let prepared = &state.prepared;
    let initialize = (prepared.mode == ExecutionMode::Container || prepared.refusal.is_some())
        .then(|| timeline.step(&ids.initialize, steps::INITIALIZE))
        .transpose()?;
    let pre_steps = build_pre_runs(timeline, state.prepared_actions.pre_steps)?;
    let step_runs = build_step_runs(timeline, body, state.display_names)?;
    let hook_completed = make_hook_step(
        timeline,
        settings,
        steps::HOOK_JOB_COMPLETED,
        (&ids.hook_completed, steps::COMPLETE_RUNNER, true),
    )?;
    timeline.debug(&mut step, "Finishing: Set up job")?;
    timeline.complete(step, TaskResult::Succeeded)?;
    Ok(PreparedJob {
        plan_id: state.plan_id,
        job_id: state.job_id,
        prepared: state.prepared,
        contexts: state.contexts,
        job_env: state.job_env,
        defaults_run: state.defaults_run,
        actions: state.prepared_actions.store,
        http_client: state.http_client,
        hook_started,
        initialize,
        pre_steps,
        steps: step_runs,
        hook_completed,
    })
}

fn make_hook_step<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    settings: &JobSettings,
    var: &str,
    (id, name, is_post): (&str, &str, bool),
) -> Result<Option<HookStep>, LogError> {
    let Some(path) = settings.variable(var).filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let record = if is_post {
        timeline.post_step(id, name)?
    } else {
        timeline.step(id, name)?
    };
    Ok(Some(HookStep { record, path }))
}

fn build_pre_runs<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    specs: Vec<PreStepSpec>,
) -> Result<Vec<(StepRun, PreStepSpec)>, LogError> {
    let mut out = Vec::with_capacity(specs.len());
    for pre in specs {
        let record = timeline.step(&pre.record_id, &pre.display_name)?;
        out.push((record, pre));
    }
    Ok(out)
}

fn build_step_runs<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    body: &JobBody,
    display_names: Vec<StepDisplayName>,
) -> Result<Vec<(StepRun, StepDisplayName)>, LogError> {
    let mut out = Vec::with_capacity(body.steps.len());
    for (job_step, display) in body.steps.iter().zip(display_names) {
        let record = timeline.step(&job_step.id, display.name())?;
        out.push((record, display));
    }
    Ok(out)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

fn write_setup_preamble<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    step: &mut StepRun,
    inputs: &JobInputs<O>,
    body: &JobBody,
) -> Result<(), LogError> {
    if let Some(raw) = non_empty(variable(body, TOKEN_PERMISSIONS)) {
        write_token_permissions(timeline, step, raw)?;
    }
    for (label, value) in [
        ("Secret source", github_field(body, "secret_source")),
        ("Cache mode", variable(body, CACHE_MODE)),
    ] {
        if let Some(value) = non_empty(value) {
            timeline.output(step, &format!("{label}: {value}"))?;
        }
    }
    if let Some(repo) = non_empty(github_field(body, "repository")) {
        timeline.debug(step, &format!("Primary repository: {repo}"))?;
    }
    write_proxy_lines(timeline, step, &inputs.settings.proxies)?;
    timeline.output(step, "Prepare workflow directory")?;
    Ok(())
}

fn write_token_permissions<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step: &mut StepRun,
    raw: &str,
) -> Result<(), LogError> {
    timeline.output(step, "##[group]GITHUB_TOKEN Permissions")?;
    match parse_permissions(raw) {
        Ok(entries) => {
            for (key, value) in entries {
                timeline.output(step, &format!("{key}: {value}"))?;
            }
            timeline.output(step, "##[endgroup]")?;
        }
        Err(error) => {
            timeline.output(
                step,
                &format!("Fail to parse and display GITHUB_TOKEN permissions list: {error}"),
            )?;
        }
    }
    Ok(())
}

fn write_proxy_lines<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step: &mut StepRun,
    proxies: &Proxies,
) -> Result<(), LogError> {
    if let Some(http) = proxies.http_address() {
        timeline.output(
            step,
            &format!("Runner is running behind proxy server '{http}' for all HTTP requests."),
        )?;
    }
    if let Some(https) = proxies.https_address() {
        timeline.output(
            step,
            &format!("Runner is running behind proxy server '{https}' for all HTTPS requests."),
        )?;
    }
    Ok(())
}

pub(crate) fn github_field<'a>(body: &'a JobBody, field: &str) -> Option<&'a str> {
    context_field(body, "github", field)
}

/// The text `field` of the context `name` in the job message.
pub(crate) fn context_field<'a>(body: &'a JobBody, name: &str, field: &str) -> Option<&'a str> {
    let context = body
        .context_data
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.as_ref())?;
    let (ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) = context
    else {
        return None;
    };
    match pairs
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(field))?
    {
        (_, Some(ContextData::String(value))) => Some(value),
        _ => None,
    }
}

struct PermissionsVisitor;

impl<'de> Visitor<'de> for PermissionsVisitor {
    type Value = Vec<(String, String)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object of permission entries")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut entries = Vec::new();
        while let Some((key, value)) = map.next_entry::<String, Option<String>>()? {
            entries.push((key, value.unwrap_or_default()));
        }
        Ok(entries)
    }
}

fn parse_permissions(raw: &str) -> Result<Vec<(String, String)>, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(raw);
    let result = de.deserialize_map(PermissionsVisitor)?;
    de.end()?;
    Ok(result)
}

async fn prepare_job_state<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    notes: &[String],
) -> Result<PreparedState, PrepareStepError> {
    let registered = Registered {
        work_name: &inputs.work_name,
        label: &inputs.label,
    };
    let mut prepared = prepare_for_os(&inputs.settings, &registered, body, &inputs.os)
        .map_err(PrepareStepError::Step)?;
    let mut contexts = build_job_contexts(timeline, step_log, inputs, body, &prepared)?;
    timeline.debug(step_log, "Evaluating job-level environment variables")?;
    let job_env = traced_part(timeline, step_log, |log| {
        evaluate_job_env(body, &mut contexts, log.trace())
    })?;
    evaluate_job_containers(timeline, step_log, inputs, body, &contexts, &mut prepared)?;
    let defaults_run = traced_part(timeline, step_log, |log| {
        evaluate_job_defaults(body, &contexts, log.trace())
    })?;
    let display_names = evaluate_display_names(timeline, step_log, body, notes)?;
    let prepared_actions = prepare_job_actions(
        timeline,
        step_log,
        inputs,
        job,
        body,
        &prepared,
        &display_names,
    )
    .await?;
    log_prepared_job(timeline, step_log, body, &job.display_name)?;
    Ok(PreparedState {
        plan_id: job.plan_id.clone(),
        job_id: job.job_id.clone(),
        prepared,
        contexts,
        job_env,
        defaults_run,
        display_names,
        prepared_actions,
        http_client: inputs.client.clone(),
    })
}

/// Evaluates one part of the job, with its expressions in the log of the
/// step; an error of the part fails the step.
fn traced_part<S: Sender, T>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    part: impl FnOnce(&ExpressionLog<'_>) -> Result<T, String>,
) -> Result<T, PrepareStepError> {
    traced(timeline, step_log, part)?.map_err(PrepareStepError::Step)
}

async fn prepare_job_actions<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    prepared: &Prepared,
    display_names: &[StepDisplayName],
) -> Result<PreparedActions, PrepareStepError> {
    let mut actions = actions::prepare_actions(
        timeline,
        step_log,
        &inputs.client,
        &inputs.settings,
        job,
        body,
        &prepared.directories,
        &body.steps,
        display_names,
    )
    .await
    .map_err(|error| match error {
        PrepareActionError::Step(msg) => PrepareStepError::Step(msg),
        PrepareActionError::Log(err) => PrepareStepError::Log(err),
    })?;
    if actions.store.take_needs_image() && !prepared.allow_docker_actions && !prepared.is_linux {
        timeline.output(step_log, actions::SKIP_IMAGES)?;
    }
    Ok(actions)
}

fn build_job_contexts<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    inputs: &JobInputs<O>,
    body: &JobBody,
    prepared: &Prepared,
) -> Result<JobContexts, PrepareStepError> {
    let mut contexts = JobContexts::from_message(body)
        .map_err(|error| PrepareStepError::Step(error.to_string()))?;
    timeline.debug(step_log, "Update context data")?;
    let tool_cache = prepared.directories.tools.to_string_lossy();
    let temp_dir = prepared.directories.temp();
    let temp = temp_dir.to_string_lossy();
    let pipeline_dir = prepared.pipeline_dir.to_string_lossy();
    let workspace = prepared.workspace.to_string_lossy();
    let facts = RunnerFacts {
        name: &inputs.agent_name,
        os: &inputs.os,
        arch: &inputs.architecture,
        tool_cache: &tool_cache,
        temp: &temp,
        workspace: &pipeline_dir,
    };
    contexts.add_host(body, &facts, &workspace);
    Ok(contexts)
}

fn evaluate_job_containers<S: Sender, O>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    inputs: &JobInputs<O>,
    body: &JobBody,
    contexts: &JobContexts,
    prepared: &mut Prepared,
) -> Result<(), PrepareStepError> {
    let limits = inputs.settings.registration_limits.get(&inputs.work_name);
    timeline.debug(step_log, "Evaluating job container")?;
    apply_primary_container(
        timeline,
        step_log,
        (&inputs.settings, &inputs.work_name),
        body,
        contexts,
        prepared,
        limits,
    )?;
    timeline.debug(step_log, "Evaluating job service containers")?;
    apply_service_containers(
        timeline,
        step_log,
        (&inputs.settings, &inputs.work_name),
        body,
        contexts,
        prepared,
        limits,
    )?;
    timeline.debug(step_log, "Evaluating job defaults")?;
    Ok(())
}

/// Whether the job may not start containers. "Initialize containers" then
/// fails with the reason.
const fn refuses_containers(prepared: &mut Prepared) -> bool {
    if prepared.allow_docker_actions {
        return false;
    }
    prepared.refusal = Some(container_refusal(prepared.is_linux));
    true
}

fn apply_primary_container<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    (settings, work_name): (&JobSettings, &str),
    body: &JobBody,
    contexts: &JobContexts,
    prepared: &mut Prepared,
    limits: Option<&ResourceLimits>,
) -> Result<(), PrepareStepError> {
    let spec = traced(timeline, step_log, |log| {
        evaluate_primary_container_spec(body, contexts, log.trace())
    })??;
    let Some(spec) = spec else {
        return Ok(());
    };
    mask_credentials(timeline, spec.credentials.as_ref())?;
    if refuses_containers(prepared) {
        // The steps belong to the container, so none of them runs on the host.
        prepared.mode = ExecutionMode::Container;
        return Ok(());
    }
    let image = spec.image.clone();
    let options = to_container_options(spec, limits);
    promote_to_container(prepared, settings, work_name, Some((&image, options)))
        .map_err(PrepareStepError::Step)
}

fn apply_service_containers<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    (settings, work_name): (&JobSettings, &str),
    body: &JobBody,
    contexts: &JobContexts,
    prepared: &mut Prepared,
    limits: Option<&ResourceLimits>,
) -> Result<(), PrepareStepError> {
    let allow_command =
        variable(body, "actions_service_container_command").is_some_and(contexts::is_true);
    let specs = traced(timeline, step_log, |log| {
        evaluate_service_specs(body, contexts, allow_command, log.trace())
    })??;
    for (alias, maybe_spec) in specs {
        let Some(spec) = maybe_spec else {
            timeline.output(
                step_log,
                &format!(
                    "The service '{alias}' will not be started because the container definition has an empty image."
                ),
            )?;
            continue;
        };
        mask_credentials(timeline, spec.credentials.as_ref())?;
        if refuses_containers(prepared) {
            continue;
        }
        if prepared.mode == ExecutionMode::Host {
            promote_to_container(prepared, settings, work_name, None)
                .map_err(PrepareStepError::Step)?;
        }
        push_service_container(settings, prepared, &alias, spec, limits)?;
    }
    Ok(())
}

fn push_service_container(
    settings: &JobSettings,
    prepared: &mut Prepared,
    alias: &str,
    spec: JobContainerSpec,
    limits: Option<&ResourceLimits>,
) -> Result<(), PrepareStepError> {
    let network = prepared
        .container
        .as_ref()
        .map_or("", |c| c.network.as_str());
    let names = Names::for_service(&spec.image, network)
        .map_err(|err| PrepareStepError::Step(err.to_string()))?;
    let image = spec.image.clone();
    let entrypoint = spec.entrypoint.clone();
    let command_args = spec.command.clone();
    prepared.services.push(JobContainer::service(&ServiceSpec {
        alias,
        image: &image,
        label: &prepared.label,
        names: &names,
        proxies: &settings.proxies,
        config: to_container_options(spec, limits),
        entrypoint,
        command_args,
    }));
    Ok(())
}

fn evaluate_primary_container_spec(
    body: &JobBody,
    contexts: &JobContexts,
    trace: Option<&dyn Trace>,
) -> Result<Option<JobContainerSpec>, PrepareStepError> {
    let values = contexts.contexts();
    Templates::new(&body.file_table, &values, Functions::Job)
        .with_trace(trace)
        .job_container(body.job_container.as_ref())
        .map_err(|error| PrepareStepError::Step(error.to_string()))
}

fn evaluate_service_specs(
    body: &JobBody,
    contexts: &JobContexts,
    allow_command: bool,
    trace: Option<&dyn Trace>,
) -> Result<Vec<(String, Option<JobContainerSpec>)>, PrepareStepError> {
    let values = contexts.contexts();
    Templates::new(&body.file_table, &values, Functions::Job)
        .with_trace(trace)
        .job_service_containers(body.service_containers.as_ref(), allow_command)
        .map_err(|error| PrepareStepError::Step(error.to_string()))
}

fn mask_credentials<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    creds: Option<&ContainerCredentials>,
) -> Result<(), PrepareStepError> {
    if let Some(password) = creds.map(|c| c.password.as_str()).filter(|p| !p.is_empty()) {
        timeline
            .add_mask(password)
            .map_err(|error| PrepareStepError::Step(error.to_string()))?;
    }
    Ok(())
}

fn to_container_options(
    spec: JobContainerSpec,
    limits: Option<&ResourceLimits>,
) -> ContainerOptions {
    ContainerOptions {
        options: spec.options,
        env: spec.env,
        ports: spec.ports,
        volumes: spec.volumes,
        credentials: spec.credentials.map(|creds| RegistryCredentials {
            username: creds.username,
            password: creds.password,
        }),
        cpus: limits.and_then(|entry| entry.cpus.clone()),
        memory: limits.and_then(|entry| entry.memory.clone()),
    }
}

/// The last lines of a job that is ready to run.
fn log_prepared_job<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    body: &JobBody,
    display_name: &str,
) -> Result<(), LogError> {
    if !display_name.trim().is_empty() {
        timeline.output(step_log, &format!("Complete job name: {display_name}"))?;
    }
    if cleans_processes(body) {
        timeline.debug(
            step_log,
            "Collect running processes for tracking orphan processes.",
        )?;
    }
    Ok(())
}

pub(crate) fn evaluate_job_env(
    body: &JobBody,
    contexts: &mut JobContexts,
    trace: Option<&dyn Trace>,
) -> Result<Vec<(String, String)>, String> {
    let mut job_env: Vec<(String, String)> = Vec::new();
    for token in &body.environment_variables {
        let values = contexts.contexts();
        let pairs = Templates::new(&body.file_table, &values, Functions::Job)
            .with_trace(trace)
            .step_env(Some(token))
            .map_err(|error| error.to_string())?;
        for (key, value) in pairs {
            contexts.set_env(&key, &value);
            EnvNames::HOST.set(&mut job_env, key, value);
        }
    }
    Ok(job_env)
}

pub(crate) fn evaluate_job_defaults(
    body: &JobBody,
    contexts: &JobContexts,
    trace: Option<&dyn Trace>,
) -> Result<Option<Vec<(String, String)>>, String> {
    let values = contexts.contexts();
    let templates = Templates::new(&body.file_table, &values, Functions::Job).with_trace(trace);
    let mut run_defaults: Option<Vec<(String, String)>> = None;
    for token in &body.defaults {
        if let Some(run_token) = find_defaults_run(token)?
            && let Some(pairs) = templates
                .job_defaults_run(Some(run_token))
                .map_err(|error| error.to_string())?
        {
            let mut kept: Vec<(String, String)> = Vec::new();
            for (key, value) in pairs {
                if !value.is_empty() {
                    set_ignore_case(&mut kept, key, value);
                }
            }
            run_defaults = Some(kept);
        }
    }
    Ok(run_defaults)
}

fn find_defaults_run(token: &Token) -> Result<Option<&Token>, String> {
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err("Job defaults must be a mapping.".to_owned());
    };
    for (key, value) in pairs {
        let TokenValue::String(name) = &key.value else {
            return Err("Job defaults key must be a string.".to_owned());
        };
        if eq_ignore_case(name, "run") {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn set_ignore_case(pairs: &mut Vec<(String, String)>, key: String, value: String) {
    match pairs
        .iter_mut()
        .find(|(held, _)| eq_ignore_case(held, &key))
    {
        Some((_, held)) => *held = value,
        None => pairs.push((key, value)),
    }
}

/// Starts the preparation of the actions in the log and names each step.
fn evaluate_display_names<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    step_log: &mut StepRun,
    body: &JobBody,
    notes: &[String],
) -> Result<Vec<StepDisplayName>, PrepareStepError> {
    timeline.output(step_log, actions::PREPARE_ACTIONS)?;
    for note in notes {
        timeline.debug(step_log, note)?;
    }
    let contexts = Contexts::new(
        body.context_data
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_ref())),
    );
    let mut names = Vec::with_capacity(body.steps.len());
    for step in &body.steps {
        let mut display = StepDisplayName::new(step);
        let result = traced(timeline, step_log, |log| {
            let templates =
                Templates::new(&body.file_table, &contexts, Functions::Job).with_trace(log.trace());
            display.evaluate_with(step, &templates, |name| log.mask(name))
        })?;
        if let Some(line) = display.take_debug() {
            timeline.debug(step_log, &line)?;
        }
        result.map_err(|error| PrepareStepError::Step(error.to_string()))?;
        names.push(display);
    }
    Ok(names)
}

/// The lines for the service log about what failed beside the steps of a job.
type Failures = Vec<(LogLevel, String)>;

/// A failure that a later try made good is a warning.
fn level_of(error: &QueueError) -> LogLevel {
    match error {
        QueueError::FeedRetried(_) => LogLevel::Warn,
        _ => LogLevel::Error,
    }
}

/// The sender of the job's queues; each failure it meets, and a feed that
/// cannot start, goes to `failures` as a line.
fn sender<O>(
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    endpoint: &str,
    failures: &Rc<RefCell<Failures>>,
) -> Result<ResultsSender, SetupError> {
    let settings = &inputs.settings;
    let token = job.connection.token.clone();
    let results = Results::new(endpoint, token, settings.policy, settings.pause)?;
    let feed = feed(job, body, settings).unwrap_or_else(|error| {
        let line = format!("The live console feed was not started: {error}");
        failures.borrow_mut().push((LogLevel::Error, line));
        None
    });
    let report = Rc::clone(failures);
    Ok(ResultsSender {
        client: inputs.client.clone(),
        results,
        plan_id: job.plan_id.clone(),
        job_id: job.job_id.clone(),
        use_sdk: to_boolean(variable(body, UPLOAD_WITH_SDK)),
        policy: settings.policy,
        pause: settings.pause,
        clock: settings.clock,
        feed,
        keep_step_logs: false,
        report: Box::new(move |error| {
            let line = format!("A job log queue call failed: {error}");
            report.borrow_mut().push((level_of(error), line));
        }),
    })
}

/// `<pages>/<attempt>`, created with mode 0700 like `pages` when missing.
/// Each attempt gets a new GUID: a job that comes again keeps its id, and
/// the block files of its first attempt may still be there.
fn job_dir(pages: &Path, attempt: &str) -> Result<PathBuf, SetupError> {
    let dir = pages.join(attempt);
    create_private_dir(&dir).map_err(SetupError::CreateDir)?;
    Ok(dir)
}

/// Blocks whose upload failed stay, and so does their directory.
fn remove_if_empty(dir: &Path) -> Result<(), SetupError> {
    match std::fs::remove_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        removed => removed.map_err(SetupError::RemoveDir),
    }
}

/// `SecretMasker::for_job` off the runtime thread: it compiles the regex
/// mask hints and runs every encoder.
async fn masker(body: &JobBody, host_secrets: &[String]) -> Result<SecretMasker, SetupError> {
    let body = body.clone();
    let host_secrets = host_secrets.to_vec();
    tokio::task::spawn_blocking(move || {
        let values: Vec<&str> = host_secrets.iter().map(String::as_str).collect();
        SecretMasker::for_job(&body, &values)
    })
    .await
    .map_err(|_| SetupError::Blocking)?
    .map_err(SetupError::Mask)
}

/// The live feed of the `FeedStreamUrl` of the `SystemVssConnection`
/// endpoint, both names compared without case. None without one.
fn feed(
    job: &AcquiredJob,
    body: &JobBody,
    settings: &JobSettings,
) -> Result<Option<Feed<Wss>>, FeedError> {
    let url = body
        .endpoints
        .iter()
        .find(|endpoint| {
            endpoint
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(SYSTEM_CONNECTION))
        })
        .and_then(|endpoint| {
            endpoint
                .data
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(FEED_STREAM_URL))
        })
        .map(|(_, url)| url.as_str())
        .filter(|url| !url.is_empty());
    let Some(url) = url else {
        return Ok(None);
    };
    let wss = Wss::new(
        settings.feed_client.clone(),
        feed_url(url)?,
        job.connection.token.clone(),
    );
    Ok(Some(Feed::new(wss)))
}

/// The value of the job variable `name`, a secret one included.
fn variable<'a>(body: &'a JobBody, name: &str) -> Option<&'a str> {
    body.variable(name).map(|value| match value {
        VariableValue::Plain(text) => text.as_str(),
        VariableValue::Secret(secret) => secret.expose(),
    })
}

/// Whether the processes a job left running end with it.
fn cleans_processes(body: &JobBody) -> bool {
    !variable(body, PROCESS_CLEAN).is_some_and(contexts::is_false)
}

/// The text read as a boolean, with a false default.
pub(crate) fn to_boolean(value: Option<&str>) -> bool {
    value.is_some_and(|text| ["1", "true", "$true"].contains(&text.to_lowercase().as_str()))
}

#[cfg(test)]
#[path = "setup_tests.rs"]
pub(crate) mod tests;
