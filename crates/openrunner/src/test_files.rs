//! The permissions, links and names that tests give their files, on every
//! system.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::path::Path;
use std::time::SystemTime;

use crate::files::FileError;

#[cfg(unix)]
pub(crate) use std::os::unix::fs::{PermissionsExt, symlink};
#[cfg(unix)]
pub(crate) use unix::{mode, set_mode, unremovable};
#[cfg(windows)]
pub(crate) use windows::{PermissionsExt, mode, set_mode, symlink, unremovable};

/// The absolute path `path`, which starts with a slash, as every system
/// takes it.
pub(crate) fn absolute(path: &str) -> String {
    let drive = if cfg!(windows) { "C:" } else { "" };
    format!("{drive}{path}")
}

/// A `PATH` whose directories hold `sh`.
pub(crate) fn shell_path() -> String {
    if cfg!(windows) {
        std::env::var("PATH").unwrap()
    } else {
        "/usr/bin:/bin".to_owned()
    }
}

/// Whether `error` refuses a file because other accounts can read it.
pub(crate) fn is_shared(error: &FileError) -> bool {
    matches!(error, FileError::Shared { .. } | FileError::Readable { .. })
}

/// Sets when the file or directory `path` was last changed.
pub(crate) fn set_modified(path: &Path, at: SystemTime) {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.read(true);
    // The right to write the attributes, and the flag that opens a directory.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        std::os::windows::fs::OpenOptionsExt::access_mode(&mut options, 0x100),
        0x0200_0000,
    );
    options.open(path).unwrap().set_modified(at).unwrap();
}

/// A word that is not text.
#[cfg(unix)]
pub(crate) fn not_text() -> OsString {
    std::os::unix::ffi::OsStringExt::from_vec(vec![b'f', 0xff])
}

/// A word that is not text: it ends with half of a surrogate pair.
#[cfg(windows)]
pub(crate) fn not_text() -> OsString {
    std::os::windows::ffi::OsStringExt::from_wide(&[0x66, 0xd800])
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// The permission bits of `path`.
    pub(crate) fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Gives `path` the permission bits `mode`.
    pub(crate) fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    /// Keeps the file `name` in `dir` from being removed until the answer is
    /// called.
    pub(crate) fn unremovable(dir: &Path, name: &str) -> impl FnOnce() + use<> {
        assert!(dir.join(name).is_file());
        set_mode(dir, 0o500);
        let dir = dir.to_owned();
        move || set_mode(&dir, 0o700)
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::{self, OpenOptions, Permissions};
    use std::io;
    use std::os::windows::fs::{OpenOptionsExt, symlink_dir, symlink_file};
    use std::path::Path;
    use std::process::Command;

    use openrunner_windows::{readers, security};

    /// Every account, in the form that the tool of the system takes.
    const EVERYONE: &str = "*S-1-1-0";
    /// The flag that opens a directory.
    const DIRECTORY: u32 = 0x0200_0000;
    /// The others may read the file but not remove it.
    const SHARE_READ: u32 = 1;

    /// Windows has no permission bits: a file takes the access list of its
    /// directory.
    pub(crate) trait PermissionsExt {
        /// The permissions of an ordinary file, whatever `mode` is.
        fn from_mode(mode: u32) -> Self;
    }

    impl PermissionsExt for Permissions {
        fn from_mode(_mode: u32) -> Self {
            let file = std::env::current_exe().unwrap();
            fs::metadata(file).unwrap().permissions()
        }
    }

    /// The bits that say the same as the access list of `path`: those of the
    /// owner alone, or those that let everyone read it.
    pub(crate) fn mode(path: &Path) -> u32 {
        let mut options = OpenOptions::new();
        let file = options.read(true).custom_flags(DIRECTORY).open(path);
        let (owner, grants) = security::grants(&file.unwrap()).unwrap();
        let user = security::current_user().unwrap();
        let shared = readers::other_reader(&[&owner, &user], grants.as_deref()).is_some();
        match (path.is_dir(), shared) {
            (true, false) => 0o700,
            (true, true) => 0o755,
            (false, false) => 0o600,
            (false, true) => 0o644,
        }
    }

    /// Gives `path` an access list that says the same as the bits `mode`:
    /// everyone may read it, or no one may make a file in it, or neither.
    pub(crate) fn set_mode(path: &Path, mode: u32) {
        change(path, &["/remove", EVERYONE]);
        if mode & 0o044 != 0 {
            change(path, &["/grant", &format!("{EVERYONE}:(R)")]);
        }
        if path.is_dir() && mode & 0o200 == 0 {
            change(path, &["/deny", &format!("{EVERYONE}:(WD,AD)")]);
        }
    }

    fn change(path: &Path, arguments: &[&str]) {
        let mut tool = Command::new("icacls");
        let changed = tool.arg(path).args(arguments).output().unwrap();
        assert!(changed.status.success(), "{changed:?}");
    }

    /// Keeps the file `name` in `dir` from being removed until the answer is
    /// called.
    pub(crate) fn unremovable(dir: &Path, name: &str) -> impl FnOnce() + use<> {
        let mut options = OpenOptions::new();
        let file = options.read(true).share_mode(SHARE_READ);
        let held = file.open(dir.join(name)).unwrap();
        move || drop(held)
    }

    /// Makes `link` a link to the file or directory `target`.
    pub(crate) fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
        if target.as_ref().is_dir() {
            symlink_dir(target, link)
        } else {
            symlink_file(target, link)
        }
    }
}
