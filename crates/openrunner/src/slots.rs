//! The job slots every registration of the process shares: at most
//! `max_concurrent_jobs` jobs run at the same time. A job acquired beyond
//! the limit waits for a slot in the order the jobs asked for one.
//!
//! While every slot is taken, the idle registrations poll as `Busy`, so the
//! broker gives them no job (measured: a `Busy` poll gets none).

use std::io;

use tokio::sync::{Semaphore, SemaphorePermit, watch};

/// The slots of the process.
pub struct Slots {
    permits: Semaphore,
    /// True while every slot is taken.
    full: watch::Sender<bool>,
}

/// A taken slot; it is free again when dropped.
pub struct Slot<'a> {
    permit: Option<SemaphorePermit<'a>>,
    slots: &'a Slots,
}

impl Slots {
    /// `limit` slots, at most [`Semaphore::MAX_PERMITS`].
    #[must_use]
    pub fn new(limit: usize) -> Self {
        let limit = limit.min(Semaphore::MAX_PERMITS);
        Self {
            permits: Semaphore::new(limit),
            full: watch::channel(limit == 0).0,
        }
    }

    /// Waits for a free slot and takes it.
    ///
    /// Dropping the future before it ends is safe: a slot already handed to
    /// it goes back to the semaphore, and the full state follows.
    ///
    /// # Errors
    ///
    /// Fails only when the slots were closed, which nothing does.
    pub async fn take(&self) -> io::Result<Slot<'_>> {
        // Declared before the statement that awaits the permit, so it is
        // dropped after the pending acquire on every path.
        let _refresh = Refresh(self);
        let permit = self
            .permits
            .acquire()
            .await
            .map_err(|error| io::Error::other(format!("no job slot: {error}")))?;
        Ok(Slot {
            permit: Some(permit),
            slots: self,
        })
    }

    /// Whether every slot is taken; a receiver sees each change of it.
    #[must_use]
    pub fn full(&self) -> watch::Receiver<bool> {
        self.full.subscribe()
    }

    /// Sends the full state when it changed. A slot freed while a job waits
    /// goes to that job at once, so the state stays full then.
    fn refresh(&self) {
        let full = self.permits.available_permits() == 0;
        self.full.send_if_modified(|state| {
            let changed = *state != full;
            *state = full;
            changed
        });
    }
}

/// Sends the full state when [`Slots::take`] ends, taken or dropped.
struct Refresh<'a>(&'a Slots);

impl Drop for Refresh<'_> {
    fn drop(&mut self) {
        self.0.refresh();
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.slots.refresh();
    }
}

#[cfg(test)]
#[path = "slots_tests.rs"]
mod tests;
