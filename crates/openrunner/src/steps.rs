//! The container steps of a job that was set up: "Initialize containers"
//! and its post job step "Stop containers", run with the job's stop.
//!
//! A stop before "Initialize containers" skips it, and "Stop containers" is
//! never registered: the step registers it as it starts. A stop while it
//! runs stops the docker command that returns an exit code, which runs then
//! or next; the step writes the message of the cut and is canceled. A stop
//! that comes once no such command is left lets the step end as it would.
//! "Stop containers" has the condition `always()`: a cancel lets it run, and
//! only a shutdown skips it or stops its commands.

use std::fs;
use std::pin::pin;

use openrunner_worker::containers::{self, Cli, ContainerError, Start, State};
use openrunner_worker::log::LogError;
use openrunner_worker::prepare;
use openrunner_worker::process::Cancel;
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
/// The message a cut step writes.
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
    // A step starts before its condition is read.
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
    let initialized = {
        let mut log = StepLog::new(timeline, &mut initialize);
        let stopped = pin!(until_stopped(stop));
        let mut cancel = Cancel::new(stopped);
        let initialized = start(job, &mut cancel, &mut state, &mut log).await;
        let initialized = match initialized {
            Err(ContainerError::Canceled) => Initialized::Cut(*stop.borrow()),
            Err(error) => Initialized::Failed(error.to_string()),
            Ok(()) => Initialized::Started,
        };
        log.finish().map(|()| initialized)
    };
    let completed = complete_initialize(timeline, initialize, initialized, logged);
    let removed = remove(timeline, post, (job, &state), stop, logged).await;
    let reached = completed?;
    removed?;
    Ok(Steps {
        reached,
        stop: *stop.borrow(),
    })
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
    log: &mut dyn containers::Log,
) -> Result<(), ContainerError> {
    let settings = job.settings;
    let read = |error: prepare::PrepareError| ContainerError::Mount(error.to_string());
    let cgroup = prepare::cgroup(fs::read(&settings.cgroup)).map_err(read)?;
    let selinux = prepare::enforces(fs::read(&settings.selinux_enforce)).map_err(read)?;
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

/// "Stop containers": skipped on a shutdown, and its commands stopped by a
/// shutdown while it runs.
async fn remove<S: Sender>(
    timeline: &mut Timeline<'_, S>,
    mut post: StepRun,
    (job, state): (&ContainerJob<'_>, &State),
    stop: &watch::Receiver<Stop>,
    logged: &mut bool,
) -> Result<(), LogError> {
    timeline.start(&mut post);
    let current = *stop.borrow();
    if matches!(current, Stop::Shutdown | Stop::CancelTimeout) {
        if current == Stop::Shutdown {
            log_shutdown(timeline, logged)?;
        }
        timeline.complete(post, TaskResult::Skipped)?;
        return Ok(());
    }
    let removed = {
        let mut log = StepLog::new(timeline, &mut post);
        let shut_down = pin!(until_shutdown(stop));
        let mut cancel = Cancel::new(shut_down);
        let container = &job.prepared.container;
        let removed =
            containers::stop(&mut cli(job, &mut cancel), container, state, &mut log).await;
        log.finish().map(|()| removed)
    }?;
    let result = match removed {
        Ok(()) => TaskResult::Succeeded,
        Err(ContainerError::Canceled) => {
            cut(timeline, &mut post, *stop.borrow(), logged)?;
            TaskResult::Canceled
        }
        Err(error) => {
            timeline.error(&mut post, &error.to_string())?;
            TaskResult::Failed
        }
    };
    timeline.complete(post, result).map(drop)
}

#[cfg(test)]
#[path = "steps_tests.rs"]
pub(crate) mod tests;
