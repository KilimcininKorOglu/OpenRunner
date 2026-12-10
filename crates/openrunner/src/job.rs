//! What the runner does with a broker message (`Runner.cs:606-822`), and
//! the job close of stage 2: a job request is acknowledged and acquired,
//! its lock is renewed before the work starts and then every 60 s while the
//! work runs (`JobDispatcher.RenewJobRequestAsync`), and the job is
//! completed as failed the way `JobDispatcher.ForceFailJob` completes a job
//! whose worker cannot start.
//!
//! Every text from the server is written with control characters escaped,
//! so a job name cannot forge another line.

use std::cell::Cell;
use std::io;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use openrunner_protocol::broker::{BrokerError, ErrorKind, Message};
use openrunner_protocol::job_cancel;
use openrunner_protocol::retry::random_millis;
use openrunner_protocol::run_service::{
    AcquiredJob, Annotation, AnnotationLevel, Completion, Conclusion, JobRequest, RunService,
    RunServiceError,
};
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::watch;

use crate::config_refresh;
use crate::dispatch::Dispatcher;
use crate::listener::{CallError, Ended, Listener, Output};
use crate::retries::AcquireThrottle;
use crate::setup::{self, JobSettings, Reached};

// The four job messages below are OpenRunner's own failure annotations
// (deviation, not runner behaviour): the runner sends none of them.

/// The message of a failed job whose message names no results service.
pub const CANNOT_RUN: &str = "OpenRunner cannot run jobs yet. The job was closed without running.";

/// The message of a job whose "Set up job" step failed.
pub const NOT_SET_UP: &str = "The job failed while it was set up. Its steps did not run.";

/// The message of a job whose container steps ran.
pub const STEPS_CANNOT_RUN: &str = "OpenRunner cannot run the job's steps yet. The job container was started and removed without running them.";

/// The message of a job whose container did not start.
pub const NOT_STARTED: &str =
    "The job container could not be started. The job's steps did not run.";

/// The issue of a job whose runner got SIGINT or SIGTERM
/// (`JobRunner.cs:125-142`).
pub const SHUTDOWN_SIGNAL: &str = "The runner has received a shutdown signal. This can happen when the runner service is stopped, or a manually started runner is canceled.";

/// The start of the message of a job whose steps or data cannot be read; the
/// reason follows. It names a member path, never a value.
pub const UNREADABLE: &str = "The job was closed without running: the job message cannot be read:";

/// `firstRenewRetryLimit`: the first renew is tried again five times
/// (`JobDispatcher.cs:751, :799-806`).
const FIRST_RENEW_RETRIES: u32 = 5;
/// `GetRandomBackoff(1 s, 10 s)` before each of those tries.
const FIRST_RENEW_WAIT_MS: Range<u64> = 1_000..10_000;
/// The wait after each renew that succeeded (`JobDispatcher.cs:775`).
pub const RENEW_INTERVAL: Duration = Duration::from_secs(60);
/// A failed renew is tried again until the last `lockedUntil` plus this
/// (`JobDispatcher.cs:806-809`).
const LOCK_GRACE: Duration = Duration::from_mins(5);
/// `GetRandomBackoff(5 s, 15 s)` before a renew is tried again, and
/// `GetRandomBackoff(15 s, 30 s)` once more than [`RENEW_SHORT_ERRORS`]
/// renews failed in a row (`JobDispatcher.cs:822-830`).
const RENEW_WAIT_MS: Range<u64> = 5_000..15_000;
const RENEW_LONG_WAIT_MS: Range<u64> = 15_000..30_000;
const RENEW_SHORT_ERRORS: u32 = 5;

/// What the message loop does next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Listen,
    /// `RunnerShutdown`: stop with success and keep the session.
    Shutdown,
    /// A one-time (ephemeral) runner is done: stop with success.
    RunOnceDone,
    /// The runner settings were refreshed: delete the session and open a
    /// new one once no job runs (`Runner.cs:518-524`).
    RestartSession,
}

/// `RunnerJobRequestRef`. Json.NET leaves a missing or null member at its
/// default.
#[derive(Deserialize)]
struct JobRef {
    runner_request_id: Option<String>,
    should_acknowledge: Option<bool>,
    run_service_url: Option<String>,
    billing_owner_id: Option<String>,
}

/// What the listener tells a running job: the message `JobDispatcher` sends
/// its worker when the job is to stop (`JobDispatcher.cs:617-640`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stop {
    /// The job runs on.
    #[default]
    Run,
    /// `CancelRequest`: a `JobCancellation`, a new job, or an end of the
    /// listener that no signal caused.
    Cancel,
    /// `RunnerShutdown`: the process got SIGINT or SIGTERM
    /// (`Runner.cs:363-389`); the job fails (`StepsRunner.cs:150-154`,
    /// `:191-195`).
    Shutdown,
}

/// Tells the job of `sender` to stop as `stop`. Only the first stop counts:
/// the listener sends its worker one message (`JobDispatcher.cs:617-640`).
pub fn tell(sender: &watch::Sender<Stop>, stop: Stop) {
    sender.send_if_modified(|now| {
        let first = *now == Stop::Run;
        if first {
            *now = stop;
        }
        first
    });
}

/// How the job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Completed with this conclusion.
    Completed(Conclusion),
    /// The first renew failed.
    Abandoned,
    /// Cancelled before the first renew succeeded: `RunAsync` returns
    /// Canceled and, for a run service job, completes nothing
    /// (`JobDispatcher.cs:407-417`, `:1124-1128`).
    Cancelled,
    /// The renew ended before the work and before a cancel: the run service
    /// no longer knows the job, or the retries ran out
    /// (`JobDispatcher.cs:612-615`, `:700-702`).
    LockLost,
}

/// The `TaskResult` name of `conclusion`.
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
    /// The runner version the listener reports.
    pub version: String,
    /// `AgentName` of `.runner`.
    pub agent_name: String,
    /// The name of the registration's work directory: its directory name,
    /// or the agent name of a JIT registration.
    pub work_name: String,
    /// The instance label of `.runner`, read as each job's
    /// `DockerCommandManager.Initialize` reads it (`DockerCommandManager.cs:50-52`),
    /// or why the file could not be read.
    pub label: Result<String, String>,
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
        Kind::Unsupported => listener.output().error(&format!(
            "Received message {} with unsupported message type {}.",
            message.message_id,
            printable(name)
        ))?,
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
/// `RunnerRefreshConfig` compare exactly (`Runner.cs:608-820`).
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

/// `JobCancellation` (`Runner.cs:772-782`): cancels the running job when the
/// message names it. A body the runner cannot read throws and stops the
/// runner; here it writes an error line and the job goes on.
fn cancel_job<O, P>(
    listener: &mut Listener<O, P>,
    body: &str,
    dispatcher: &Dispatcher,
) -> io::Result<()>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    match job_cancel::cancelled_job(body) {
        Ok(job_id) => {
            dispatcher.cancel(&job_id);
            Ok(())
        }
        Err(reason) => listener.output().error(&format!(
            "A job cancellation was not applied: its body cannot be read: {reason}"
        )),
    }
}

/// Acknowledges and acquires the job; the acquired job goes to `dispatcher`,
/// which the caller starts (`JobDispatcher.Run`).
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
    // A one-time runner takes no job after its first (`Runner.cs:682-687`).
    if listener.run_once() && dispatcher.started() {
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

/// Runs the acquired job, which in stage 2 means closing it, until it ends
/// or `cancel` tells it to stop (`JobDispatcher.RunAsync`).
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
    inputs.output.line(&format!("Running job: {name}"))?;
    let completed = |conclusion| {
        format!(
            "Job {name} completed with result: {}",
            result_name(conclusion)
        )
    };
    match close(&mut inputs, &acquired, &mut cancel).await? {
        Outcome::Completed(conclusion) => inputs.output.line(&completed(conclusion)),
        Outcome::LockLost => inputs.output.line(&completed(Conclusion::Abandoned)),
        Outcome::Abandoned => inputs.output.error(&format!(
            "Unable to renew job request for job {name} for the first time, stop dispatching job to worker."
        )),
        Outcome::Cancelled => Ok(()),
    }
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
/// cannot be read stop the loop (`Runner.cs:726-728` is outside the catch).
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
    let service = match RunService::new(url) {
        Ok(service) => service,
        Err(error) => return Ok(skip(listener, &error.to_string())?),
    };
    let request = JobRequest {
        runner_request_id: id,
        runner_os: "Linux",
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
            // Runner.cs:747-756: any other failure defers the migration.
            let trace = format!("Acquire job failed with exception: {error}");
            listener
                .migration()
                .defer_after_failure(Instant::now(), &trace);
            Ok(skip(listener, &error.to_string())?)
        }
    }
}

/// Acknowledges the job request when the message asks for it, as a best
/// effort. Returns false when a one-time runner learns that its job is
/// gone, which ends it (`Runner.cs:692-709`).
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
    listener.output().error(&format!(
        "Best-effort acknowledge failed ({what}): {}",
        printable(&error.to_string())
    ))?;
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

/// Renews the job lock, sends the steps of a readable job while the lock is
/// renewed, then completes the job: as canceled when `cancel` told it to
/// stop with [`Stop::Cancel`] or the lock was lost before, else as failed.
/// Without a first renew the job is abandoned and not completed; a stop
/// during it ends the job at once (`JobDispatcher.cs:399-417`).
async fn close<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    cancel: &mut watch::Receiver<Stop>,
) -> io::Result<Outcome> {
    let renewal = Renewal {
        client: inputs.client.clone(),
        settings: Rc::clone(&inputs.settings),
        job,
    };
    let locked = tokio::select! {
        locked = first_renew(&renewal) => match locked {
            Some(locked) => locked,
            None => return Ok(Outcome::Abandoned),
        },
        () = signalled(cancel) => return Ok(Outcome::Cancelled),
    };
    // The setup step is sent to its end, so its queues drain and its log
    // directory is removed. The work reads the job's stop from `stop`, which
    // holds the first of `cancel` and a lost lock. The work is boxed, so the
    // job's future holds a pointer to it and not the work itself.
    let (stop, told) = watch::channel(Stop::Run);
    let lost = Cell::new(false);
    let work = Box::pin(complete(inputs, job, &told));
    let conclusion = while_renewing(&renewal, locked, cancel, &stop, &lost, work).await?;
    Ok(if lost.get() {
        Outcome::LockLost
    } else {
        Outcome::Completed(conclusion)
    })
}

/// Waits until `signal` tells the job to stop; without a sender, forever.
pub(crate) async fn signalled(signal: &mut watch::Receiver<Stop>) {
    if signal.wait_for(|stop| *stop != Stop::Run).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Sends the steps and completes the job as `stop` tells it; returns the
/// conclusion it was completed with. The stop the container steps acted on
/// counts; without them, the stop when the steps were sent.
async fn complete<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    stop: &watch::Receiver<Stop>,
) -> io::Result<Conclusion> {
    // The job is completed even when a line of a step cannot be written.
    let (sent, message, ran) = match &job.body {
        Ok(body) => {
            let sent = setup::run_steps(inputs, job, body, stop).await;
            let ran = sent.as_ref().ok().copied();
            let message = ran.map_or(NOT_SET_UP, |ran| closing(ran.reached));
            (sent.map(drop), message.to_owned(), ran)
        }
        Err(error) => (Ok(()), format!("{UNREADABLE} {error}."), None),
    };
    let acted = ran.and_then(|ran| ran.stop).unwrap_or(*stop.borrow());
    let logged = ran.is_some_and(|ran| ran.shutdown_logged);
    let (conclusion, message) = verdict(acted, job.body.is_ok(), &message, logged);
    let annotation = message.map(|message| Annotation {
        level: AnnotationLevel::Failure,
        message,
    });
    let annotations = annotation.as_slice();
    let completion = Completion {
        plan_id: &job.plan_id,
        job_id: &job.job_id,
        conclusion,
        annotations,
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
    Ok(conclusion)
}

/// The conclusion of a job told to `stop`, and its annotation; `failed` is
/// the annotation of a job that failed on its own. A cancelled job the
/// runner ran sends its job annotations, which hold nothing without the
/// `SendJobLevelAnnotations` feature (`JobRunner.cs:332`,
/// `ExecutionContext.cs:575-607`). A shutdown fails the job; once `logged`,
/// the job log holds the runner's issue and the job sends no annotation.
/// Without that line, the issue is the annotation, and a job whose message
/// cannot be read keeps its reason (deviation, not runner behaviour).
fn verdict(stop: Stop, readable: bool, failed: &str, logged: bool) -> (Conclusion, Option<&str>) {
    match (stop, readable) {
        (Stop::Cancel, true) => (Conclusion::Canceled, None),
        (Stop::Cancel, false) => (Conclusion::Canceled, Some(failed)),
        (Stop::Shutdown, true) if logged => (Conclusion::Failed, None),
        (Stop::Shutdown, true) => (Conclusion::Failed, Some(SHUTDOWN_SIGNAL)),
        (Stop::Run | Stop::Shutdown, _) => (Conclusion::Failed, Some(failed)),
    }
}

/// The annotation of a job that came as far as `reached` and failed
/// (deviation, not runner behaviour: the runner sends none without the
/// `SendJobLevelAnnotations` feature).
fn closing(reached: Reached) -> &'static str {
    match reached {
        Reached::NoResults => CANNOT_RUN,
        Reached::NotSetUp => NOT_SET_UP,
        Reached::NotStarted => NOT_STARTED,
        Reached::Started => STEPS_CANNOT_RUN,
    }
}

/// What renewing the lock of a job takes, apart from the job's inputs, so
/// that the renew runs next to the job's work.
struct Renewal<'a> {
    client: Client,
    settings: Rc<JobSettings>,
    job: &'a AcquiredJob,
}

impl Renewal<'_> {
    /// One `RenewJobAsync` with the job token: `lockedUntil`, `None` when
    /// the answer leaves it out.
    async fn renew(&self) -> Result<Option<SystemTime>, RunServiceError> {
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
async fn first_renew(renewal: &Renewal<'_>) -> Option<Locked> {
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
/// after its cancel message (`JobDispatcher.cs:612-640`). `work` is polled
/// last, so it never reads a `stop` behind `cancel`.
async fn while_renewing<T>(
    renewal: &Renewal<'_>,
    locked: Locked,
    cancel: &watch::Receiver<Stop>,
    stop: &watch::Sender<Stop>,
    lost: &Cell<bool>,
    work: impl Future<Output = T>,
) -> T {
    let forward = async {
        let mut cancel = cancel.clone();
        signalled(&mut cancel).await;
        tell(stop, *cancel.borrow());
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

/// Renews the lock every [`JobSettings::renew_interval`] and returns when
/// the run service no longer knows the job, or when a renew failed after
/// the last `lockedUntil` plus [`LOCK_GRACE`]. A success resets the error
/// count (`JobDispatcher.cs:748-850`).
async fn keep_renewing(renewal: &Renewal<'_>, mut locked: Locked) {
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
/// already over, as Json.NET leaves `DateTime.MinValue`.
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
