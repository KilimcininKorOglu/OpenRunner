//! What the listener does with a broker message, and the job close: a job
//! request is acknowledged and acquired, its lock is renewed before the work
//! starts and then every 60 s while the work runs, and a job whose worker
//! cannot start is completed as failed.
//!
//! Every text from the server is written with control characters escaped,
//! so a job name cannot forge another line.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use openrunner_protocol::broker::{BrokerError, ErrorKind, Message};
use openrunner_protocol::job_cancel;
use openrunner_protocol::retry::random_millis;
use openrunner_protocol::run_service::{
    AcquiredJob, Annotation, AnnotationLevel, Completion, Conclusion, JobRequest, RunService,
    RunServiceError,
};
use openrunner_worker::process::Cancel;
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::watch;

use crate::config::LogLevel;
use crate::config_refresh;
use crate::crash_cleanup::find_docker;
use crate::dispatch::Dispatcher;
use crate::history::{JobRecord, Recorder, Verdict};
use crate::job_images::Engine;
use crate::listener::{CallError, Ended, Listener, Output};
use crate::metrics::{JobResult, Metrics};
use crate::retries::AcquireThrottle;
use crate::service_log::JobEvent;
use crate::setup::{self, JobSettings, Reached};

// Job failure annotations produced by OpenRunner outside timeline issues.

/// The message of a failed job whose message names no results service.
pub const NO_RESULTS: &str =
    "The job message has no results endpoint or access token. Its steps did not run.";

/// The issue of a job whose process got SIGINT or SIGTERM.
pub const SHUTDOWN_SIGNAL: &str = "The runner has received a shutdown signal. This can happen when the runner service is stopped, or a manually started runner is canceled.";

/// The start of the message of a job whose steps or data cannot be read; the
/// reason follows. It names a member path, never a value.
pub const UNREADABLE: &str = "The job was closed without running: the job message cannot be read:";

/// The first renew is tried again five times.
const FIRST_RENEW_RETRIES: u32 = 5;
/// A random wait between 1 s and 10 s before each of those tries.
const FIRST_RENEW_WAIT_MS: Range<u64> = 1_000..10_000;
/// The wait after each renew that succeeded.
pub const RENEW_INTERVAL: Duration = Duration::from_secs(60);
/// A failed renew is tried again until the last `lockedUntil` plus this.
const LOCK_GRACE: Duration = Duration::from_mins(5);
/// A random wait between 5 s and 15 s before a renew is tried again, and
/// between 15 s and 30 s once more than [`RENEW_SHORT_ERRORS`] renews failed
/// in a row.
const RENEW_WAIT_MS: Range<u64> = 5_000..15_000;
const RENEW_LONG_WAIT_MS: Range<u64> = 15_000..30_000;
const RENEW_SHORT_ERRORS: u32 = 5;

/// How long the removal of old job images may take after a job.
const IMAGE_REMOVAL_LIMIT: Duration = Duration::from_mins(2);

/// What the message loop does next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Listen,
    /// `RunnerShutdown`: stop with success and keep the session.
    Shutdown,
    /// A one-time (ephemeral) registration is done: stop with success.
    RunOnceDone,
    /// The registration settings were refreshed: delete the session and
    /// open a new one once no job runs.
    RestartSession,
}

/// The job request a broker message names; a missing or null member keeps
/// its default.
#[derive(Deserialize)]
struct JobRef {
    runner_request_id: Option<String>,
    should_acknowledge: Option<bool>,
    run_service_url: Option<String>,
    billing_owner_id: Option<String>,
}

/// What the listener tells a running job: the message its worker gets when
/// the job is to stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stop {
    /// The job runs on.
    #[default]
    Run,
    /// A `JobCancellation`, a new job, or an end of the listener that no
    /// signal caused.
    Cancel,
    /// The cancellation grace deadline elapsed while a step was still running.
    CancelTimeout,
    /// The process got SIGINT or SIGTERM; the job fails.
    Shutdown,
}

/// Tells the job of `sender` to stop as `stop`. Only the first stop counts:
/// the listener sends its worker one message.
pub fn tell(sender: &watch::Sender<Stop>, stop: Stop) {
    let _ = try_tell(sender, stop);
}

fn try_tell(sender: &watch::Sender<Stop>, stop: Stop) -> bool {
    sender.send_if_modified(|now| {
        let first = *now == Stop::Run;
        if first {
            *now = stop;
        }
        first
    })
}

/// Escalates a cancelled job to [`Stop::CancelTimeout`] when the deadline
/// expires.
fn escalate_cancel(sender: &watch::Sender<Stop>) {
    sender.send_if_modified(|now| {
        let escalate = *now == Stop::Cancel;
        if escalate {
            *now = Stop::CancelTimeout;
        }
        escalate
    });
}

/// Tells one job to stop. A clone is for the same job.
#[derive(Clone)]
pub struct Canceller {
    stop: watch::Sender<Stop>,
    /// The time from a cancellation to its deadline, from the timeout of
    /// the cancellation.
    deadline: fn(Duration) -> Duration,
}

impl Canceller {
    #[must_use]
    pub fn new(deadline: fn(Duration) -> Duration) -> Self {
        Self {
            stop: watch::Sender::new(Stop::Run),
            deadline,
        }
    }

    /// What the job is told. The deadline of a cancellation counts only
    /// while a receiver is there, so the job needs one before it starts.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Stop> {
        self.stop.subscribe()
    }

    /// Tells the job to stop as `stop`; only the first stop counts.
    pub fn tell(&self, stop: Stop) {
        tell(&self.stop, stop);
    }

    /// Cancels the job, and cuts it off when it still runs at the deadline
    /// for `timeout`. A job that was told to stop before keeps that stop and
    /// its deadline.
    pub fn cancel(&self, timeout: Duration) {
        if !try_tell(&self.stop, Stop::Cancel) {
            return;
        }
        let stop = self.stop.clone();
        let delay = (self.deadline)(timeout);
        // On the runtime, because the job may outlive the `LocalSet` of the
        // caller.
        tokio::spawn(async move {
            tokio::select! {
                () = stop.closed() => {}
                () = tokio::time::sleep(delay) => escalate_cancel(&stop),
            }
        });
    }
}

/// How the job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Completed with this conclusion.
    Completed(Conclusion),
    /// The first renew failed.
    Abandoned,
    /// Cancelled before the first renew succeeded: the job ends as Canceled
    /// and, for a run service job, nothing is completed.
    Cancelled,
    /// The renew ended before the work and before a cancel: the run service
    /// no longer knows the job, or the retries ran out.
    LockLost,
}

/// The result name of `conclusion`.
fn result_name(conclusion: Conclusion) -> &'static str {
    match conclusion {
        Conclusion::Succeeded => "Succeeded",
        Conclusion::SucceededWithIssues => "SucceededWithIssues",
        Conclusion::Failed => "Failed",
        Conclusion::Canceled => "Canceled",
        Conclusion::Skipped => "Skipped",
        Conclusion::Abandoned => "Abandoned",
    }
}

/// What a job takes from its registration, so that it needs no listener.
/// Its waits go through the pause of `settings`.
pub struct JobInputs<O> {
    /// The registration's lines; a clone writes to the same place.
    pub output: O,
    pub client: Client,
    pub settings: Rc<JobSettings>,
    /// The version the listener reports.
    pub version: String,
    /// `AgentName` of `.runner`.
    pub agent_name: String,
    /// Operating system label reported in `runner.os` (`Linux` or `macOS`).
    pub os: String,
    /// Architecture label reported in `runner.arch` (such as `X64` or `ARM64`).
    pub architecture: String,
    /// The name of the registration's work directory: its directory name,
    /// or the agent name of a JIT registration.
    pub work_name: String,
    /// The instance label of `.runner`, read for each job, or why the file
    /// could not be read.
    pub label: Result<String, String>,
    /// Stops this job, whoever asks for it.
    pub canceller: Canceller,
}

/// `text` with control characters, quotes and backslashes escaped.
#[must_use]
pub fn printable(text: &str) -> String {
    text.escape_debug().to_string()
}

/// Handles one message.
///
/// # Errors
///
/// Fails when the output cannot be written or the credentials cannot be
/// read again.
pub async fn handle<O, P>(
    listener: &mut Listener<O, P>,
    message: &Message,
    throttle: &mut AcquireThrottle,
    dispatcher: &mut Dispatcher,
) -> Result<Next, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let name = message.message_type.as_str();
    let received = format!(
        "Received message {} of type {}.",
        message.message_id,
        printable(name)
    );
    listener.output().log(LogLevel::Debug, &received)?;
    match kind_of(name) {
        Kind::JobRequest => return run_job(listener, &message.body, throttle, dispatcher).await,
        Kind::Shutdown => return Ok(Next::Shutdown),
        Kind::TokenRefresh => listener.refresh_token()?,
        Kind::Cancellation => cancel_job(listener, &message.body, dispatcher)?,
        Kind::Refresh => listener.output().line(&format!(
            "Received a {} message; OpenRunner does not update itself or its settings from the service",
            printable(name)
        ))?,
        Kind::RefreshConfig => {
            let limit = config_refresh::REFRESH_LIMIT;
            if config_refresh::refresh(listener, &message.body, limit).await? {
                return Ok(Next::RestartSession);
            }
        }
        Kind::Unsupported => {
            let text = format!(
                "Received message {} with unsupported message type {}.",
                message.message_id,
                printable(name)
            );
            listener.output().log(LogLevel::Warn, &text)?;
        }
    }
    Ok(Next::Listen)
}

/// The message types the loop tells apart.
#[derive(Clone, Copy)]
enum Kind {
    JobRequest,
    Shutdown,
    TokenRefresh,
    Cancellation,
    Refresh,
    RefreshConfig,
    Unsupported,
}

/// Most types compare without case; `ForceTokenRefresh` and
/// `RunnerRefreshConfig` compare exactly.
fn kind_of(name: &str) -> Kind {
    match name {
        "ForceTokenRefresh" => return Kind::TokenRefresh,
        "RunnerRefreshConfig" => return Kind::RefreshConfig,
        _ => {}
    }
    let ignoring_case = [
        ("AgentRefresh", Kind::Refresh),
        ("RunnerRefresh", Kind::Refresh),
        ("RunnerJobRequest", Kind::JobRequest),
        ("JobCancellation", Kind::Cancellation),
        ("RunnerShutdown", Kind::Shutdown),
    ];
    ignoring_case
        .into_iter()
        .find(|(known, _)| name.eq_ignore_ascii_case(known))
        .map_or(Kind::Unsupported, |(_, kind)| kind)
}

/// Whether `message` offers a job.
#[must_use]
pub fn is_job_request(message: &Message) -> bool {
    matches!(kind_of(&message.message_type), Kind::JobRequest)
}

/// `JobCancellation`: cancels the running job when the message names it. A
/// body that cannot be read writes an error line and the job goes on.
fn cancel_job<O, P>(
    listener: &mut Listener<O, P>,
    body: &str,
    dispatcher: &Dispatcher,
) -> io::Result<()>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    match job_cancel::parse(body) {
        Ok(cancellation) => {
            dispatcher.cancel(&cancellation.job_id, cancellation.timeout);
            Ok(())
        }
        Err(reason) => listener.output().error(&format!(
            "A job cancellation was not applied: its body cannot be read: {reason}"
        )),
    }
}

/// Acknowledges and acquires the job; the acquired job goes to `dispatcher`,
/// which the caller starts.
async fn run_job<O, P>(
    listener: &mut Listener<O, P>,
    body: &str,
    throttle: &mut AcquireThrottle,
    dispatcher: &mut Dispatcher,
) -> Result<Next, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    // A job that is not acknowledged stays in the queue and comes again.
    if !has_place(listener, dispatcher)? {
        return Ok(Next::Listen);
    }
    let Some(job) = job_ref(listener, body)? else {
        return Ok(Next::Listen);
    };
    if !acknowledged(listener, &job).await? {
        return Ok(Next::RunOnceDone);
    }
    if let Some(acquired) = acquire(listener, &job, throttle).await? {
        dispatcher.acquired(acquired);
    }
    Ok(Next::Listen)
}

/// Whether the registration may take one more job and the process has a place
/// for it, which `dispatcher` then holds.
fn has_place<O, P>(listener: &mut Listener<O, P>, dispatcher: &mut Dispatcher) -> io::Result<bool>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    // A one-time registration takes no job after its first.
    if listener.run_once() && dispatcher.started() {
        return Ok(false);
    }
    let gate = listener.gate();
    if dispatcher.claim(&gate) {
        return Ok(true);
    }
    if let Some(hold) = gate.hold() {
        let line = format!("A job request was not taken: {hold}.");
        listener.output().log(LogLevel::Debug, &line)?;
    }
    Ok(false)
}

/// Runs the acquired job, which here means closing it, until it ends or
/// `cancel` tells it to stop.
///
/// # Errors
///
/// Fails when a line cannot be written.
pub async fn run<O: Output>(
    mut inputs: JobInputs<O>,
    acquired: AcquiredJob,
    mut cancel: watch::Receiver<Stop>,
) -> io::Result<()> {
    let name = printable(&acquired.display_name);
    let event = |result| JobEvent {
        name: &acquired.display_name,
        result,
    };
    let text = format!("Running job: {name}");
    inputs.output.log_job(LogLevel::Info, event(None), &text)?;
    let outcome = close(&mut inputs, &acquired, &mut cancel).await?;
    let (level, conclusion) = match outcome {
        Outcome::Completed(conclusion) => (LogLevel::Info, conclusion),
        Outcome::LockLost => (LogLevel::Info, Conclusion::Abandoned),
        Outcome::Abandoned => (LogLevel::Error, Conclusion::Abandoned),
        Outcome::Cancelled => return Ok(()),
    };
    let result = result_name(conclusion);
    let text = if outcome == Outcome::Abandoned {
        format!(
            "Unable to renew job request for job {name} for the first time, stop dispatching job to worker."
        )
    } else {
        format!("Job {name} completed with result: {result}")
    };
    inputs.output.log_job(level, event(Some(result)), &text)
}

/// The job request, or `None` after an error line.
fn job_ref<O, P>(listener: &mut Listener<O, P>, body: &str) -> io::Result<Option<JobRef>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let reason = match serde_json::from_str::<JobRef>(body) {
        Ok(job)
            if job
                .runner_request_id
                .as_deref()
                .is_some_and(|id| !id.is_empty()) =>
        {
            if job
                .run_service_url
                .as_deref()
                .is_some_and(|url| !url.is_empty())
            {
                return Ok(Some(job));
            }
            "it has no run_service_url, and OpenRunner supports only the run service".to_owned()
        }
        Ok(_) => "it has no runner_request_id".to_owned(),
        Err(error) => format!(
            "it is not the expected JSON (line {}, column {})",
            error.line(),
            error.column()
        ),
    };
    listener
        .output()
        .error(&format!("Cannot read the job request: {reason}."))?;
    Ok(None)
}

/// Acquires the job; `None` after the job was skipped. Credentials that
/// cannot be read stop the loop.
async fn acquire<O, P>(
    listener: &mut Listener<O, P>,
    job: &JobRef,
    throttle: &mut AcquireThrottle,
) -> Result<Option<AcquiredJob>, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let id = job.runner_request_id.as_deref().unwrap_or_default();
    let url = job.run_service_url.as_deref().unwrap_or_default();
    let service = match RunService::new(url, listener.policy()) {
        Ok(service) => service,
        Err(error) => return Ok(skip(listener, &error.to_string())?),
    };
    let runner_os = listener.os().to_owned();
    let request = JobRequest {
        runner_request_id: id,
        runner_os: &runner_os,
        billing_owner_id: job.billing_owner_id.as_deref(),
    };
    match listener
        .acquire_job(&service, &request)
        .await
        .map_err(Ended::Files)?
    {
        Ok(acquired) => {
            throttle.acquired();
            Ok(Some(acquired))
        }
        Err(CallError::RunService(
            error @ (RunServiceError::JobNotFound { .. }
            | RunServiceError::JobAlreadyAcquired { .. }
            | RunServiceError::JobUnprocessable { .. }),
        )) => {
            let wait = throttle.refused();
            listener.output().line(&format!(
                "Skipping message Job. {}",
                printable(&error.to_string())
            ))?;
            if let Some(wait) = wait {
                tokio::time::sleep((listener.pause())(wait)).await;
            }
            Ok(None)
        }
        Err(error) => {
            // Any other failure defers the migration.
            let trace = format!("Acquire job failed with exception: {error}");
            listener
                .migration()
                .defer_after_failure(Instant::now(), &trace);
            Ok(skip(listener, &error.to_string())?)
        }
    }
}

/// Acknowledges the job request when the message asks for it, as a best
/// effort. Returns false when a one-time registration learns that its job
/// is gone, which ends it.
async fn acknowledged<O, P>(listener: &mut Listener<O, P>, job: &JobRef) -> io::Result<bool>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    if !job.should_acknowledge.unwrap_or(false) {
        return Ok(true);
    }
    let id = job.runner_request_id.as_deref().unwrap_or_default();
    let Err(error) = listener.acknowledge(id).await else {
        return Ok(true);
    };
    let gone = matches!(
        error,
        CallError::Broker(BrokerError::Broker {
            kind: ErrorKind::AcknowledgeJobNotFound,
            ..
        })
    );
    if gone && listener.run_once() {
        listener
            .output()
            .line("The job request is gone; the one-time runner stops.")?;
        return Ok(false);
    }
    let what = if gone {
        "the job request is gone"
    } else {
        "the acknowledge failed"
    };
    let text = format!(
        "Best-effort acknowledge failed ({what}): {}",
        printable(&error.to_string())
    );
    listener.output().log(LogLevel::Warn, &text)?;
    Ok(true)
}

fn skip<O, P>(listener: &mut Listener<O, P>, reason: &str) -> io::Result<Option<AcquiredJob>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    listener.output().error(&format!(
        "Caught exception from acquiring job message: {}",
        printable(reason)
    ))?;
    Ok(None)
}

/// Counts a running job in the metrics until it is dropped.
struct RunningJobGuard {
    metrics: Rc<Metrics>,
    started: Instant,
}

impl RunningJobGuard {
    fn start(metrics: Rc<Metrics>) -> Self {
        metrics.inc_jobs_running();
        Self {
            metrics,
            started: Instant::now(),
        }
    }

    fn finish(self, result: JobResult) {
        self.metrics
            .record_job_result(result, self.started.elapsed());
    }
}

impl Drop for RunningJobGuard {
    fn drop(&mut self) {
        self.metrics.dec_jobs_running();
    }
}

fn metric_result(outcome: Outcome) -> JobResult {
    match outcome {
        Outcome::Completed(Conclusion::Succeeded | Conclusion::SucceededWithIssues) => {
            JobResult::Succeeded
        }
        Outcome::Completed(Conclusion::Failed) => JobResult::Failed,
        Outcome::Completed(Conclusion::Canceled | Conclusion::Skipped | Conclusion::Abandoned)
        | Outcome::LockLost
        | Outcome::Cancelled
        | Outcome::Abandoned => JobResult::Canceled,
    }
}

fn history_verdict(outcome: Outcome) -> Verdict {
    match outcome {
        Outcome::Completed(Conclusion::Succeeded | Conclusion::SucceededWithIssues) => {
            Verdict::Success
        }
        Outcome::Completed(Conclusion::Failed) => Verdict::Failure,
        Outcome::Completed(Conclusion::Canceled) | Outcome::Cancelled => Verdict::Cancelled,
        Outcome::Completed(Conclusion::Skipped) => Verdict::Skipped,
        Outcome::Completed(Conclusion::Abandoned) | Outcome::LockLost | Outcome::Abandoned => {
            Verdict::Abandoned
        }
    }
}

/// Puts the job in the history when it is on. A history that cannot be
/// written is an error line, and the job runs without it; the result of that
/// line comes back apart, because the job runs even when it is lost.
async fn start_history<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
) -> (Option<Rc<Recorder>>, io::Result<()>) {
    let settings = &inputs.settings;
    if !settings.history.is_on() {
        return (None, Ok(()));
    }
    let record = JobRecord::new(&inputs.work_name, job, (settings.clock)());
    let canceller = inputs.canceller.clone();
    match settings.history.start(record, canceller).await {
        Ok(recorder) => (Some(recorder), Ok(())),
        Err(error) => (None, history_error(&mut inputs.output, &error.to_string())),
    }
}

/// Writes the end of the job to the history, then removes the ended jobs
/// that are over its limits.
async fn finish_history<O: Output>(
    inputs: &mut JobInputs<O>,
    recorder: Option<Rc<Recorder>>,
    outcome: Outcome,
) -> io::Result<()> {
    let Some(recorder) = recorder else {
        return Ok(());
    };
    let now = (inputs.settings.clock)();
    let failure = recorder.finish(history_verdict(outcome), now).await;
    // The job has ended for the limits only without its recorder.
    drop(recorder);
    let failures = inputs.settings.history.prune(now).await;
    for reason in failure
        .map(|error| error.to_string())
        .into_iter()
        .chain(failures)
    {
        history_error(&mut inputs.output, &reason)?;
    }
    Ok(())
}

fn history_error<O: Output>(output: &mut O, reason: &str) -> io::Result<()> {
    output.error(&history_failure(reason))
}

/// The error line of a history that could not be written or cleaned.
pub(crate) fn history_failure(reason: &str) -> String {
    format!("The job history failed: {}", printable(reason))
}

/// Renews the job lock, sends the steps of a readable job while the lock is
/// renewed, then completes the job: as canceled when `cancel` told it to
/// stop with [`Stop::Cancel`] or the lock was lost before, else as failed.
/// Without a first renew the job is abandoned and not completed; a stop
/// during it ends the job at once. Neither is in the history.
async fn close<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    cancel: &mut watch::Receiver<Stop>,
) -> io::Result<Outcome> {
    let renewal = Renewal {
        client: inputs.client.clone(),
        settings: Rc::clone(&inputs.settings),
        output: inputs.output.clone(),
        job,
    };
    let locked = tokio::select! {
        locked = first_renew(&renewal) => match locked {
            Some(locked) => locked,
            None => return Ok(Outcome::Abandoned),
        },
        () = signalled(cancel) => return Ok(Outcome::Cancelled),
    };
    let guard = RunningJobGuard::start(Rc::clone(&inputs.settings.metrics));
    let (recorder, reported) = start_history(inputs, job).await;
    // The setup step is sent to its end, so its queues drain and its log
    // directory is removed. The work reads the job's stop from `stop`, which
    // holds the first of `cancel` and a lost lock. The work is boxed, so the
    // job's future holds a pointer to it and not the work itself.
    let (stop, told) = watch::channel(Stop::Run);
    let lost = Cell::new(false);
    let work = Box::pin(complete(inputs, job, &told, recorder.as_ref()));
    let work = while_renewing(&renewal, locked, cancel, &stop, &lost, work);
    let (conclusion, images) = work.await?;
    let outcome = if lost.get() {
        Outcome::LockLost
    } else {
        Outcome::Completed(conclusion)
    };
    guard.finish(metric_result(outcome));
    reported?;
    finish_history(inputs, recorder, outcome).await?;
    // Boxed, so the job holds no memory for it while its steps run.
    Box::pin(remove_old_images(inputs, &images, cancel)).await?;
    Ok(outcome)
}

/// Removes the versions that the images in `used`, which the job pulled, had
/// before. A stop ends it, and the next job goes on with it.
async fn remove_old_images<O: Output>(
    inputs: &mut JobInputs<O>,
    used: &BTreeSet<String>,
    stop: &mut watch::Receiver<Stop>,
) -> io::Result<()> {
    let settings = &inputs.settings;
    if used.is_empty() || *stop.borrow() != Stop::Run {
        return Ok(());
    }
    let Some(docker) = find_docker(settings) else {
        return Ok(());
    };
    let stopped = pin!(async {
        tokio::select! {
            () = signalled(stop) => {}
            () = tokio::time::sleep(IMAGE_REMOVAL_LIMIT) => {}
        }
    });
    let mut engine = Engine {
        docker: &docker,
        cwd: Path::new(&settings.cwd),
        env: &settings.env,
        waits: settings.docker_waits,
        cancel: Cancel::new(stopped),
    };
    match settings.images.settle(&mut engine, used).await {
        Ok(removed) => removed.iter().try_for_each(|id| {
            let line = format!("Removed the old version of a job image: {id}");
            inputs.output.line(&line)
        }),
        Err(reason) => {
            let reason = printable(&reason);
            let line = format!("The old versions of the job images stay for now: {reason}");
            inputs.output.log(LogLevel::Warn, &line)
        }
    }
}

/// Waits until `signal` tells the job to stop; without a sender, forever.
pub(crate) async fn signalled(signal: &mut watch::Receiver<Stop>) {
    if signal.wait_for(|stop| *stop != Stop::Run).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Sends the steps and completes the job as `stop` tells it; returns the
/// conclusion it was completed with and the images it pulled. The stop the container steps acted on
/// counts; without them, the stop when the steps were sent. `recorder` gets
/// the errors of the job itself.
async fn complete<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    stop: &watch::Receiver<Stop>,
    recorder: Option<&Rc<Recorder>>,
) -> io::Result<(Conclusion, BTreeSet<String>)> {
    // The job is completed even when a line of a step cannot be written.
    let (sent, ran) = match &job.body {
        Ok(body) => match setup::run_steps(inputs, job, body, stop, recorder).await {
            Ok(ran) => (Ok(()), Some(ran)),
            Err(error) => (Err(error), None),
        },
        Err(_) => (Ok(()), None),
    };
    let ran_ref = ran.as_ref();
    let acted = ran_ref.and_then(|ran| ran.stop).unwrap_or(*stop.borrow());
    let (conclusion, fallback_message) = complete_verdict(acted, &job.body, ran_ref);
    if let Some(recorder) = recorder {
        recorder.set_errors(job_errors(ran_ref, fallback_message.as_ref()));
    }
    let empty_outputs = BTreeMap::new();
    let fallback_annotation =
        fallback_message.map(|msg| Annotation::plain(AnnotationLevel::Failure, msg));
    let has_timeline =
        job.body.is_ok() && ran_ref.is_some_and(|ran| ran.reached != Reached::NoResults);
    let (outputs, step_results, annotations, telemetry) = if has_timeline {
        let outputs = ran_ref.map_or(&empty_outputs, |ran| &ran.job_outputs);
        let step_results = ran_ref.and_then(|ran| ran.step_results.as_deref());
        let annotations = ran_ref.map_or(&[][..], |ran| ran.job_annotations.as_slice());
        let telemetry =
            ran_ref.and_then(|ran| (!ran.telemetry.is_empty()).then_some(ran.telemetry.as_slice()));
        (Some(outputs), step_results, annotations, telemetry)
    } else {
        (None, None, fallback_annotation.as_slice(), None)
    };
    let completion = Completion {
        plan_id: &job.plan_id,
        job_id: &job.job_id,
        conclusion,
        outputs,
        step_results,
        annotations,
        telemetry,
        billing_owner_id: job.billing_owner_id.as_deref(),
    };
    let connection = &job.connection;
    let (client, pause) = (&inputs.client, inputs.settings.pause);
    if let Err(error) = connection
        .service
        .complete_job(client, &connection.token, &completion, pause)
        .await
    {
        inputs.output.error(&format!(
            "Fail to raise job completion back to service: {}",
            printable(&error.to_string())
        ))?;
    }
    sent?;
    Ok((conclusion, ran.map_or_default(|ran| ran.images)))
}

/// The errors in the job log of a job that ran, and why another did not.
fn job_errors(ran: Option<&setup::Ran>, fallback: Option<&String>) -> Vec<String> {
    let logged = ran.map_or(&[][..], |ran| ran.job_errors.as_slice());
    logged.iter().chain(fallback).cloned().collect()
}

fn complete_verdict<E: fmt::Display>(
    acted: Stop,
    body: &Result<openrunner_protocol::job_message::JobBody, E>,
    ran: Option<&setup::Ran>,
) -> (Conclusion, Option<String>) {
    let Err(error) = body else {
        return match ran.map(|ran| ran.reached) {
            Some(Reached::Completed(result)) => completed_verdict(acted, result),
            Some(Reached::NotSetUp | Reached::NotStarted) => {
                let conclusion = if matches!(acted, Stop::Cancel | Stop::CancelTimeout) {
                    Conclusion::Canceled
                } else {
                    Conclusion::Failed
                };
                (conclusion, None)
            }
            None | Some(Reached::NoResults) => {
                let (conclusion, message) = verdict(acted, true, NO_RESULTS);
                (conclusion, message.map(str::to_owned))
            }
        };
    };
    let failed = format!("{UNREADABLE} {error}.");
    let (conclusion, message) = verdict(acted, false, &failed);
    (conclusion, message.map(str::to_owned))
}

fn completed_verdict(
    acted: Stop,
    result: openrunner_worker::queue::TaskResult,
) -> (Conclusion, Option<String>) {
    use openrunner_worker::queue::TaskResult;
    let conclusion = match (acted, result) {
        (Stop::Cancel | Stop::CancelTimeout, _) | (Stop::Shutdown, TaskResult::Canceled) => {
            Conclusion::Canceled
        }
        (Stop::Shutdown, _) => Conclusion::Failed,
        (Stop::Run, result) => conclusion_of(result),
    };
    (conclusion, None)
}

fn conclusion_of(result: openrunner_worker::queue::TaskResult) -> Conclusion {
    use openrunner_worker::queue::TaskResult;
    match result {
        TaskResult::Succeeded => Conclusion::Succeeded,
        TaskResult::SucceededWithIssues => Conclusion::SucceededWithIssues,
        TaskResult::Failed => Conclusion::Failed,
        TaskResult::Canceled => Conclusion::Canceled,
        TaskResult::Skipped => Conclusion::Skipped,
        TaskResult::Abandoned => Conclusion::Abandoned,
    }
}

/// The conclusion of a job told to `stop`, and its annotation; `failed` is
/// the annotation of a job that failed on its own. A cancelled job sends no
/// annotation. A shutdown fails the job and sends no annotation either; the
/// job log holds its issue. A job whose message cannot be read keeps its
/// reason.
fn verdict(stop: Stop, readable: bool, failed: &str) -> (Conclusion, Option<&str>) {
    match (stop, readable) {
        (Stop::Cancel | Stop::CancelTimeout, true) => (Conclusion::Canceled, None),
        (Stop::Cancel | Stop::CancelTimeout, false) => (Conclusion::Canceled, Some(failed)),
        (Stop::Shutdown, true) => (Conclusion::Failed, None),
        (Stop::Run | Stop::Shutdown, _) => (Conclusion::Failed, Some(failed)),
    }
}

/// What renewing the lock of a job takes, apart from the job's inputs, so
/// that the renew runs next to the job's work.
struct Renewal<'a, O> {
    client: Client,
    settings: Rc<JobSettings>,
    output: O,
    job: &'a AcquiredJob,
}

impl<O: Output> Renewal<'_, O> {
    /// One renew with the job token: `lockedUntil`, `None` when
    /// the answer leaves it out.
    async fn renew(&self) -> Result<Option<SystemTime>, RunServiceError> {
        let renewed = self.send().await;
        let name = printable(&self.job.display_name);
        let (level, text) = match &renewed {
            Ok(_) => (
                LogLevel::Trace,
                format!("The lock of job {name} was renewed."),
            ),
            Err(error) => (
                LogLevel::Debug,
                format!(
                    "The lock of job {name} was not renewed: {}",
                    printable(&error.to_string())
                ),
            ),
        };
        // An output that is gone fails the line at the end of the job too,
        // and is reported there.
        self.output.clone().log(level, &text).ok();
        renewed
    }

    async fn send(&self) -> Result<Option<SystemTime>, RunServiceError> {
        let (job, connection) = (self.job, &self.job.connection);
        connection
            .service
            .renew_job(
                &self.client,
                &connection.token,
                &job.plan_id,
                &job.job_id,
                self.settings.pause,
            )
            .await
    }
}

/// The `lockedUntil` of the last renew that succeeded.
struct Locked(Option<SystemTime>);

/// The first renew: tried again up to [`FIRST_RENEW_RETRIES`] times, but
/// not after the run service answered that the job is gone.
async fn first_renew<O: Output>(renewal: &Renewal<'_, O>) -> Option<Locked> {
    for retry in 0..=FIRST_RENEW_RETRIES {
        if retry > 0 {
            let wait = Duration::from_millis(random_millis(FIRST_RENEW_WAIT_MS));
            tokio::time::sleep((renewal.settings.pause)(wait)).await;
        }
        match renewal.renew().await {
            Ok(until) => return Some(Locked(until)),
            Err(RunServiceError::JobNotFound { .. }) => return None,
            Err(_) => {}
        }
    }
    None
}

/// Runs `work` while the job lock is renewed, and returns what `work`
/// returns. The renew stops with `work`. The first stop of `cancel` goes to
/// `stop`; when the renew ends first and no stop came before, `lost` turns
/// true and `stop` gets a cancel, and `work` goes on, as the worker goes on
/// after its cancel message. `work` is polled
/// last, so it never reads a `stop` behind `cancel`.
async fn while_renewing<O: Output, T>(
    renewal: &Renewal<'_, O>,
    locked: Locked,
    cancel: &watch::Receiver<Stop>,
    stop: &watch::Sender<Stop>,
    lost: &Cell<bool>,
    work: impl Future<Output = T>,
) -> T {
    let forward = async {
        forward_stop(cancel, stop).await;
        std::future::pending::<T>().await
    };
    let renew = async {
        keep_renewing(renewal, locked).await;
        // A stop of `cancel` before this point went to `stop` through
        // `forward`, which is polled first.
        if *cancel.borrow() == Stop::Run {
            lost.set(true);
            tell(stop, Stop::Cancel);
        }
        std::future::pending::<T>().await
    };
    tokio::select! {
        biased;
        never = forward => never,
        never = renew => never,
        output = work => output,
    }
}

async fn forward_stop(cancel: &watch::Receiver<Stop>, stop: &watch::Sender<Stop>) {
    let mut cancel = cancel.clone();
    loop {
        match *cancel.borrow_and_update() {
            Stop::Run => {}
            Stop::Cancel => {
                tell(stop, Stop::Cancel);
            }
            Stop::CancelTimeout => {
                if !try_tell(stop, Stop::CancelTimeout) {
                    escalate_cancel(stop);
                }
                return;
            }
            Stop::Shutdown => {
                tell(stop, Stop::Shutdown);
                return;
            }
        }
        if cancel.changed().await.is_err() {
            return;
        }
    }
}

/// Renews the lock every [`JobSettings::renew_interval`] and returns when
/// the run service no longer knows the job, or when a renew failed after
/// the last `lockedUntil` plus [`LOCK_GRACE`]. A success resets the error
/// count.
async fn keep_renewing<O: Output>(renewal: &Renewal<'_, O>, mut locked: Locked) {
    let settings = &renewal.settings;
    let mut errors = 0_u32;
    let mut wait = settings.renew_interval;
    loop {
        tokio::time::sleep(wait).await;
        match renewal.renew().await {
            Ok(until) => {
                locked = Locked(until);
                errors = 0;
                wait = settings.renew_interval;
            }
            Err(RunServiceError::JobNotFound { .. }) => return,
            Err(_) => {
                settings.metrics.inc_lock_renew_errors();
                errors = errors.saturating_add(1);
                if !may_retry(&locked, (settings.clock)()) {
                    return;
                }
                let backoff = Duration::from_millis(random_millis(renew_wait_ms(errors)));
                wait = (settings.pause)(backoff);
            }
        }
    }
}

/// The wait before a renew is tried again after `errors` failed renews in
/// a row.
fn renew_wait_ms(errors: u32) -> Range<u64> {
    if errors > RENEW_SHORT_ERRORS {
        RENEW_LONG_WAIT_MS
    } else {
        RENEW_WAIT_MS
    }
}

/// Whether a failed renew is tried again at `now`: while `lockedUntil`
/// plus [`LOCK_GRACE`] is later than `now`. A lock without `lockedUntil` is
/// already over.
fn may_retry(locked: &Locked, now: SystemTime) -> bool {
    let Some(until) = locked.0 else {
        return false;
    };
    now.checked_sub(LOCK_GRACE)
        .is_none_or(|start| until > start)
}

#[cfg(test)]
#[path = "job_tests.rs"]
pub(crate) mod tests;
