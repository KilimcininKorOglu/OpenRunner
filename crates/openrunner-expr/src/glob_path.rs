//! How a search reads the paths of a system.
//!
//! Inside a search every path and pattern is plain: it has one `/` between
//! its parts, also on Windows, where both kinds of slash separate them.
//! [`Paths::shown`] gives the form that the system uses.

use std::io;
use std::path::PathBuf;

#[derive(Clone, Copy)]
pub(crate) struct Paths {
    /// Drives, shares, `\` as a separator, and names whose case does not
    /// count.
    pub windows: bool,
}

/// The paths of the system this program runs on.
pub(crate) const HOST: Paths = Paths {
    windows: cfg!(windows),
};

impl Paths {
    /// The plain form of `path`. The two slashes before the name of a server
    /// stay.
    pub(crate) fn plain(self, path: &str) -> String {
        let separates = |ch: char| ch == '/' || self.windows && ch == '\\';
        let mut out = String::with_capacity(path.len());
        for ch in path.chars() {
            if !separates(ch) {
                out.push(ch);
            } else if !out.ends_with('/') {
                out.push('/');
            }
        }
        let slashes = path.chars().take_while(|ch| separates(*ch)).count();
        if self.windows && slashes > 1 && out.len() > 1 {
            out.insert(0, '/');
        }
        out
    }

    /// The length of the root of a plain path, 0 for a relative one: `/`,
    /// and on Windows also `C:/`, `C:` and `//server/share`.
    pub(crate) fn root_len(self, path: &str) -> usize {
        if self.windows {
            if let Some(share) = path.strip_prefix("//") {
                let mut slashes = share.match_indices('/').map(|(at, _)| at + 2);
                return slashes.nth(1).unwrap_or(path.len());
            }
            if has_drive(path) {
                return if path[2..].starts_with('/') { 3 } else { 2 };
            }
        }
        usize::from(path.starts_with('/'))
    }

    /// Whether a plain path depends on no current directory or drive.
    pub(crate) fn is_absolute(self, path: &str) -> bool {
        if self.windows {
            path.starts_with("//") || self.root_len(path) == 3
        } else {
            path.starts_with('/')
        }
    }

    /// A plain path without the slash at its end; a root keeps it.
    pub(crate) fn trimmed(self, path: &str) -> &str {
        match path.strip_suffix('/') {
            Some(rest) if rest.len() >= self.root_len(path) => rest,
            _ => path,
        }
    }

    /// The parts of a plain path. The root, when it has one, is the first.
    pub(crate) fn segments(self, path: &str) -> Vec<&str> {
        let (root, rest) = path.split_at(self.root_len(path));
        if root.is_empty() {
            return rest.split('/').collect();
        }
        let mut out = vec![root];
        if !rest.is_empty() {
            out.extend(rest.strip_prefix('/').unwrap_or(rest).split('/'));
        }
        out
    }

    /// The directory of a plain path; a root has none.
    pub(crate) fn parent(self, path: &str) -> Option<&str> {
        let root = self.root_len(path);
        if path.len() <= root {
            return None;
        }
        Some(&path[..path.rfind('/').unwrap_or(0).max(root)])
    }

    /// The absolute start, and the rest, of a pattern that depends on the
    /// drive of the directory `root`: `C:name` and `/name` on Windows.
    pub(crate) fn drive_base<'a>(self, path: &'a str, root: &str) -> Option<(String, &'a str)> {
        if !self.windows || self.is_absolute(path) {
            return None;
        }
        let on_drive = has_drive(root);
        if let Some(rest) = path.strip_prefix('/') {
            return on_drive.then(|| (format!("{}:/", &root[..1]), rest));
        }
        if !has_drive(path) {
            return None;
        }
        let (drive, rest) = (&path[..1], &path[2..]);
        let here = on_drive && root[..1].eq_ignore_ascii_case(drive);
        let inside = if here { root.get(3..) } else { None };
        let mut base = format!("{drive}:/{}", inside.unwrap_or_default());
        if !rest.is_empty() && !base.ends_with('/') {
            base.push('/');
        }
        Some((base, rest))
    }

    /// Whether two names are the same.
    pub(crate) fn same(self, left: &str, right: &str) -> bool {
        left == right || self.windows && left.chars().map(fold).eq(right.chars().map(fold))
    }

    /// Whether two letters are the same.
    pub(crate) fn same_letter(self, left: char, right: char) -> bool {
        left == right || self.windows && fold(left) == fold(right)
    }

    /// Whether the letters from `low` to `high` hold `ch`, in any case.
    pub(crate) fn in_range(self, ch: char, low: char, high: char) -> bool {
        let mut range = low..=high;
        if range.contains(&ch) || !self.windows {
            return range.contains(&ch);
        }
        if ch.is_ascii() {
            // An ASCII letter is the same only as its other ASCII case.
            return range.contains(&ch.to_ascii_uppercase())
                || range.contains(&ch.to_ascii_lowercase());
        }
        range.any(|other| fold(other) == fold(ch))
    }

    /// What tells whether two searches start at the same path.
    pub(crate) fn key(self, path: &str) -> String {
        if self.windows {
            path.to_uppercase()
        } else {
            path.to_owned()
        }
    }

    pub(crate) fn separator(self) -> char {
        if self.windows { '\\' } else { '/' }
    }

    /// A plain path as the system writes it.
    pub(crate) fn shown(self, path: &str) -> String {
        if self.windows {
            path.replace('/', "\\")
        } else {
            path.to_owned()
        }
    }

    /// The path for a call to the system. On Windows it has the form in
    /// which every name stands for itself: without it `a.` opens `a`, and
    /// `NUL` a device.
    pub(crate) fn on_disk(self, path: &str) -> PathBuf {
        if !self.windows {
            return path.into();
        }
        match path.strip_prefix(r"\\") {
            Some(share) => format!(r"\\?\UNC\{share}").into(),
            None => format!(r"\\?\{path}").into(),
        }
    }

    /// Whether `err` tells that nothing has the name. Windows gives another
    /// error for a name that no file can have. A server or a share that does
    /// not answer is no missing file.
    pub(crate) fn is_missing(self, err: &io::Error) -> bool {
        const BAD_NETPATH: i32 = 53;
        const BAD_NET_NAME: i32 = 67;
        match err.kind() {
            io::ErrorKind::NotFound => {
                !(self.windows && matches!(err.raw_os_error(), Some(BAD_NETPATH | BAD_NET_NAME)))
            }
            io::ErrorKind::InvalidFilename => self.windows,
            _ => false,
        }
    }
}

fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

/// The upper-case letter of `ch` when it is one letter. A letter outside
/// ASCII never becomes an ASCII letter, and one outside the basic plane
/// stays as it is.
fn fold(ch: char) -> char {
    let mut upper = ch.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(one), None) if ch.len_utf16() == 1 && (ch.is_ascii() || !one.is_ascii()) => one,
        _ => ch,
    }
}
