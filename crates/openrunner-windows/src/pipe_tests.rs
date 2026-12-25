use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::ErrorKind;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;

use super::{ACCESS, Unreached, open, open_with, reach};
use crate::readers::other_reader;
use crate::security::{current_user, grants};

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

/// `BU` is the group of the users, which holds every account of the machine.
#[tokio::test]
async fn a_client_refuses_a_pipe_that_an_untrusted_account_owns() {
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
