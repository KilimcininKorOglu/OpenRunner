//! What this process may do in a directory.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{FILE_DIRECTORY_FILE, FILE_OPEN, NtCreateFile};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, RtlNtStatusToDosError, UNICODE_STRING};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// Asks the system for the right to make files in the directory `dir`, and
/// makes none.
///
/// The answer is the one that a write of a file gets: a privilege to restore
/// files, which only an open for a backup uses, does not count.
///
/// # Errors
///
/// The directory does not exist or the process does not have the right.
pub fn may_add_files(dir: &Path) -> io::Result<()> {
    // The flag lets a directory open, and no right is asked for here, so
    // this open only finds the directory.
    let found = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    let name = UNICODE_STRING {
        Length: 0,
        MaximumLength: 0,
        Buffer: ptr::null_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: u32::try_from(size_of::<OBJECT_ATTRIBUTES>()).map_err(io::Error::other)?,
        RootDirectory: found.as_raw_handle(),
        ObjectName: &raw const name,
        Attributes: 0,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut opened: HANDLE = ptr::null_mut();
    let mut block = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer leads to a value that lives until the call
    // returns, and the empty name opens the directory of `found` again
    // without the intent of a backup.
    let status = unsafe {
        NtCreateFile(
            &raw mut opened,
            FILE_ADD_FILE,
            &raw const attributes,
            &raw mut block,
            ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: the call takes no pointer.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(
            i32::try_from(code).map_err(io::Error::other)?,
        ));
    }
    // SAFETY: the call above opened the handle and nothing else closes it.
    unsafe { CloseHandle(opened) };
    Ok(())
}

#[cfg(test)]
#[path = "dirs_tests.rs"]
mod tests;
