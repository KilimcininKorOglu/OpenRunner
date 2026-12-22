//! The restart of a serving process on a newly installed binary: the process
//! watches the link it was started through and, once its registrations have
//! ended, replaces itself with the binary behind that link.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::cli;

/// The wait between two looks at the link.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The device and the inode of a file.
type FileId = (u64, u64);

/// The binary this process runs, as its link showed it at the start.
#[derive(Debug)]
pub struct Installed {
    link: PathBuf,
    file: FileId,
}

impl Installed {
    /// The binary behind `link` when this process runs it. A process started
    /// from another file is not replaced by what is installed at `link`.
    #[must_use]
    pub fn running(link: &Path) -> Option<Self> {
        let running = std::env::current_exe().and_then(|path| file_id(&path));
        Self::matching(link, running.ok()?)
    }

    fn matching(link: &Path, running: FileId) -> Option<Self> {
        let file = file_id(link).ok()?;
        (file == running).then(|| Self {
            link: link.to_path_buf(),
            file,
        })
    }

    /// Waits until another binary is behind the link: the link points to
    /// another file, or its file was replaced. A link that cannot be read
    /// shows no new binary, so the wait goes on.
    pub async fn replaced(&self) {
        loop {
            tokio::time::sleep(CHECK_INTERVAL).await;
            if file_id(&self.link).is_ok_and(|file| file != self.file) {
                return;
            }
        }
    }

    /// Replaces this process with `run` of the binary behind the link. The
    /// process id, the environment and the current directory stay. Returns
    /// only when that fails.
    #[must_use]
    pub fn restart(&self) -> io::Error {
        Command::new(&self.link).arg(cli::RUN).exec()
    }

    /// The link this process was started through.
    #[must_use]
    pub fn link(&self) -> &Path {
        &self.link
    }
}

/// The file behind `path`, links followed.
fn file_id(path: &Path) -> io::Result<FileId> {
    fs::metadata(path).map(|file| (file.dev(), file.ino()))
}

#[cfg(test)]
#[path = "restart_tests.rs"]
mod tests;
