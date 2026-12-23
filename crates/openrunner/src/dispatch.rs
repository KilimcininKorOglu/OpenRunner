//! The job of one registration: it runs in a task of its own while the
//! listener polls. A registration runs one job at a time; a new job cancels
//! the one still running and waits for it before it starts.
//!
//! The registration reports `Busy` from the start of a job until the task
//! ends.

use std::io;
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::run_service::AcquiredJob;
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle};

use crate::gate::{Gate, Slot};
use crate::job::{self, Canceller, JobInputs, Stop};
use crate::listener::{Ended, Output};

/// The job of one registration.
pub struct Dispatcher {
    /// A job acquired and not started yet.
    acquired: Option<AcquiredJob>,
    running: Option<Running>,
    /// The place of the acquired or running job among the jobs of the
    /// process.
    slot: Option<Slot>,
    /// Whether a job has been started, for a one-time registration.
    started: bool,
    /// True while a job runs; the listener reports `Busy` then.
    busy: Rc<watch::Sender<bool>>,
}

/// A started job.
struct Running {
    /// The job id in the lower-case `D` form.
    job_id: String,
    canceller: Canceller,
    task: JoinHandle<io::Result<()>>,
}

impl Dispatcher {
    /// A dispatcher that reports its running job through `busy`.
    #[must_use]
    pub fn new(busy: Rc<watch::Sender<bool>>) -> Self {
        Self {
            acquired: None,
            running: None,
            slot: None,
            started: false,
            busy,
        }
    }

    /// Whether a job has been started.
    #[must_use]
    pub fn started(&self) -> bool {
        self.started
    }

    /// Takes a place for a job from `gate`; returns false when there is none.
    /// A new job gets the place of the one it cancels.
    pub fn claim(&mut self, gate: &Rc<Gate>) -> bool {
        if self.slot.is_none() {
            self.slot = gate.take();
        }
        self.slot.is_some()
    }

    /// Gives the place back when no job came to it.
    pub fn release_unused(&mut self) {
        if self.acquired.is_none() && self.running.is_none() {
            self.slot = None;
        }
    }

    /// Keeps `job` to be started.
    pub fn acquired(&mut self, job: AcquiredJob) {
        self.acquired = Some(job);
    }

    /// The job acquired and not started yet.
    pub fn take_acquired(&mut self) -> Option<AcquiredJob> {
        self.acquired.take()
    }

    /// Whether a job runs.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Starts `job` in a task of its own on the current `LocalSet`. A job
    /// still running is cancelled, and the new one waits for it first.
    pub fn start<O: Output + 'static>(&mut self, inputs: JobInputs<O>, job: AcquiredJob) {
        let previous = self.running.take();
        let canceller = inputs.canceller.clone();
        let told = canceller.subscribe();
        let job_id = job.job_id.clone();
        let task = tokio::task::spawn_local(async move {
            if let Some(previous) = previous {
                previous.canceller.tell(Stop::Cancel);
                finished(previous.task.await)?;
            }
            job::run(inputs, job, told).await
        });
        self.running = Some(Running {
            job_id,
            canceller,
            task,
        });
        self.started = true;
        self.busy.send_replace(true);
    }

    /// Takes the end of a job that has ended; returns whether there was
    /// one. The registration is `Online` again then.
    ///
    /// # Errors
    ///
    /// Fails as [`Dispatcher::ended`] does.
    pub async fn reap(&mut self) -> Result<bool, Ended> {
        let finished = self
            .running
            .as_ref()
            .is_some_and(|running| running.task.is_finished());
        if finished {
            self.ended().await?;
        }
        Ok(finished)
    }

    /// Waits until the running job ends; while none runs, forever. The
    /// registration is `Online` again once it has.
    ///
    /// # Errors
    ///
    /// Fails when the job could not write a line or its task failed.
    pub async fn ended(&mut self) -> Result<(), Ended> {
        let Some(running) = self.running.as_mut() else {
            return std::future::pending().await;
        };
        let result = (&mut running.task).await;
        self.running = None;
        self.slot = None;
        self.busy.send_replace(false);
        finished(result).map_err(Ended::Job)
    }

    /// Cancels the running job when it is `job_id`, in the lower-case
    /// hyphenated form, and ignores any other id. `timeout` sets the deadline
    /// of the job.
    pub fn cancel(&self, job_id: &str, timeout: Duration) {
        if let Some(running) = &self.running
            && running.job_id == job_id
        {
            running.canceller.cancel(timeout);
        }
    }

    /// Tells the running job to stop as `stop` and waits for it, without a
    /// time limit.
    ///
    /// # Errors
    ///
    /// Fails as [`Dispatcher::ended`] does.
    pub async fn shutdown(&mut self, stop: Stop) -> Result<(), Ended> {
        let Some(running) = &self.running else {
            return Ok(());
        };
        running.canceller.tell(stop);
        self.ended().await
    }
}

/// The end of a job task as an I/O result; a task that panicked fails.
fn finished(result: Result<io::Result<()>, JoinError>) -> io::Result<()> {
    result.map_err(|error| io::Error::other(format!("the job task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use openrunner_protocol::job_cancel::kill_after;

    #[tokio::test(start_paused = true)]
    async fn cancel_escalates_to_cancel_timeout_only_after_kill_deadline() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (busy, _) = watch::channel(false);
                let mut dispatcher = Dispatcher::new(Rc::new(busy));
                let canceller = Canceller::new(kill_after);
                let mut cancel_rx = canceller.subscribe();
                let job_id = "daa65814-b50f-49c4-8761-88e4b459003f";
                let handle = tokio::task::spawn_local(async move {
                    assert!(cancel_rx.changed().await.is_ok());
                    let first = *cancel_rx.borrow_and_update();
                    assert!(cancel_rx.changed().await.is_ok());
                    let second = *cancel_rx.borrow_and_update();
                    (first, second)
                });
                dispatcher.running = Some(Running {
                    job_id: job_id.to_owned(),
                    canceller,
                    task: tokio::task::spawn_local(async { Ok(()) }),
                });
                dispatcher.cancel(job_id, Duration::from_secs(300));
                tokio::task::yield_now().await;
                tokio::time::advance(Duration::from_secs(284)).await;
                tokio::task::yield_now().await;
                assert!(!handle.is_finished());
                tokio::time::advance(Duration::from_secs(1)).await;
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                assert!(handle.is_finished());
                let Ok((first, second)) = handle.await else {
                    panic!("observer task should finish");
                };
                assert_eq!((first, second), (Stop::Cancel, Stop::CancelTimeout));
            })
            .await;
    }
}
