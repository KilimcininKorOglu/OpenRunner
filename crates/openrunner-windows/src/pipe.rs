//! The named pipe that a serving process answers commands on.

use std::ffi::OsStr;
use std::io;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

use crate::security::{Local, grants, is_own};
use crate::service::SERVICE;

/// The access list of the pipe: the system, the administrators and the
/// account that owns the pipe get every right, and nobody else gets one.
const ACCESS: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)";

/// Opens one end of the pipe `name` for a client of this machine. With
/// `first`, the open fails when the name already has a pipe.
///
/// # Errors
///
/// The pipe could not be made, or `first` is set and the name is taken.
pub fn open(name: &OsStr, first: bool) -> io::Result<NamedPipeServer> {
    open_with(name, first, ACCESS)
}

/// Whether any process has a pipe with the name `name`. The pipe sees no
/// client.
///
/// # Errors
///
/// The system did not tell.
pub fn exists(name: &OsStr) -> io::Result<bool> {
    let name: Vec<u16> = name.encode_wide().chain(once(0)).collect();
    // SAFETY: the name ends with a zero and lives until the call returns.
    if unsafe { WaitNamedPipeW(name.as_ptr(), 1) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.kind() {
        io::ErrorKind::NotFound => Ok(false),
        // Every end of the pipe serves another client.
        io::ErrorKind::TimedOut => Ok(true),
        _ => Err(error),
    }
}

/// Why a client has no pipe to talk to.
#[derive(Debug)]
pub enum Unreached {
    /// The pipe could not be opened.
    Closed(io::Error),
    /// The pipe is open, but nothing shows that a trusted account made it.
    Untrusted(io::Error),
}

/// Opens the pipe `name` as a client. Any account can take a free name, so
/// the pipe counts only when its owner is the account of this process or one
/// that manages the machine and the service.
///
/// # Errors
///
/// The pipe could not be opened, or its owner is not trusted or not known.
pub fn reach(name: &OsStr) -> Result<NamedPipeClient, Unreached> {
    let client = ClientOptions::new().open(name).map_err(Unreached::Closed)?;
    check_owner(SERVICE, &client).map_err(Unreached::Untrusted)?;
    Ok(client)
}

/// Fails when the pipe of `client` belongs to an account that is not trusted
/// beside the one of the service `service`.
fn check_owner(service: &str, client: &NamedPipeClient) -> io::Result<()> {
    let (owner, _) = grants(client)?;
    if is_own(service, &owner)? {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("another account made the pipe: {owner}"),
    ))
}

/// Opens one end of the pipe `name` with the security descriptor `access`.
fn open_with(name: &OsStr, first: bool, access: &str) -> io::Result<NamedPipeServer> {
    let access: Vec<u16> = OsStr::new(access).encode_wide().chain(once(0)).collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the text ends with a zero, and the call writes the address of
    // the descriptor that it allocates to a writable pointer.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            access.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let descriptor = Local(descriptor);
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: the attributes and the descriptor that they point to live
    // until the call returns.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
    }
}

#[cfg(test)]
#[path = "pipe_tests.rs"]
mod tests;
