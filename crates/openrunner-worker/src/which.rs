//! Finds the docker command as the runner does when it starts its docker
//! command manager: `WhichUtil.Which("docker", require: true)`
//! (`DockerCommandManager.cs:49`, `WhichUtil.cs:9-129`, the Linux branch).
//!
//! The rules come from the runner's own code run in a .NET container
//! (`tests/fixtures/docker/which-results.jsonl`):
//!
//! - PATH is split on `:` and empty parts are dropped; each part goes
//!   through .NET's `%NAME%` expansion, once.
//! - A path is made absolute against the current directory as text, the way
//!   .NET's `Path.GetFullPath` does: `..` removes the part before it, even
//!   when that part is a symbolic link.
//! - In each directory the entry named exactly `docker` counts unless it is
//!   a directory or a link to one. The execute bit is not checked.
//! - A link counts when its target, read as text after the link's directory
//!   or on its own, names something that is not a directory. A broken link
//!   counts as something. A link that cannot be read counts as a file.
//! - A directory that cannot be listed for lack of permission is passed over.
//!
//! The process environment and current directory come from the caller.

use std::fs;
use std::io;

/// The command the runner looks for.
pub const COMMAND: &str = "docker";

/// Why the docker command was not found.
#[derive(Debug, thiserror::Error)]
pub enum WhichError {
    /// No PATH directory holds it: the message of the runner's
    /// `FileNotFoundException` (`WhichUtil.cs:122-124`).
    #[error("docker: command not found")]
    NotFound,
    /// A PATH directory could not be listed for a reason other than a
    /// refused permission. The runner fails with the .NET exception's own
    /// text here (deviation, not runner behaviour).
    #[error("cannot list the PATH directory {directory}: {source}")]
    Unlistable {
        directory: String,
        #[source]
        source: io::Error,
    },
}

/// The docker path as the runner prints it: the PATH part as written after
/// expansion, then `/docker`.
///
/// `path` is the value of PATH, `cwd` the absolute current directory and
/// `var` the value of an environment variable.
///
/// # Errors
///
/// [`WhichError::NotFound`] when no PATH directory holds the command,
/// [`WhichError::Unlistable`] when one cannot be listed.
pub fn find_docker(
    path: Option<&str>,
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<String, WhichError> {
    for part in path.unwrap_or_default().split(':') {
        let part = expand(part, var);
        if part.is_empty() {
            continue;
        }
        if let Some(found) = search(&part, cwd)? {
            return Ok(found);
        }
    }
    Err(WhichError::NotFound)
}

/// `Environment.ExpandEnvironmentVariables` on Unix: a `%NAME%` whose
/// variable is set becomes its value; any other `%` stays and may start the
/// next name.
fn expand(text: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
    let bytes = text.as_bytes();
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    while last < text.len() {
        let Some(offset) = bytes[last + 1..].iter().position(|&byte| byte == b'%') else {
            break;
        };
        let next = last + 1 + offset;
        if bytes[last] == b'%'
            && let Some(value) = var(&text[last + 1..next])
        {
            result.push_str(&value);
            last = next + 1;
            continue;
        }
        result.push_str(&text[last..next]);
        last = next;
    }
    result.push_str(&text[last..]);
    result
}

/// The command in one PATH directory, if that directory holds it.
fn search(part: &str, cwd: &str) -> Result<Option<String>, WhichError> {
    let directory = full_path(cwd, part);
    if !fs::metadata(&directory).is_ok_and(|meta| meta.is_dir()) {
        return Ok(None);
    }
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        Err(source) => return Err(unlistable(part, source)),
    };
    for entry in entries {
        let entry = entry.map_err(|source| unlistable(part, source))?;
        if entry.file_name() != COMMAND || is_directory(&entry) {
            continue;
        }
        let found = join(part, COMMAND);
        if link_is_valid(&full_path(cwd, &found), cwd) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn unlistable(part: &str, source: io::Error) -> WhichError {
    WhichError::Unlistable {
        directory: part.to_owned(),
        source,
    }
}

/// Whether `Directory.EnumerateFiles` leaves the entry out: a directory, or
/// a link whose target is one. An entry whose kind cannot be read counts as
/// a file, as .NET's enumerator counts it.
fn is_directory(entry: &fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(kind) if kind.is_symlink() => fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()),
        Ok(kind) => kind.is_dir(),
        Err(_) => false,
    }
}

/// `WhichUtil.IsPathValid`: anything that is not a readable link counts; a
/// link counts when `File.Exists` finds its target after the link's
/// directory, joined as text, or on its own.
fn link_is_valid(file: &str, cwd: &str) -> bool {
    let Ok(target) = fs::read_link(file) else {
        return true;
    };
    let target = target.to_string_lossy();
    let directory = file.rfind('/').map_or("", |slash| &file[..slash]);
    file_exists(&full_path(cwd, &format!("{directory}/{target}")))
        || file_exists(&full_path(cwd, &target))
}

/// `File.Exists`: the path counts when it, followed or not, is not a
/// directory. .NET refuses a path that ends with `/`; the kernel already
/// refuses one that names something other than a directory.
fn file_exists(path: &str) -> bool {
    fs::metadata(path)
        .or_else(|_| fs::symlink_metadata(path))
        .is_ok_and(|meta| !meta.is_dir())
}

/// `Path.Join`: one `/` between the parts unless the first ends with one.
fn join(directory: &str, name: &str) -> String {
    if directory.ends_with('/') {
        format!("{directory}{name}")
    } else {
        format!("{directory}/{name}")
    }
}

/// `Path.GetFullPath` on Unix: the path after `cwd` unless it starts with
/// `/`, with empty and `.` parts dropped and each `..` removing the part
/// before it. A trailing `/` stays.
fn full_path(cwd: &str, path: &str) -> String {
    let joined = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("{cwd}/{path}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut full = format!("/{}", parts.join("/"));
    if joined.ends_with('/') && !parts.is_empty() {
        full.push('/');
    }
    full
}

#[cfg(test)]
#[path = "which_tests.rs"]
mod tests;
