//! What each registration of the process does now, for the web interface.

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::Serialize;
use tokio::sync::watch;

/// The link of a registration to the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Link {
    /// Not served yet: the clean-up at the start of the process runs.
    Starting,
    /// Not connected yet, or the session is closed.
    #[default]
    Disconnected,
    Connected,
    /// No job runs, and the process takes no new one.
    Waiting,
    Reconnecting,
    /// The registration takes no more jobs and did not fail.
    Ended,
    /// The registration stopped with an error.
    Failed,
}

impl Link {
    /// Its name in the output of a command.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Disconnected => "disconnected",
            Self::Connected => "connected",
            Self::Waiting => "waiting",
            Self::Reconnecting => "reconnecting",
            Self::Ended => "ended",
            Self::Failed => "failed",
        }
    }
}

#[derive(Default)]
struct Entry {
    link: Link,
    busy: Option<watch::Receiver<bool>>,
}

/// One registration as [`Live::registrations`] sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub name: String,
    pub link: Link,
    /// Whether a job runs.
    pub busy: bool,
}

/// The registrations of the process by name.
#[derive(Default)]
pub struct Live(RefCell<BTreeMap<String, Entry>>);

impl Live {
    /// Adds the registration `name`, or starts it again.
    pub fn enter(&self, name: &str) {
        self.0
            .borrow_mut()
            .insert(name.to_owned(), Entry::default());
    }

    pub fn leave(&self, name: &str) {
        self.0.borrow_mut().remove(name);
    }

    /// Follows `busy`, which is true while a job of `name` runs.
    pub fn follow(&self, name: &str, busy: watch::Receiver<bool>) {
        self.entry(name, |entry| entry.busy = Some(busy));
    }

    pub fn set(&self, name: &str, link: Link) {
        self.entry(name, |entry| entry.link = link);
    }

    fn entry(&self, name: &str, change: impl FnOnce(&mut Entry)) {
        change(self.0.borrow_mut().entry(name.to_owned()).or_default());
    }

    /// Each registration, in the order of the names.
    #[must_use]
    pub fn registrations(&self) -> Vec<Seen> {
        self.0
            .borrow()
            .iter()
            .map(|(name, entry)| Seen {
                name: name.clone(),
                link: entry.link,
                busy: entry.busy.as_ref().is_some_and(|busy| *busy.borrow()),
            })
            .collect()
    }
}
