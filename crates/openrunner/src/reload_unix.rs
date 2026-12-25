//! The socket file that a serving process answers commands on.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

use super::{RequestError, SOCKET, in_use};

/// A client as the process sees it.
pub(super) type Client = UnixStream;
/// The process as a command sees it.
pub(super) type Stream = UnixStream;

/// The socket a serving process answers on; its file goes with it.
pub(super) struct ControlSocket {
    listener: UnixListener,
    path: PathBuf,
}

impl ControlSocket {
    /// Fails when another process answers at the path or something other
    /// than a socket is there. A socket nobody answers is replaced.
    pub(super) async fn bind(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(SOCKET);
        if let Ok(file) = fs::symlink_metadata(&path) {
            if !file.file_type().is_socket() {
                return Err(in_use(&path, "is not a socket"));
            }
            match UnixStream::connect(&path).await {
                Ok(_) => return Err(in_use(&path, "belongs to another running process")),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(&path)?;
                }
                Err(error) => return Err(error),
            }
        }
        let listener = UnixListener::bind(&path)?;
        let socket = Self { listener, path };
        fs::set_permissions(&socket.path, Permissions::from_mode(0o600))?;
        Ok(socket)
    }

    /// The next client.
    pub(super) async fn accept(&mut self) -> io::Result<Client> {
        self.listener.accept().await.map(|(client, _)| client)
    }
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        // A file that stays is replaced by the next process.
        fs::remove_file(&self.path).ok();
    }
}

/// Reaches the process that serves `data_dir`.
pub(super) async fn connect(data_dir: &Path) -> Result<Stream, RequestError> {
    let path = data_dir.join(SOCKET);
    UnixStream::connect(&path)
        .await
        .map_err(|source| RequestError::NoProcess { path, source })
}

#[cfg(test)]
#[path = "reload_unix_tests.rs"]
mod tests;
