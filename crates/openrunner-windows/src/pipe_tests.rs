use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{ACCESS, Unreached, check_owner, exists, open, open_with, reach};
use crate::readers::other_reader;
use crate::security::{current_user, grants};
use crate::test_service::TestService;

/// A name that no other test and no other run of the tests uses.
fn name(test: &str) -> String {
    format!(r"\\.\pipe\openrunner-test-{}-{test}", std::process::id())
}

#[tokio::test]
async fn a_second_first_pipe_on_a_name_is_refused_and_the_first_still_answers() {
    let name = name("first");
    let mut server = open(OsStr::new(&name), true).unwrap();
    let second = open(OsStr::new(&name), true).map(drop);
    assert_eq!(second.unwrap_err().kind(), ErrorKind::PermissionDenied);
    let mut client = ClientOptions::new().open(&name).unwrap();
    server.connect().await.unwrap();
    client.write_all(b"ask").await.unwrap();
    let mut asked = [0; 3];
    server.read_exact(&mut asked).await.unwrap();
    assert_eq!(&asked, b"ask");
}

#[tokio::test]
async fn a_further_pipe_on_the_name_serves_the_next_client() {
    let name = name("next");
    let first = open(OsStr::new(&name), true).unwrap();
    let _one = ClientOptions::new().open(&name).unwrap();
    first.connect().await.unwrap();
    let next = open(OsStr::new(&name), false).unwrap();
    let mut two = ClientOptions::new().open(&name).unwrap();
    next.connect().await.unwrap();
    drop(next);
    let mut rest = Vec::new();
    two.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, b"");
}

/// Turns on the privilege that lets this process name any account as the owner
/// of a new pipe. The administrators hold it, but it is off when a process
/// starts, unless its parent turned it on.
fn allow_any_owner() {
    let mut token = ptr::null_mut();
    // SAFETY: the call takes nothing and only names the own process.
    let process = unsafe { GetCurrentProcess() };
    let rights = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
    // SAFETY: the handle of the own process is always valid, and `token` is
    // writable.
    let opened = unsafe { OpenProcessToken(process, rights, &raw mut token) };
    assert_ne!(opened, 0, "{}", io::Error::last_os_error());
    // SAFETY: the handle is open and nothing else closes it.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut wanted = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        ..Default::default()
    };
    wanted.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    let luid = &raw mut wanted.Privileges[0].Luid;
    // SAFETY: the name ends with a zero, and `luid` is writable.
    let known = unsafe { LookupPrivilegeValueW(ptr::null(), SE_RESTORE_NAME, luid) };
    assert_ne!(known, 0, "{}", io::Error::last_os_error());
    // SAFETY: the token is open, `wanted` holds the one privilege that it
    // counts, and no old state is asked for.
    let changed = unsafe {
        AdjustTokenPrivileges(
            token.as_raw_handle(),
            0,
            &raw const wanted,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    // The call also succeeds when the account does not hold the privilege;
    // only the last error tells.
    let error = io::Error::last_os_error();
    assert!(changed != 0 && error.raw_os_error() == Some(0), "{error}");
}

/// `BU` is the group of the users, which holds every account of the machine.
#[tokio::test]
async fn a_client_refuses_a_pipe_that_an_untrusted_account_owns() {
    allow_any_owner();
    let name = name("stranger");
    let mut server = open_with(OsStr::new(&name), true, &format!("O:BU{ACCESS}")).unwrap();
    let refused = reach(OsStr::new(&name)).map(drop);
    assert!(
        matches!(&refused, Err(Unreached::Untrusted(error))
            if error.kind() == ErrorKind::PermissionDenied
                && error.to_string().ends_with("S-1-5-32-545")),
        "{refused:?}"
    );
    server.connect().await.unwrap();
    let mut sent = Vec::new();
    server.read_to_end(&mut sent).await.unwrap();
    assert_eq!(sent, b"");
}

#[tokio::test]
async fn a_client_takes_a_pipe_of_the_account_that_runs_the_service() {
    allow_any_owner();
    let service = TestService::new("pipe", r"NT AUTHORITY\LocalService");
    let name = name("service");
    let _server = open_with(OsStr::new(&name), true, &format!("O:LS{ACCESS}")).unwrap();
    let client = ClientOptions::new().open(&name).unwrap();
    check_owner(&service.name, &client).unwrap();
    let refused = check_owner("openrunner-test-missing", &client).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
    assert!(refused.to_string().ends_with("S-1-5-19"), "{refused}");
}

#[tokio::test]
async fn a_pipe_is_seen_without_a_client_and_also_while_it_serves_one() {
    let name = name("seen");
    assert!(!exists(OsStr::new(&name)).unwrap());
    let mut server = open(OsStr::new(&name), true).unwrap();
    assert!(exists(OsStr::new(&name)).unwrap());
    let _client = ClientOptions::new().open(&name).unwrap();
    server.connect().await.unwrap();
    assert!(exists(OsStr::new(&name)).unwrap());
    server.write_all(b"x").await.unwrap();
}

#[tokio::test]
async fn a_client_reaches_the_pipe_of_its_own_account() {
    let name = name("own");
    let _server = open(OsStr::new(&name), true).unwrap();
    reach(OsStr::new(&name)).unwrap();
}

#[tokio::test]
async fn only_the_owner_the_system_and_the_administrators_reach_the_pipe() {
    let name = name("access");
    let _server = open(OsStr::new(&name), true).unwrap();
    let client = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .unwrap();
    let (owner, list) = grants(&client).unwrap();
    let user = current_user().unwrap();
    assert_eq!(other_reader(&[&owner, &user], list.as_deref()), None);
    let mut accounts: Vec<String> = list
        .unwrap()
        .into_iter()
        .map(|grant| grant.account)
        .collect();
    accounts.sort();
    assert_eq!(accounts, ["S-1-3-4", "S-1-5-18", "S-1-5-32-544"]);
}
