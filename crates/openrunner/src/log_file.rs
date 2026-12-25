//! A log file that never fills the disk: when it is full, it becomes the one
//! old copy and a new file starts.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The size after which a new file starts, in bytes.
pub const LIMIT: u64 = 10 * 1024 * 1024;

pub struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    limit: u64,
}

impl LogFile {
    /// Opens the file `path` for more lines, with its directory, and makes
    /// both when they are missing.
    ///
    /// # Errors
    ///
    /// The directory or the file could not be made or opened.
    pub fn open(path: &Path, limit: u64) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = appended(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path: path.to_path_buf(),
            file,
            size,
            limit,
        })
    }

    /// Writes `line`, which has its line end. A full file becomes the old
    /// copy first. When that fails, the line still goes to the full file.
    ///
    /// # Errors
    ///
    /// The line could not be written.
    pub fn write(&mut self, line: &[u8]) -> io::Result<()> {
        let length = line.len() as u64;
        if self.size > 0
            && self.size + length > self.limit
            && fs::rename(&self.path, old_copy(&self.path)).is_ok()
        {
            self.file = appended(&self.path)?;
            self.size = 0;
        }
        self.file.write_all(line)?;
        self.size += length;
        Ok(())
    }
}

fn appended(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// The path of the old copy of the log `path`.
fn old_copy(path: &Path) -> PathBuf {
    path.with_extension("old.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_full_log_becomes_the_one_old_copy() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("logs").join("service.log");
        let mut log = LogFile::open(&path, 10).unwrap();
        for line in ["one..\n", "two\n", "three\n", "four..\n"] {
            log.write(line.as_bytes()).unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "four..\n");
        let dir = path.parent().unwrap();
        assert_eq!(names(dir), ["service.log", "service.old.log"]);
        let old = fs::read_to_string(dir.join("service.old.log")).unwrap();
        assert_eq!(old, "three\n");
    }

    #[test]
    fn a_log_goes_on_after_a_new_start_and_counts_what_it_holds() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("service.log");
        LogFile::open(&path, 10).unwrap().write(b"first\n").unwrap();
        let mut log = LogFile::open(&path, 10).unwrap();
        log.write(b"two\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\ntwo\n");
        log.write(b"x\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "x\n");
    }

    #[test]
    fn a_line_over_the_limit_is_kept_whole() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("service.log");
        let mut log = LogFile::open(&path, 4).unwrap();
        log.write(b"longer than that\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "longer than that\n");
        assert_eq!(names(root.path()), ["service.log"]);
    }
}
