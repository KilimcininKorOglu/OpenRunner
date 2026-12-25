use std::fs;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

#[test]
fn a_directory_has_one_pipe_name_however_it_is_written() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("Data");
    fs::create_dir(&dir).unwrap();
    let plain = name(&dir).unwrap();
    assert_eq!(name(&root.path().join("data")).unwrap(), plain);
    assert_eq!(name(&dir.join(".")).unwrap(), plain);
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    assert_ne!(name(&other).unwrap(), plain);
    assert!(plain.to_string_lossy().starts_with(r"\\.\pipe\openrunner-"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_process_on_a_directory_is_refused_and_the_first_still_answers() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = ControlSocket::bind(dir.path()).await.unwrap();
    let second = ControlSocket::bind(dir.path()).await.map(drop);
    assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    let mut command = connect(dir.path()).await.unwrap();
    let mut client = first.accept().await.unwrap();
    command.write_all(b"ask").await.unwrap();
    let mut asked = [0; 3];
    client.read_exact(&mut asked).await.unwrap();
    assert_eq!(&asked, b"ask");
}

#[tokio::test(flavor = "current_thread")]
async fn a_long_answer_arrives_whole_and_ends_when_the_process_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let mut socket = ControlSocket::bind(dir.path()).await.unwrap();
    let mut command = connect(dir.path()).await.unwrap();
    let mut client = socket.accept().await.unwrap();
    let answer = vec![b'a'; 64 * 1024];
    let (written, read) = tokio::join!(
        async {
            let written = client.write_all(&answer).await;
            drop(client);
            written
        },
        async {
            let mut read = Vec::new();
            command.read_to_end(&mut read).await.map(|_| read)
        }
    );
    written.unwrap();
    assert_eq!(read.unwrap(), answer);
}

#[tokio::test(flavor = "current_thread")]
async fn two_commands_at_once_are_both_served() {
    let dir = tempfile::tempdir().unwrap();
    let mut socket = ControlSocket::bind(dir.path()).await.unwrap();
    let serve = async {
        for _ in 0..2 {
            let mut client = socket.accept().await.unwrap();
            client.write_all(b"ok").await.unwrap();
        }
    };
    let ask = async {
        let mut command = connect(dir.path()).await.unwrap();
        let mut answer = Vec::new();
        command.read_to_end(&mut answer).await.unwrap();
        answer
    };
    let ((), one, two) = tokio::join!(serve, ask, ask_again(dir.path()));
    assert_eq!((one.as_slice(), two.as_slice()), (&b"ok"[..], &b"ok"[..]));
}

async fn ask_again(data_dir: &Path) -> Vec<u8> {
    let mut command = connect(data_dir).await.unwrap();
    let mut answer = Vec::new();
    command.read_to_end(&mut answer).await.unwrap();
    answer
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_that_leaves_before_its_turn_does_not_keep_the_next_one_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut socket = ControlSocket::bind(dir.path()).await.unwrap();
    drop(connect(dir.path()).await.unwrap());
    // The one that left may cost an error, but only one.
    let left = socket.accept().await.map(drop);
    let mut command = connect(dir.path()).await.unwrap();
    let mut client = socket.accept().await.unwrap();
    client.write_all(b"ok").await.unwrap();
    drop(client);
    let mut answer = Vec::new();
    command.read_to_end(&mut answer).await.unwrap();
    assert_eq!(answer, b"ok", "after {left:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_directory_without_a_process_has_no_one_to_reach() {
    let dir = tempfile::tempdir().unwrap();
    let reached = connect(dir.path()).await.map(drop);
    assert!(
        matches!(reached, Err(RequestError::NoProcess { .. })),
        "{reached:?}"
    );
}
