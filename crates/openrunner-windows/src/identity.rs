//! What tells a file or a directory from another one, and one content of it
//! from the next.

use std::fs::OpenOptions;
use std::io;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FileBasicInfo,
    GetFileInformationByHandle, GetFileInformationByHandleEx,
};

/// The file or directory behind a path, links followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The serial number of the volume.
    pub volume: u32,
    /// The number of the file on its volume.
    pub index: u64,
    pub size: u64,
    /// The time of the last change of the content, the name or the access
    /// list, in units of 100 ns.
    pub changed: i64,
}

/// What the system tells about `path`.
///
/// # Errors
///
/// The path cannot be opened or the system does not answer for it.
pub fn of(path: &Path) -> io::Result<Seen> {
    // No right to read the content is asked for, and the flag lets a
    // directory open too.
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut by_handle = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `by_handle` is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut by_handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut basic = FILE_BASIC_INFO::default();
    let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).map_err(io::Error::other)?;
    // SAFETY: the handle is open, and `basic` is writable and has the size
    // that is given.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            size,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Seen {
        volume: by_handle.dwVolumeSerialNumber,
        index: wide(by_handle.nFileIndexHigh, by_handle.nFileIndexLow),
        size: wide(by_handle.nFileSizeHigh, by_handle.nFileSizeLow),
        changed: basic.ChangeTime,
    })
}

fn wide(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

#[cfg(test)]
#[path = "identity_tests.rs"]
mod tests;
