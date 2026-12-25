//! The programs that Git brings to Windows, such as `gzip`. An action that
//! saves a cache needs them, and Git does not always put their directory on
//! the search path.

use std::path::{Path, PathBuf};

use openrunner_expr::eq_ignore_case;
use openrunner_worker::env_names::EnvNames;

const PROGRAM_FILES: &str = "ProgramFiles";

/// The search path of `env` with the directory of the programs at its end, so
/// that a program of the system with the same name comes first. `None` when
/// Git is not there or the search path has the directory.
#[must_use]
pub fn search_path(env: &[(String, String)], names: EnvNames) -> Option<String> {
    let directory = directory(Path::new(&names.get(env, PROGRAM_FILES)?))?;
    let directory = directory.to_str()?;
    let held = names.get(env, names.path()).unwrap_or_default();
    let separator = names.path_separator();
    let same = |part: &str| eq_ignore_case(part.trim_end_matches(['\\', '/']), directory);
    if held.split(separator).any(same) {
        return None;
    }
    let held = held.trim_end_matches(separator);
    if held.is_empty() {
        return Some(directory.to_owned());
    }
    Some(format!("{held}{separator}{directory}"))
}

fn directory(program_files: &Path) -> Option<PathBuf> {
    let directory = program_files.join("Git").join("usr").join("bin");
    (program_files.is_absolute() && directory.is_dir()).then_some(directory)
}

#[cfg(test)]
#[path = "git_programs_tests.rs"]
mod tests;
