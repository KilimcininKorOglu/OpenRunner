//! The serving process below the service process of Windows.
//!
//! The service process starts this program with [`SERVE`] as its only
//! argument. It asks for the end by closing the standard input, which also
//! happens when it dies, and it starts the installed version again when the
//! exit code is [`RESTART`]. A service process stays the same over an update,
//! so these three must keep their meaning.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::AsHandle;
use std::path::Path;
use std::sync::OnceLock;

use tokio::sync::watch;

use crate::console::Console;
use crate::reload;

/// The only argument of the process.
pub const SERVE: &str = "--service-run";

/// The exit code of a process that wants to be started again.
pub const RESTART: u8 = 75;

/// Turns true when the service process asks for the end; empty in a process
/// that was started in another way.
static STOP: OnceLock<watch::Receiver<bool>> = OnceLock::new();

/// Follows the service process from now on.
///
/// # Errors
///
/// The standard input could not be read by a thread of its own.
pub fn begin() -> io::Result<()> {
    let mut input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
    // A program of a job that kept the output would keep the log open.
    openrunner_windows::console::keep_handles()?;
    let (stop, stopped) = watch::channel(false);
    std::thread::Builder::new()
        .name("service-stop".to_owned())
        .stack_size(64 * 1024)
        .spawn(move || {
            // Nothing is ever sent. An input that fails is gone as well.
            while input.read(&mut [0; 16]).is_ok_and(|count| count > 0) {}
            stop.send_replace(true);
        })?;
    STOP.get_or_init(|| stopped);
    Ok(())
}

/// Whether the service process started this one.
#[must_use]
pub fn is_hosted() -> bool {
    STOP.get().is_some()
}

/// Waits until the service process asks for the end; forever in a process
/// that it did not start.
pub async fn stopped() {
    if let Some(stop) = STOP.get()
        && stop.clone().wait_for(|stop| *stop).await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

/// Refuses to serve `data_dir` while another process serves it: the one of a
/// service process that died may still end its jobs. The service process
/// tries again later.
///
/// # Errors
///
/// Another process serves the directory, or that is not known.
pub fn check_free(data_dir: &Path) -> io::Result<()> {
    if is_hosted() {
        reload::check_free(data_dir)?;
    }
    Ok(())
}

/// The console of the process: what it writes goes to the log of the service.
#[must_use]
pub fn console() -> Console<io::Empty, impl Write, impl Write> {
    Console::new(
        io::empty(),
        Unfailing(io::stdout()),
        Unfailing(io::stderr()),
        None,
    )
}

/// An output whose reader may die. The process then has to end its jobs in
/// order, so a line that nobody can read is no reason to stop at once.
struct Unfailing<W>(W);

impl<W: Write> Write for Unfailing<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.0.write_all(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}
