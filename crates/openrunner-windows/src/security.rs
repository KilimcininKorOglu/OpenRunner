//! The owner and the access list of an open file or pipe.

use std::ffi::c_void;
use std::io;
use std::mem::offset_of;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::readers::Grant;

/// The entry types that allow and that deny rights to one account.
const ALLOWS: u8 = 0;
const DENIES: u8 = 1;
/// The mark of an entry that is only handed on.
const INHERIT_ONLY: u8 = 8;

/// Memory that the system allocated, freed when it is dropped.
pub(crate) struct Local(pub(crate) *mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the system allocated the memory and nothing else frees it.
        unsafe { LocalFree(self.0) };
    }
}

/// The owner of `file` and the entries of its access list that allow
/// rights, `None` when the file has no list. An entry that denies rights is
/// left out.
///
/// # Errors
///
/// The security information could not be read, or the list has an entry of
/// a type that is neither a plain allow nor a plain deny.
pub fn grants(file: &impl AsHandle) -> io::Result<(String, Option<Vec<Grant>>)> {
    let mut owner: PSID = ptr::null_mut();
    let mut list: *mut ACL = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the handle is open, and the three pointers are writable. The
    // owner and the list point into the descriptor that the call allocates.
    let failed = unsafe {
        GetSecurityInfo(
            file.as_handle().as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut list,
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    if failed != 0 {
        return Err(io::Error::from_raw_os_error(failed.cast_signed()));
    }
    let _descriptor = Local(descriptor);
    let owner = text(owner)?;
    if list.is_null() {
        return Ok((owner, None));
    }
    // SAFETY: the list is not null and lives as long as the descriptor.
    let count = unsafe { (*list).AceCount };
    let mut found = Vec::new();
    for index in 0..u32::from(count) {
        found.extend(grant(list, index)?);
    }
    Ok((owner, Some(found)))
}

/// The entry `index` of `list` when it allows rights.
fn grant(list: *const ACL, index: u32) -> io::Result<Option<Grant>> {
    let mut entry: *mut c_void = ptr::null_mut();
    // SAFETY: the list is valid and `entry` is writable.
    if unsafe { GetAce(list, index, &raw mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: every entry starts with a header.
    let header = unsafe { entry.cast::<ACE_HEADER>().read_unaligned() };
    match header.AceType {
        ALLOWS => {}
        DENIES => return Ok(None),
        other => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("an access list entry of type {other}"),
            ));
        }
    }
    let bytes = entry.cast::<u8>();
    let rights = bytes
        .wrapping_add(offset_of!(ACCESS_ALLOWED_ACE, Mask))
        .cast::<[u8; 4]>();
    // SAFETY: an entry of this type has the rights after its header.
    let rights = u32::from_ne_bytes(unsafe { rights.read() });
    // The account of an entry of this type starts at this field.
    let account = bytes.wrapping_add(offset_of!(ACCESS_ALLOWED_ACE, SidStart));
    Ok(Some(Grant {
        account: text(account.cast())?,
        rights,
        inherit_only: header.AceFlags & INHERIT_ONLY != 0,
    }))
}

/// An open handle of the system, closed when it is dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and nothing else closes it.
        unsafe { CloseHandle(self.0) };
    }
}

/// The account that runs this process, as its security identifier in text
/// form.
///
/// # Errors
///
/// The system does not tell the account of the process.
pub fn current_user() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the call takes nothing and only names the own process.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: the handle of the own process is always valid, and `token` is
    // writable.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    // The answer is a small record and the identifier it points to, which is
    // at most 68 bytes long. The buffer has the alignment of the record.
    let mut answer = [0_u64; 32];
    let size = u32::try_from(size_of_val(&answer)).map_err(io::Error::other)?;
    let mut filled = 0;
    // SAFETY: the token is open, the buffer is writable and has the size
    // that is given, and `filled` is writable.
    let read = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            answer.as_mut_ptr().cast(),
            size,
            &raw mut filled,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call filled the buffer with a record of this type.
    let user = unsafe { answer.as_ptr().cast::<TOKEN_USER>().read() };
    // The identifier points into `answer`, which is still alive.
    text(user.User.Sid)
}

/// The security identifier `account` in text form.
fn text(account: PSID) -> io::Result<String> {
    let mut wide: *mut u16 = ptr::null_mut();
    // SAFETY: the identifier is valid and `wide` is writable.
    if unsafe { ConvertSidToStringSidW(account, &raw mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _wide = Local(wide.cast());
    let mut length = 0;
    // SAFETY: the text ends with a zero, and the loop stops there.
    while unsafe { wide.wrapping_add(length).read() } != 0 {
        length += 1;
    }
    // SAFETY: the text has `length` units before its zero.
    let units = unsafe { std::slice::from_raw_parts(wide, length) };
    Ok(String::from_utf16_lossy(units))
}

#[cfg(test)]
#[path = "security_tests.rs"]
mod tests;
