//! Each file gets a list of its own first, so the result does not depend on
//! the directory of the user who runs the tests.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{current_user, grants, outsider_of};
use crate::readers::other_reader;
use crate::test_service::TestService;

const USERS: &str = "S-1-5-32-545";

/// Changes the access list of `path` with the tool of the system.
fn change(path: &Path, arguments: &[&str]) {
    let changed = Command::new("icacls")
        .arg(path)
        .args(arguments)
        .output()
        .unwrap();
    assert!(changed.status.success(), "{changed:?}");
}

/// A file in `dir` that only its owner, the system, the administrators and
/// the network service may read.
fn secret(dir: &Path) -> PathBuf {
    let path = dir.join("secret");
    fs::write(&path, b"x").unwrap();
    change(&path, &["/inheritance:r"]);
    // The file keeps an entry for the user who made it.
    let user = std::env::var("USERNAME").unwrap();
    change(&path, &["/remove:g", &user]);
    change(
        &path,
        &[
            "/grant:r",
            "*S-1-3-4:F",
            "*S-1-5-18:F",
            "*S-1-5-32-544:F",
            "*S-1-5-20:R",
        ],
    );
    path
}

fn reader(path: &Path) -> Option<String> {
    let (owner, list) = grants(&File::open(path).unwrap()).unwrap();
    assert!(owner.starts_with("S-1-"), "{owner}");
    other_reader(&[&owner], list.as_deref())
}

#[test]
fn the_account_of_the_process_is_the_one_the_system_tool_names() {
    let told = Command::new("whoami").arg("/user").output().unwrap();
    let told = String::from_utf8_lossy(&told.stdout).into_owned();
    let user = current_user().unwrap();
    assert!(user.starts_with("S-1-5-"), "{user}");
    assert!(told.split_whitespace().any(|word| word == user), "{told}");
}

#[test]
fn a_new_file_of_the_user_is_open_to_no_account_but_the_own_ones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain");
    fs::write(&path, b"x").unwrap();
    let (owner, list) = grants(&File::open(&path).unwrap()).unwrap();
    let user = current_user().unwrap();
    assert_eq!(
        other_reader(&[&owner, &user], list.as_deref()),
        None,
        "{owner} {user} {list:?}"
    );
}

/// The access list of `path` as the tool of the system prints it.
fn listing(path: &Path) -> String {
    let listed = Command::new("icacls").arg(path).output().unwrap();
    String::from_utf8_lossy(&listed.stdout).into_owned()
}

#[test]
fn a_file_of_the_trusted_accounts_is_open_to_no_other_account() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret(dir.path());
    let read = grants(&File::open(&path).unwrap()).unwrap();
    assert_eq!(reader(&path), None, "{read:?} {}", listing(&path));
}

#[test]
fn a_file_written_in_a_directory_of_the_trusted_accounts_has_no_other_reader() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    fs::write(&plain, b"x").unwrap();
    println!("a new file:\n{}", listing(&plain));
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    println!("a new directory:\n{}", listing(&locked));
    change(&locked, &["/inheritance:r"]);
    println!("without the inherited entries:\n{}", listing(&locked));
    change(
        &locked,
        &[
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-20:(OI)(CI)M",
        ],
    );
    let user = std::env::var("USERNAME").unwrap();
    change(&locked, &["/remove:g", &user]);
    println!("the directory of the service:\n{}", listing(&locked));
    let path = locked.join("secret");
    fs::write(&path, b"x").unwrap();
    let read = grants(&File::open(&path).unwrap()).unwrap();
    println!("a file written in it:\n{}{read:?}", listing(&path));
    assert_eq!(reader(&path), None, "{read:?}");
}

#[test]
fn a_file_that_the_users_group_may_read_names_the_group() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret(dir.path());
    change(&path, &["/grant", "*S-1-5-32-545:R"]);
    assert_eq!(reader(&path).as_deref(), Some(USERS));
    assert_eq!(fs::read(&path).unwrap(), b"x");
}

#[test]
fn the_account_that_runs_the_service_may_read_and_no_other_one_beside_it() {
    let service = TestService::new("reader", r"NT AUTHORITY\LocalService");
    let dir = tempfile::tempdir().unwrap();
    let path = secret(dir.path());
    change(&path, &["/grant", "*S-1-5-19:R"]);
    let outsider = |service: &str| {
        let (owner, list) = grants(&File::open(&path).unwrap()).unwrap();
        outsider_of(service, &owner, list.as_deref()).unwrap()
    };
    assert_eq!(outsider(&service.name), None);
    assert_eq!(
        outsider("openrunner-test-missing").as_deref(),
        Some("S-1-5-19")
    );
    change(&path, &["/grant", "*S-1-5-32-545:R"]);
    assert_eq!(outsider(&service.name).as_deref(), Some(USERS));
}

#[test]
fn a_right_to_write_alone_opens_the_file_to_no_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret(dir.path());
    change(&path, &["/grant", "*S-1-5-32-545:(WD)"]);
    assert_eq!(reader(&path), None);
}

#[test]
fn a_denied_account_is_no_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret(dir.path());
    change(&path, &["/deny", "*S-1-5-32-546:R"]);
    assert_eq!(reader(&path), None);
}
