//! The registrations directory of a serving process: which registrations
//! were added, replaced or removed since the last look.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use tokio::sync::mpsc;

use crate::registration::{CREDENTIALS_FILE, RSA_PARAMS_FILE, RUNNER_FILE};
use crate::registrations::{Registrations, StoreError};
use crate::reload::FileState;
use crate::roster::{Change, Changes};
use crate::serve::one_line;

/// What tells a registration from the one that replaces it: the device and
/// the inode of its directory and the files that only a configure writes.
/// The files the running registration writes itself are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrationState {
    directory: Option<(u64, u64)>,
    files: [Option<FileState>; 3],
}

impl RegistrationState {
    fn of(dir: &Path) -> Self {
        Self {
            directory: fs::metadata(dir).ok().map(|dir| (dir.dev(), dir.ino())),
            files: [RUNNER_FILE, CREDENTIALS_FILE, RSA_PARAMS_FILE]
                .map(|file| FileState::of(&dir.join(file))),
        }
    }
}

/// The registrations as one look shows them.
pub type States = BTreeMap<String, RegistrationState>;

/// The registrations a process serves and where it sends their changes.
pub struct Followed {
    store: Registrations,
    known: States,
    changes: mpsc::UnboundedSender<Change>,
}

impl Followed {
    /// Follows `store` from its state now on.
    ///
    /// # Errors
    ///
    /// Fails when the registrations directory exists but cannot be listed.
    pub fn new(store: &Registrations) -> Result<(Self, Changes), StoreError> {
        let (changes, received) = mpsc::unbounded_channel();
        let followed = Self {
            store: store.clone(),
            known: states(store)?,
            changes,
        };
        let changes = Changes {
            store: store.clone(),
            received,
        };
        Ok((followed, changes))
    }

    /// The registrations the process knows.
    #[must_use]
    pub fn known(&self) -> &States {
        &self.known
    }

    /// The registrations as they are now, or why they cannot be listed.
    ///
    /// # Errors
    ///
    /// Fails when the registrations directory exists but cannot be listed.
    pub fn look(&self) -> Result<States, String> {
        states(&self.store).map_err(|error| error.to_string())
    }

    /// Sends what differs in `now` from the known registrations; returns a
    /// line for each change.
    pub fn apply(&mut self, now: States) -> Vec<String> {
        let mut lines = Vec::new();
        for (name, state) in &now {
            let line = match self.known.get(name) {
                None => "was added",
                Some(known) if known != state => {
                    "was replaced: the new one starts after the running job of the old one"
                }
                Some(_) => continue,
            };
            lines.push(self.send(Change::Serve(name.clone()), name, line));
        }
        for name in self.known.keys().filter(|name| !now.contains_key(*name)) {
            let line = "was removed: it takes no new job and ends after its running job";
            lines.push(self.send(Change::Retire(name.clone()), name, line));
        }
        self.known = now;
        lines
    }

    fn send(&self, change: Change, name: &str, line: &str) -> String {
        // Without a receiver the process is at its end and serves nothing.
        self.changes.send(change).ok();
        format!("Registration {} {line}.", one_line(name))
    }
}

fn states(store: &Registrations) -> Result<States, StoreError> {
    let names = store.names()?;
    Ok(names
        .into_iter()
        .map(|name| {
            let state = RegistrationState::of(&store.dir(&name));
            (name, state)
        })
        .collect())
}
