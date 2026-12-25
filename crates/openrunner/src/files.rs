//! Bounded reads and atomic, private writes for settings and credential files.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Largest settings or credential file `OpenRunner` reads.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Mode of every file `OpenRunner` writes.
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o600;

/// Permission bits that let a group or other users touch a file.
#[cfg(unix)]
const SHARED_BITS: u32 = 0o077;

/// UTF-8 byte order mark.
const UTF8_BOM: &str = "\u{feff}";

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path}: not a regular file")]
    NotRegular { path: PathBuf },
    #[error("{path}: larger than {limit} bytes")]
    TooLarge { path: PathBuf, limit: u64 },
    #[error("{path}: other users can read it (mode {mode:o}); run `chmod 600 {path}`")]
    Shared { path: PathBuf, mode: u32 },
    #[error(
        "{path}: the account {account} can read it; run `icacls \"{path}\" /reset` to give it the access list of its directory, and check that list"
    )]
    Readable { path: PathBuf, account: String },
    #[error("{path}: not UTF-8 text")]
    NotUtf8 { path: PathBuf },
    #[error("{cause}; the temporary file {temp} could not be removed: {cleanup}")]
    Leftover {
        cause: Box<FileError>,
        temp: PathBuf,
        cleanup: io::Error,
    },
}

/// Whether a file must be private to its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Holds a secret: the read fails when the file lets an account read it
    /// that is neither its owner nor one that manages the machine.
    Private,
    /// Holds no secret.
    Shared,
}

/// What tells the file or directory behind a path from another one: the
/// device or volume and its number there.
pub(crate) type FileId = (u64, u64);

/// The file or directory behind `path`, links followed.
///
/// # Errors
///
/// Fails when the path cannot be looked at.
pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    file_state(path).map(|state| (state.0, state.1))
}

/// Fails unless files can be made in the directory `dir`.
#[cfg(unix)]
pub(crate) fn can_make_files(dir: &Path) -> io::Result<()> {
    use rustix::fs::{Access, access};
    Ok(access(dir, Access::WRITE_OK | Access::EXEC_OK)?)
}

/// Fails unless files can be made in the directory `dir`.
#[cfg(windows)]
pub(crate) fn can_make_files(dir: &Path) -> io::Result<()> {
    openrunner_windows::dirs::may_add_files(dir)
}

/// The [`FileId`] of `path`, its size, and the time of its last change in
/// seconds and the rest in nanoseconds. A new owner or mode moves that time
/// too.
///
/// # Errors
///
/// Fails when the path cannot be looked at.
#[cfg(unix)]
pub(crate) fn file_state(path: &Path) -> io::Result<(u64, u64, u64, i64, i64)> {
    let file = fs::metadata(path)?;
    Ok((
        file.dev(),
        file.ino(),
        file.len(),
        file.ctime(),
        file.ctime_nsec(),
    ))
}

/// The [`FileId`] of `path`, its size, and the time of its last change in
/// units of 100 ns. A new access list moves that time too.
///
/// # Errors
///
/// Fails when the path cannot be looked at.
#[cfg(windows)]
pub(crate) fn file_state(path: &Path) -> io::Result<(u64, u64, u64, i64, i64)> {
    let seen = openrunner_windows::identity::of(path)?;
    Ok((seen.volume.into(), seen.index, seen.size, seen.changed, 0))
}

fn io_error(path: &Path, source: io::Error) -> FileError {
    FileError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Reads a UTF-8 text file of at most [`MAX_FILE_BYTES`] and strips a leading byte order mark.
///
/// The type is checked before opening, because opening a FIFO for reading
/// blocks until a writer appears. All checks run again on the opened file, so
/// a file swapped in between is not read.
///
/// # Errors
///
/// Fails when the file cannot be opened or read, is not a regular file, is
/// larger than [`MAX_FILE_BYTES`], is not UTF-8, or is [`Access::Private`] and
/// grants any permission to group or others.
pub fn read_text(path: &Path, access: Access) -> Result<String, FileError> {
    read_text_within(path, access, MAX_FILE_BYTES)
}

/// [`read_text`] for a file of at most `limit` bytes.
///
/// # Errors
///
/// Fails as [`read_text`] does, with `limit` as the largest size.
pub(crate) fn read_text_within(
    path: &Path,
    access: Access,
    limit: u64,
) -> Result<String, FileError> {
    text(path, read_bytes_within(path, access, limit)?)
}

/// The bytes of a file of at most `limit` bytes.
fn read_bytes_within(path: &Path, access: Access, limit: u64) -> Result<Vec<u8>, FileError> {
    let file = open_checked(path, access)?;
    let mut bytes = Vec::new();
    // One byte past the limit tells a file that grew after the metadata check.
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(path, e))?;
    within(path, &bytes, limit)?;
    Ok(bytes)
}

/// The text of a file that [`write_sealed`] wrote on this machine.
///
/// # Errors
///
/// Fails as [`read_text`] does for a private file, and on Windows when the
/// file is not encrypted with a key of this machine.
pub(crate) fn read_sealed(path: &Path) -> Result<String, FileError> {
    let bytes = read_bytes_within(path, Access::Private, MAX_FILE_BYTES)?;
    #[cfg(windows)]
    let bytes = openrunner_windows::protect::unprotect(&bytes).map_err(|e| io_error(path, e))?;
    text(path, bytes)
}

/// [`write_private`], on Windows encrypted with a key of this machine.
///
/// # Errors
///
/// Fails as [`write_private`] does, and when the system cannot encrypt.
pub(crate) fn write_sealed(path: &Path, contents: &[u8]) -> Result<(), FileError> {
    #[cfg(windows)]
    let contents =
        &openrunner_windows::protect::protect(contents).map_err(|e| io_error(path, e))?;
    write_private(path, contents)
}

/// [`read_text`], with `None` when `path` does not exist.
///
/// # Errors
///
/// Fails as [`read_text`] does for any other reason.
pub fn read_text_if_present(path: &Path, access: Access) -> Result<Option<String>, FileError> {
    match read_text(path, access) {
        Ok(text) => Ok(Some(text)),
        Err(FileError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The checks [`read_text`] makes on the bytes of a file, for file contents
/// that do not come from disk; `path` names them in errors.
///
/// # Errors
///
/// Fails when `bytes` is larger than [`MAX_FILE_BYTES`] or is not UTF-8.
pub(crate) fn text_from_bytes(path: &Path, bytes: Vec<u8>) -> Result<String, FileError> {
    within(path, &bytes, MAX_FILE_BYTES)?;
    text(path, bytes)
}

fn within(path: &Path, bytes: &[u8], limit: u64) -> Result<(), FileError> {
    if bytes.len() as u64 > limit {
        return Err(FileError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    Ok(())
}

/// `bytes` as text, without a leading byte order mark.
fn text(path: &Path, bytes: Vec<u8>) -> Result<String, FileError> {
    let text = String::from_utf8(bytes).map_err(|_| FileError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    Ok(text
        .strip_prefix(UTF8_BOM)
        .map(str::to_owned)
        .unwrap_or(text))
}

/// Opens `path` after checking it is a regular file, then checks type and
/// permissions again on the opened file.
fn open_checked(path: &Path, access: Access) -> Result<File, FileError> {
    regular(path, &fs::metadata(path).map_err(|e| io_error(path, e))?)?;
    let file = File::open(path).map_err(|e| io_error(path, e))?;
    let meta = file.metadata().map_err(|e| io_error(path, e))?;
    regular(path, &meta)?;
    if access == Access::Private {
        private(path, &file, &meta)?;
    }
    Ok(file)
}

/// Fails when the mode of the file grants anything to group or others.
#[cfg(unix)]
fn private(path: &Path, _file: &File, meta: &fs::Metadata) -> Result<(), FileError> {
    let mode = meta.permissions().mode() & 0o777;
    if mode & SHARED_BITS == 0 {
        return Ok(());
    }
    Err(FileError::Shared {
        path: path.to_path_buf(),
        mode,
    })
}

/// Fails when the access list of the file lets an account read it that is
/// neither its owner, nor the account of this process, nor one that manages
/// the machine.
#[cfg(windows)]
fn private(path: &Path, file: &File, _meta: &fs::Metadata) -> Result<(), FileError> {
    use openrunner_windows::{readers, security};
    let (owner, grants) = security::grants(file).map_err(|e| io_error(path, e))?;
    let user = security::current_user().map_err(|e| io_error(path, e))?;
    match readers::other_reader(&[&owner, &user], grants.as_deref()) {
        None => Ok(()),
        Some(account) => Err(FileError::Readable {
            path: path.to_path_buf(),
            account,
        }),
    }
}

fn regular(path: &Path, meta: &fs::Metadata) -> Result<(), FileError> {
    if meta.is_file() {
        Ok(())
    } else {
        Err(FileError::NotRegular {
            path: path.to_path_buf(),
        })
    }
}

/// Creates `dir` with mode 0700, and its missing parents like it. On Windows
/// a new directory takes the access list of the one it is in.
///
/// # Errors
///
/// Fails when a directory cannot be created.
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)
}

/// Writes `contents` to `path` with mode 0600, atomically. On Windows the
/// file takes the access list of its directory.
///
/// The data goes to a new file in the same directory, which is synced and then
/// renamed over `path`; the directory is synced last, where the system can
/// sync one. A reader sees the old file or the new one, never a part of
/// either.
///
/// # Errors
///
/// Fails when `path` has no parent directory or any create, write, sync or
/// rename step fails. A failure before the rename leaves `path` with its old
/// contents; a failure to sync the directory after the rename leaves the new
/// contents in place, possibly not yet durable.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<(), FileError> {
    write_atomic(path, contents, |_| Ok(()))
}

/// [`write_private`] for a file that belongs to another user: written by
/// root, it goes to the owner of the file it replaces, or of the directory
/// when there is none. Without that the owner could not read it any more.
///
/// # Errors
///
/// Fails as [`write_private`] does, and when the owner cannot be set.
#[cfg(unix)]
pub fn write_private_for_owner(path: &Path, contents: &[u8]) -> Result<(), FileError> {
    write_atomic(path, contents, |file| {
        // Only root can give a file away.
        if file.metadata()?.uid() != 0 {
            return Ok(());
        }
        let owner = match fs::metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::metadata(path.parent().unwrap_or(path))?
            }
            found => found?,
        };
        fchown(file, Some(owner.uid()), Some(owner.gid()))
    })
}

/// [`write_private`]: the access list of the directory decides who reads
/// the file, whoever wrote it.
///
/// # Errors
///
/// Fails as [`write_private`] does.
#[cfg(windows)]
pub fn write_private_for_owner(path: &Path, contents: &[u8]) -> Result<(), FileError> {
    write_private(path, contents)
}

/// Writes the new file, lets `prepare` change it and puts it at `path`.
fn write_atomic(
    path: &Path,
    contents: &[u8],
    prepare: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), FileError> {
    let dir = path.parent().ok_or_else(|| {
        io_error(
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory"),
        )
    })?;
    let temp = temp_path(path);
    let result = write_new(&temp, contents, prepare).and_then(|()| {
        fs::rename(&temp, path).map_err(|e| io_error(path, e))?;
        sync_dir(dir).map_err(|e| io_error(dir, e))
    });
    let Err(cause) = result else {
        return Ok(());
    };
    // After a successful rename the temp file no longer exists.
    match fs::remove_file(&temp) {
        Ok(()) => Err(cause),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(cause),
        Err(cleanup) => Err(FileError::Leftover {
            cause: Box::new(cause),
            temp,
            cleanup,
        }),
    }
}

/// Makes the new names in `dir` durable.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// A directory cannot be opened as a file here, so nothing is synced.
#[cfg(windows)]
#[expect(clippy::unnecessary_wraps, reason = "the other systems can fail here")]
pub(crate) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

fn write_new(
    temp: &Path,
    contents: &[u8],
    prepare: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), FileError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(PRIVATE_MODE);
    let mut file = options.open(temp).map_err(|e| io_error(temp, e))?;
    file.write_all(contents).map_err(|e| io_error(temp, e))?;
    prepare(&file).map_err(|e| io_error(temp, e))?;
    file.sync_all().map_err(|e| io_error(temp, e))
}

fn temp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy().into_owned());
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.tmp-{}-{unique}", std::process::id()))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    fn write_with_mode(path: &Path, contents: &[u8], mode: u32) {
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn private_read_refuses_a_file_others_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials");
        write_with_mode(&path, b"{}", 0o644);
        let err = read_text(&path, Access::Private).unwrap_err();
        assert!(matches!(err, FileError::Shared { mode: 0o644, .. }));
        assert!(err.to_string().contains("chmod 600"));
    }

    /// Root changes the file of a service that runs as another user, which
    /// must still read it. Only root can set this up; for any other user the
    /// owner cannot change.
    #[test]
    fn a_file_that_root_writes_stays_with_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "old").unwrap();
        let own = fs::metadata(&path).unwrap();
        let owner = if own.uid() == 0 {
            (4321, 8765)
        } else {
            (own.uid(), own.gid())
        };
        std::os::unix::fs::chown(&path, Some(owner.0), Some(owner.1)).unwrap();
        write_private_for_owner(&path, b"new").unwrap();
        let written = fs::metadata(&path).unwrap();
        assert_eq!((written.uid(), written.gid()), owner);
        assert_eq!(written.mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        // A new file goes to the owner of its directory.
        std::os::unix::fs::chown(dir.path(), Some(owner.0), Some(owner.1)).unwrap();
        let new = dir.path().join("new.toml");
        write_private_for_owner(&new, b"new").unwrap();
        let written = fs::metadata(&new).unwrap();
        assert_eq!((written.uid(), written.gid()), owner);
    }

    #[test]
    fn private_read_refuses_group_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        write_with_mode(&path, b"{}", 0o620);
        assert!(matches!(
            read_text(&path, Access::Private),
            Err(FileError::Shared { .. })
        ));
    }

    #[test]
    fn private_read_accepts_mode_0600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        write_with_mode(&path, b"{}", 0o600);
        assert_eq!(read_text(&path, Access::Private).unwrap(), "{}");
    }

    #[test]
    fn shared_read_accepts_mode_0644() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_with_mode(&path, b"log_level = \"info\"", 0o644);
        assert_eq!(
            read_text(&path, Access::Shared).unwrap(),
            "log_level = \"info\""
        );
    }

    #[test]
    fn read_accepts_exactly_the_limit_and_refuses_one_byte_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let limit = usize::try_from(MAX_FILE_BYTES).unwrap();
        write_with_mode(&path, &vec![b'#'; limit], 0o600);
        assert_eq!(read_text(&path, Access::Private).unwrap().len(), limit);
        write_with_mode(&path, &vec![b'#'; limit + 1], 0o600);
        assert!(matches!(
            read_text(&path, Access::Private),
            Err(FileError::TooLarge { .. })
        ));
    }

    #[test]
    fn read_strips_a_leading_byte_order_mark() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        write_with_mode(&path, b"\xef\xbb\xbf{\"AgentId\": 1}", 0o600);
        assert_eq!(
            read_text(&path, Access::Private).unwrap(),
            "{\"AgentId\": 1}"
        );
    }

    #[test]
    fn read_refuses_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        write_with_mode(&path, b"{\"AgentName\": \"\xff\"}", 0o600);
        assert!(matches!(
            read_text(&path, Access::Private),
            Err(FileError::NotUtf8 { .. })
        ));
    }

    #[test]
    fn read_refuses_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(
            read_text(&path, Access::Private),
            Err(FileError::NotRegular { .. })
        ));
    }

    #[test]
    fn read_refuses_a_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let refused = matches!(
                read_text(&path, Access::Shared),
                Err(FileError::NotRegular { .. })
            );
            sender.send(refused).unwrap();
        });
        let refused = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("read_text blocked on a FIFO");
        assert!(refused);
    }

    #[test]
    fn write_private_creates_mode_0600_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials");
        write_private(&path, b"first").unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(".credentials")]);
    }

    #[test]
    fn write_private_replaces_a_shared_file_with_a_private_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".runner");
        write_with_mode(&path, b"old", 0o644);
        write_private(&path, b"new").unwrap();
        assert_eq!(read_text(&path, Access::Private).unwrap(), "new");
    }

    #[test]
    fn write_private_fails_without_touching_the_target_when_the_directory_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join(".runner");
        assert!(matches!(
            write_private(&path, b"data"),
            Err(FileError::Io { .. })
        ));
        assert!(!path.exists());
    }
}
