use std::fs;
use std::path::Path;
use std::process::Command;

use super::*;

const PLAIN: &[u8] = b"{\"modulus\": \"AQID\"}";

/// The version, the provider, the key and the flags at the start of the
/// encrypted data. The key and the flags tell the computer from an account.
const HEADER: usize = 44;

/// Lets the system class for protected data run `method` for the computer on
/// `data`, and gives the answer.
fn system_class(dir: &Path, method: &str, data: &[u8]) -> Vec<u8> {
    let (input, output) = (dir.join("input"), dir.join("output"));
    fs::write(&input, data).unwrap();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.Security; \
         $data = [IO.File]::ReadAllBytes('{}'); \
         $answer = [Security.Cryptography.ProtectedData]::{method}($data, $null, 'LocalMachine'); \
         [IO.File]::WriteAllBytes('{}', $answer)",
        input.display(),
        output.display()
    );
    let ran = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    fs::read(output).unwrap()
}

#[test]
fn the_system_class_reads_what_is_protected_here() {
    let dir = tempfile::tempdir().unwrap();
    let sealed = protect(PLAIN).unwrap();
    assert_eq!(system_class(dir.path(), "Unprotect", &sealed), PLAIN);
}

#[test]
fn data_that_the_system_class_protected_for_the_computer_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let sealed = system_class(dir.path(), "Protect", PLAIN);
    assert_eq!(unprotect(&sealed).unwrap(), PLAIN);
}

/// A service must read what an administrator wrote, so the key belongs to
/// the computer and not to the account.
#[test]
fn the_key_belongs_to_the_computer() {
    let dir = tempfile::tempdir().unwrap();
    let expected = system_class(dir.path(), "Protect", PLAIN);
    let sealed = protect(PLAIN).unwrap();
    assert_eq!(sealed[..HEADER], expected[..HEADER]);
}

#[test]
fn data_that_is_not_protected_is_refused() {
    for data in [PLAIN, b""] {
        assert!(unprotect(data).is_err(), "{data:?}");
    }
}
