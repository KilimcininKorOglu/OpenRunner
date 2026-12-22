//! The registrations of a serving process. Each one runs in a task of its
//! own. A registration that is added, replaced or removed while the process
//! serves changes only its own task. The process ends with the last task,
//! or stays and waits for a registration when all of them were removed.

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

use crate::command::Terminal;
use crate::crash_cleanup;
use crate::listener::{Host, Listener};
use crate::live::{Link, Live};
use crate::registrations::Registrations;
use crate::serve::{
    Exit, Named, SUCCESS, Served, Signals, TERMINATED_ERROR, refuse, serve, turned,
};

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
/// registrations were all removed waits for the next one. A one-time
/// registration that ran its job counts only when no other one runs then.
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
    /// How the registrations that end the process ended.
    over: BTreeMap<String, Exit>,
}

impl<T, P> Roster<T, P>
where
    T: Terminal + 'static,
    P: FnMut(Duration) -> Duration + Copy + 'static,
{
    async fn run(mut self) -> Exit {
        let mut signals = self.service.signals.clone();
        let mut idle = false;
        while !self.is_over() {
            let was_idle = std::mem::replace(&mut idle, self.tasks.is_empty());
            if idle && !was_idle && self.service.terminal.borrow_mut().write(IDLE).is_err() {
                return Exit::with(TERMINATED_ERROR);
            }
            tokio::select! {
                Some(ended) = self.tasks.join_next_with_id() => self.ended(ended),
                change = next_change(&mut self.received) => match change {
                    Some(change) => self.follow(change),
                    None => self.received = None,
                },
                // The tasks end by the signals themselves.
                () = turned(&mut signals.shutdown), if idle => {}
                () = turned(&mut signals.drain), if idle => {}
            }
        }
        self.exit()
    }

    /// Whether nothing runs and nothing is to come.
    fn is_over(&self) -> bool {
        let waits = self.received.is_some() && self.over.is_empty() && !self.is_ending();
        self.tasks.is_empty() && !waits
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
            Change::Serve(name) => self.serve(name),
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
    /// one of the same name has ended.
    fn serve(&mut self, name: String) {
        self.over.remove(&name);
        if self.retire(&name) || self.is_ending() {
            self.waiting.insert(name);
        } else if let Some(store) = &self.store {
            let served = Served::load(store, name);
            self.start(served, true);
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

    fn ended(&mut self, ended: Result<(Id, Exit), JoinError>) {
        // A task that panicked has failed.
        let (task, exit) = ended.unwrap_or_else(|error| (error.id(), Exit::with(TERMINATED_ERROR)));
        let Some(name) = self
            .running
            .iter()
            .find(|(_, running)| running.task == task)
            .map(|(name, _)| name.clone())
        else {
            return;
        };
        let retired = self
            .running
            .remove(&name)
            .is_some_and(|running| *running.retire.borrow());
        // A one-time registration ends the process only as the last one.
        let forgotten = exit.removed || (exit.spent && !self.tasks.is_empty());
        if retired || forgotten {
            self.live().leave(&name);
        } else {
            let failed = exit.code != SUCCESS;
            let link = if failed { Link::Failed } else { Link::Ended };
            self.live().set(&name, link);
            self.over.insert(name.clone(), exit);
        }
        if self.waiting.remove(&name) {
            self.serve(name);
        }
    }

    fn exit(&self) -> Exit {
        let signals = &self.service.signals;
        let ends = || self.over.values();
        let code = ends()
            .map(|exit| exit.code)
            .find(|code| *code != SUCCESS)
            .unwrap_or(SUCCESS);
        let left =
            self.over.is_empty() || !self.waiting.is_empty() || ends().any(|exit| exit.drained);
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

#[cfg(test)]
#[path = "roster_tests.rs"]
mod tests;
