use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use super::*;

/// Changes the access list of `path` with the tool of the system.
fn change(path: &Path, arguments: &[&str]) {
    let changed = Command::new("icacls")
        .arg(path)
        .args(arguments)
        .output()
        .unwrap();
    assert!(changed.status.success(), "{changed:?}");
}

#[test]
fn files_may_be_added_to_a_directory_of_the_user() {
    let dir = tempfile::tempdir().unwrap();
    may_add_files(dir.path()).unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_directory_that_denies_new_files_is_refused_and_stays_empty() {
    let dir = tempfile::tempdir().unwrap();
    let closed = dir.path().join("closed");
    fs::create_dir(&closed).unwrap();
    let user = std::env::var("USERNAME").unwrap();
    change(&closed, &["/deny", &format!("{user}:(WD)")]);
    let error = may_add_files(&closed).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(fs::read_dir(&closed).unwrap().count(), 0);
    assert_eq!(
        fs::write(closed.join("file"), b"x").unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
}

#[test]
fn a_missing_directory_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let error = may_add_files(&dir.path().join("missing")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
}
