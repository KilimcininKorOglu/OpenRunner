//! The search in one PATH directory on Windows.
//!
//! - A command that ends with an extension of PATHEXT is the name of the
//!   file. Any other command gets each extension of PATHEXT.
//! - The order of the directory listing decides between two files, not the
//!   order of PATHEXT.
//! - The found path has the spelling of the disk for a command with an
//!   extension, and the spelling of the command and of PATHEXT for another.
//! - The command may lead to a directory below the PATH directory.

use std::fs::{self, DirEntry};
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use openrunner_expr::{ends_with_ignore_case, eq_ignore_case};

use super::{WhichError, unlistable};

/// What separates the parts of PATH.
pub(super) const SEPARATOR: char = ';';

/// The extensions of a program without PATHEXT.
const EXTENSIONS: &str = ".com;.exe;.bat;.cmd;.vbs;.vbe;.js;.jse;.wsf;.wsh";

/// The attribute of a directory, and of a link to one.
const DIRECTORY: u32 = 0x10;

/// The command when it is the full path of a file. PATH is searched for any
/// other command.
pub(super) fn rooted(command: &str) -> Option<Result<String, WhichError>> {
    let path = Path::new(command);
    (path.is_absolute() && file_exists(path)).then(|| Ok(command.to_owned()))
}

/// The command in one PATH directory, if that directory holds it.
pub(super) fn search(
    command: &str,
    part: &str,
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, WhichError> {
    let Some(directory) = full_path(cwd, part).filter(|path| path.is_dir()) else {
        return Ok(None);
    };
    if Path::new(command).has_root() || command.as_bytes().get(1) == Some(&b':') {
        return Err(WhichError::Rooted);
    }
    let (below, _) = command.rsplit_once(['\\', '/']).unwrap_or_default();
    let listed = directory.join(below);
    let entries = match fs::read_dir(&listed) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(WhichError::Missing(listed.to_string_lossy().into_owned()));
        }
        Err(source) => return Err(unlistable(part, source)),
    };
    let names = Names::new(command, part, var);
    for entry in entries {
        let entry = entry.map_err(|source| unlistable(part, source))?;
        if let Some(found) = names.found(&entry, &join(part, below))
            && link_is_valid(&entry, cwd)
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// The paths that count as the command in one PATH directory.
enum Names {
    /// The command with its own extension.
    Full(String),
    /// The command with each extension of PATHEXT.
    Extended(Vec<String>),
}

impl Names {
    fn new(command: &str, part: &str, var: &dyn Fn(&str) -> Option<String>) -> Self {
        let extensions = var("PATHEXT")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| EXTENSIONS.to_owned());
        let extensions = || extensions.split(';').filter(|text| !text.is_empty());
        if extensions().any(|extension| ends_with_ignore_case(command, extension)) {
            let name = command.rsplit(['\\', '/']).next().unwrap_or_default();
            return Self::Full(name.to_owned());
        }
        // Only a name with a dot after the command is looked at.
        let path = join(part, command);
        Self::Extended(
            extensions()
                .filter(|text| text.starts_with('.'))
                .map(|text| format!("{path}{text}"))
                .collect(),
        )
    }

    /// The path that `entry` of `directory` is found by, if it counts.
    fn found(&self, entry: &DirEntry, directory: &str) -> Option<String> {
        if entry
            .metadata()
            .is_ok_and(|meta| meta.file_attributes() & DIRECTORY != 0)
        {
            return None;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = join(directory, &name);
        match self {
            Self::Full(command) => eq_ignore_case(command, &name).then_some(path),
            Self::Extended(paths) => paths
                .iter()
                .find(|wanted| eq_ignore_case(wanted, &path))
                .cloned(),
        }
    }
}

/// Anything that is not a readable link counts; a link counts when its
/// target is a file after the link's directory, joined as text, or on its
/// own.
fn link_is_valid(entry: &DirEntry, cwd: &str) -> bool {
    let path = entry.path();
    let Ok(target) = fs::read_link(&path) else {
        return true;
    };
    let directory = path.parent().unwrap_or(&path).to_string_lossy();
    let target = target.to_string_lossy();
    file_exists(Path::new(&format!("{directory}\\{target}")))
        || full_path(cwd, &target).is_some_and(|path| file_exists(&path))
}

/// Whether the path names something that is not a directory. A link counts
/// by itself.
fn file_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_attributes() & DIRECTORY == 0)
}

/// One `\` between the parts unless one of them is empty or the first ends
/// with a separator.
fn join(directory: &str, name: &str) -> String {
    if name.is_empty() || directory.ends_with(['\\', '/']) {
        format!("{directory}{name}")
    } else {
        format!("{directory}\\{name}")
    }
}

/// The absolute path of `path` from the current directory `cwd`.
fn full_path(cwd: &str, path: &str) -> Option<PathBuf> {
    std::path::absolute(Path::new(cwd).join(path)).ok()
}
