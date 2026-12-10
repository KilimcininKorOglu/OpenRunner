//! moby's `stdcopy.StdCopy`: the frames of a multiplexed answer, split into
//! the container's output streams as their parts come. `logs` and `exec`
//! read their answers through it.

use super::error_text;
use crate::daemon::{ANSWER_LIMIT, DaemonError};

/// The output stream a part of the container's output belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// The length of a `stdcopy` frame header: the stream type, three unused
/// bytes and the payload size as a big-endian `uint32`.
const HEADER: usize = 8;

/// The frames of a multiplexed answer, read as its parts come. A header or
/// a frame cut by the end of the answer ends it without an error, the cut
/// frame unwritten.
#[derive(Default)]
pub(super) struct Frames {
    /// The bytes of the frame not yet complete.
    held: Vec<u8>,
}

impl Frames {
    /// Writes each frame `chunk` completes to `out`. The error is the text
    /// the CLI prints.
    pub(super) fn push(
        &mut self,
        chunk: &[u8],
        out: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<(), Vec<u8>> {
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
#[path = "command_stdcopy_tests.rs"]
mod tests;
