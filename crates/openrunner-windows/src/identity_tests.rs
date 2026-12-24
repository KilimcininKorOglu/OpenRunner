use std::fs;

use super::of;

#[test]
fn a_file_keeps_its_place_and_shows_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, b"12345").unwrap();
    let first = of(&path).unwrap();
    let again = of(&path).unwrap();
    assert_eq!(first, again);
    assert_eq!(first.size, 5);
}

#[test]
fn two_files_of_one_directory_differ_in_their_number_only() {
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (dir.path().join("one"), dir.path().join("two"));
    fs::write(&one, b"x").unwrap();
    fs::write(&two, b"x").unwrap();
    let (one, two) = (of(&one).unwrap(), of(&two).unwrap());
    assert_eq!(one.volume, two.volume);
    assert_ne!(one.index, two.index);
}

#[test]
fn a_file_that_replaces_another_one_has_another_number() {
    let dir = tempfile::tempdir().unwrap();
    let (path, new) = (dir.path().join("file"), dir.path().join("new"));
    fs::write(&path, b"old").unwrap();
    let old = of(&path).unwrap();
    fs::write(&new, b"new").unwrap();
    fs::rename(&new, &path).unwrap();
    let replaced = of(&path).unwrap();
    assert_ne!(old.index, replaced.index);
    assert_eq!(fs::read(&path).unwrap(), b"new");
}

#[test]
fn new_content_of_the_same_size_moves_the_time_of_the_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, b"one").unwrap();
    let before = of(&path).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(&path, b"two").unwrap();
    let after = of(&path).unwrap();
    assert_eq!(before.index, after.index);
    assert_eq!(before.size, after.size);
    assert!(after.changed > before.changed, "{before:?} {after:?}");
}

#[test]
fn a_directory_has_an_identity_and_a_missing_path_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let seen = of(dir.path()).unwrap();
    assert_ne!(seen.index, 0);
    let missing = of(&dir.path().join("missing")).unwrap_err();
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
}
