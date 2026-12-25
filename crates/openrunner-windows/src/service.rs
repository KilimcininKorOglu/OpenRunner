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
    ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR,
};
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_PRESHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_PRESHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_RUNNING, SERVICE_STATUS, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows_sys::core::PWSTR;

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

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
