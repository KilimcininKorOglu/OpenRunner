//! Safe `.tar.gz` extraction and file SHA-256 verification.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::digest::{Context, SHA256};
use flate2::read::GzDecoder;
use tar::{Archive, Entry, EntryType};

/// Default cap on total uncompressed bytes written by one archive extraction (512 MiB).
pub const DEFAULT_MAX_EXTRACT_BYTES: u64 = 512 * 1024 * 1024;

const BUF_SIZE: usize = 16 * 1024;
const HEX: &[u8; 16] = b"0123456789abcdef";

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("failed to read archive: {0}")]
    Io(#[from] io::Error),
    #[error("archive entry path is not safe: {0}")]
    UnsafePath(String),
    #[error("archive symlink target escapes destination: {0}")]
    SymlinkEscape(String),
    #[error("archive hardlink target is not safe: {0}")]
    HardlinkEscape(String),
    #[error("unsupported archive entry type")]
    UnsupportedEntry,
    #[error("archive with strip_top_dir must have a single top directory")]
    MultipleTopDirs,
    #[error("extracted archive size exceeds limit of {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("{0}")]
    Damaged(String),
    #[error("'{}' contains '{count}' directories", archive.display())]
    Directories { archive: PathBuf, count: usize },
}

struct ExtractState<'a> {
    dest_root: &'a Path,
    strip_top_dir: bool,
    top_dir: Option<OsString>,
    max_bytes: u64,
    remaining: u64,
}

/// Extracts `.tar.gz` `archive` into `dest`, optionally stripping a single top-level directory.
///
/// # Errors
///
/// Rejects path traversal, escaping symlinks/hardlinks, unsupported entry types,
/// multiple top directories when `strip_top_dir` is set, or payloads above `max_bytes`.
pub fn extract_tar_gz(
    archive: &Path,
    dest: &Path,
    strip_top_dir: bool,
    max_bytes: u64,
) -> Result<(), ArchiveError> {
    fs::create_dir_all(dest)?;
    let dest_root = fs::canonicalize(dest)?;
    let file = File::open(archive)?;
    let gz = GzDecoder::new(BufReader::with_capacity(BUF_SIZE, file));
    let mut tar = Archive::new(gz);
    let mut state = ExtractState {
        dest_root: &dest_root,
        strip_top_dir,
        top_dir: None,
        max_bytes,
        remaining: max_bytes,
    };
    let entries = tar.entries()?;
    for item in entries {
        process_entry(&mut state, item?)?;
    }
    Ok(())
}

/// Returns the lowercase hex SHA-256 digest of `path`.
///
/// # Errors
///
/// Fails when `path` cannot be opened or read.
pub fn sha256_file(path: &Path) -> Result<String, ArchiveError> {
    let mut file = File::open(path)?;
    let mut hasher = Context::new(&SHA256);
    let mut buf = [0_u8; BUF_SIZE];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let digest = hasher.finish();
    Ok(hex_encode(digest.as_ref()))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn is_metadata_entry(kind: EntryType) -> bool {
    matches!(
        kind,
        EntryType::XGlobalHeader
            | EntryType::XHeader
            | EntryType::GNULongName
            | EntryType::GNULongLink
    )
}

fn process_entry<R: Read>(
    state: &mut ExtractState<'_>,
    entry: Entry<'_, R>,
) -> Result<(), ArchiveError> {
    let kind = entry.header().entry_type();
    if is_metadata_entry(kind) {
        return Ok(());
    }
    let raw_path = entry.path()?.into_owned();
    let rel = resolve_parts(
        &raw_path,
        kind.is_dir(),
        state.strip_top_dir,
        &mut state.top_dir,
    )?;
    if rel.is_empty() {
        return Ok(());
    }
    let mode = entry.header().mode().unwrap_or(0o644);
    dispatch_entry(state, kind, &rel, entry, mode)
}

fn dispatch_entry<R: Read>(
    state: &mut ExtractState<'_>,
    kind: EntryType,
    rel: &[OsString],
    entry: Entry<'_, R>,
    mode: u32,
) -> Result<(), ArchiveError> {
    match kind {
        EntryType::Directory => extract_dir(state.dest_root, rel, mode),
        EntryType::Regular | EntryType::Continuous => extract_file(state, rel, entry, mode),
        EntryType::Symlink => extract_symlink(state.dest_root, rel, &entry),
        EntryType::Link => extract_hardlink(state, rel, &entry),
        _ => Err(ArchiveError::UnsupportedEntry),
    }
}

fn safe_components(path: &Path) -> Result<Vec<OsString>, ArchiveError> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                if part.as_encoded_bytes().contains(&0) {
                    return Err(ArchiveError::UnsafePath(path.display().to_string()));
                }
                parts.push(part.to_os_string());
            }
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                return Err(ArchiveError::UnsafePath(path.display().to_string()));
            }
        }
    }
    Ok(parts)
}

fn resolve_parts(
    path: &Path,
    is_dir: bool,
    strip_top_dir: bool,
    top_dir: &mut Option<OsString>,
) -> Result<Vec<OsString>, ArchiveError> {
    let parts = safe_components(path)?;
    if !strip_top_dir || parts.is_empty() {
        return Ok(parts);
    }
    let first = &parts[0];
    match top_dir {
        Some(expected) if expected != first => return Err(ArchiveError::MultipleTopDirs),
        Some(_) => {}
        None => *top_dir = Some(first.clone()),
    }
    if parts.len() == 1 && !is_dir {
        return Err(ArchiveError::MultipleTopDirs);
    }
    Ok(parts[1..].to_vec())
}

fn prepare_parent(dest_root: &Path, parents: &[OsString]) -> Result<PathBuf, ArchiveError> {
    let mut current = dest_root.to_path_buf();
    for part in parents {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(ArchiveError::UnsafePath(current.display().to_string()));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(err) => return Err(ArchiveError::Io(err)),
        }
    }
    let canon = fs::canonicalize(&current)?;
    if !canon.starts_with(dest_root) {
        return Err(ArchiveError::UnsafePath(current.display().to_string()));
    }
    Ok(canon)
}

pub(crate) fn target_location(dest_root: &Path, rel: &[OsString]) -> Result<PathBuf, ArchiveError> {
    let Some((leaf, parents)) = rel.split_last() else {
        return Err(ArchiveError::UnsafePath(String::new()));
    };
    let parent = prepare_parent(dest_root, parents)?;
    Ok(parent.join(leaf))
}

fn remove_existing_non_dir(path: &Path) -> Result<(), ArchiveError> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        crate::modes::remove_file(path)?;
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32, extra: u32) -> io::Result<()> {
    crate::modes::set(path, (mode & 0o777) | extra)
}

pub(crate) fn extract_dir(
    dest_root: &Path,
    rel: &[OsString],
    mode: u32,
) -> Result<(), ArchiveError> {
    let target = target_location(dest_root, rel)?;
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ArchiveError::UnsafePath(target.display().to_string()));
        }
    } else {
        fs::create_dir(&target)?;
    }
    set_mode(&target, mode, 0o700)?;
    Ok(())
}

fn extract_file<R: Read>(
    state: &mut ExtractState<'_>,
    rel: &[OsString],
    mut entry: Entry<'_, R>,
    mode: u32,
) -> Result<(), ArchiveError> {
    let declared = entry.header().size()?;
    if declared > state.remaining {
        return Err(ArchiveError::TooLarge {
            limit: state.max_bytes,
        });
    }
    let target = target_location(state.dest_root, rel)?;
    remove_existing_non_dir(&target)?;
    let file = File::create(&target)?;
    let written = copy_bounded(&mut entry, file, &target, state.remaining, state.max_bytes)?;
    state.remaining = state.remaining.saturating_sub(written);
    set_mode(&target, mode, 0o200)?;
    Ok(())
}

/// Copies `reader` into `file` at the path `target`, which goes again when
/// more than `remaining` bytes come. Gives the size of the file.
pub(crate) fn copy_bounded<R: Read>(
    reader: &mut R,
    file: File,
    target: &Path,
    remaining: u64,
    max_bytes: u64,
) -> Result<u64, ArchiveError> {
    let mut writer = BufWriter::with_capacity(BUF_SIZE, file);
    let mut buf = [0_u8; BUF_SIZE];
    let mut written: u64 = 0;
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        written = written.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if written > remaining {
            drop(writer);
            let _ = fs::remove_file(target);
            return Err(ArchiveError::TooLarge { limit: max_bytes });
        }
        writer.write_all(&buf[..read])?;
    }
    writer.flush()?;
    Ok(written)
}

fn extract_symlink<R: Read>(
    dest_root: &Path,
    rel: &[OsString],
    entry: &Entry<'_, R>,
) -> Result<(), ArchiveError> {
    let link_name = entry
        .link_name()?
        .ok_or_else(|| ArchiveError::SymlinkEscape("missing symlink target".to_owned()))?;
    validate_symlink_target(&link_name, rel.len().saturating_sub(1))?;
    let target = target_location(dest_root, rel)?;
    remove_existing_non_dir(&target)?;
    crate::modes::symlink(&link_name, &target)?;
    Ok(())
}

fn validate_symlink_target(link_name: &Path, parent_depth: usize) -> Result<(), ArchiveError> {
    if link_name.is_absolute() || has_nul_os_str(link_name.as_os_str()) {
        return Err(ArchiveError::SymlinkEscape(link_name.display().to_string()));
    }
    let mut depth = i64::try_from(parent_depth).unwrap_or(i64::MAX);
    for component in link_name.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(ArchiveError::SymlinkEscape(link_name.display().to_string()));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::SymlinkEscape(link_name.display().to_string()));
            }
        }
    }
    Ok(())
}

fn extract_hardlink<R: Read>(
    state: &mut ExtractState<'_>,
    rel: &[OsString],
    entry: &Entry<'_, R>,
) -> Result<(), ArchiveError> {
    let link_name = entry
        .link_name()?
        .ok_or_else(|| ArchiveError::HardlinkEscape("missing hardlink target".to_owned()))?;
    let rel_target = resolve_parts(&link_name, false, state.strip_top_dir, &mut state.top_dir)
        .map_err(|_| ArchiveError::HardlinkEscape(link_name.display().to_string()))?;
    if rel_target.is_empty() {
        return Err(ArchiveError::HardlinkEscape(
            link_name.display().to_string(),
        ));
    }
    let source = resolve_existing_regular(state.dest_root, &rel_target)?;
    let target = target_location(state.dest_root, rel)?;
    remove_existing_non_dir(&target)?;
    fs::hard_link(source, target)?;
    Ok(())
}

fn resolve_existing_regular(dest_root: &Path, rel: &[OsString]) -> Result<PathBuf, ArchiveError> {
    let Some((leaf, parents)) = rel.split_last() else {
        return Err(ArchiveError::HardlinkEscape(String::new()));
    };
    let parent = prepare_parent(dest_root, parents)?;
    let source = parent.join(leaf);
    let meta = fs::symlink_metadata(&source)?;
    if meta.file_type().is_symlink() || meta.is_dir() {
        return Err(ArchiveError::HardlinkEscape(source.display().to_string()));
    }
    Ok(source)
}

fn has_nul_os_str(text: &OsStr) -> bool {
    text.as_encoded_bytes().contains(&0)
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
