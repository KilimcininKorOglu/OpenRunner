//! `docker logs --details {id}` (`DockerCommandManager.cs:274-277`) as the
//! docker CLI runs it (`cli/command/container/logs.go`): an inspect of the
//! container, the logs request for the id the engine named, and the answer
//! copied as it is for a container with a TTY, split into its streams as
//! moby's `stdcopy.StdCopy` splits it otherwise.

use reqwest::{Method, Response};

use super::{ContainerId, Output, Place, boolean, error_text, mismatch, text};
use crate::daemon::{ANSWER_LIMIT, Daemon, DaemonError};
use crate::jsonmessage::{Kind, PullError, Reader, field, first_value, object};

/// The output stream a part of the container's log belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// The first line of the panic the CLI ends with when the inspect answer
/// has no `Config` (`logs.go:77` dereferences it), measured. The CLI also
/// prints the goroutine trace, which changes from run to run; `OpenRunner`
/// prints the first line alone (deviation, not runner behaviour).
const NIL_CONFIG_PANIC: &[u8] =
    b"panic: runtime error: invalid memory address or nil pointer dereference";

/// The exit code of a Go program that ends with a panic.
const PANIC_CODE: i32 = 2;

/// The length of a `stdcopy` frame header: the stream type, three unused
/// bytes and the payload size as a big-endian `uint32`.
const HEADER: usize = 8;

/// `docker logs --details {id}`. The runner logs each line of both output
/// streams as it comes (`ContainerOperationProvider.cs:135`, `:251`,
/// `:341`), so each part of the container's log goes to `out` with its
/// stream as the CLI writes it; the returned [`Output`] holds the CLI's own
/// error text and the exit code, and its stdout stays empty.
///
/// The CLI sends any id the engine names; `OpenRunner` refuses one outside
/// the characters of a [`ContainerId`] (deviation, not runner behaviour).
pub async fn logs(daemon: &Daemon, id: &ContainerId, out: &mut dyn FnMut(Stream, &[u8])) -> Output {
    let target = match inspect(daemon, id).await {
        Ok(target) => target,
        Err(output) => return output,
    };
    let path = format!("/containers/{}/logs", target.id);
    let query = [("details", "1"), ("stderr", "1"), ("stdout", "1")];
    let response = match daemon.send(Method::GET, &path, &query, None).await {
        Ok(response) => response,
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    let copied = match target.tty {
        None => return panicked(),
        Some(true) => copy(response, out).await,
        Some(false) => demux(response, out).await,
    };
    match copied {
        Ok(()) => Output::default(),
        Err(text) => Output::failed(Vec::new(), &text),
    }
}

/// The container the logs request names and its `Config.Tty`, `None` when
/// `Config` is a nil pointer.
struct Target {
    id: ContainerId,
    tty: Option<bool>,
}

/// `ContainerInspect`, then the moby client's `trimID` on the id it names.
async fn inspect(daemon: &Daemon, id: &ContainerId) -> Result<Target, Output> {
    let fail = |text: &[u8]| Output::failed(Vec::new(), text);
    let body = daemon
        .get(&format!("/containers/{id}/json"), &[])
        .await
        .map_err(|error| fail(&error_text(&error)))?;
    let inspected = inspected(&body).map_err(|error| fail(error.to_string().as_bytes()))?;
    // Go's `strings.TrimSpace` trims the characters of Unicode's
    // White_Space, as Rust's `trim` does.
    let named = inspected.id.trim();
    if named.is_empty() {
        return Err(fail(b"invalid container name or ID: value is empty"));
    }
    let id = ContainerId::new(named).map_err(|error| fail(error.to_string().as_bytes()))?;
    Ok(Target {
        id,
        tty: inspected.tty,
    })
}

struct Inspected {
    id: String,
    tty: Option<bool>,
}

/// `Id` and `Config.Tty` of `container.InspectResponse`.
fn inspected(body: &[u8]) -> Result<Inspected, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut found = Inspected {
        id: String::new(),
        tty: None,
    };
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            match field(key, &["Id", "Config"]) {
                Some("Id") => text(reader, &mut found.id, &Place::Field("InspectResponse.Id")),
                Some(_) => config_tty(reader, &mut found.tty),
                None => reader.skip(),
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "container.InspectResponse")),
    }
    Ok(found)
}

/// The `Config` pointer: an object fills the struct already there, `null`
/// drops it.
fn config_tty(reader: &mut Reader<'_>, tty: &mut Option<bool>) -> Result<(), PullError> {
    let path = "InspectResponse.Config";
    match reader.kind()? {
        Kind::Null => {
            *tty = None;
            reader.skip()
        }
        Kind::Object => {
            let tty = tty.get_or_insert(false);
            object(reader, |reader, key| {
                if field(key, &["Tty"]).is_some() {
                    boolean(reader, tty, "InspectResponse.Config.Tty")
                } else {
                    reader.skip()
                }
            })
        }
        kind => Err(mismatch(kind, &Place::Field(path), "container.Config")),
    }
}

fn panicked() -> Output {
    let mut stderr = NIL_CONFIG_PANIC.to_vec();
    stderr.push(b'\n');
    Output {
        stdout: Vec::new(),
        stderr,
        code: PANIC_CODE,
    }
}

/// `io.Copy` of the answer to stdout, part by part. The answer has no
/// limit, as in the CLI.
async fn copy(mut response: Response, out: &mut dyn FnMut(Stream, &[u8])) -> Result<(), Vec<u8>> {
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        out(Stream::Stdout, &chunk);
    }
    Ok(())
}

/// `stdcopy.StdCopy` of the answer. A header or a frame cut by the end of
/// the answer ends it without an error, the cut frame unwritten.
async fn demux(mut response: Response, out: &mut dyn FnMut(Stream, &[u8])) -> Result<(), Vec<u8>> {
    let mut frames = Frames::default();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        frames.push(&chunk, out)?;
    }
    Ok(())
}

fn transport(error: reqwest::Error) -> Vec<u8> {
    error_text(&DaemonError::Transport(error))
}

/// The frames of a multiplexed answer, read as its parts come.
#[derive(Default)]
struct Frames {
    /// The bytes of the frame not yet complete.
    held: Vec<u8>,
}

impl Frames {
    /// Writes each frame `chunk` completes to `out`. The error is the text
    /// the CLI prints.
    fn push(&mut self, chunk: &[u8], out: &mut dyn FnMut(Stream, &[u8])) -> Result<(), Vec<u8>> {
        self.held.extend_from_slice(chunk);
        let mut start = 0;
        while let Some(size) = next_frame(&self.held[start..], out)? {
            start += HEADER + size;
        }
        self.held.drain(..start);
        Ok(())
    }
}

/// What a frame header names.
enum Frame {
    Output(Stream),
    /// The engine's error in the stream (`Systemerr`).
    Error,
}

/// Writes the frame at the start of `bytes` and returns its payload size;
/// `None` while the header or the payload is incomplete.
fn next_frame(bytes: &[u8], out: &mut dyn FnMut(Stream, &[u8])) -> Result<Option<usize>, Vec<u8>> {
    let Some((frame, size)) = header(bytes)? else {
        return Ok(None);
    };
    let Some(payload) = bytes.get(HEADER..HEADER + size) else {
        return Ok(None);
    };
    match frame {
        Frame::Output(stream) => {
            // `StdCopy` writes an empty payload too.
            out(stream, payload);
            Ok(Some(size))
        }
        Frame::Error => {
            let mut text = b"error from daemon in stream: ".to_vec();
            text.extend_from_slice(payload);
            Err(text)
        }
    }
}

/// The stream and the payload size of a complete header. `StdCopy` checks
/// the stream as soon as the header is in, before the payload.
///
/// The CLI holds a frame of any size; `OpenRunner` refuses one past
/// [`ANSWER_LIMIT`] as soon as its header names the size (deviation, not
/// runner behaviour).
fn header(bytes: &[u8]) -> Result<Option<(Frame, usize)>, Vec<u8>> {
    let Some(&[kind, _, _, _, a, b, c, d]) = bytes.get(..HEADER) else {
        return Ok(None);
    };
    let frame = match kind {
        0 | 1 => Frame::Output(Stream::Stdout),
        2 => Frame::Output(Stream::Stderr),
        3 => Frame::Error,
        other => return Err(format!("unrecognized stream: {other}").into_bytes()),
    };
    let too_large = || error_text(&DaemonError::TooLarge);
    let size = usize::try_from(u32::from_be_bytes([a, b, c, d])).map_err(|_| too_large())?;
    if size > ANSWER_LIMIT {
        return Err(too_large());
    }
    Ok(Some((frame, size)))
}

#[cfg(test)]
#[path = "command_logs_tests.rs"]
mod tests;
