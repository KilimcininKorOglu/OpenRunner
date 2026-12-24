//! What this process may do in a directory.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS};

/// Asks the system for the right to make files in the directory `dir`, and
/// makes none.
///
/// # Errors
///
/// The directory does not exist or the process does not have the right.
pub fn may_add_files(dir: &Path) -> io::Result<()> {
    // The flag lets a directory open.
    OpenOptions::new()
        .access_mode(FILE_ADD_FILE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .map(drop)
}

#[cfg(test)]
#[path = "dirs_tests.rs"]
mod tests;
