//! The registrations directory: one subdirectory per registration under
//! `<data_dir>/registrations/`.
//!
//! A new registration is written to `.<name>.new/` and renamed to `<name>/`,
//! so a configure that stops half way never leaves a `<name>/` with some of
//! its files. A replace renames the old `<name>/` to `.<name>.old/` first and
//! deletes it after the new one is in place. A `.new` or `.old` directory
//! left by a configure that stopped is reported, never reused or deleted.

use std::fs::{self, DirBuilder, File};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::registration::{Registration, RegistrationDir, RegistrationError};

/// The subdirectory of the data directory that holds the registrations.
pub const REGISTRATIONS_DIR: &str = "registrations";

/// Mode of every directory `OpenRunner` creates here: the files hold a private key.
#[cfg(unix)]
const DIR_MODE: u32 = 0o700;

const NEW_SUFFIX: &str = ".new";
const OLD_SUFFIX: &str = ".old";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "registration name {0:?} is not valid: use letters, digits, '-', '_' and '.', with no '.' at the start"
    )]
    BadName(String),
    #[error(
        "{path} already exists; pass --registration with another name to keep it, or --replace to replace it"
    )]
    Exists { path: PathBuf },
    #[error("{path} is left from a configure that stopped; check it and remove it")]
    Leftover { path: PathBuf },
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Registration(#[from] RegistrationError),
}

fn io_error(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Fails unless `name` holds only ASCII letters, digits, `-`, `_` and `.`
/// and is not `.` or `..`.
///
/// # Errors
///
/// Returns [`StoreError::BadName`] for any other name.
pub fn check_name(name: &str) -> Result<(), StoreError> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name == "." || name == ".." || !name.chars().all(allowed) {
        return Err(StoreError::BadName(name.to_owned()));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Registrations {
    root: PathBuf,
}

impl Registrations {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join(REGISTRATIONS_DIR),
        }
    }

    /// The registrations directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of the registration `name`.
    #[must_use]
    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The registration names: the entries that do not start with `.`, sorted.
    ///
    /// # Errors
    ///
    /// Fails when the registrations directory exists but cannot be listed.
    pub fn names(&self) -> Result<Vec<String>, StoreError> {
        let mut names: Vec<String> = self
            .entries()?
            .into_iter()
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        Ok(names)
    }

    fn entries(&self) -> Result<Vec<String>, StoreError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_error(&self.root, e)),
        };
        entries
            .map(|entry| {
                entry
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .map_err(|e| io_error(&self.root, e))
            })
            .collect()
    }

    /// The `.new` and `.old` directories that a configure left when it stopped.
    ///
    /// # Errors
    ///
    /// Fails when the registrations directory exists but cannot be listed.
    pub fn leftovers(&self) -> Result<Vec<PathBuf>, StoreError> {
        let mut found: Vec<PathBuf> = self
            .entries()?
            .into_iter()
            .filter(|name| {
                name.starts_with('.') && (name.ends_with(NEW_SUFFIX) || name.ends_with(OLD_SUFFIX))
            })
            .map(|name| self.root.join(name))
            .collect();
        found.sort();
        Ok(found)
    }

    /// The checks of [`Registrations::prepare`] without creating anything,
    /// for a name known before the configure talks to GitHub.
    ///
    /// # Errors
    ///
    /// As [`Registrations::prepare`], except for directory creation.
    pub fn check(&self, name: &str, replace: bool) -> Result<(), StoreError> {
        self.checked(name, replace).map(drop)
    }

    fn checked(&self, name: &str, replace: bool) -> Result<Staging, StoreError> {
        check_name(name)?;
        // It would never be listed and so never be served.
        if name.starts_with('.') {
            return Err(StoreError::BadName(name.to_owned()));
        }
        let staging = Staging {
            root: self.root.clone(),
            new: self.root.join(format!(".{name}{NEW_SUFFIX}")),
            old: self.root.join(format!(".{name}{OLD_SUFFIX}")),
            target: self.dir(name),
            replace,
        };
        for path in [&staging.new, &staging.old] {
            if exists(path)? {
                return Err(StoreError::Leftover { path: path.clone() });
            }
        }
        staging.check_target()?;
        Ok(staging)
    }

    /// Checks the name and the directories, then creates the staging
    /// directory `.<name>.new/`. Every local check runs here, before anything
    /// is sent to GitHub.
    ///
    /// # Errors
    ///
    /// Fails when the name is not valid, a `.new` or `.old` directory of this
    /// name is left, `<name>/` exists and `replace` is false, or a directory
    /// cannot be created.
    pub fn prepare(&self, name: &str, replace: bool) -> Result<Staging, StoreError> {
        let staging = self.checked(name, replace)?;
        private_dirs()
            .recursive(true)
            .create(&self.root)
            .map_err(|e| io_error(&self.root, e))?;
        private_dirs()
            .create(&staging.new)
            .map_err(|e| io_error(&staging.new, e))?;
        Ok(staging)
    }
}

/// A builder of directories for the owner only. On Windows a directory
/// takes the access list of the one it is in.
#[cfg(unix)]
fn private_dirs() -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.mode(DIR_MODE);
    builder
}

/// A builder of directories that take the access list of the directory
/// they are in.
#[cfg(windows)]
fn private_dirs() -> DirBuilder {
    DirBuilder::new()
}

/// `path` exists, as a file, a directory or a link.
fn exists(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

fn sync_dir(path: &Path) -> Result<(), StoreError> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| io_error(path, e))
}

/// A created `.<name>.new/` directory, waiting for the registration files.
#[derive(Debug)]
pub struct Staging {
    root: PathBuf,
    new: PathBuf,
    old: PathBuf,
    target: PathBuf,
    replace: bool,
}

impl Staging {
    fn check_target(&self) -> Result<(), StoreError> {
        if !self.replace && exists(&self.target)? {
            return Err(StoreError::Exists {
                path: self.target.clone(),
            });
        }
        Ok(())
    }

    /// Writes the three files and moves the directory into place; returns
    /// the registration directory.
    ///
    /// # Errors
    ///
    /// Fails when `<name>/` appeared since [`Registrations::prepare`] and
    /// `replace` is false (the staging directory is then removed), or when a
    /// write, rename or sync fails; the `.new` or `.old` directory left by a
    /// failed rename is reported by the next configure.
    pub fn commit(self, registration: &Registration) -> Result<PathBuf, StoreError> {
        if let Err(error) = self.check_target() {
            self.discard()?;
            return Err(error);
        }
        RegistrationDir::new(&self.new).save(registration)?;
        sync_dir(&self.new)?;
        self.swap()
    }

    /// Moves `.<name>.new/` to `<name>/`; an existing `<name>/` goes to
    /// `.<name>.old/` first and is removed last.
    fn swap(self) -> Result<PathBuf, StoreError> {
        let replacing = exists(&self.target)?;
        if replacing {
            fs::rename(&self.target, &self.old).map_err(|e| io_error(&self.target, e))?;
        }
        fs::rename(&self.new, &self.target).map_err(|e| io_error(&self.new, e))?;
        sync_dir(&self.root)?;
        if replacing {
            fs::remove_dir_all(&self.old).map_err(|e| io_error(&self.old, e))?;
        }
        Ok(self.target)
    }

    /// Removes the staging directory and the files written to it.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be removed.
    pub fn discard(self) -> Result<(), StoreError> {
        fs::remove_dir_all(&self.new).map_err(|e| io_error(&self.new, e))
    }
}

#[cfg(test)]
#[path = "registrations_tests.rs"]
mod tests;
