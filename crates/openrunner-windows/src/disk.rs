//! The free space of a disk.

use std::io;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

/// The bytes that the user of this process can still write on the disk of the
/// directory `dir`.
///
/// # Errors
///
/// The directory does not exist, its name holds a zero, or the system does
/// not answer for it.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let name: Vec<u16> = dir.as_os_str().encode_wide().chain(once(0)).collect();
    if name.iter().filter(|unit| **unit == 0).count() != 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut free = 0;
    // SAFETY: `name` ends with a zero and `free` is writable; the two other
    // answers are not asked for.
    let read = unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &raw mut free, null_mut(), null_mut()) };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

#[cfg(test)]
#[path = "disk_tests.rs"]
mod tests;
