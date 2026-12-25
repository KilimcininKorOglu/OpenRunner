//! The processes of the system: their list, the end of one of them, and the
//! variables another one has.

use std::ffi::c_void;
use std::io;
use std::mem::{ManuallyDrop, size_of};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessWow64Information,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQueryEx};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS,
    PROCESS_BASIC_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, PROCESS_VM_READ, TerminateProcess,
};

use crate::environment;
use crate::tree::{Listed, ending_order, short_name};

/// Where a 64-bit process block holds the address of its parameters, and
/// where they hold the address of the environment block.
const PARAMETERS: usize = 0x20;
const ENVIRONMENT: usize = 0x80;
/// The same two places of a 32-bit process.
const NARROW_PARAMETERS: usize = 0x10;
const NARROW_ENVIRONMENT: usize = 0x48;

/// An open handle, closed when it is dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and nothing else closes it.
        unsafe { CloseHandle(self.0) };
    }
}

/// The running processes.
///
/// # Errors
///
/// The list could not be taken.
pub fn list() -> io::Result<Vec<Listed>> {
    // SAFETY: the call takes no pointer.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = Handle(snapshot);
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).map_err(io::Error::other)?,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: `entry` is writable and holds its own size.
    if unsafe { Process32FirstW(snapshot.0, &raw mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = Vec::new();
    loop {
        found.push(Listed {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            name: short_name(&entry.szExeFile),
        });
        // SAFETY: `entry` is writable and holds its own size.
        if unsafe { Process32NextW(snapshot.0, &raw mut entry) } == 0 {
            return Ok(found);
        }
    }
}

/// The ids of the process `root` and of every process below it, each one
/// after the ones it started. A process whose start time cannot be read is
/// left out.
///
/// # Errors
///
/// The processes could not be listed.
pub fn tree(root: u32) -> io::Result<Vec<u32>> {
    Ok(ending_order(root, &list()?, |pid| started(pid).ok()))
}

/// When the process `pid` started, by the clock of the system. A clock that
/// is set back can make a process older than the one that started it.
fn started(pid: u32) -> io::Result<u64> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: each of the four values is writable for one time.
    let read = unsafe {
        GetProcessTimes(
            process.0,
            &raw mut start,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime))
}

/// Ends the process `pid`, and no other one.
///
/// # Errors
///
/// The process could not be ended. A process that already ended is no
/// error.
pub fn end(pid: u32) -> io::Result<()> {
    let process = match open(pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION) {
        Ok(process) => process,
        // No process has this id.
        Err(error) if is(&error, ERROR_INVALID_PARAMETER) => return Ok(()),
        Err(error) => return Err(error),
    };
    // SAFETY: the handle is open with the right to end the process.
    if unsafe { TerminateProcess(process.0, u32::MAX) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if is(&error, ERROR_ACCESS_DENIED) && ended(&process) {
        return Ok(());
    }
    Err(error)
}

/// Holds the process `pid`: while the handle is open, no other process gets
/// its id, also after it ended.
///
/// # Errors
///
/// The process could not be opened.
pub fn hold(pid: u32) -> io::Result<OwnedHandle> {
    let process = ManuallyDrop::new(open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?);
    // SAFETY: the handle is open, and only the returned value closes it.
    Ok(unsafe { OwnedHandle::from_raw_handle(process.0) })
}

/// The value of the variable `name` of the process `pid`.
///
/// # Errors
///
/// The process could not be opened or its memory could not be read; both
/// hold for a process of another user.
pub fn variable(pid: u32, name: &str) -> io::Result<Option<String>> {
    let process = open(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
    let block = environment_block(&process)?;
    Ok(environment::value(&block, name))
}

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> io::Result<Handle> {
    // SAFETY: the call takes no pointer.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == i32::try_from(code).ok()
}

/// Whether the process has an exit code.
fn ended(process: &Handle) -> bool {
    let mut code = 0_u32;
    // SAFETY: `code` is writable for one exit code.
    let read = unsafe { GetExitCodeProcess(process.0, &raw mut code) };
    read != 0 && i32::try_from(code).ok() != Some(STILL_ACTIVE)
}

/// The environment block of `process`, from its start to the end of the
/// memory region it is in.
fn environment_block(process: &Handle) -> io::Result<Vec<u16>> {
    let start = environment_address(process)?;
    let mut region = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `region` is writable, and the call gets its size.
    let written = unsafe {
        VirtualQueryEx(
            process.0,
            ptr::with_exposed_provenance(start),
            &raw mut region,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written == 0 {
        return Err(io::Error::last_os_error());
    }
    let length = region
        .BaseAddress
        .addr()
        .checked_add(region.RegionSize)
        .and_then(|end| end.checked_sub(start))
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut bytes = vec![0_u8; length];
    read(process, start, &mut bytes)?;
    let (units, _) = bytes.as_chunks::<2>();
    Ok(units.iter().copied().map(u16::from_le_bytes).collect())
}

/// The address of the environment block in the memory of `process`.
fn environment_address(process: &Handle) -> io::Result<usize> {
    let narrow = narrow_block(process)?;
    if narrow != 0 {
        let parameters = read_narrow(process, narrow + NARROW_PARAMETERS)?;
        return read_narrow(process, parameters + NARROW_ENVIRONMENT);
    }
    let parameters = read_address(process, wide_block(process)? + PARAMETERS)?;
    read_address(process, parameters + ENVIRONMENT)
}

/// The address of the 32-bit process block of `process`, or 0 when it is a
/// 64-bit process.
fn narrow_block(process: &Handle) -> io::Result<usize> {
    let mut address = 0_usize;
    query(
        process,
        ProcessWow64Information,
        (&raw mut address).cast(),
        size_of::<usize>(),
    )?;
    Ok(address)
}

/// The address of the process block of `process`.
fn wide_block(process: &Handle) -> io::Result<usize> {
    let mut basic = PROCESS_BASIC_INFORMATION::default();
    query(
        process,
        ProcessBasicInformation,
        (&raw mut basic).cast(),
        size_of::<PROCESS_BASIC_INFORMATION>(),
    )?;
    Ok(basic.PebBaseAddress.addr())
}

/// Fills `into`, which is writable for `size` bytes, with the information
/// `class` of `process`.
fn query(process: &Handle, class: i32, into: *mut c_void, size: usize) -> io::Result<()> {
    let size = u32::try_from(size).map_err(io::Error::other)?;
    // SAFETY: the callers pass a value of the type `class` fills and its
    // size, and the call writes no more than that.
    let status =
        unsafe { NtQueryInformationProcess(process.0, class, into, size, ptr::null_mut()) };
    if status < 0 {
        return Err(io::Error::other(format!(
            "the process information {class} could not be read: status {status:#x}"
        )));
    }
    Ok(())
}

/// The address a 64-bit process holds at `address`.
fn read_address(process: &Handle, address: usize) -> io::Result<usize> {
    let mut bytes = [0_u8; size_of::<u64>()];
    read(process, address, &mut bytes)?;
    usize::try_from(u64::from_le_bytes(bytes)).map_err(io::Error::other)
}

/// The address a 32-bit process holds at `address`.
fn read_narrow(process: &Handle, address: usize) -> io::Result<usize> {
    let mut bytes = [0_u8; size_of::<u32>()];
    read(process, address, &mut bytes)?;
    usize::try_from(u32::from_le_bytes(bytes)).map_err(io::Error::other)
}

/// Fills `into` with the memory of `process` at `address`.
fn read(process: &Handle, address: usize, into: &mut [u8]) -> io::Result<()> {
    let mut count = 0_usize;
    // SAFETY: `into` is writable for its length and `count` for one number;
    // the address belongs to the other process, and the call checks it.
    let done = unsafe {
        ReadProcessMemory(
            process.0,
            ptr::with_exposed_provenance(address),
            into.as_mut_ptr().cast(),
            into.len(),
            &raw mut count,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    if count != into.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
