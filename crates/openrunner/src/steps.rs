//! The container steps of a job that was set up: "Initialize containers"
//! and its post job step "Stop containers", run as `StepsRunner` runs them
//! (`StepsRunner.cs:57-286`) with the job's stop.
//!
//! A stop before "Initialize containers" skips it, and "Stop containers" is
//! never registered (`ContainerOperationProvider.cs:56-63` registers it as
//! the step starts). A stop while it runs cuts it, as the cancelled token
//! of the step kills its docker command (`ProcessInvoker.cs:369`); the step
//! writes the exception's message and is canceled (`StepsRunner.cs:322-337`).
//! "Stop containers" has the condition `always()`: a cancel lets it run, and
//! only a shutdown skips or cuts it (`:149-185`, `:205-208`).

use std::fs;

use openrunner_worker::containers::{self, ContainerError, Start, State};
use openrunner_worker::daemon::Daemon;
use openrunner_worker::log::LogError;
use openrunner_worker::prepare;
use openrunner_worker::queue::{Sender, TaskResult};
use openrunner_worker::timeline::{StepLog, StepRun, Timeline};
use tokio::sync::watch;

use crate::job::{SHUTDOWN_SIGNAL, Stop, signalled};
use crate::set_up::Prepared;
use crate::setup::{JobSettings, Reached};

/// The name of the step that starts the job container.
pub const INITIALIZE: &str = "Initialize containers";
/// The name of the post job step that removes it.
pub const STOP: &str = "Stop containers";
/// `OperationCanceledException.Message`, measured with the probe's .NET.
pub const CANCELED: &str = "The operation was canceled.";

/// What the container steps of a job start from.
pub struct ContainerJob<'a> {
    pub prepared: &'a Prepared,
    pub settings: &'a JobSettings,
    /// The id of the record of "Stop containers".
    pub stop_id: &'a str,
}

/// How the container steps ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steps {
    pub reached: Reached,
    /// The stop when the last step record was completed.
    pub stop: Stop,
}

/// How "Initialize containers" ended.
enum Initialized {
    Started,
    Failed(String),
    /// The stop cut it.
    Cut(Stop),
}

/// Runs the container steps of `job`, starting with `initialize`, the
/// record of "Initialize containers" made while the job was set up;
/// `logged` turns true once the job log has the line of a shutdown.
///
/// # Errors
///
/// The first log write that failed. "Stop containers" runs even when
/// "Initialize containers" could not complete its record.
pub async fn run<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    job: &ContainerJob<'_>,
    mut initialize: StepRun,
    stop: &watch::Receiver<Stop>,
    logged: &mut bool,
) -> Result<Steps, LogError> {
    // StepsRunner.cs:87-90: a step starts before its condition is read.
    timeline.start(&mut initialize);
    let before = *stop.borrow();
    if before != Stop::Run {
        if before == Stop::Shutdown {
            log_shutdown(timeline, logged)?;
        }
        timeline.complete(initialize, TaskResult::Skipped)?;
        return Ok(Steps {
            reached: Reached::NotStarted,
            stop: *stop.borrow(),
        });
    }
    let post = timeline.post_step(job.stop_id, STOP)?;
    let mut state = State::default();
    let mut daemon = None;
    let initialized = {
        let mut log = StepLog::new(timeline, &mut initialize);
        let started = start(job, &mut daemon, &mut state, &mut log);
        let initialized = tokio::select! {
            biased;
            () = until_stopped(stop) => Initialized::Cut(*stop.borrow()),
            started = started => started.map_or_else(Initialized::Failed, |()| Initialized::Started),
        };
        log.finish().map(|()| initialized)
    };
    let completed = complete_initialize(timeline, initialize, initialized, logged);
    let removed = remove(timeline, post, (job, daemon.as_ref(), &state), stop, logged).await;
    let reached = completed?;
    removed?;
    Ok(Steps {
        reached,
        stop: *stop.borrow(),
    })
}

/// Writes the line of a shutdown to the job log, once (`JobRunner.cs:125-142`).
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

/// Waits until the job is told to shut down; a cancel does not end it.
async fn until_shutdown(stop: &watch::Receiver<Stop>) {
    if stop
        .clone()
        .wait_for(|stop| *stop == Stop::Shutdown)
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}

/// What "Initialize containers" runs: the files it reads, the engine, then
/// [`containers::start`]. The engine goes to `daemon` and what the step made
/// to `state`, so "Stop containers" has them however far it came.
async fn start(
    job: &ContainerJob<'_>,
    daemon: &mut Option<Daemon>,
    state: &mut State,
    log: &mut dyn containers::Log,
) -> Result<(), String> {
    let settings = job.settings;
    let cgroup = prepare::cgroup(fs::read(&settings.cgroup)).map_err(|error| error.to_string())?;
    let selinux = prepare::enforces(fs::read(&settings.selinux_enforce))
        .map_err(|error| error.to_string())?;
    let socket = settings
        .docker_socket
        .as_deref()
        .map_err(ToString::to_string)?;
    let connected = Daemon::connect(socket)
        .await
        .map_err(|error| error.to_string())?;
    let daemon = daemon.insert(connected);
    let prepared = job.prepared;
    let lookup = |name: &str| settings.variable(name);
    let mut backoff = settings.backoff;
    let mut mount = || prepare::mount(&prepared.directories).map_err(|error| error.to_string());
    let mut start = Start {
        docker: &prepared.docker,
        cgroup: &cgroup,
        container: &prepared.container,
        selinux,
        lookup: &lookup,
        backoff: &mut backoff,
        mount: &mut mount,
    };
    containers::start(daemon, &mut start, state, log)
        .await
        .map_err(|error| error.to_string())
}

/// Completes "Initialize containers" as it ended.
fn complete_initialize<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut initialize: StepRun,
    initialized: Result<Initialized, LogError>,
    logged: &mut bool,
) -> Result<Reached, LogError> {
    let (result, reached) = match initialized? {
        Initialized::Started => (TaskResult::Succeeded, Reached::Started),
        Initialized::Failed(error) => {
            timeline.error(&mut initialize, &error)?;
            (TaskResult::Failed, Reached::NotStarted)
        }
        Initialized::Cut(by) => {
            cut(timeline, &mut initialize, by, logged)?;
            (TaskResult::Canceled, Reached::NotStarted)
        }
    };
    timeline.complete(initialize, result)?;
    Ok(reached)
}

/// The lines of a step that the stop `by` cut. The job context's callback
/// for the shutdown was registered after the job token's link, so its line
/// comes first (measured with the probe's .NET).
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

/// "Stop containers" (`StopContainersAsync`): skipped on a shutdown, cut by
/// a shutdown while it runs. Without an engine nothing was made, and the
/// step fails as the runner's fails without a network.
async fn remove<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut post: StepRun,
    (job, daemon, state): (&ContainerJob<'_>, Option<&Daemon>, &State),
    stop: &watch::Receiver<Stop>,
    logged: &mut bool,
) -> Result<(), LogError> {
    timeline.start(&mut post);
    if *stop.borrow() == Stop::Shutdown {
        log_shutdown(timeline, logged)?;
        timeline.complete(post, TaskResult::Skipped)?;
        return Ok(());
    }
    let removed = {
        let mut log = StepLog::new(timeline, &mut post);
        let prepared = job.prepared;
        let removed = async {
            let Some(daemon) = daemon else {
                return Err(ContainerError::NoNetwork);
            };
            containers::stop(
                daemon,
                &prepared.docker,
                &prepared.container,
                state,
                &mut log,
            )
            .await
        };
        let removed = tokio::select! {
            biased;
            () = until_shutdown(stop) => None,
            removed = removed => Some(removed),
        };
        log.finish().map(|()| removed)
    }?;
    let result = match removed {
        Some(Ok(())) => TaskResult::Succeeded,
        Some(Err(error)) => {
            timeline.error(&mut post, &error.to_string())?;
            TaskResult::Failed
        }
        None => {
            cut(timeline, &mut post, Stop::Shutdown, logged)?;
            TaskResult::Canceled
        }
    };
    timeline.complete(post, result).map(drop)
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
