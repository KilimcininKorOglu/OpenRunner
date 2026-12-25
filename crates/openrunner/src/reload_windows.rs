//! The named pipe that a serving process answers commands on.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::{Ready, ready};
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use openrunner_windows::pipe::{Unreached, reach};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};

use super::{ANSWER_LIMIT, RequestError, in_use};
use crate::update::hex_lower;

/// A client as the process sees it.
pub(super) type Client = NamedPipeServer;
/// The process as a command sees it.
pub(super) type Stream = NamedPipeClient;

/// The error of a pipe whose every end serves another client.
const BUSY: i32 = 231;

/// The wait before the next try to reach a busy pipe.
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// The name of the pipe for the data directory `dir`, written in the one
/// form that the system has for it.
fn name_of(dir: &Path) -> String {
    let hash = digest(&SHA256, dir.as_os_str().as_encoded_bytes());
    format!(r"\\.\pipe\openrunner-{}", hex_lower(&hash.as_ref()[..16]))
}

/// The name of the pipe for `data_dir`, however that directory is written.
fn name(data_dir: &Path) -> io::Result<OsString> {
    fs::canonicalize(data_dir).map(|dir| name_of(&dir).into())
}

/// Fails when another process serves `data_dir`. A directory that does not
/// exist yet is served by none.
pub(crate) fn check_free(data_dir: &Path) -> io::Result<()> {
    let name = match name(data_dir) {
        Ok(name) => name,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if openrunner_windows::pipe::exists(&name)? {
        return Err(taken(&name));
    }
    Ok(())
}

fn taken(name: &OsStr) -> io::Error {
    in_use(Path::new(name), "belongs to another running process")
}

/// The pipe a serving process answers on; it goes with the process.
pub(super) struct ControlSocket {
    name: OsString,
    /// The end that the next client reaches.
    next: NamedPipeServer,
}

impl ControlSocket {
    /// Fails when the name of the pipe is taken.
    pub(super) fn bind(data_dir: &Path) -> Ready<io::Result<Self>> {
        ready(Self::open(data_dir))
    }

    fn open(data_dir: &Path) -> io::Result<Self> {
        let name = name(data_dir)?;
        match openrunner_windows::pipe::open(&name, true) {
            Ok(next) => Ok(Self { name, next }),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Err(taken(&name)),
            Err(error) => Err(error),
        }
    }

    /// The next client. The end for the client after it exists before this
    /// one is handed on, so no client finds the name without a pipe.
    pub(super) async fn accept(&mut self) -> io::Result<Client> {
        self.next.connect().await?;
        match openrunner_windows::pipe::open(&self.name, false) {
            Ok(following) => Ok(mem::replace(&mut self.next, following)),
            Err(error) => {
                self.next.disconnect()?;
                Err(error)
            }
        }
    }
}

/// Reaches the process that serves `data_dir`, and waits while its pipe
/// serves other clients.
pub(super) async fn connect(data_dir: &Path) -> Result<Stream, RequestError> {
    let name = name(data_dir).map_err(|source| RequestError::NoProcess {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let free = async {
        loop {
            match reach(&name) {
                Err(Unreached::Closed(error)) if error.raw_os_error() == Some(BUSY) => {
                    tokio::time::sleep(BUSY_WAIT).await;
                }
                reached => return reached,
            }
        }
    };
    match tokio::time::timeout(ANSWER_LIMIT, free).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(Unreached::Closed(source))) => Err(RequestError::NoProcess {
            path: PathBuf::from(name),
            source,
        }),
        Ok(Err(Unreached::Untrusted(source))) => Err(RequestError::NoAnswer(source)),
        Err(_) => Err(RequestError::NoAnswer(io::ErrorKind::TimedOut.into())),
    }
}

#[cfg(test)]
#[path = "reload_windows_tests.rs"]
mod tests;
