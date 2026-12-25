//! Finds commands on PATH or as rooted files.
//!
//! The expected results for `docker` on Unix are in
//! `tests/fixtures/docker/which-results.jsonl`, and the ones for Windows in
//! `tests/fixtures/which/windows-results.jsonl`:
//!
//! - PATH is split on `:`, or on `;` on Windows, and empty parts are
//!   dropped; each part goes through `%NAME%` expansion, once.
//! - A path is made absolute against the current directory as text: `..`
//!   removes the part before it, even when that part is a symbolic link.
//! - In each directory the entry with the name of the command counts unless
//!   it is a directory or a link to one. The execute bit is not checked.
//! - A link counts when its target, read as text after the link's directory
//!   or on its own, names something that is not a directory. A broken link
//!   counts as something. A link that cannot be read counts as a file.
//! - A directory that cannot be listed for lack of permission is passed over.
//!
//! The process environment and current directory come from the caller.

use std::io;

#[cfg_attr(unix, path = "which_unix.rs")]
#[cfg_attr(windows, path = "which_windows.rs")]
mod system;

/// The command looked for.
pub const COMMAND: &str = "docker";

/// Why the requested command was not found.
#[derive(Debug, thiserror::Error)]
pub enum WhichError {
    /// No PATH directory (or rooted file path) holds it.
    #[error("{0}: command not found")]
    NotFound(String),
    /// A PATH directory could not be listed for a reason other than a
    /// refused permission.
    #[error("cannot list the PATH directory {directory}: {source}")]
    Unlistable {
        directory: String,
        #[source]
        source: io::Error,
    },
    /// PATH was searched for a command with a drive or a root.
    #[cfg(windows)]
    #[error("Second path fragment must not be a drive or UNC name. (Parameter 'expression')")]
    Rooted,
    /// The command leads to a directory that a PATH directory does not have.
    #[cfg(windows)]
    #[error("Could not find a part of the path '{0}'.")]
    Missing(String),
}

/// Finds `command` either as a rooted file path or in PATH.
///
/// `path` is the value of PATH, `cwd` the absolute current directory and
/// `var` the value of an environment variable.
///
/// # Errors
///
/// [`WhichError::NotFound`] when no PATH directory (or rooted file) holds
/// the command, another error when a PATH directory cannot be searched.
pub fn find_command(
    command: &str,
    path: Option<&str>,
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<String, WhichError> {
    if command.is_empty() {
        return Err(WhichError::NotFound(String::new()));
    }
    if let Some(answer) = system::rooted(command) {
        return answer;
    }
    for part in path.unwrap_or_default().split(system::SEPARATOR) {
        let part = expand(part, var);
        if part.is_empty() {
            continue;
        }
        if let Some(found) = system::search(command, &part, cwd, var)? {
            return Ok(found);
        }
    }
    Err(WhichError::NotFound(command.to_owned()))
}

/// The printed docker path: the PATH part as written after
/// expansion, then the name of the program.
///
/// `path` is the value of PATH, `cwd` the absolute current directory and
/// `var` the value of an environment variable.
///
/// # Errors
///
/// The errors of [`find_command`].
pub fn find_docker(
    path: Option<&str>,
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<String, WhichError> {
    find_command(COMMAND, path, cwd, var)
}

/// Variable expansion: a `%NAME%` whose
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

fn unlistable(part: &str, source: io::Error) -> WhichError {
    WhichError::Unlistable {
        directory: part.to_owned(),
        source,
    }
}

#[cfg(test)]
#[cfg_attr(unix, path = "which_tests.rs")]
#[cfg_attr(windows, path = "which_windows_tests.rs")]
mod tests;
