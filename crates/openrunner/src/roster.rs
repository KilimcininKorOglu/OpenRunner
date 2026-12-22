//! The registrations of a serving process. Each one runs in a task of its
//! own. A registration that is added, replaced or removed while the process
//! serves changes only its own task. One that failed is tried again. The
//! process ends with the last task, or stays and waits for a registration
//! when all of them were removed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::vss;
use reqwest::Client;
use tokio::sync::{mpsc, watch};
use tokio::task::{Id, JoinError, JoinSet, LocalSet};
use tokio::time::Instant;

use crate::command::Terminal;
use crate::config::LogLevel;
use crate::crash_cleanup;
use crate::listener::{Host, Listener, Output};
use crate::live::{Link, Live};
use crate::registrations::Registrations;
use crate::serve::{
    Exit, Named, SUCCESS, Served, Signals, TERMINATED_ERROR, refuse, serve, turned,
};

/// The wait before a registration that failed is tried again.
pub const RETRY: Duration = Duration::from_secs(60);

/// Written each time the last registration is gone.
const IDLE: &str =
    "No registration to serve. The service waits: 'openrunner configure' adds one.\n";

/// A change of the registrations directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The registration is new or was replaced.
    Serve(String),
    /// The registration was removed.
    Retire(String),
}

/// The changes of a registrations directory while the process serves.
pub struct Changes {
    pub store: Registrations,
    pub received: mpsc::UnboundedReceiver<Change>,
}

/// What every registration of the process is served with. Server calls retry
/// as `policy` says.
pub struct Service<T, P> {
    pub client: Client,
    pub policy: vss::Policy,
    pub host: Host,
    pub terminal: Rc<RefCell<T>>,
    pub signals: Signals,
    pub pause: P,
    /// The wait before a registration that failed is tried again.
    pub retry: Duration,
}

impl<T, P> Service<T, P>
where
    T: Terminal + 'static,
    P: FnMut(Duration) -> Duration + Copy + 'static,
{
    /// Serves one registration to its end. One that was `added` while the
    /// process serves is cleaned up first, as the others were at the start.
    async fn serve_one(&self, served: Served, signals: Signals, added: bool) -> Exit {
        let mut output = Named::new(&served.name, &self.terminal);
        if added && let Err(error) = Box::pin(self.clean_up(&served)).await {
            return Exit::with(refuse(&mut output, &error.to_string()));
        }
        let dir = served.store.dir().map(Path::to_path_buf);
        let listener = served
            .registration
            .map_err(|error| error.to_string())
            .and_then(|registration| {
                Listener::new(
                    self.client.clone(),
                    self.policy,
                    &registration,
                    served.store,
                    self.host.clone(),
                    output.clone(),
                    self.pause,
                )
                .map_err(|error| error.to_string())
            });
        match listener {
            Ok(listener) => Box::pin(serve(listener, signals)).await,
            Err(reason) => Exit {
                removed: dir.is_some_and(|dir| matches!(dir.try_exists(), Ok(false))),
                ..Exit::with(refuse(&mut output, &reason))
            },
        }
    }

    async fn clean_up(&self, served: &Served) -> io::Result<()> {
        let jobs = self.host.jobs.get();
        let report = crash_cleanup::run_for_added(served, &jobs, &self.terminal).await?;
        jobs.metrics.add_crash_cleanups(report.cleaned_items());
        Ok(())
    }
}

/// Serves every registration until each one ends or the signals of
/// `service` end it; returns the exit code of the first registration that
/// failed in name order, else success. The end is drained when the drain
/// left something to serve and no shutdown came.
///
/// With `changes`, registrations come and go meanwhile. One that was removed
/// counts neither as an end nor as a failure, so a process whose
/// registrations were all removed waits for the next one. One that failed is
/// read and tried again after a while, so failures alone do not end the
/// process. A one-time registration that ran its job counts only when no
/// other one runs or is tried again then.
pub async fn serve_all<T, P>(
    service: Service<T, P>,
    served: Vec<Served>,
    changes: Option<Changes>,
) -> Exit
where
    T: Terminal + 'static,
    P: FnMut(Duration) -> Duration + Copy + 'static,
{
    let (store, received) = changes
        .map(|changes| (changes.store, changes.received))
        .unzip();
    let mut roster = Roster {
        service: Rc::new(service),
        store,
        received,
        tasks: JoinSet::new(),
        running: BTreeMap::new(),
        waiting: BTreeSet::new(),
        over: BTreeMap::new(),
    };
    LocalSet::new()
        .run_until(async move {
            for served in served {
                roster.start(served, false);
            }
            roster.run().await
        })
        .await
}

/// A registration whose task runs.
struct Running {
    task: Id,
    retire: watch::Sender<bool>,
}

/// A registration whose task has ended.
struct Over {
    exit: Exit,
    /// When it is tried again; None when it is not.
    retry: Option<Instant>,
}

struct Roster<T, P> {
    service: Rc<Service<T, P>>,
    store: Option<Registrations>,
    /// None when no change can come any more.
    received: Option<mpsc::UnboundedReceiver<Change>>,
    tasks: JoinSet<Exit>,
    running: BTreeMap<String, Running>,
    /// The registrations to start once the running one of the same name has
    /// ended; during a drain or a shutdown they are not started.
    waiting: BTreeSet<String>,
    /// How the registrations that count for the end of the process ended.
    over: BTreeMap<String, Over>,
}

impl<T, P> Roster<T, P>
where
    T: Terminal + 'static,
    P: FnMut(Duration) -> Duration + Copy + 'static,
{
    /// Runs until the roster is over. A terminal that cannot be written ends
    /// the process with a failure.
    async fn run(self) -> Exit {
        let ended = self.run_until_over().await;
        ended.unwrap_or_else(|_| Exit::with(TERMINATED_ERROR))
    }

    async fn run_until_over(mut self) -> io::Result<Exit> {
        let mut signals = self.service.signals.clone();
        let mut idle = false;
        while !self.is_over() {
            idle = self.announce_idle(idle)?;
            // The tasks end by the signals themselves.
            let goes_on = !self.is_ending();
            let retry = self.next_retry();
            tokio::select! {
                Some(ended) = self.tasks.join_next_with_id() => self.ended(ended)?,
                change = next_change(&mut self.received) => match change {
                    Some(change) => self.follow(change),
                    None => self.received = None,
                },
                () = reached(retry), if goes_on => self.try_again(),
                () = turned(&mut signals.shutdown), if goes_on => {}
                () = turned(&mut signals.drain), if goes_on => {}
            }
        }
        Ok(self.exit())
    }

    /// Whether the process has no registration, which is written when it was
    /// not so before.
    fn announce_idle(&self, was_idle: bool) -> io::Result<bool> {
        let idle = self.tasks.is_empty() && self.over.is_empty();
        if idle && !was_idle {
            self.service.terminal.borrow_mut().write(IDLE)?;
        }
        Ok(idle)
    }

    /// Whether nothing runs and nothing is to come.
    fn is_over(&self) -> bool {
        let waits = self.received.is_some() && self.over.is_empty();
        let is_done = self.is_ending() || !(waits || self.next_retry().is_some());
        self.tasks.is_empty() && is_done
    }

    /// When the next failed registration is tried again.
    fn next_retry(&self) -> Option<Instant> {
        self.over.values().filter_map(|over| over.retry).min()
    }

    /// Starts each failed registration whose wait is over.
    fn try_again(&mut self) {
        let now = Instant::now();
        let is_due = |over: &Over| over.retry.is_some_and(|retry| retry <= now);
        let due: Vec<String> = self
            .over
            .iter()
            .filter(|(_, over)| is_due(over))
            .map(|(name, _)| name.clone())
            .collect();
        for name in due {
            // What an earlier one of the same name left went before it failed.
            self.serve(name, false);
        }
    }

    /// Whether the process takes no new registration.
    fn is_ending(&self) -> bool {
        let signals = &self.service.signals;
        *signals.drain.borrow() || *signals.shutdown.borrow()
    }

    fn live(&self) -> Rc<Live> {
        Rc::clone(&self.service.host.jobs.get().live)
    }

    fn start(&mut self, served: Served, added: bool) {
        let (retire, retired) = watch::channel(false);
        let signals = self.service.signals.retired_by(retired);
        let service = Rc::clone(&self.service);
        let name = served.name.clone();
        self.live().enter(&name);
        let task = self
            .tasks
            .spawn_local(async move { service.serve_one(served, signals, added).await })
            .id();
        self.running.insert(name, Running { task, retire });
    }

    fn follow(&mut self, change: Change) {
        match change {
            Change::Serve(name) => self.serve(name, true),
            Change::Retire(name) => {
                self.over.remove(&name);
                self.waiting.remove(&name);
                if !self.retire(&name) {
                    self.live().leave(&name);
                }
            }
        }
    }

    /// Starts the registration `name` from its directory, after the running
    /// one of the same name has ended. One that was `added` is cleaned up
    /// first.
    fn serve(&mut self, name: String, added: bool) {
        self.over.remove(&name);
        if self.retire(&name) || self.is_ending() {
            self.waiting.insert(name);
        } else if let Some(store) = &self.store {
            let served = Served::load(store, name);
            self.start(served, added);
        }
    }

    /// Lets the registration `name` end after its job; returns whether it
    /// runs.
    fn retire(&self, name: &str) -> bool {
        self.running
            .get(name)
            .map(|running| running.retire.send_replace(true))
            .is_some()
    }

    fn ended(&mut self, ended: Result<(Id, Exit), JoinError>) -> io::Result<()> {
        // A task that panicked has failed.
        let (task, exit) = ended.unwrap_or_else(|error| (error.id(), Exit::with(TERMINATED_ERROR)));
        let Some(name) = self
            .running
            .iter()
            .find(|(_, running)| running.task == task)
            .map(|(name, _)| name.clone())
        else {
            return Ok(());
        };
        let retired = self
            .running
            .remove(&name)
            .is_some_and(|running| *running.retire.borrow());
        // A one-time registration ends the process only as the last one.
        let is_last = self.tasks.is_empty() && self.next_retry().is_none();
        let forgotten = exit.removed || (exit.spent && !is_last);
        if retired || forgotten {
            self.live().leave(&name);
        } else {
            self.count(&name, exit)?;
        }
        if self.waiting.remove(&name) {
            self.serve(name, true);
        }
        Ok(())
    }

    /// Keeps how the registration `name` ended. A failed one with a directory
    /// to be read from is tried again, by the next process when this one
    /// ends first.
    fn count(&mut self, name: &str, exit: Exit) -> io::Result<()> {
        let failed = exit.code != SUCCESS;
        let link = if failed { Link::Failed } else { Link::Ended };
        self.live().set(name, link);
        let wait = self.service.retry;
        let retry = (failed && self.store.is_some()).then(|| Instant::now() + wait);
        if retry.is_some() && !self.is_ending() {
            let text = format!("It is tried again in {} seconds.", wait.as_secs());
            Named::new(name, &self.service.terminal).log(LogLevel::Warn, &text)?;
        }
        self.over.insert(name.to_owned(), Over { exit, retry });
        Ok(())
    }

    fn exit(&self) -> Exit {
        let signals = &self.service.signals;
        let ends = || self.over.values().map(|over| over.exit);
        let code = ends()
            .map(|exit| exit.code)
            .find(|code| *code != SUCCESS)
            .unwrap_or(SUCCESS);
        let left = self.over.is_empty()
            || !self.waiting.is_empty()
            || self.next_retry().is_some()
            || ends().any(|exit| exit.drained);
        Exit {
            drained: *signals.drain.borrow() && left && !*signals.shutdown.borrow(),
            ..Exit::with(code)
        }
    }
}

/// The next change, or none once no change can come any more.
async fn next_change(received: &mut Option<mpsc::UnboundedReceiver<Change>>) -> Option<Change> {
    match received {
        Some(received) => received.recv().await,
        None => std::future::pending().await,
    }
}

/// Waits until `time`; forever without one.
async fn reached(time: Option<Instant>) {
    match time {
        Some(time) => tokio::time::sleep_until(time).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "roster_tests.rs"]
mod tests;
