//! Safe `.zip` extraction with the file names of Windows, on every system.
//!
//! The expected results are in `tests/fixtures/zip/`.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufReader, ErrorKind};
use std::path::{Path, PathBuf};

use zip::ZipReadOptions;
use zip::read::{Config, ZipFileEntry};
use zip::result::ZipError;
use zip::unstable::read::ZipIterable;

use crate::archive::{ArchiveError, copy_bounded, extract_dir, target_location};

/// Extracts the `.zip` file `archive` into `dest`. An entry that is a link
/// becomes a file that holds its target.
///
/// # Errors
///
/// Rejects an entry that leaves `dest` or whose file exists already, a
/// damaged archive, and payloads above `max_bytes`.
pub fn extract_zip(archive: &Path, dest: &Path, max_bytes: u64) -> Result<(), ArchiveError> {
    fs::create_dir_all(dest)?;
    let mut extraction = Extraction {
        root: fs::canonicalize(dest)?,
        contents: BufReader::new(File::open(archive)?),
        max_bytes,
        remaining: max_bytes,
    };
    let names = BufReader::new(File::open(archive)?);
    let mut zip = ZipIterable::try_new(names, Config::default())?;
    for entry in zip.files()? {
        extraction.extract(entry?)?;
    }
    Ok(())
}

struct Extraction {
    root: PathBuf,
    /// The archive, from which the data of the entries is read.
    contents: BufReader<File>,
    max_bytes: u64,
    remaining: u64,
}

impl Extraction {
    fn extract(&mut self, entry: ZipFileEntry<'_>) -> Result<(), ArchiveError> {
        let name = String::from_utf8_lossy(entry.name_raw()).into_owned();
        let target = Target::of(&name)?;
        if !target.is_dir {
            return self.extract_file(&target.parts, entry);
        }
        if entry.size() > 0 {
            return Err(ArchiveError::UnsafePath(name));
        }
        if target.parts.is_empty() {
            return Ok(());
        }
        extract_dir(&self.root, &target.parts, 0o755)
    }

    /// Writes one file, which must not exist.
    fn extract_file(
        &mut self,
        parts: &[OsString],
        entry: ZipFileEntry<'_>,
    ) -> Result<(), ArchiveError> {
        let mut data = entry.with_reader(&mut self.contents, ZipReadOptions::new())?;
        let target = target_location(&self.root, parts)?;
        let file = File::create_new(&target)?;
        let written = copy_bounded(&mut data, file, &target, self.remaining, self.max_bytes);
        self.remaining -= written.map_err(|error| match error {
            ArchiveError::Io(error) => damaged(error),
            other => other,
        })?;
        Ok(())
    }
}

/// The one directory at the top of `dir`, into which `archive` was extracted.
///
/// # Errors
///
/// Fails when `dir` holds no directory or more than one.
pub fn single_directory(archive: &Path, dir: &Path) -> Result<PathBuf, ArchiveError> {
    let mut directories = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            directories.push(entry.path());
        }
    }
    let count = directories.len();
    match directories.pop() {
        Some(directory) if count == 1 => Ok(directory),
        _ => Err(ArchiveError::Directories {
            archive: archive.to_path_buf(),
            count,
        }),
    }
}

/// Where an entry goes, below the directory of the extraction.
struct Target {
    parts: Vec<OsString>,
    is_dir: bool,
}

impl Target {
    /// Both slashes separate the parts of `name`. A character that no file
    /// name may have becomes `_`, so a drive is a part like every other.
    fn of(name: &str) -> Result<Self, ArchiveError> {
        let refused = || ArchiveError::UnsafePath(name.to_owned());
        let clean = name.replace(is_forbidden, "_");
        if clean.starts_with(is_separator) {
            return Err(refused());
        }
        let is_dir = clean.ends_with(is_separator);
        let mut pieces: Vec<&str> = clean.split(is_separator).collect();
        let last = if is_dir { None } else { pieces.pop() };
        let mut parts = Vec::new();
        for piece in pieces {
            let part = piece.strip_suffix('.').filter(|part| !part.is_empty());
            push_part(&mut parts, piece, part.unwrap_or(piece)).ok_or_else(refused)?;
        }
        if let Some(last) = last {
            push_part(&mut parts, last, last.trim_end_matches(['.', ' '])).ok_or_else(refused)?;
        }
        if parts.is_empty() && !is_dir {
            return Err(refused());
        }
        Ok(Self { parts, is_dir })
    }
}

/// Follows one `piece` of a name, whose file name is `part`. None when it
/// leaves the directory or when the system would open another name.
fn push_part(parts: &mut Vec<OsString>, piece: &str, part: &str) -> Option<()> {
    match piece {
        "" | "." => {}
        ".." => {
            parts.pop()?;
        }
        _ if part.is_empty() || part.ends_with(['.', ' ']) => return None,
        _ => parts.push(part.into()),
    }
    Some(())
}

fn is_separator(c: char) -> bool {
    matches!(c, '/' | '\\')
}

fn is_forbidden(c: char) -> bool {
    matches!(c, '\0'..='\x1f' | '"' | '<' | '>' | '|' | ':' | '*' | '?')
}

/// An error of the reader that comes from the bytes of the archive.
fn damaged(error: io::Error) -> ArchiveError {
    match error.kind() {
        ErrorKind::InvalidData
        | ErrorKind::InvalidInput
        | ErrorKind::UnexpectedEof
        | ErrorKind::Unsupported => ArchiveError::Damaged(error.to_string()),
        _ => ArchiveError::Io(error),
    }
}

impl From<ZipError> for ArchiveError {
    fn from(error: ZipError) -> Self {
        match error {
            ZipError::Io(error) => damaged(error),
            other => Self::Damaged(other.to_string()),
        }
    }
}

#[cfg(test)]
#[path = "unzip_tests.rs"]
mod tests;
