use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::point;

/// Two directories with a file `v` that names them, and the path of a link.
fn versions() -> (tempfile::TempDir, [PathBuf; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["one", "two", "current"].map(|name| dir.path().join(name));
    for path in &paths[..2] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("v"), path.file_name().unwrap().as_encoded_bytes()).unwrap();
    }
    (dir, paths)
}

fn read(link: &Path) -> String {
    fs::read_to_string(link.join("v")).unwrap()
}

#[test]
fn a_junction_is_made_and_then_led_to_another_directory() {
    let (dir, [one, two, link]) = versions();
    point(&link, &one).unwrap();
    assert_eq!(read(&link), "one");
    assert_eq!(fs::read_link(&link).unwrap(), one);
    point(&link, &two).unwrap();
    assert_eq!(read(&link), "two");
    assert_eq!(fs::read_link(&link).unwrap(), two);
    assert_eq!(read(&one), "one");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn a_junction_changes_while_a_program_that_was_started_through_it_runs() {
    let (_dir, [one, two, link]) = versions();
    let system = std::env::var("SystemRoot").unwrap();
    fs::copy(format!(r"{system}\System32\cmd.exe"), one.join("p.exe")).unwrap();
    point(&link, &one).unwrap();
    // It waits for the input that this test holds.
    let mut program = Command::new(link.join("p.exe"))
        .args(["/D", "/C", "set /p line="])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let changed = point(&link, &two);
    let ended = program.try_wait();
    drop(program.stdin.take());
    program.wait().unwrap();
    changed.unwrap();
    assert!(ended.unwrap().is_none());
    assert_eq!(read(&link), "two");
}

/// An empty directory would become a junction without a word.
#[test]
fn a_directory_and_a_file_are_no_junction_and_stay() {
    let (dir, [one, _, link]) = versions();
    fs::create_dir(&link).unwrap();
    let file = dir.path().join("file");
    fs::write(&file, "text").unwrap();
    for path in [&link, &file] {
        assert_eq!(
            point(path, &one).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
    }
    assert_eq!(fs::read_dir(&link).unwrap().count(), 0);
    assert!(fs::symlink_metadata(&link).unwrap().is_dir());
    assert_eq!(fs::read_to_string(&file).unwrap(), "text");
}

#[test]
fn a_target_on_another_machine_is_refused_and_the_link_stays() {
    let (_dir, [one, _, link]) = versions();
    point(&link, &one).unwrap();
    for target in [r"\\server\share\two", r"\\?\UNC\server\share"] {
        let refused = point(&link, Path::new(target)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::InvalidInput, "{target}");
    }
    assert_eq!(read(&link), "one");
}
