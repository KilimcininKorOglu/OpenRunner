//! What can be seen and done with the process from outside. The web
//! interface and the MCP server call it and add only their own side.

use std::rc::Rc;
use std::time::{Duration, SystemTime};

use openrunner_protocol::timestamp::millisecond_utc;
use serde::Serialize;

use crate::gate::{Gate, Hold};
use crate::history::History;
use crate::history_reader::{Cursor, JobDetail, JobPage, LogPart, ReadError, SummaryPart};
use crate::list::{NONE, columns};
use crate::listener::Host;
use crate::live::{Link, Live, Seen};
use crate::operation::{Addition, Operation, OperationError, Operations, Removal};
use crate::restart::{RestartError, Restarter};
use crate::serve::one_line;
use crate::settings::{SettingsChange, SettingsError, SettingsStore, SettingsView};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RegistrationStatus {
    pub name: String,
    pub link: Link,
    /// Whether a job runs.
    pub busy: bool,
    /// The running job in the history.
    pub job: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// The version of this program.
    pub version: &'static str,
    pub machine: String,
    pub os: String,
    pub architecture: String,
    pub started_at: String,
    /// Whether the process can restart itself.
    pub can_restart: bool,
    /// Whether the process takes no new job and restarts after the running
    /// ones.
    pub restarting: bool,
    /// Why the process takes no new job, if a limit keeps it from that.
    pub hold: Option<Hold>,
    /// The version that is newer than this program, if one is known.
    pub new_version: Option<String>,
    /// Whether the process can install a new version and restart on it.
    pub can_update: bool,
    pub registrations: Vec<RegistrationStatus>,
}

impl Status {
    /// The status as lines for a terminal.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = format!(
            "OpenRunner {} serves since {}.\n",
            self.version, self.started_at
        );
        if self.restarting {
            text.push_str("No new job is taken; the restart waits for the running jobs.\n");
        }
        if let Some(hold) = &self.hold {
            let hold = one_line(&hold.to_string());
            text.push_str(&["No new job is taken: ", &hold, ".\n"].concat());
        }
        if let Some(version) = &self.new_version {
            text.push_str(&["Version ", &one_line(version), " is available.\n"].concat());
        }
        if self.registrations.is_empty() {
            text.push_str(NONE);
        }
        let rows: Vec<_> = self.registrations.iter().map(row).collect();
        text.push_str(&columns(&rows));
        text
    }
}

/// The name, the link and, where it can run jobs, whether one runs.
fn row(registration: &RegistrationStatus) -> Vec<String> {
    let mut row = vec![
        registration.name.clone(),
        registration.link.name().to_owned(),
    ];
    if registration.busy {
        row.push("busy".to_owned());
    } else if registration.link == Link::Connected {
        row.push("idle".to_owned());
    }
    row
}

pub struct Manager {
    machine: String,
    os: String,
    architecture: String,
    started_at: String,
    live: Rc<Live>,
    gate: Rc<Gate>,
    history: History,
    restarter: Restarter,
    settings: Rc<SettingsStore>,
    operations: Operations,
}

impl Manager {
    /// The manager of the process that serves with `host` since `now`.
    #[must_use]
    pub fn new(
        host: &Host,
        now: SystemTime,
        restarter: Restarter,
        settings: Rc<SettingsStore>,
        operations: Operations,
    ) -> Self {
        let jobs = host.jobs.get();
        Self {
            machine: jobs.machine_name.clone(),
            os: host.identity.os.clone(),
            architecture: host.identity.architecture.clone(),
            started_at: millisecond_utc(now),
            live: Rc::clone(&jobs.live),
            gate: Rc::clone(&jobs.gate),
            history: jobs.history.clone(),
            restarter,
            settings,
            operations,
        }
    }

    /// The running operation or the last one.
    #[must_use]
    pub fn operation(&self) -> Option<Operation> {
        self.operations.current()
    }

    /// Starts to add a registration.
    ///
    /// # Errors
    ///
    /// Fails when the process waits for its restart or the operation cannot
    /// start.
    pub fn add_registration(&self, addition: Addition) -> Result<Operation, OperationError> {
        self.check_not_restarting()?;
        self.operations.add(addition)
    }

    /// Starts to remove a registration.
    ///
    /// # Errors
    ///
    /// Fails when the process waits for its restart or the operation cannot
    /// start.
    pub fn remove_registration(&self, removal: Removal) -> Result<Operation, OperationError> {
        self.check_not_restarting()?;
        self.operations.remove(removal)
    }

    /// Starts to install the new version that was found. The process
    /// restarts on it by itself after the running jobs.
    ///
    /// # Errors
    ///
    /// Fails when the process waits for its restart already or could not
    /// restart, or the operation cannot start.
    pub fn update(&self) -> Result<Operation, OperationError> {
        self.check_not_restarting()?;
        self.restarter.check()?;
        self.operations.update()
    }

    /// Whether the process takes no new job and restarts after the running
    /// ones.
    #[must_use]
    pub fn is_restarting(&self) -> bool {
        self.restarter.is_restarting()
    }

    fn check_not_restarting(&self) -> Result<(), OperationError> {
        if self.is_restarting() {
            return Err(OperationError::Restarting);
        }
        Ok(())
    }

    /// The settings of the config file and of each registration.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds a wrong value.
    pub fn settings(&self) -> Result<SettingsView, SettingsError> {
        let served = self.live.registrations().into_iter();
        self.settings.view(served.map(|seen| seen.name).collect())
    }

    /// Writes `change` to the config file, puts it in use and returns the
    /// settings after it.
    ///
    /// # Errors
    ///
    /// Fails when the change is refused or cannot be written; the file is
    /// unchanged then.
    pub async fn change_settings(
        &self,
        change: &SettingsChange,
    ) -> Result<SettingsView, SettingsError> {
        self.settings.change(change).await?;
        self.settings()
    }

    #[must_use]
    pub fn status(&self) -> Status {
        let running = self.history.running();
        let job_of = |name: &str| {
            let job = running
                .iter()
                .find(|(_, registration)| *registration == name);
            job.map(|(id, _)| id.clone())
        };
        let hold = self.gate.hold();
        let link_of = |seen: &Seen| match seen.link {
            Link::Connected if hold.is_some() && !seen.busy => Link::Waiting,
            link => link,
        };
        let registrations = self
            .live
            .registrations()
            .into_iter()
            .map(|seen| RegistrationStatus {
                job: job_of(&seen.name),
                link: link_of(&seen),
                name: seen.name,
                busy: seen.busy,
            })
            .collect();
        Status {
            version: env!("CARGO_PKG_VERSION"),
            machine: self.machine.clone(),
            os: self.os.clone(),
            architecture: self.architecture.clone(),
            started_at: self.started_at.clone(),
            can_restart: self.restarter.is_possible(),
            restarting: self.is_restarting(),
            hold,
            new_version: self.operations.updates().new_version(),
            can_update: self.operations.updates().can_install(),
            registrations,
        }
    }

    /// The jobs of page `page`, counted from 1.
    ///
    /// # Errors
    ///
    /// Fails when the history cannot be read.
    pub async fn jobs(&self, page: usize) -> Result<JobPage, ReadError> {
        self.history.page(page).await
    }

    /// The job `id` with its steps.
    ///
    /// # Errors
    ///
    /// Fails when the history has no such job or cannot be read.
    pub async fn job(&self, id: String) -> Result<JobDetail, ReadError> {
        self.history.job(id).await
    }

    /// The log of the step `step` of the job `id` from `from` on, at most
    /// `limit` bytes of it.
    ///
    /// # Errors
    ///
    /// Fails when the history has no such job or cannot be read.
    pub async fn log(
        &self,
        id: String,
        step: String,
        from: Cursor,
        limit: u64,
    ) -> Result<LogPart, ReadError> {
        self.history.log(id, step, from, limit).await
    }

    /// The summary of the step `step` of the job `id`, in Markdown, from the
    /// byte `offset` on, at most `limit` bytes of it.
    ///
    /// # Errors
    ///
    /// Fails when the step has no summary or it cannot be read.
    pub async fn summary(
        &self,
        id: String,
        step: String,
        offset: u64,
        limit: u64,
    ) -> Result<SummaryPart, ReadError> {
        self.history.summary(id, step, offset, limit).await
    }

    /// Asks the job `id` to stop as cancelled; returns false when it does
    /// not run. The job gets the shortest time a cancelled job may take.
    #[must_use]
    pub fn cancel(&self, id: &str) -> bool {
        self.history.cancel(id, Duration::ZERO)
    }

    /// Lets the process take no new job and restart after the running ones.
    ///
    /// # Errors
    ///
    /// Fails when the process cannot restart itself, or could not start with
    /// the settings on disk.
    pub fn restart(&self) -> Result<(), RestartError> {
        self.restarter.restart()
    }
}

#[cfg(test)]
#[path = "manage_tests.rs"]
mod tests;
