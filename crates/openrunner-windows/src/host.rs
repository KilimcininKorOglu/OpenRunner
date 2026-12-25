//! What this machine is called and which version of the system it runs.

use std::io;

use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::WindowsProgramming::{GetComputerNameW, MAX_COMPUTERNAME_LENGTH};

/// The name of this computer in its short form.
///
/// # Errors
///
/// The system does not answer.
pub fn computer_name() -> io::Result<String> {
    let mut name = [0_u16; MAX_COMPUTERNAME_LENGTH as usize + 1];
    let mut length = MAX_COMPUTERNAME_LENGTH + 1;
    // SAFETY: `name` is writable for `length` characters.
    let read = unsafe { GetComputerNameW(name.as_mut_ptr(), &raw mut length) };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(text(&name))
}

/// The version of the system as `<major>.<minor>.<build>`, with the name of
/// the service pack behind it when one is installed.
///
/// # Errors
///
/// The system does not answer.
pub fn version() -> io::Result<String> {
    let mut found = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>())
            .map_err(io::Error::other)?,
        ..OSVERSIONINFOW::default()
    };
    // SAFETY: `found` is writable and holds its own size.
    let status = unsafe { RtlGetVersion(&raw mut found) };
    if status < 0 {
        // SAFETY: the call takes no pointer.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(
            i32::try_from(code).map_err(io::Error::other)?,
        ));
    }
    let OSVERSIONINFOW {
        dwMajorVersion: major,
        dwMinorVersion: minor,
        dwBuildNumber: build,
        szCSDVersion: pack,
        ..
    } = found;
    let version = format!("{major}.{minor}.{build} {}", text(&pack));
    Ok(version.trim_end().to_owned())
}

/// The characters before the first zero.
fn text(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&units[..end.unwrap_or(units.len())])
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
