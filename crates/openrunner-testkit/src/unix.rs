//! A stand-in Docker engine on a Unix socket: it writes scripted raw
//! answers and keeps the raw requests, so a test sees the exact bytes on
//! both sides.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// How long a switched connection waits for the client to close its side.
pub const SWITCH_WAIT: Duration = Duration::from_secs(5);

/// What the scripted socket writes on one connection.
#[derive(Debug, Clone)]
pub enum UnixAnswer {
    /// Written as it is; then the socket closes.
    Raw(Vec<u8>),
    /// A switched connection, as the engine answers an exec start: `head`
    /// is written, then the socket waits up to [`SWITCH_WAIT`] for the
    /// client to close its side and keeps what the client wrote, then
    /// writes `stream` and closes. With `together` the stream goes in the
    /// same write as the head, before the wait.
    Switch {
        head: Vec<u8>,
        stream: Vec<u8>,
        together: bool,
    },
    /// Written as it is; then the connection stays open until the socket
    /// is dropped, so a request whose answer is not complete never ends.
    /// The socket goes on to the next connection.
    Hold(Vec<u8>),
    /// Written after the wait; then the connection closes and the socket
    /// goes on to the next connection.
    Late(Vec<u8>, Duration),
}

/// What the client did on a switched connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    /// The bytes the client wrote after the switch.
    pub sent: Vec<u8>,
    /// Whether the client closed its side within [`SWITCH_WAIT`].
    pub closed: bool,
}

type Shared<T> = Arc<Mutex<Vec<T>>>;

/// A Unix socket that answers each connection with the next scripted
/// answer and then closes it.
pub struct UnixScript {
    dir: PathBuf,
    path: PathBuf,
    requests: Shared<Vec<u8>>,
    switched: Shared<Switched>,
    task: tokio::task::JoinHandle<()>,
}

impl UnixScript {
    /// Listens on a socket in a new directory under `/tmp`; a short path
    /// stays inside the `sun_path` limit on every system.
    #[must_use]
    pub fn start(answers: Vec<Vec<u8>>) -> Self {
        Self::start_with(answers.into_iter().map(UnixAnswer::Raw).collect())
    }

    /// As [`UnixScript::start`], with switched connections among the
    /// answers.
    #[must_use]
    pub fn start_with(answers: Vec<UnixAnswer>) -> Self {
        let dir = new_dir();
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).expect("bind the scripted socket");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let switched = Arc::new(Mutex::new(Vec::new()));
        let kept = Kept {
            requests: Arc::clone(&requests),
            switched: Arc::clone(&switched),
        };
        let task = tokio::spawn(answer(listener, answers, kept));
        Self {
            dir,
            path,
            requests,
            switched,
            task,
        }
    }

    /// What the client did on each switched connection, in order.
    #[must_use]
    pub fn switched(&self) -> Vec<Switched> {
        self.switched.lock().expect("switched lock").clone()
    }

    /// The socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Each request as it arrived: the head, the blank line and the body
    /// its `Content-Length` announced.
    #[must_use]
    pub fn requests(&self) -> Vec<Vec<u8>> {
        self.requests.lock().expect("requests lock").clone()
    }

    /// The request lines (`METHOD target`) without the version.
    #[must_use]
    pub fn request_lines(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|request| {
                let head = String::from_utf8_lossy(request);
                let line = head.split("\r\n").next().unwrap_or_default();
                line.rsplit_once(' ')
                    .map_or(line, |(start, _)| start)
                    .to_owned()
            })
            .collect()
    }
}

impl Drop for UnixScript {
    fn drop(&mut self) {
        self.task.abort();
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            eprintln!("testkit: removing {} failed: {error}", self.dir.display());
        }
    }
}

/// A new, empty directory under `/tmp` for a socket or a crafted path.
#[must_use]
pub fn new_dir() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(format!(
        "/tmp/openrunner-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).expect("create the socket directory");
    dir
}

/// What the socket keeps for the test.
struct Kept {
    requests: Shared<Vec<u8>>,
    switched: Shared<Switched>,
}

async fn answer(listener: UnixListener, answers: Vec<UnixAnswer>, kept: Kept) {
    // The held connections stay open until the task ends.
    let mut held = Vec::new();
    for answer in answers {
        let (mut stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                eprintln!("testkit: scripted socket accept failed: {error}");
                return;
            }
        };
        match read_request(&mut stream).await {
            Ok(request) => kept.requests.lock().expect("requests lock").push(request),
            Err(error) => {
                eprintln!("testkit: reading a request failed: {error}");
                continue;
            }
        }
        match answer {
            UnixAnswer::Raw(bytes) => write_and_close(&mut stream, &bytes).await,
            UnixAnswer::Switch {
                head,
                stream: output,
                together,
            } => {
                let switched = switch(&mut stream, head, &output, together).await;
                kept.switched.lock().expect("switched lock").push(switched);
            }
            UnixAnswer::Hold(bytes) => {
                stream
                    .write_all(&bytes)
                    .await
                    .expect("write the held answer");
                held.push(stream);
            }
            UnixAnswer::Late(bytes, wait) => {
                tokio::time::sleep(wait).await;
                write_and_close(&mut stream, &bytes).await;
            }
        }
    }
    // The socket refuses new connections, as it did before `Hold`, but the
    // held connections stay open.
    drop(listener);
    if !held.is_empty() {
        std::future::pending::<()>().await;
    }
}

/// Writes `bytes` and closes. The client stops reading a long error body at
/// its limit and closes, so a failed write or shutdown is expected there.
async fn write_and_close(stream: &mut UnixStream, bytes: &[u8]) {
    if stream.write_all(bytes).await.is_ok() {
        stream.shutdown().await.ok();
    }
}

async fn switch(
    stream: &mut UnixStream,
    mut head: Vec<u8>,
    output: &[u8],
    together: bool,
) -> Switched {
    if together {
        head.extend_from_slice(output);
    }
    stream.write_all(&head).await.expect("write the switch");
    let switched = client_input(stream).await;
    if !together {
        stream.write_all(output).await.expect("write the stream");
    }
    stream.shutdown().await.ok();
    switched
}

/// Reads what the client writes until it closes its side or
/// [`SWITCH_WAIT`] passes.
async fn client_input(stream: &mut UnixStream) -> Switched {
    let mut sent = Vec::new();
    let read = tokio::time::timeout(SWITCH_WAIT, stream.read_to_end(&mut sent)).await;
    Switched {
        sent,
        closed: matches!(read, Ok(Ok(_))),
    }
}

async fn read_request(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }
    let length = content_length(&request);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    request.extend_from_slice(&body);
    Ok(request)
}

fn content_length(head: &[u8]) -> usize {
    String::from_utf8_lossy(head)
        .split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().expect("a length"))
}
