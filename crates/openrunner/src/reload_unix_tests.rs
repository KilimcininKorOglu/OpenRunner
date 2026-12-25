use super::*;

#[tokio::test(flavor = "current_thread")]
async fn only_the_owner_reaches_the_socket_and_its_file_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SOCKET);
    let socket = ControlSocket::bind(dir.path()).await.unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    drop(socket);
    assert!(!path.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn the_socket_of_a_crashed_process_is_replaced_and_no_other_file_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SOCKET);
    drop(UnixListener::bind(&path).unwrap());
    let first = ControlSocket::bind(dir.path()).await.unwrap();
    let second = ControlSocket::bind(dir.path()).await.map(drop);
    assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AddrInUse);
    assert!(UnixStream::connect(&path).await.is_ok());
    drop(first);
    fs::write(&path, "kept").unwrap();
    assert!(ControlSocket::bind(dir.path()).await.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
}
