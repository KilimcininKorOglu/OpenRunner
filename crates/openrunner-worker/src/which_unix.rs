//! The search in one PATH directory on Unix.

use std::fs;
use std::io;

use super::{WhichError, unlistable};

/// What separates the parts of PATH.
pub(super) const SEPARATOR: char = ':';

/// The answer for a command that is an absolute path, or `None` for a
/// command that PATH is searched for.
pub(super) fn rooted(command: &str) -> Option<Result<String, WhichError>> {
    if !command.starts_with('/') {
        return None;
    }
    Some(if fs::metadata(command).is_ok_and(|meta| meta.is_file()) {
        Ok(command.to_owned())
    } else {
        Err(WhichError::NotFound(command.to_owned()))
    })
}

/// The command in one PATH directory, if that directory holds it.
pub(super) fn search(
    command: &str,
    part: &str,
    cwd: &str,
    _var: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, WhichError> {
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
        if entry.file_name() != command || is_directory(&entry) {
            continue;
        }
        let found = join(part, command);
        if link_is_valid(&full_path(cwd, &found), cwd) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Whether the file listing leaves the entry out: a directory, or a link
/// whose target is one. An entry whose kind cannot be read counts as a file.
fn is_directory(entry: &fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(kind) if kind.is_symlink() => fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()),
        Ok(kind) => kind.is_dir(),
        Err(_) => false,
    }
}

/// Anything that is not a readable link counts; a link counts when
/// [`file_exists`] finds its target after the link's directory, joined as
/// text, or on its own.
fn link_is_valid(file: &str, cwd: &str) -> bool {
    let Ok(target) = fs::read_link(file) else {
        return true;
    };
    let target = target.to_string_lossy();
    let directory = file.rfind('/').map_or("", |slash| &file[..slash]);
    file_exists(&full_path(cwd, &format!("{directory}/{target}")))
        || file_exists(&full_path(cwd, &target))
}

/// The path counts when it, followed or not, is not a directory. A path
/// that ends with `/` and names something other than a directory is refused
/// by the kernel.
fn file_exists(path: &str) -> bool {
    fs::metadata(path)
        .or_else(|_| fs::symlink_metadata(path))
        .is_ok_and(|meta| !meta.is_dir())
}

/// One `/` between the parts unless the first ends with one.
fn join(directory: &str, name: &str) -> String {
    if directory.ends_with('/') {
        format!("{directory}{name}")
    } else {
        format!("{directory}/{name}")
    }
}

/// The absolute path: the path after `cwd` unless it starts with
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
