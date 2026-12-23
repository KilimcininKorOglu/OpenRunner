//! `openrunner run`: the serving of one registration, from its session to
//! its end.

use std::cell::RefCell;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::broker::Message;
use tokio::sync::watch;

use crate::command::Terminal;
use crate::config::LogLevel;
use crate::config_store::ConfigStore;
use crate::dispatch::Dispatcher;
use crate::job::{self, Next, Stop};
use crate::listener::{Ended, Listener, Output};
use crate::registration::{Registration, RegistrationDir, RegistrationError};
use crate::registrations::Registrations;
use crate::remove::delete_local_config;
use crate::retries::AcquireThrottle;
use crate::service_log::{JobEvent, Source};

/// The exit code of success.
pub const SUCCESS: u8 = 0;
/// The exit code of a failure that ends the registration.
pub const TERMINATED_ERROR: u8 = 1;
/// The exit code of a session conflict.
pub const SESSION_CONFLICT: u8 = 5;

/// The longest time a session delete may take at shutdown, token request
/// included; the delete request alone has the same limit.
pub const CLOSE_LIMIT: Duration = Duration::from_secs(30);

/// After a stop, a message in hand gets this long to finish: an acknowledge
/// and an acquire, not the job, which the stop ends and waits for
/// without a limit.
pub const HANDLE_LIMIT: Duration = Duration::from_secs(30);

/// What ends the serving from outside; each turns true once.
#[derive(Clone)]
pub struct Signals {
    /// End now: a running job is told to stop.
    pub shutdown: watch::Receiver<bool>,
    /// Take no new job, and end once no job runs.
    pub drain: watch::Receiver<bool>,
    /// The same for one registration, which was replaced or removed.
    retire: watch::Receiver<bool>,
}

impl Signals {
    /// The signals of the process, which retire no registration.
    #[must_use]
    pub fn new(shutdown: watch::Receiver<bool>, drain: watch::Receiver<bool>) -> Self {
        Self {
            shutdown,
            drain,
            retire: watch::channel(false).1,
        }
    }

    /// These signals for a registration that `retire` ends too.
    #[must_use]
    pub fn retired_by(&self, retire: watch::Receiver<bool>) -> Self {
        Self {
            retire,
            ..self.clone()
        }
    }
}

/// How the serving ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: u8,
    /// The drain ended it, so there is something left to serve.
    pub drained: bool,
    /// The registration is not there any more or another one took its place.
    /// A one-time registration that ran its job is not meant.
    pub removed: bool,
    /// A one-time registration ran its job and its files are deleted.
    pub spent: bool,
}

impl Exit {
    /// An end of which nothing but the code is known.
    #[must_use]
    pub fn with(code: u8) -> Self {
        Self {
            code,
            drained: false,
            removed: false,
            spent: false,
        }
    }
}

/// A registration to serve. One that cannot be read is reported and the
/// others are served.
pub struct Served {
    pub name: String,
    pub registration: Result<Registration, RegistrationError>,
    /// Where its files live: a directory, or memory for a JIT config.
    pub store: ConfigStore,
}

impl Served {
    /// The registration `name` of `store`. One that cannot be read keeps its
    /// error, so the others are still served.
    #[must_use]
    pub fn load(store: &Registrations, name: String) -> Self {
        let dir = store.dir(&name);
        Self {
            name,
            registration: RegistrationDir::new(&dir).load(),
            store: ConfigStore::Dir(dir),
        }
    }
}

/// The lines of one registration on the shared terminal, each with the
/// registration name in front. Control characters are escaped, so one
/// write is one line whatever text the server sent.
pub struct Named<T> {
    name: String,
    terminal: Rc<RefCell<T>>,
}

impl<T> Named<T> {
    #[must_use]
    pub fn new(name: &str, terminal: &Rc<RefCell<T>>) -> Self {
        Self {
            name: name.to_owned(),
            terminal: Rc::clone(terminal),
        }
    }
}

impl<T: Terminal> Named<T> {
    fn put(&self, level: LogLevel, job: Option<JobEvent<'_>>, text: &str) -> io::Result<()> {
        let source = Source {
            registration: &one_line(&self.name),
            job,
        };
        self.terminal
            .borrow_mut()
            .log_from(level, source, &one_line(text))
    }
}

impl<T> Clone for Named<T> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            terminal: Rc::clone(&self.terminal),
        }
    }
}

impl<T: Terminal> Output for Named<T> {
    fn line(&mut self, text: &str) -> io::Result<()> {
        self.log(LogLevel::Info, text)
    }

    fn error(&mut self, text: &str) -> io::Result<()> {
        self.log(LogLevel::Error, text)
    }

    fn log(&mut self, level: LogLevel, text: &str) -> io::Result<()> {
        self.put(level, None, text)
    }

    fn log_job(&mut self, level: LogLevel, job: JobEvent<'_>, text: &str) -> io::Result<()> {
        let name = one_line(job.name);
        self.put(level, Some(JobEvent { name: &name, ..job }), text)
    }
}

/// `text` with each control character written as its escape; other
/// characters, backslashes included, stay as they are.
pub(crate) fn one_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

/// Writes `reason` as an error line. Standard error is the last channel
/// left, so a failed write is not reported anywhere else; the exit code
/// reports the failure either way.
pub(crate) fn refuse<O: Output>(output: &mut O, reason: &str) -> u8 {
    match output.error(reason) {
        Ok(()) | Err(_) => TERMINATED_ERROR,
    }
}

/// How a listening ended without a stop of the listener.
#[derive(Debug, PartialEq, Eq)]
enum Listened {
    /// `shutdown` turned true.
    Stopped,
    /// `drain` turned true and no job runs.
    Drained,
    /// `retire` turned true and no job runs.
    Retired,
    /// The configuration was refreshed: the session is deleted and the
    /// listener runs again.
    Restart,
}

/// Listens until the listener stops or `signals` end it, then deletes the
/// session and, when the stop calls for it, the files in the registration
/// directory. After a config refresh the session is deleted and a new one
/// opened; a failed delete stops the registration.
///
/// The job of the registration runs in a task of its own on the current
/// `LocalSet`. Before the session is deleted, a running job is told to stop
/// and awaited without a time limit: a shutdown sends it `RunnerShutdown`,
/// any other end a cancel request. A drain and a retirement tell it nothing
/// and end the listening after the job.
pub async fn serve<O, P>(mut listener: Listener<O, P>, mut signals: Signals) -> Exit
where
    O: Output + 'static,
    P: FnMut(Duration) -> Duration + Copy,
{
    let mut dispatcher = Dispatcher::new(listener.busy());
    loop {
        // A signal sends the job `RunnerShutdown`; any other end of the
        // listener sends it a cancel request.
        let outcome = listen(&mut listener, &mut signals, &mut dispatcher).await;
        let drained = matches!(outcome, Ok(Listened::Drained));
        let (ended, stop) = match outcome {
            Ok(Listened::Restart) if close(&mut listener).await => continue,
            Ok(Listened::Restart) => return Exit::with(TERMINATED_ERROR),
            // No job runs after a drain or a retirement, so there the stop
            // reaches none.
            Ok(Listened::Stopped | Listened::Drained | Listened::Retired) => (None, Stop::Shutdown),
            Err(ended) => (Some(ended), Stop::Cancel),
        };
        let stopped_job = dispatcher.shutdown(stop).await.err();
        let ended = match (ended, stopped_job) {
            (ended, None) => ended,
            (None, Some(error)) => Some(error),
            (Some(ended), Some(error)) => {
                refuse(listener.output(), &error.to_string());
                Some(ended)
            }
        };
        let one_time_done = matches!(ended, Some(Ended::RunOnceDone));
        let code = finish(&mut listener, ended).await;
        return Exit {
            code,
            drained,
            removed: !one_time_done && !listener.owns_directory(),
            spent: one_time_done && code == SUCCESS,
        };
    }
}

/// The clean-up after `ended`, or after a shutdown.
async fn finish<O, P>(listener: &mut Listener<O, P>, ended: Option<Ended>) -> u8
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let mut code = ended.as_ref().map_or(SUCCESS, exit_code);
    // The other stops have written their own lines already.
    if let Some(
        ended @ (Ended::PollFailed(_)
        | Ended::Files(_)
        | Ended::MigratedSettings(_)
        | Ended::Output(_)
        | Ended::Job(_)),
    ) = &ended
    {
        code = refuse(listener.output(), &ended.to_string());
    }
    if ended.as_ref().is_none_or(Ended::deletes_session) && !close(listener).await {
        code = TERMINATED_ERROR;
    }
    let deletes =
        ended.as_ref().is_some_and(Ended::deletes_local_config) && listener.owns_directory();
    let dir = listener.store().dir().map(Path::to_path_buf);
    if let Some(dir) = dir.filter(|_| deletes)
        && !clean_up(listener.output(), &dir)
    {
        code = TERMINATED_ERROR;
    }
    code
}

/// Deletes the registration files in `dir`, with a line for each file.
fn clean_up<O: Output>(output: &mut O, dir: &Path) -> bool {
    let mut steps = Vec::new();
    let deleted = delete_local_config(dir, &mut |step| {
        steps.push(step);
        Ok(())
    });
    let written = steps
        .iter()
        .try_for_each(|step| output.line(&step.to_string()));
    match (deleted, written) {
        (Ok(()), Ok(())) => return true,
        (Err(error), _) => refuse(
            output,
            &format!("Failed to delete the local configuration: {error}"),
        ),
        (Ok(()), Err(error)) => refuse(output, &error.to_string()),
    };
    false
}

/// Deletes the session within [`CLOSE_LIMIT`]. A one-time registration
/// ignores a failure, since the server may have deleted it already. For a
/// registration that was replaced or removed the same holds, and the failure
/// is written as a plain line.
async fn close<O, P>(listener: &mut Listener<O, P>) -> bool
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let reason = match tokio::time::timeout(CLOSE_LIMIT, listener.close()).await {
        Ok(Ok(())) => return true,
        Ok(Err(error)) => error.to_string(),
        Err(_) => format!("no answer within {} seconds", CLOSE_LIMIT.as_secs()),
    };
    if listener.run_once() {
        return true;
    }
    if !listener.owns_directory() {
        let line = format!("The session of the removed registration was not deleted: {reason}");
        return listener.output().line(&line).is_ok();
    }
    refuse(
        listener.output(),
        &format!("Failed to delete the session: {reason}"),
    );
    false
}

/// Opens a session and handles messages until the listener stops (`Err`),
/// `signals` end it or the session is to be opened anew (`Ok`). A stop
/// interrupts the session and the poll, but a received message is handled
/// to its end within [`HANDLE_LIMIT`] of the stop. An acquired job starts
/// in its own task, and the next message is read while it runs.
///
/// A drain or a retirement interrupts the session and the poll too, but only
/// while no job runs; a received message is handled to its end. While a job
/// runs, the messages are read on, so the job can still be cancelled.
async fn listen<O, P>(
    listener: &mut Listener<O, P>,
    signals: &mut Signals,
    dispatcher: &mut Dispatcher,
) -> Result<Listened, Ended>
where
    O: Output + 'static,
    P: FnMut(Duration) -> Duration + Copy,
{
    if let Some(outcome) = open(listener, signals).await? {
        return Ok(outcome);
    }
    let mut throttle = AcquireThrottle::default();
    let mut restart_pending = false;
    loop {
        if let Some(listened) =
            before_read(dispatcher, listener.run_once(), restart_pending).await?
        {
            return Ok(listened);
        }
        let message = match receive_wanted(listener, signals, dispatcher).await? {
            ControlFlow::Continue(message) => message,
            ControlFlow::Break(outcome) => return Ok(outcome),
        };
        let shutdown = &mut signals.shutdown;
        let Some(next) = handled(listener, &message, &mut throttle, shutdown, dispatcher).await?
        else {
            return Ok(Listened::Stopped);
        };
        match next {
            Next::Listen => {}
            Next::Shutdown => return Err(Ended::Shutdown),
            Next::RunOnceDone => return Err(Ended::RunOnceDone),
            Next::RestartSession => restart_pending = true,
        }
    }
}

/// Opens a session and reports it; `Some` when `signals` end the listening
/// first.
async fn open<O, P>(
    listener: &mut Listener<O, P>,
    signals: &mut Signals,
) -> Result<Option<Listened>, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    tokio::select! {
        biased;
        () = turned(&mut signals.shutdown) => return Ok(Some(Listened::Stopped)),
        left = leaving(&mut signals.drain, &mut signals.retire) => return Ok(Some(left)),
        opened = listener.open() => opened?,
    }
    let version = listener.version().to_owned();
    let output = listener.output();
    output.line(&format!("Current runner version: '{version}'"))?;
    output.line("Listening for Jobs")?;
    Ok(None)
}

/// [`receive`] without the job requests a drain or a retirement leaves alone.
async fn receive_wanted<O, P>(
    listener: &mut Listener<O, P>,
    signals: &mut Signals,
    dispatcher: &mut Dispatcher,
) -> Result<ControlFlow<Listened, Message>, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    loop {
        let received = receive(listener, signals, dispatcher).await?;
        match &received {
            ControlFlow::Continue(message) if left_to_others(message, signals, dispatcher) => {
                listener.output().line(
                    "A job request was not taken: this registration ends after its running job.",
                )?;
            }
            _ => return Ok(received),
        }
    }
}

/// Whether `message` offers a job during a drain or a retirement while a job
/// runs. It is not acknowledged, since a new job would cancel the running
/// one.
fn left_to_others(message: &Message, signals: &Signals, dispatcher: &Dispatcher) -> bool {
    let leaving = *signals.drain.borrow() || *signals.retire.borrow();
    leaving && dispatcher.is_running() && job::is_job_request(message)
}

/// Handles `message` to its end within [`HANDLE_LIMIT`] of a stop and
/// starts the job it acquired in its own task; `None` when the limit ran
/// out first.
async fn handled<O, P>(
    listener: &mut Listener<O, P>,
    message: &Message,
    throttle: &mut AcquireThrottle,
    shutdown: &mut watch::Receiver<bool>,
    dispatcher: &mut Dispatcher,
) -> Result<Option<Next>, Ended>
where
    O: Output + 'static,
    P: FnMut(Duration) -> Duration + Copy,
{
    let next = tokio::select! {
        next = job::handle(listener, message, throttle, dispatcher) => next?,
        () = after_stop(shutdown) => return Ok(None),
    };
    if let Some(job) = dispatcher.take_acquired() {
        dispatcher.start(listener.job_inputs(), job);
    }
    dispatcher.release_unused();
    Ok(Some(next))
}

/// Before each read: a job that ended while a message was handled is
/// taken, and it ends a one-time registration; a pending restart goes ahead
/// once no job runs.
async fn before_read(
    dispatcher: &mut Dispatcher,
    run_once: bool,
    restart_pending: bool,
) -> Result<Option<Listened>, Ended> {
    if dispatcher.reap().await? && run_once {
        return Err(Ended::RunOnceDone);
    }
    Ok((restart_pending && !dispatcher.is_running()).then_some(Listened::Restart))
}

/// Reads the next message, or breaks when `signals` end the listening: a
/// shutdown at once, a drain or a retirement while no job runs. The end of
/// the job is taken while the read goes on; it ends a one-time registration.
async fn receive<O, P>(
    listener: &mut Listener<O, P>,
    signals: &mut Signals,
    dispatcher: &mut Dispatcher,
) -> Result<ControlFlow<Listened, Message>, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let run_once = listener.run_once();
    let next = listener.next_message();
    tokio::pin!(next);
    loop {
        tokio::select! {
            // In this order, so that no poll that could bring a job is sent
            // between the end of the last job and the end of a drain.
            biased;
            () = turned(&mut signals.shutdown) => {
                return Ok(ControlFlow::Break(Listened::Stopped));
            }
            left = leaving(&mut signals.drain, &mut signals.retire), if !dispatcher.is_running() => {
                return Ok(ControlFlow::Break(left));
            }
            message = &mut next => return Ok(ControlFlow::Continue(message?)),
            ended = dispatcher.ended() => {
                ended?;
                if run_once {
                    return Err(Ended::RunOnceDone);
                }
            }
        }
    }
}

/// Ends [`HANDLE_LIMIT`] after `shutdown` turns true.
async fn after_stop(shutdown: &mut watch::Receiver<bool>) {
    turned(shutdown).await;
    tokio::time::sleep(HANDLE_LIMIT).await;
}

/// Waits until no new job is to be taken, and tells which signal said so.
async fn leaving(
    drain: &mut watch::Receiver<bool>,
    retire: &mut watch::Receiver<bool>,
) -> Listened {
    tokio::select! {
        biased;
        () = turned(drain) => Listened::Drained,
        () = turned(retire) => Listened::Retired,
    }
}

/// Waits until `signal` turns true. Without a sender it never does.
pub(crate) async fn turned(signal: &mut watch::Receiver<bool>) {
    if signal.wait_for(|on| *on).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The exit code of a stop: a removed registration leaves the message loop,
/// and a deprovisioned registration, a shutdown request and a finished
/// one-time registration stop it, all with success.
fn exit_code(ended: &Ended) -> u8 {
    match ended {
        Ended::SessionConflict => SESSION_CONFLICT,
        Ended::RunnerNotFound | Ended::Deprovisioned | Ended::Shutdown | Ended::RunOnceDone => {
            SUCCESS
        }
        _ => TERMINATED_ERROR,
    }
}

#[cfg(test)]
#[path = "serve_tests.rs"]
pub(crate) mod tests;
