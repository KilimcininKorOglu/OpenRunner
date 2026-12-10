//! The host side of a job before its container: the workspace name, the
//! directories the runner makes during "Set up job", and the files read in
//! "Initialize containers".

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::container::Directories;

/// The longest repository name `OpenRunner` takes as a directory name
/// (deviation, not runner behaviour): GitHub allows 100 characters.
pub const NAME_LIMIT: usize = 100;

/// The levels `IOUtil.ValidateExecutePermission` checks at most
/// (`IOUtil.cs:436-440`, the failsafe default).
const PERMISSION_LEVELS: usize = 100;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PrepareError {
    /// The repository name is not one plain directory name. The runner takes
    /// the text after the last `/` as it is (`TrackingConfig.cs:51-62`);
    /// `OpenRunner` refuses what would leave the work directory or forge a
    /// log line (deviation, not runner behaviour). The value is not printed.
    #[error(
        "The repository name of the job is not one plain directory name: it must be 1 to 100 letters, digits, '.', '_' or '-', and not '.' or '..'."
    )]
    Workspace,
    /// A directory of the job could not be made or read.
    #[error("{0}")]
    Directory(String),
    /// `/sys/fs/selinux/enforce` holds something other than `0` or `1`, or
    /// could not be read (deviation, not runner behaviour).
    #[error("{0}")]
    Enforce(String),
    /// `/proc/1/cgroup` could not be read. The runner throws the .NET
    /// exception; `OpenRunner` writes its own text (deviation, not runner
    /// behaviour).
    #[error("{0}")]
    Cgroup(String),
}

/// The contents of `/proc/1/cgroup` from its read. The runner reads it with
/// `File.ReadLines` (`ContainerOperationProvider.cs:552`), so every read
/// error, a missing file included, fails "Initialize containers".
///
/// # Errors
///
/// [`PrepareError::Cgroup`] when the read failed.
pub fn cgroup(read: io::Result<Vec<u8>>) -> Result<Vec<u8>, PrepareError> {
    read.map_err(|error| PrepareError::Cgroup(format!("Cannot read /proc/1/cgroup: {error}")))
}

/// The directory name of the repository `owner/name`: the text after the
/// last `/`, as the runner takes it (`TrackingConfig.cs:57`), when it is a
/// name GitHub gives a repository.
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

/// The workspace of a job, `{work}/{name}/{name}` (`TrackingConfig.cs:61-62`).
#[must_use]
pub fn workspace(work: &Path, name: &str) -> PathBuf {
    work.join(name).join(name)
}

/// The directories "Set up job" makes, in the runner's order: the work
/// directory with its read check (`JobRunner.cs:146-158`), the tool cache
/// (`:175`), `_temp` (`TempDirectoryManager`), the pipeline directory and
/// the workspace (`PipelineDirectoryManager.cs:106-116`), and
/// `_temp/_github_workflow` (`ExecutionContext.cs:1325`).
///
/// `OpenRunner` deviation (not runner behaviour): the externals and
/// `_actions` are made here too, because the container mounts them and
/// nothing else makes them before stage 4. `_temp` keeps its contents; its
/// cleaning comes with stage 2.11.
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

/// The directories `MountWellKnownDirectories` makes after the pull and
/// before the create (`ContainerOperationProvider.cs:311`, `:317`).
///
/// # Errors
///
/// [`PrepareError::Directory`] when one cannot be made.
pub fn mount(directories: &Directories) -> Result<(), PrepareError> {
    make(&directories.github_home())?;
    make(&directories.github_workflow())
}

/// Whether `SELinux` enforces, from the read of `/sys/fs/selinux/enforce`:
/// a missing file means it does not (deviation, not runner behaviour).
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

/// `Directory.CreateDirectory`: the directory and its parents, kept when
/// they are there.
fn make(path: &Path) -> Result<(), PrepareError> {
    fs::create_dir_all(path).map_err(|error| {
        PrepareError::Directory(format!(
            "Cannot create the directory '{}': {error}",
            path.display()
        ))
    })
}

/// `IOUtil.ValidateExecutePermission` (`IOUtil.cs:431-462`): the directory
/// and each one above it must list. The runner adds the .NET text of the
/// exception; `OpenRunner` adds the system's.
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
