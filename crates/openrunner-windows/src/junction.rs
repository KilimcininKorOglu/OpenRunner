//! A directory that leads to another one.
//!
//! A junction needs no privilege, and it can be pointed to another directory
//! in one step while a program that was started through it runs.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf, absolute};
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

/// The mark of the data of a junction.
const MOUNT_POINT: u32 = 0xA000_0003;

/// Points the junction `link` to the directory `target`. A link that does
/// not exist is made; its parent directory must exist.
///
/// # Errors
///
/// `link` is there and is no junction, `target` is not on a drive of this
/// machine, or the system refuses the change. What `link` leads to stays
/// then.
pub fn point(link: &Path, target: &Path) -> io::Result<()> {
    let data = data(target)?;
    match fs::symlink_metadata(link) {
        // The data would turn an empty directory into a junction.
        Ok(found) if !found.file_type().is_symlink() => Err(io::ErrorKind::AlreadyExists.into()),
        Ok(_) => set(link, &data),
        Err(error) if error.kind() == io::ErrorKind::NotFound => make(link, &data),
        Err(error) => Err(error),
    }
}

/// Makes the junction `link`. It gets its name last, so no empty directory
/// ever has it.
fn make(link: &Path, data: &[u8]) -> io::Result<()> {
    let mut name = link.as_os_str().to_owned();
    name.push(format!(".{}", std::process::id()));
    let next = PathBuf::from(name);
    fs::create_dir(&next)?;
    set(&next, data)
        .and_then(|()| fs::rename(&next, link))
        .inspect_err(|_| {
            // The first error is the one that tells why.
            let _ = fs::remove_dir(&next);
        })
}

fn set(link: &Path, data: &[u8]) -> io::Result<()> {
    let link = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)?;
    let size = u32::try_from(data.len()).map_err(io::Error::other)?;
    let mut returned = 0;
    // SAFETY: the handle is open, `data` is readable for `size` bytes, and
    // `returned` is writable. The call gives nothing back.
    let done = unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            size,
            ptr::null_mut(),
            0,
            &raw mut returned,
            ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The data of a junction to `target`: the mark, the length of the rest, the
/// places of the two names, and the names, each with a zero at its end. The
/// first name is the one that the system follows, the second is shown.
fn data(target: &Path) -> io::Result<Vec<u8>> {
    let target = absolute(target)?;
    let shown = target.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let shown = shown.strip_prefix(r"\\?\").unwrap_or(shown);
    if shown.as_bytes().get(1) != Some(&b':') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let followed = units(&format!(r"\??\{shown}"));
    let shown = units(shown);
    let length = |bytes: usize| u16::try_from(bytes).map_err(|_| io::ErrorKind::InvalidInput);
    let places = [
        0,
        length(followed.len())?,
        length(followed.len() + 2)?,
        length(shown.len())?,
    ];
    let rest = length(8 + followed.len() + 2 + shown.len() + 2)?;
    let mut data = MOUNT_POINT.to_le_bytes().to_vec();
    data.extend(rest.to_le_bytes());
    data.extend([0, 0]);
    data.extend(places.iter().flat_map(|place| place.to_le_bytes()));
    for name in [followed, shown] {
        data.extend(name);
        data.extend([0, 0]);
    }
    Ok(data)
}

fn units(text: &str) -> Vec<u8> {
    OsStr::new(text)
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(test)]
#[path = "junction_tests.rs"]
mod tests;
