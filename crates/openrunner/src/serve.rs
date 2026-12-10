//! `openrunner run`: one broker listener for each registration, in one
//! process (`Runner.RunAsync`). The official runner serves one registration
//! per process; here each registration ends on its own, and the process
//! ends when all of them have.

use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::broker::Message;
use openrunner_protocol::vss;
use reqwest::Client;
use tokio::sync::watch;
use tokio::task::LocalSet;

use crate::command::Terminal;
use crate::config_store::ConfigStore;
use crate::dispatch::Dispatcher;
use crate::job::{self, Next, Stop};
use crate::listener::{Ended, Host, Listener, Output};
use crate::registration::{Registration, RegistrationError};
use crate::remove::delete_local_config;
use crate::retries::AcquireThrottle;

/// `Constants.Runner.ReturnCode.Success`.
pub const SUCCESS: u8 = 0;
/// `Constants.Runner.ReturnCode.TerminatedError`.
pub const TERMINATED_ERROR: u8 = 1;
/// `Constants.Runner.ReturnCode.SessionConflict`.
pub const SESSION_CONFLICT: u8 = 5;

/// The longest time a session delete may take at shutdown, token request
/// included; the delete request alone has the same limit
/// (`BrokerMessageListener.cs:252`).
pub const CLOSE_LIMIT: Duration = Duration::from_secs(30);

/// After a stop, a message in hand gets this long to finish: an acknowledge
/// and an acquire, not the job, which the stop ends and waits for
/// without a limit (`JobDispatcher.ShutdownAsync`).
pub const HANDLE_LIMIT: Duration = Duration::from_secs(30);

/// A registration to serve. One that cannot be read is reported and the
/// others are served.
pub struct Served {
    pub name: String,
    pub registration: Result<Registration, RegistrationError>,
    /// Where its files live: a directory, or memory for a JIT config.
    pub store: ConfigStore,
}

/// The lines of one registration on the shared terminal, each with the
/// registration name in front. Control characters are escaped, so one
/// write is one line whatever text the server sent.
pub struct Named<T> {
    name: String,
    terminal: Rc<RefCell<T>>,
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
        let line = format!("[{}] {}\n", one_line(&self.name), one_line(text));
        self.terminal.borrow_mut().write(&line)
    }

    fn error(&mut self, text: &str) -> io::Result<()> {
        let line = format!("[{}] {}", one_line(&self.name), one_line(text));
        self.terminal.borrow_mut().write_error(&line)
    }
}

/// `text` with each control character written as its escape; other
/// characters, backslashes included, stay as they are.
fn one_line(text: &str) -> String {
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

/// Serves every registration until each one ends or `shutdown` turns true;
/// returns the exit code of the first registration that failed, else
/// success. Runner server calls retry as `policy` says.
pub async fn serve_all<T, P>(
    served: Vec<Served>,
    client: &Client,
    policy: vss::Policy,
    host: &Host,
    terminal: Rc<RefCell<T>>,
    shutdown: &watch::Receiver<bool>,
    pause: P,
) -> u8
where
    T: Terminal + 'static,
    P: FnMut(Duration) -> Duration + Copy + 'static,
{
    let local = LocalSet::new();
    let mut tasks = Vec::new();
    for Served {
        name,
        registration,
        store,
    } in served
    {
        let named = |name| Named {
            name,
            terminal: Rc::clone(&terminal),
        };
        let mut setup_output = named(name.clone());
        let output = named(name);
        let listener = registration
            .map_err(|error| error.to_string())
            .and_then(|registration| {
                Listener::new(
                    client.clone(),
                    policy,
                    &registration,
                    store,
                    host.clone(),
                    output,
                    pause,
                )
                .map_err(|error| error.to_string())
            });
        let task = match listener {
            Ok(listener) => local.spawn_local(serve(listener, shutdown.clone())),
            Err(reason) => local.spawn_local(async move { refuse(&mut setup_output, &reason) }),
        };
        tasks.push(task);
    }
    local
        .run_until(async move {
            let mut code = SUCCESS;
            for task in tasks {
                // A listener that panicked has failed.
                let ended = task.await.unwrap_or(TERMINATED_ERROR);
                if code == SUCCESS {
                    code = ended;
                }
            }
            code
        })
        .await
}

/// Writes `reason` as an error line. Standard error is the last channel
/// left, so a failed write is not reported anywhere else; the exit code
/// reports the failure either way.
fn refuse<O: Output>(output: &mut O, reason: &str) -> u8 {
    match output.error(reason) {
        Ok(()) | Err(_) => TERMINATED_ERROR,
    }
}

/// How a listening ended without a stop of the listener.
#[derive(Debug, PartialEq, Eq)]
enum Listened {
    /// `shutdown` turned true.
    Stopped,
    /// `RunnerConfigurationRefreshed`: the session is deleted and `RunAsync`
    /// runs again (`Runner.cs:884-918`).
    Restart,
}

/// Listens until the listener stops or `shutdown` turns true, then deletes
/// the session and, when the stop calls for it, the files in the
/// registration directory, as the `finally` of `Runner.RunAsync` does
/// (`Runner.cs:852-881`). After a config refresh the session is deleted and
/// a new one opened; a failed delete stops the runner, as the exception out
/// of the `finally` does.
///
/// The job of the registration runs in a task of its own on the current
/// `LocalSet`. Before the session is deleted, a running job is told to stop
/// and awaited without a time limit (`JobDispatcher.ShutdownAsync`,
/// `Runner.cs:855-858`): a signal sends it `RunnerShutdown`, any other end
/// `CancelRequest`.
pub async fn serve<O, P>(mut listener: Listener<O, P>, mut shutdown: watch::Receiver<bool>) -> u8
where
    O: Output + 'static,
    P: FnMut(Duration) -> Duration + Copy,
{
    let mut dispatcher = Dispatcher::new(listener.busy());
    loop {
        // A signal sends the job `RunnerShutdown`; any other end of the
        // listener sends it `CancelRequest` (`JobDispatcher.cs:626-640`).
        let (ended, stop) = match listen(&mut listener, &mut shutdown, &mut dispatcher).await {
            Ok(Listened::Restart) if close(&mut listener).await => continue,
            Ok(Listened::Restart) => return TERMINATED_ERROR,
            Ok(Listened::Stopped) => (None, Stop::Shutdown),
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
        return finish(&mut listener, ended).await;
    }
}

/// The `finally` of `Runner.RunAsync` after `ended`, or after a shutdown.
async fn finish<O, P>(listener: &mut Listener<O, P>, ended: Option<Ended>) -> u8
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let mut code = ended.as_ref().map_or(SUCCESS, exit_code);
    // The other stops have written their own lines already.
    if let Some(
        ended @ (Ended::PollFailed(_) | Ended::Files(_) | Ended::Output(_) | Ended::Job(_)),
    ) = &ended
    {
        code = refuse(listener.output(), &ended.to_string());
    }
    if ended.as_ref().is_none_or(Ended::deletes_session) && !close(listener).await {
        code = TERMINATED_ERROR;
    }
    let deletes = ended.as_ref().is_some_and(Ended::deletes_local_config);
    let dir = listener.store().dir().map(Path::to_path_buf);
    if let Some(dir) = dir.filter(|_| deletes)
        && !clean_up(listener.output(), &dir)
    {
        code = TERMINATED_ERROR;
    }
    code
}

/// `DeleteLocalRunnerConfig` on `dir`, with a line for each file.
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

/// Deletes the session within [`CLOSE_LIMIT`]. A one-time runner ignores a
/// failure, since the server may have deleted the runner already
/// (`Runner.cs:867-872`).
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
    refuse(
        listener.output(),
        &format!("Failed to delete the session: {reason}"),
    );
    false
}

/// Opens a session and handles messages until the listener stops (`Err`),
/// `shutdown` turns true or the session is to be opened anew (`Ok`). A stop
/// interrupts the session and the poll, but a received message is handled
/// to its end within [`HANDLE_LIMIT`] of the stop. An acquired job starts
/// in its own task, and the next message is read while it runs.
async fn listen<O, P>(
    listener: &mut Listener<O, P>,
    shutdown: &mut watch::Receiver<bool>,
    dispatcher: &mut Dispatcher,
) -> Result<Listened, Ended>
where
    O: Output + 'static,
    P: FnMut(Duration) -> Duration + Copy,
{
    tokio::select! {
        () = stopped(shutdown) => return Ok(Listened::Stopped),
        opened = listener.open() => opened?,
    }
    let version = listener.version().to_owned();
    let output = listener.output();
    output.line(&format!("Current runner version: '{version}'"))?;
    output.line("Listening for Jobs")?;
    let mut throttle = AcquireThrottle::default();
    let mut restart_pending = false;
    loop {
        if let Some(listened) =
            before_read(dispatcher, listener.run_once(), restart_pending).await?
        {
            return Ok(listened);
        }
        let Some(message) = receive(listener, shutdown, dispatcher).await? else {
            return Ok(Listened::Stopped);
        };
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
    Ok(Some(next))
}

/// Before each read: a job that ended while a message was handled is
/// taken, and it ends a one-time runner; a pending restart goes ahead once
/// no job runs (`Runner.cs:517-524`, `:568-602`).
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

/// Reads the next message; `None` when `shutdown` turned true. The end of
/// the job is taken while the read goes on; it ends a one-time runner
/// (`Runner.cs:568-602`).
async fn receive<O, P>(
    listener: &mut Listener<O, P>,
    shutdown: &mut watch::Receiver<bool>,
    dispatcher: &mut Dispatcher,
) -> Result<Option<Message>, Ended>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let run_once = listener.run_once();
    let next = listener.next_message();
    tokio::pin!(next);
    loop {
        tokio::select! {
            () = stopped(shutdown) => return Ok(None),
            message = &mut next => return Ok(Some(message?)),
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
    stopped(shutdown).await;
    tokio::time::sleep(HANDLE_LIMIT).await;
}

/// Waits until `shutdown` turns true. Without a sender no shutdown can come.
async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    if shutdown.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The exit code of a stop: a removed runner leaves the message loop, and a
/// deprovisioned runner, a shutdown request and a finished one-time runner
/// stop it, all with success (`Runner.cs:477-485`, `:602`, `:783-790`,
/// `:823-829`, `:894-899`).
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
mod tests;
