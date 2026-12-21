//! The host side of a job before its container: the workspace name, the
//! directories made during "Set up job", and the files read in
//! "Initialize containers".

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::container::Directories;

/// The longest repository name taken as a directory name: GitHub allows
/// 100 characters.
pub const NAME_LIMIT: usize = 100;

/// The directory levels the read permission check walks at most.
const PERMISSION_LEVELS: usize = 100;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PrepareError {
    /// The repository name is not one plain directory name: it would leave
    /// the work directory or forge a log line. The value is not printed.
    #[error(
        "The repository name of the job is not one plain directory name: it must be 1 to 100 letters, digits, '.', '_' or '-', and not '.' or '..'."
    )]
    Workspace,
    /// A directory of the job could not be made or read.
    #[error("{0}")]
    Directory(String),
    /// `/sys/fs/selinux/enforce` holds something other than `0` or `1`, or
    /// could not be read.
    #[error("{0}")]
    Enforce(String),
    /// `/proc/1/cgroup` could not be read.
    #[error("{0}")]
    Cgroup(String),
}

/// The contents of `/proc/1/cgroup` from its read. Every read error, a
/// missing file included, fails "Initialize containers".
///
/// # Errors
///
/// [`PrepareError::Cgroup`] when the read failed.
pub fn cgroup(read: io::Result<Vec<u8>>) -> Result<Vec<u8>, PrepareError> {
    read.map_err(|error| PrepareError::Cgroup(format!("Cannot read /proc/1/cgroup: {error}")))
}

/// The directory name of the repository `owner/name`: the text after the
/// last `/`, when it is a name GitHub gives a repository.
///
/// # Errors
///
/// [`PrepareError::Workspace`] when that text is empty, longer than
/// [`NAME_LIMIT`], `.` or `..`, or holds another character.
pub fn workspace_name(repository: &str) -> Result<&str, PrepareError> {
    let name = repository.rsplit('/').next().unwrap_or(repository);
    let plain = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    let dots = name == "." || name == "..";
    if name.is_empty() || name.len() > NAME_LIMIT || !plain || dots {
        return Err(PrepareError::Workspace);
    }
    Ok(name)
}

/// The workspace of a job, `{work}/{name}/{name}`.
#[must_use]
pub fn workspace(work: &Path, name: &str) -> PathBuf {
    work.join(name).join(name)
}

/// The directories "Set up job" makes, in this order: the work directory
/// with its read check, the tool cache, `_temp`, the externals, `_actions`,
/// the pipeline directory, the workspace, and `_temp/_github_workflow`.
///
/// The externals and `_actions` are made here because the container mounts
/// them. `_temp` keeps its contents.
///
/// # Errors
///
/// [`PrepareError::Directory`] when a directory cannot be made, or the work
/// directory or one above it cannot be listed.
pub fn set_up(directories: &Directories, name: &str) -> Result<PathBuf, PrepareError> {
    make(&directories.work)?;
    check_read(&directories.work)?;
    let workspace = workspace(&directories.work, name);
    let made = [
        directories.tools.clone(),
        directories.temp(),
        directories.externals.clone(),
        directories.actions(),
        directories.work.join(name),
        workspace.clone(),
        directories.github_workflow(),
    ];
    made.iter().try_for_each(|path| make(path))?;
    Ok(workspace)
}

/// The directories made for the container mounts after the pull and before
/// the create.
///
/// # Errors
///
/// [`PrepareError::Directory`] when one cannot be made.
pub fn mount(directories: &Directories) -> Result<(), PrepareError> {
    make(&directories.github_home())?;
    make(&directories.github_workflow())
}

/// Clears all entries inside `temp` and ensures `temp` exists.
///
/// # Errors
///
/// [`PrepareError::Directory`] when `temp` cannot be created after cleanup.
pub fn init_temp(temp: &Path) -> Result<(), PrepareError> {
    clean_temp(temp);
    make(temp)
}

/// Whether `path` or an entry under it has another owner than `uid`. Symlinks
/// are not followed. An entry that cannot be read counts as foreign; a
/// missing entry does not.
#[must_use]
pub fn foreign_owned(path: &Path, uid: u32) -> bool {
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        if meta.uid() != uid {
            return true;
        }
        if !meta.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&current) else {
            return true;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return true;
            };
            pending.push(entry.path());
        }
    }
    false
}

/// Removes all contents inside `temp` without following symlinks or deleting `temp` itself.
pub fn clean_temp(temp: &Path) {
    let Ok(meta) = fs::symlink_metadata(temp) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    make_writable(temp, true);
    remove_dir_contents(temp);
}

fn remove_dir_contents(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        remove_entry(&entry.path());
    }
}

fn remove_entry(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        make_writable(path, false);
        let _ = fs::remove_file(path);
        return;
    }
    make_writable(path, true);
    remove_dir_contents(path);
    let _ = fs::remove_dir(path);
}

fn make_writable(path: &Path, is_dir: bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    let mut perms = meta.permissions();
    let mode = perms.mode();
    let extra = if is_dir { 0o700 } else { 0o200 };
    if mode & extra != extra {
        perms.set_mode(mode | extra);
        let _ = fs::set_permissions(path, perms);
    }
}

/// Whether `SELinux` enforces, from the read of `/sys/fs/selinux/enforce`:
/// a missing file means it does not.
///
/// # Errors
///
/// [`PrepareError::Enforce`] when the read failed for another reason, or
/// the file holds anything but `0` or `1` with an optional newline.
pub fn enforces(read: io::Result<Vec<u8>>) -> Result<bool, PrepareError> {
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(PrepareError::Enforce(format!(
                "Cannot read the SELinux enforce file: {error}"
            )));
        }
    };
    match bytes.strip_suffix(b"\n").unwrap_or(&bytes) {
        b"1" => Ok(true),
        b"0" => Ok(false),
        _ => Err(PrepareError::Enforce(
            "The SELinux enforce file holds neither 0 nor 1.".to_owned(),
        )),
    }
}

/// Checks whether `directory` exists and contains no entries.
///
/// # Errors
///
/// Any I/O error returned while opening or reading `directory`.
pub fn is_dir_empty(directory: &Path) -> io::Result<bool> {
    let mut entries = fs::read_dir(directory)?;
    Ok(entries.next().transpose()?.is_none())
}

/// Ensures `workspace` is empty after container cleanup.
///
/// # Errors
///
/// [`PrepareError::Directory`] when `workspace` still contains an entry or
/// cannot be read.
pub fn check_workspace_empty(workspace: &Path) -> Result<(), PrepareError> {
    match is_dir_empty(workspace) {
        Ok(true) => Ok(()),
        Ok(false) => Err(PrepareError::Directory(format!(
            "Workspace directory '{}' is not empty after cleanup.",
            workspace.display()
        ))),
        Err(error) => Err(PrepareError::Directory(format!(
            "Cannot verify workspace directory '{}': {error}",
            workspace.display()
        ))),
    }
}

/// Makes the directory and its parents, kept when they are there.
fn make(path: &Path) -> Result<(), PrepareError> {
    fs::create_dir_all(path).map_err(|error| {
        PrepareError::Directory(format!(
            "Cannot create the directory '{}': {error}",
            path.display()
        ))
    })
}

/// The directory and each one above it must list; the error text ends with
/// the system's.
fn check_read(directory: &Path) -> Result<(), PrepareError> {
    for dir in directory.ancestors().take(PERMISSION_LEVELS) {
        if let Err(error) = fs::read_dir(dir) {
            let text = if error.kind() == io::ErrorKind::PermissionDenied {
                format!(
                    "Permission to read the directory contents is required for '{}' and each directory up the hierarchy. {error}",
                    directory.display()
                )
            } else {
                format!("Cannot read the directory '{}': {error}", dir.display())
            };
            return Err(PrepareError::Directory(text));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
