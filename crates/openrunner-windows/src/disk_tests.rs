use std::io::ErrorKind;
use std::path::Path;

use super::*;

#[test]
fn a_directory_has_the_free_space_of_its_disk() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    assert!(free_bytes(dir.path()).unwrap() > 0);
    assert!(free_bytes(&nested).unwrap() > 0);
}

#[test]
fn a_missing_directory_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let error = free_bytes(&dir.path().join("missing").join("deeper")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[test]
fn a_name_with_a_zero_is_refused() {
    let error = free_bytes(Path::new("C:\\a\0b")).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}
