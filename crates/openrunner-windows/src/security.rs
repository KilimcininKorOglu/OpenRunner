//! The owner and the access list of an open file or pipe.

use std::ffi::c_void;
use std::io;
use std::iter::once;
use std::mem::offset_of;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
    LookupAccountNameW, OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::readers::{Grant, is_trusted, other_reader};
use crate::service::{SERVICE, account_of};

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

/// The first account that `grants` lets read a file of `owner` and that is
/// neither the owner, nor the account of this process, nor the one of the
/// service, nor one that manages the machine.
///
/// # Errors
///
/// The system does not tell one of these accounts.
pub fn outsider(owner: &str, grants: Option<&[Grant]>) -> io::Result<Option<String>> {
    outsider_of(SERVICE, owner, grants)
}

/// `outsider` with the service `service`.
fn outsider_of(service: &str, owner: &str, grants: Option<&[Grant]>) -> io::Result<Option<String>> {
    let user = current_user()?;
    let found = other_reader(&[owner, &user], grants);
    if found.is_none() {
        return Ok(None);
    }
    Ok(match account_of(service)? {
        Some(account) => other_reader(&[owner, &user, &account], grants),
        None => found,
    })
}

/// Whether `account` is the one of this process, the one of the service
/// `service` or one that manages the machine.
///
/// # Errors
///
/// The system does not tell one of these accounts.
pub(crate) fn is_own(service: &str, account: &str) -> io::Result<bool> {
    if is_trusted(&[&current_user()?], account) {
        return Ok(true);
    }
    Ok(account_of(service)?.as_deref() == Some(account))
}

/// The security identifier of the account with the name `name`, in text form.
///
/// # Errors
///
/// The machine knows no such account.
pub(crate) fn identifier(name: &str) -> io::Result<String> {
    let name: Vec<u16> = name.encode_utf16().chain(once(0)).collect();
    // An identifier is at most 68 bytes long, the name of a domain at most
    // 255 characters.
    let mut account = [0_u32; 17];
    let mut domain = [0_u16; 256];
    let mut account_size = u32::try_from(size_of_val(&account)).map_err(io::Error::other)?;
    let mut domain_size = u32::try_from(domain.len()).map_err(io::Error::other)?;
    let mut kind = 0;
    // SAFETY: the name ends with a zero, both buffers are writable and have
    // the sizes that are given, and the last pointer is writable.
    let found = unsafe {
        LookupAccountNameW(
            ptr::null(),
            name.as_ptr(),
            account.as_mut_ptr().cast(),
            &raw mut account_size,
            domain.as_mut_ptr(),
            &raw mut domain_size,
            &raw mut kind,
        )
    };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    text(account.as_mut_ptr().cast())
}

/// The security identifier `account` in text form.
fn text(account: PSID) -> io::Result<String> {
    let mut wide: *mut u16 = ptr::null_mut();
    // SAFETY: the identifier is valid and `wide` is writable.
    if unsafe { ConvertSidToStringSidW(account, &raw mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _wide = Local(wide.cast());
    // SAFETY: the system wrote a text that ends with a zero.
    Ok(unsafe { read_text(wide) })
}

/// The text at `wide`.
///
/// # Safety
///
/// `wide` leads to a text that ends with a zero.
pub(crate) unsafe fn read_text(wide: *const u16) -> String {
    let mut length = 0;
    // SAFETY: the text ends with a zero, and the loop stops there.
    while unsafe { wide.wrapping_add(length).read() } != 0 {
        length += 1;
    }
    // SAFETY: the text has `length` units before its zero.
    let units = unsafe { std::slice::from_raw_parts(wide, length) };
    String::from_utf16_lossy(units)
}

#[cfg(test)]
#[path = "security_tests.rs"]
mod tests;
