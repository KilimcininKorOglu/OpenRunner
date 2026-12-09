use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{BLOCK_SIZE, Block, LogError, PagingLog, Written};

const RECORD: &str = "6f3b2a10-8c4d-4e5f-9a0b-1c2d3e4f5a6b";

/// The time of the first line of the official run log the plan measured:
/// `2026-12-07T18:16:53.6147636Z`.
fn measured_time() -> SystemTime {
    UNIX_EPOCH + Duration::new(1_796_667_413, 614_763_600)
}

/// `{time:O} ` of `measured_time`: 28 characters and a space.
const PREFIX: &str = "2026-12-07T18:16:53.6147636Z ";

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// A fresh directory for one test's block files.
struct Dir(PathBuf);

impl Dir {
    fn new(test: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("openrunner-log-{}-{test}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path).expect("remove an old test directory");
        }
        fs::create_dir(&path).expect("create the test directory");
        Self(path)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .expect("list the test directory")
            .map(|entry| {
                let entry = entry.expect("read a directory entry");
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn block(&self, number: u32) -> PathBuf {
        self.0.join(format!("{RECORD}.{number}"))
    }

    fn remove(self) {
        fs::remove_dir_all(&self.0).expect("remove the test directory");
    }
}

fn log(dir: &Dir) -> PagingLog {
    PagingLog::new(&dir.0, RECORD).expect("a GUID record id")
}

fn write(log: &mut PagingLog, message: &str) -> Written {
    log.write(message, measured_time()).expect("write a line")
}

fn contents(lines: &[&str]) -> Vec<u8> {
    let mut bytes = BOM.to_vec();
    for line in lines {
        bytes.extend_from_slice(format!("{PREFIX}{line}\n").as_bytes());
    }
    bytes
}

#[test]
fn a_line_is_the_round_trip_time_and_the_message() {
    // Logging.cs:86-88: `{DateTime.UtcNow:O} {message}` through WriteLine on
    // a StreamWriter over Encoding.UTF8; the official log starts with a BOM.
    let dir = Dir::new("line");
    let mut log = log(&dir);
    let written = write(&mut log, "Current runner version: 'x'");
    assert_eq!(
        written,
        Written {
            line: 1,
            block: None
        }
    );
    let block = log.end().expect("end the log");
    assert_eq!(
        block,
        Some(Block {
            path: dir.block(1),
            first: true,
            last: true,
            total_lines: 1,
        })
    );
    let bytes = fs::read(dir.block(1)).expect("read the block");
    assert_eq!(bytes, contents(&["Current runner version: 'x'"]));
    dir.remove();
}

#[test]
fn line_numbers_count_the_breaks_inside_a_message() {
    // Logging.cs:90-100 counts one line plus each '\n';
    // ExecutionContext.cs:1105 gives the feed TotalLines + 1.
    let dir = Dir::new("numbers");
    let mut log = log(&dir);
    assert_eq!(write(&mut log, "a").line, 1);
    assert_eq!(write(&mut log, "b\nc\r\nd").line, 2);
    assert_eq!(write(&mut log, "e").line, 5);
    assert_eq!(log.total_lines(), 5);
    let block = log.end().expect("end the log").expect("a block");
    assert_eq!(block.total_lines, 5);
    dir.remove();
}

#[test]
fn a_log_without_lines_uploads_nothing() {
    // Logging.cs:75-84: the block file is made on the first write, and
    // EndBlock queues nothing without one.
    let dir = Dir::new("empty");
    let mut log = log(&dir);
    assert_eq!(log.end().expect("end the log"), None);
    assert_eq!(dir.names(), Vec::<String>::new());
    dir.remove();
}

#[test]
fn a_block_ends_once_its_lines_reach_the_block_size() {
    // Logging.cs:102-113: the count is the line's UTF-8 bytes without the new
    // line, and the block ends after the write that reaches 2 MB. NewBlock
    // opens the next file at once; StreamWriter writes its preamble on
    // dispose even without text, so the last block is the BOM alone.
    let dir = Dir::new("roll");
    let mut log = log(&dir);
    let filler = "x".repeat(BLOCK_SIZE - 1 - PREFIX.len());
    assert_eq!(write(&mut log, &filler).block, None);
    let first = write(&mut log, "y").block;
    assert_eq!(
        first,
        Some(Block {
            path: dir.block(1),
            first: true,
            last: false,
            total_lines: 2,
        })
    );
    let bytes = fs::read(dir.block(1)).expect("read the first block");
    assert_eq!(bytes, contents(&[&filler, "y"]));
    let last = log.end().expect("end the log");
    assert_eq!(
        last,
        Some(Block {
            path: dir.block(2),
            first: false,
            last: true,
            total_lines: 2,
        })
    );
    assert_eq!(fs::read(dir.block(2)).expect("read the last block"), BOM);
    dir.remove();
}

#[test]
fn a_line_of_the_block_size_ends_the_block() {
    // Logging.cs:110: `>= BlockSize`.
    let dir = Dir::new("exact");
    let mut log = log(&dir);
    let filler = "x".repeat(BLOCK_SIZE - PREFIX.len());
    let block = write(&mut log, &filler).block.expect("a closed block");
    assert_eq!(block.path, dir.block(1));
    assert!(!block.last);
    dir.remove();
}

#[test]
fn the_block_size_counts_utf8_bytes() {
    // Logging.cs:104: Encoding.UTF8.GetByteCount(line). 'é' is two bytes, so
    // this line reaches 2 MB in bytes with about half as many characters.
    let dir = Dir::new("utf8");
    let mut log = log(&dir);
    let bytes = BLOCK_SIZE - PREFIX.len();
    let filler = format!("{}x", "é".repeat((bytes - 1) / 2));
    assert_eq!(filler.len(), bytes);
    let block = write(&mut log, &filler).block.expect("a closed block");
    assert_eq!(block.path, dir.block(1));
    dir.remove();
}

#[test]
fn a_record_id_that_is_not_a_guid_is_refused() {
    // The id names a file; it comes from the job message.
    let dir = Dir::new("refused");
    for id in [
        "",
        "../../../../../../../../../../../tmp",
        "6F3B2A10-8C4D-4E5F-9A0B-1C2D3E4F5A6B",
        "6f3b2a10-8c4d-4e5f-9a0b/1c2d3e4f5a6b",
        "6f3b2a10-8c4d-4e5f-9a0b-1c2d3e4f5a6b0",
        "6f3b2a108c4d-4e5f-9a0b-1c2d3e4f5a6b-",
        "6f3b2a10-8c4d-4e5f-9a0b-1c2d3e4f5a6g",
    ] {
        let result = PagingLog::new(&dir.0, id);
        assert!(matches!(result, Err(LogError::RecordId)), "{id:?}");
    }
    assert_eq!(dir.names(), Vec::<String>::new());
    dir.remove();
}

#[test]
fn an_existing_block_file_is_kept() {
    // Logging.cs:151: FileMode.CreateNew.
    let dir = Dir::new("existing");
    fs::write(dir.block(1), b"kept").expect("write a block file");
    let mut log = log(&dir);
    let result = log.write("a", measured_time());
    assert!(matches!(result, Err(LogError::Io(_))));
    assert_eq!(fs::read(dir.block(1)).expect("read the block"), b"kept");
    dir.remove();
}

#[test]
fn block_files_are_readable_by_the_owner_only() {
    // A block holds job output; the plan keeps job files private.
    let dir = Dir::new("mode");
    let mut log = log(&dir);
    write(&mut log, "a");
    let mode = fs::metadata(dir.block(1))
        .expect("stat the block")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    log.end().expect("end the log");
    dir.remove();
}
