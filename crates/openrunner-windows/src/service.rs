//! What a service needs from the service manager and the event log.

use std::ffi::{OsStr, c_void};
use std::io;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR,
};
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW,
    RegisterServiceCtrlHandlerExW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_ACCEPT_PRESHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_PRESHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_QUERY_CONFIG, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows_sys::core::PWSTR;

use crate::host::computer_name;
use crate::readers::full_name;
use crate::security::{identifier, read_text};

/// The name of the service on every machine.
pub const SERVICE: &str = "openrunner";

/// The source of the entries in the event log.
const SOURCE: &str = "OpenRunner";

/// The number of an entry; its text says everything.
const ENTRY: u32 = 1;

/// What the service does from its start to its end. It returns whether it
/// ended as it should.
pub type Work = Box<dyn FnOnce() -> bool + Send>;

/// The work of the service until the manager starts it.
static WORK: Mutex<Option<Work>> = Mutex::new(None);

/// Asks the work to end.
static STOP: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Where the state of the service is told.
static STATUS: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// The longest wait for the end of the work that the manager is told, in
/// milliseconds.
static STOP_LIMIT: OnceLock<u32> = OnceLock::new();

/// Does `work` as a service. A stop of the service and the shutdown of the
/// machine call `stop`, and the work has `limit` milliseconds to end then.
/// Gives the work back when this process was not started as a service.
///
/// # Errors
///
/// The service manager could not be reached.
pub fn run(work: Work, stop: Box<dyn Fn() + Send + Sync>, limit: u32) -> io::Result<Option<Work>> {
    *WORK.lock().unwrap_or_else(PoisonError::into_inner) = Some(work);
    STOP.get_or_init(|| stop);
    STOP_LIMIT.get_or_init(|| limit);
    // The name counts only in a process with several services.
    let mut name = [0_u16];
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table ends with an empty entry and lives until the call
    // returns, which is after the service has stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0 {
        return Ok(None);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT.cast_signed()) {
        return Ok(take_work());
    }
    Err(error)
}

fn take_work() -> Option<Work> {
    WORK.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// The service from its start to its end, on a thread of the manager.
unsafe extern "system" fn main(_count: u32, _arguments: *mut PWSTR) {
    let name = [0_u16];
    // SAFETY: the name ends with a zero, and `control` lives as long as the
    // process and takes no context.
    let status =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), ptr::null()) };
    STATUS.store(status, Ordering::Release);
    tell(SERVICE_RUNNING, NO_ERROR);
    let ended_well = take_work().is_some_and(|work| work());
    let error = if ended_well {
        NO_ERROR
    } else {
        ERROR_SERVICE_SPECIFIC_ERROR
    };
    tell(SERVICE_STOPPED, error);
}

/// Takes what the manager asks of the service.
unsafe extern "system" fn control(
    asked: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match asked {
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN => {
            tell(SERVICE_STOP_PENDING, NO_ERROR);
            if let Some(stop) = STOP.get() {
                stop();
            }
            NO_ERROR
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// Tells the manager the state of the service and the error it ended with.
/// Nothing can be done when that fails: the manager then takes the end of the
/// process as the end.
fn tell(state: u32, error: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: error,
        // Counts only with the error of a service.
        dwServiceSpecificExitCode: 1,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING {
            STOP_LIMIT.get().copied().unwrap_or_default()
        } else {
            0
        },
    };
    // SAFETY: the handle comes from the manager and is never closed, and the
    // record lives until the call returns.
    unsafe { SetServiceStatus(STATUS.load(Ordering::Acquire), &raw const status) };
}

/// Writes `text` as an error to the event log of the machine.
///
/// # Errors
///
/// The event log could not be opened or written.
pub fn log_error(text: &str) -> io::Result<()> {
    let [source, text] = [SOURCE, text].map(|text| {
        let units = OsStr::new(text).encode_wide().filter(|unit| *unit != 0);
        units.chain(once(0)).collect::<Vec<u16>>()
    });
    // SAFETY: the name ends with a zero.
    let log = unsafe { RegisterEventSourceW(ptr::null(), source.as_ptr()) };
    if log.is_null() {
        return Err(io::Error::last_os_error());
    }
    let texts = [text.as_ptr()];
    // SAFETY: the log is open, and the one text ends with a zero and lives
    // until the call returns.
    let written = unsafe {
        ReportEventW(
            log,
            EVENTLOG_ERROR_TYPE,
            0,
            ENTRY,
            ptr::null_mut(),
            1,
            0,
            texts.as_ptr(),
            ptr::null(),
        )
    };
    let failed = (written == 0).then(io::Error::last_os_error);
    // SAFETY: the log is open and is not used after this.
    unsafe { DeregisterEventSource(log) };
    failed.map_or(Ok(()), Err)
}

/// An open handle of the service manager, closed when it is dropped.
struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and nothing else closes it.
        unsafe { CloseServiceHandle(self.0) };
    }
}

impl Handle {
    fn new(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

/// The account that runs the service `name`, as its security identifier in
/// text form. `None` when the machine has no such service or the system
/// itself runs it. Only an administrator can make a service or change its
/// account.
///
/// # Errors
///
/// The service manager does not tell the account, or the machine does not
/// know it.
pub fn account_of(name: &str) -> io::Result<Option<String>> {
    let Some(service) = open(name)? else {
        return Ok(None);
    };
    let account = start_name(&service)?;
    full_name(&account, &computer_name()?)
        .map(|account| identifier(&account))
        .transpose()
}

/// Opens the service `name` to read its settings; `None` when there is none.
fn open(name: &str) -> io::Result<Option<Handle>> {
    let name: Vec<u16> = name.encode_utf16().chain(once(0)).collect();
    // SAFETY: the call takes no text, which stands for this machine.
    let manager = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    let manager = Handle::new(manager)?;
    // SAFETY: the manager is open and the name ends with a zero.
    let service = unsafe { OpenServiceW(manager.0, name.as_ptr(), SERVICE_QUERY_CONFIG) };
    match Handle::new(service) {
        Ok(service) => Ok(Some(service)),
        Err(error) if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST.cast_signed()) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The name of the account in the settings of `service`.
fn start_name(service: &Handle) -> io::Result<String> {
    // The settings of a service take at most 8 KiB. The buffer has the
    // alignment of the record.
    let mut answer = [0_u64; 1024];
    let size = u32::try_from(size_of_val(&answer)).map_err(io::Error::other)?;
    let mut needed = 0;
    // SAFETY: the service is open, the buffer is writable and has the size
    // that is given, and `needed` is writable.
    let read = unsafe {
        QueryServiceConfigW(service.0, answer.as_mut_ptr().cast(), size, &raw mut needed)
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call filled the buffer with a record of this type.
    let settings = unsafe { answer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>().read() };
    if settings.lpServiceStartName.is_null() {
        return Err(io::Error::other("the service has no account"));
    }
    // SAFETY: the text ends with a zero and lies in `answer`, which is still
    // alive.
    Ok(unsafe { read_text(settings.lpServiceStartName) })
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
