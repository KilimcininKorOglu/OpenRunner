//! A stand-in Docker engine on a Unix socket: it writes scripted raw
//! answers and keeps the raw requests, so a test sees the exact bytes on
//! both sides.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// A Unix socket that answers each connection with the next scripted
/// answer and then closes it.
pub struct UnixScript {
    dir: PathBuf,
    path: PathBuf,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl UnixScript {
    /// Listens on a socket in a new directory under `/tmp`; a short path
    /// stays inside the `sun_path` limit on every system.
    #[must_use]
    pub fn start(answers: Vec<Vec<u8>>) -> Self {
        let dir = new_dir();
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).expect("bind the scripted socket");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn(answer(listener, answers, Arc::clone(&requests)));
        Self {
            dir,
            path,
            requests,
            task,
        }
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

async fn answer(listener: UnixListener, answers: Vec<Vec<u8>>, requests: Arc<Mutex<Vec<Vec<u8>>>>) {
    for answer in answers {
        let (mut stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                eprintln!("testkit: scripted socket accept failed: {error}");
                return;
            }
        };
        match read_request(&mut stream).await {
            Ok(request) => requests.lock().expect("requests lock").push(request),
            Err(error) => {
                eprintln!("testkit: reading a request failed: {error}");
                continue;
            }
        }
        // The client stops reading a long error body at its limit and
        // closes, so a failed write or shutdown is expected there.
        if stream.write_all(&answer).await.is_ok() {
            stream.shutdown().await.ok();
        }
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
