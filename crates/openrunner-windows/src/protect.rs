//! Data that only this computer can read again.

use std::io;
use std::ptr;

use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};

use crate::security::Local;

const EMPTY: CRYPT_INTEGER_BLOB = CRYPT_INTEGER_BLOB {
    cbData: 0,
    pbData: ptr::null_mut(),
};

/// Encrypts `plain` with a key of this computer. Every account of the
/// computer can decrypt it, so the access list of the file still decides who
/// reads the data.
///
/// # Errors
///
/// The system could not encrypt the data.
pub fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(plain)?;
    let mut output = EMPTY;
    // SAFETY: `input` describes `plain`, which the call only reads, `output`
    // is writable, and the parameters that are null are optional.
    let done = unsafe {
        CryptProtectData(
            &raw const input,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output,
        )
    };
    answer(done, output)
}

/// Decrypts what [`protect`] made on this computer.
///
/// # Errors
///
/// `sealed` was not made on this computer, or is damaged.
pub fn unprotect(sealed: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(sealed)?;
    let mut output = EMPTY;
    // SAFETY: `input` describes `sealed`, which the call only reads, `output`
    // is writable, and the parameters that are null are optional.
    let done = unsafe {
        CryptUnprotectData(
            &raw const input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output,
        )
    };
    answer(done, output)
}

fn blob(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(io::Error::other)?,
        pbData: data.as_ptr().cast_mut(),
    })
}

/// A copy of what a call that answered `done` put into `output`.
fn answer(done: i32, output: CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    let memory = Local(output.pbData.cast());
    if memory.0.is_null() {
        return Ok(Vec::new());
    }
    let length = usize::try_from(output.cbData).map_err(io::Error::other)?;
    // SAFETY: the call allocated `cbData` bytes at `pbData`, and they are
    // freed only after the copy.
    Ok(unsafe { std::slice::from_raw_parts(output.pbData, length) }.to_vec())
}

#[cfg(test)]
#[path = "protect_tests.rs"]
mod tests;
