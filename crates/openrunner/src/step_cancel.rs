//! What stops a running step: the stop of its job, unless the condition of
//! the step also holds in a cancelled job, and its deadline.

use std::cell::{Cell, RefCell};

use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::Token;
use openrunner_template::{Functions, Templates};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::contexts::JobContexts;
use crate::job::{Stop, signalled};

/// The lines that a stop adds to the log of the step.
#[derive(Default)]
pub(crate) struct Notes {
    pub debug: Vec<String>,
    pub errors: Vec<String>,
}

/// The cancel of one step, from its start to its end.
pub(crate) struct StepCancel<'a> {
    stop: &'a watch::Receiver<Stop>,
    condition: &'a Token,
    name: &'a str,
    file_table: &'a [String],
    /// What the condition reads once the job is cancelled; `None` for a step
    /// that started after that, which only a shutdown stops.
    contexts: Option<JobContexts>,
    deadline: Option<Instant>,
    notes: RefCell<Notes>,
    timed_out: Cell<bool>,
}

/// `contexts` as they are in the cancelled job, for a step that starts at
/// `stop`; `None` when the job was told to stop before.
pub(crate) fn once_cancelled(stop: Stop, contexts: &JobContexts) -> Option<JobContexts> {
    (stop == Stop::Run).then(|| {
        let mut copy = contexts.clone();
        copy.set_job_status(JobStatus::Cancelled);
        copy
    })
}

impl<'a> StepCancel<'a> {
    pub(crate) fn new(
        stop: &'a watch::Receiver<Stop>,
        condition: &'a Token,
        name: &'a str,
        file_table: &'a [String],
        contexts: Option<JobContexts>,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            stop,
            condition,
            name,
            file_table,
            contexts,
            deadline,
            notes: RefCell::default(),
            timed_out: Cell::new(false),
        }
    }

    /// Waits until the step has to stop.
    pub(crate) async fn fired(&self) {
        let stopped = async {
            if let Some(contexts) = &self.contexts {
                signalled(&mut self.stop.clone()).await;
                let stop = *self.stop.borrow();
                if !self.goes_on(stop, contexts) {
                    return;
                }
            }
            until_shutdown(self.stop).await;
        };
        tokio::select! {
            () = stopped => {}
            () = until(self.deadline) => self.timed_out.set(true),
        }
    }

    /// Whether the step passed its deadline.
    pub(crate) fn timed_out(&self) -> bool {
        self.timed_out.get()
    }

    pub(crate) fn into_notes(self) -> Notes {
        self.notes.into_inner()
    }

    /// Whether the step still runs after `stop`.
    fn goes_on(&self, stop: Stop, contexts: &JobContexts) -> bool {
        if stop == Stop::CancelTimeout {
            return false;
        }
        let mut notes = self.notes.borrow_mut();
        notes.debug.push(format!(
            "Re-evaluate condition on job cancellation for step: '{}'.",
            self.name
        ));
        if stop == Stop::Shutdown {
            let line = "Skip Re-evaluate condition on runner shutdown.";
            notes.debug.push(line.to_owned());
            return false;
        }
        let values = contexts.contexts();
        let templates = Templates::new(self.file_table, &values, Functions::Step);
        match templates.step_if(Some(self.condition), JobStatus::Cancelled) {
            Ok(holds) => holds,
            Err(error) => {
                notes.errors.push(error.to_string());
                false
            }
        }
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Waits until the job is told to shut down or exceeds its cancel deadline.
pub(crate) async fn until_shutdown(stop: &watch::Receiver<Stop>) {
    if stop
        .clone()
        .wait_for(|stop| matches!(*stop, Stop::Shutdown | Stop::CancelTimeout))
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}
