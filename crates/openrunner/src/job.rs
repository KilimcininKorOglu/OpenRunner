//! What the runner does with a broker message (`Runner.cs:606-822`), and
//! the job close of stage 1: a job request is acknowledged and acquired,
//! its lock is renewed once like `JobDispatcher.RunAsync` does before it
//! starts a worker, and the job is completed as failed the way
//! `JobDispatcher.ForceFailJob` completes a job whose worker cannot start.
//!
//! Every text from the server is written with control characters escaped,
//! so a job name cannot forge another line.

use std::io;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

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
use crate::setup::{self, JobSettings};

/// The message of the failed job.
pub const CANNOT_RUN: &str = "OpenRunner cannot run jobs yet. The job was closed without running.";

/// The start of the message of a job whose steps or data cannot be read; the
/// reason follows. It names a member path, never a value.
pub const UNREADABLE: &str = "The job was closed without running: the job message cannot be read:";

/// `firstRenewRetryLimit`: the first renew is tried again five times
/// (`JobDispatcher.cs:751, :799-806`).
const FIRST_RENEW_RETRIES: u32 = 5;
/// `GetRandomBackoff(1 s, 10 s)` before each of those tries.
const FIRST_RENEW_WAIT_MS: Range<u64> = 1_000..10_000;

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
/// or `cancel` turns true (`JobDispatcher.RunAsync`).
///
/// # Errors
///
/// Fails when a line cannot be written.
pub async fn run<O: Output>(
    mut inputs: JobInputs<O>,
    acquired: AcquiredJob,
    mut cancel: watch::Receiver<bool>,
) -> io::Result<()> {
    let name = printable(&acquired.display_name);
    inputs.output.line(&format!("Running job: {name}"))?;
    match close(&mut inputs, &acquired, &mut cancel).await? {
        Outcome::Completed(conclusion) => inputs.output.line(&format!(
            "Job {name} completed with result: {}",
            result_name(conclusion)
        )),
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

/// Renews the job lock once, sends the failed "Set up job" step of a
/// readable job, then completes the job: as canceled when `cancel` turned
/// true before, else as failed. Without a first renew the job is abandoned
/// and not completed; a cancel during it ends the job at once
/// (`JobDispatcher.cs:399-417`).
async fn close<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    cancel: &mut watch::Receiver<bool>,
) -> io::Result<Outcome> {
    tokio::select! {
        renewed = first_renew(inputs, job) => if !renewed {
            return Ok(Outcome::Abandoned);
        },
        () = signalled(cancel) => return Ok(Outcome::Cancelled),
    }
    // The setup step is sent to its end, so its queues drain and its log
    // directory is removed; the cancel is read when the job is completed.
    let conclusion = complete(inputs, job, cancel).await?;
    Ok(Outcome::Completed(conclusion))
}

/// Waits until `signal` turns true; without a sender, forever.
pub(crate) async fn signalled(signal: &mut watch::Receiver<bool>) {
    if signal.wait_for(|on| *on).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Sends the failed setup step and completes the job; returns the
/// conclusion it was completed with.
async fn complete<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    cancel: &watch::Receiver<bool>,
) -> io::Result<Conclusion> {
    // The job is completed even when a line of the step cannot be written.
    let (sent, message) = match &job.body {
        Ok(body) => (
            setup::send_failed_setup(inputs, job, body, CANNOT_RUN).await,
            CANNOT_RUN.to_owned(),
        ),
        Err(error) => (Ok(()), format!("{UNREADABLE} {error}.")),
    };
    let annotations = [Annotation {
        level: AnnotationLevel::Failure,
        message: &message,
    }];
    let conclusion = if *cancel.borrow() {
        Conclusion::Canceled
    } else {
        Conclusion::Failed
    };
    let completion = Completion {
        plan_id: &job.plan_id,
        job_id: &job.job_id,
        conclusion,
        annotations: &annotations,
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

/// The first renew with the job token: tried again up to
/// [`FIRST_RENEW_RETRIES`] times, but not after the run service answered
/// that the job is gone.
async fn first_renew<O>(inputs: &JobInputs<O>, job: &AcquiredJob) -> bool {
    let connection = &job.connection;
    let (client, pause) = (&inputs.client, inputs.settings.pause);
    for retry in 0..=FIRST_RENEW_RETRIES {
        if retry > 0 {
            let wait = Duration::from_millis(random_millis(FIRST_RENEW_WAIT_MS));
            tokio::time::sleep(pause(wait)).await;
        }
        match connection
            .service
            .renew_job(client, &connection.token, &job.plan_id, &job.job_id, pause)
            .await
        {
            Ok(_) => return true,
            Err(RunServiceError::JobNotFound { .. }) => return false,
            Err(_) => {}
        }
    }
    false
}

#[cfg(test)]
#[path = "job_tests.rs"]
pub(crate) mod tests;
