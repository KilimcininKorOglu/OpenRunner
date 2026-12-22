//! The paging log of the results service: each line gets the round-trip UTC
//! time and goes to a block file that the results queue uploads. A block
//! ends once it holds `BLOCK_SIZE` bytes of lines.
//!
//! The caller masks every message first and writes a step's lines to the job
//! log too.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use openrunner_protocol::timestamp::round_trip_utc;

/// The block size: 2 MB of line bytes, new lines not counted.
pub const BLOCK_SIZE: usize = 2 * 1024 * 1024;

/// The UTF-8 preamble at the start of each block file, even one that gets
/// no line.
pub const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("the log record id is not a lower-case GUID")]
    RecordId,
    #[error("a log block could not be written")]
    Io(#[from] io::Error),
}

/// A closed block file, queued for upload.
#[derive(Debug, PartialEq, Eq)]
pub struct Block {
    pub path: PathBuf,
    /// The log's first block file.
    pub first: bool,
    /// The block `end` closed.
    pub last: bool,
    /// The line count of the log when the block closed.
    pub total_lines: u64,
}

/// What a write gave: the line number the live feed shows for it
/// (the line count plus one before the write) and a block it closed.
#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub line: u64,
    pub block: Option<Block>,
}

/// The block files of one timeline record (a step or the job).
pub struct PagingLog {
    dir: PathBuf,
    record_id: String,
    current: Option<(PathBuf, BufWriter<File>)>,
    block_bytes: usize,
    blocks: u32,
    total_lines: u64,
    /// Whether each line is in its file when the write returns.
    live: bool,
}

impl PagingLog {
    /// A log of `record_id` whose blocks go to `dir`. No file exists until
    /// the first write, so a record without lines uploads nothing.
    ///
    /// `dir` belongs to one job: the file names carry the record id but not
    /// the timeline id, so a second log of the same record in the same
    /// directory fails on its first write.
    ///
    /// # Errors
    ///
    /// `RecordId` when `record_id` is not the lower-case hyphenated form of
    /// a GUID; it names the block files.
    pub fn new(dir: &Path, record_id: &str) -> Result<Self, LogError> {
        if !is_guid(record_id) {
            return Err(LogError::RecordId);
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            record_id: record_id.to_owned(),
            current: None,
            block_bytes: 0,
            blocks: 0,
            total_lines: 0,
            live: false,
        })
    }

    /// Puts each line in its file at once, for a reader that follows the
    /// log; otherwise lines wait for more of them.
    #[must_use]
    pub fn live(self, live: bool) -> Self {
        Self { live, ..self }
    }

    #[must_use]
    pub fn total_lines(&self) -> u64 {
        self.total_lines
    }

    /// Writes `message` as the line `{now:O} {message}`.
    ///
    /// # Errors
    ///
    /// `Io` when a block file cannot be created or written.
    pub fn write(&mut self, message: &str, now: SystemTime) -> Result<Written, LogError> {
        let number = self.total_lines + 1;
        let line = format!("{} {message}", round_trip_utc(now));
        let open = match self.current.take() {
            Some(open) => open,
            None => self.create()?,
        };
        let (_, writer) = self.current.insert(open);
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
        if self.live {
            writer.flush()?;
        }
        let breaks = line.bytes().filter(|byte| *byte == b'\n').count();
        self.total_lines += 1 + breaks as u64;
        self.block_bytes = self.block_bytes.saturating_add(line.len());
        let block = if self.block_bytes >= BLOCK_SIZE {
            // The next file opens at once, so a log that ends here
            // still uploads a last block holding only the preamble.
            let block = self.close(false)?;
            self.current = Some(self.create()?);
            block
        } else {
            None
        };
        Ok(Written {
            line: number,
            block,
        })
    }

    /// Closes the open block as the last one.
    ///
    /// # Errors
    ///
    /// `Io` when the block cannot be flushed.
    pub fn end(&mut self) -> Result<Option<Block>, LogError> {
        self.close(true)
    }

    /// The next block file, `{record id}.{number}`, holding the
    /// preamble.
    fn create(&mut self) -> Result<(PathBuf, BufWriter<File>), LogError> {
        self.blocks += 1;
        self.block_bytes = 0;
        let path = self.dir.join(format!("{}.{}", self.record_id, self.blocks));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(BOM)?;
        Ok((path, writer))
    }

    fn close(&mut self, last: bool) -> Result<Option<Block>, LogError> {
        let Some((path, mut writer)) = self.current.take() else {
            return Ok(None);
        };
        writer.flush()?;
        Ok(Some(Block {
            path,
            first: self.blocks == 1,
            last,
            total_lines: self.total_lines,
        }))
    }
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` in lower-case hex, the form the job
/// message model gives every id.
#[must_use]
pub fn is_guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
