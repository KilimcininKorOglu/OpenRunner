//! Shared action and tool caches with job pinning and LRU eviction.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::prepare::clean_temp;

/// Default cache cap: 10 GiB.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("invalid cache key: {0}")]
    InvalidKey(String),
    #[error("cache I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("cached symlink escapes action directory: {0}")]
    UnsafeSymlink(String),
    #[error("cache entries could not be removed: {}", join_paths(.0))]
    NotRemoved(Vec<PathBuf>),
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ActionCacheKey {
    repo_key: String,
    sha: String,
}

impl ActionCacheKey {
    /// Validates `resolved_name_with_owner` and `resolved_sha` as safe two-level cache keys.
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::InvalidKey`] on empty, traversal, or non-plain segments.
    pub fn new(resolved_name_with_owner: &str, resolved_sha: &str) -> Result<Self, CacheError> {
        let sha = validate_segment(resolved_sha)?;
        let parts: Vec<&str> = resolved_name_with_owner.split(['/', '\\']).collect();
        if parts.len() < 2 {
            return Err(CacheError::InvalidKey(resolved_name_with_owner.to_owned()));
        }
        let mut clean_parts = Vec::with_capacity(parts.len());
        for part in parts {
            clean_parts.push(validate_segment(part)?);
        }
        Ok(Self {
            repo_key: clean_parts.join("__"),
            sha: sha.to_owned(),
        })
    }

    fn entry_dir(&self, root: &Path) -> PathBuf {
        root.join(&self.repo_key).join(&self.sha)
    }
}

fn validate_segment(seg: &str) -> Result<&str, CacheError> {
    let valid = !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if valid {
        Ok(seg)
    } else {
        Err(CacheError::InvalidKey(seg.to_owned()))
    }
}

#[derive(Clone, Debug)]
pub struct CacheManager {
    inner: Rc<RefCell<CacheState>>,
}

#[derive(Debug)]
struct CacheState {
    actions_dir: PathBuf,
    tools_dir: PathBuf,
    max_bytes: u64,
    active_jobs: usize,
    pinned_actions: HashMap<ActionCacheKey, usize>,
    clock: fn() -> SystemTime,
}

impl CacheManager {
    #[must_use]
    pub fn new(actions_dir: PathBuf, tools_dir: PathBuf, max_bytes: u64) -> Self {
        Self::with_clock(actions_dir, tools_dir, max_bytes, SystemTime::now)
    }

    #[must_use]
    pub fn with_clock(
        actions_dir: PathBuf,
        tools_dir: PathBuf,
        max_bytes: u64,
        clock: fn() -> SystemTime,
    ) -> Self {
        Self {
            inner: Rc::new(RefCell::new(CacheState {
                actions_dir,
                tools_dir,
                max_bytes,
                active_jobs: 0,
                pinned_actions: HashMap::new(),
                clock,
            })),
        }
    }

    #[must_use]
    pub fn actions_dir(&self) -> PathBuf {
        self.inner.borrow().actions_dir.clone()
    }

    #[must_use]
    pub fn tools_dir(&self) -> PathBuf {
        self.inner.borrow().tools_dir.clone()
    }

    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        self.inner.borrow().max_bytes
    }

    /// Sets the limit of the next eviction.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.inner.borrow_mut().max_bytes = max_bytes;
    }

    #[must_use]
    pub fn begin_job(&self) -> CacheLease {
        let mut state = self.inner.borrow_mut();
        state.active_jobs = state.active_jobs.saturating_add(1);
        CacheLease {
            manager: self.clone(),
            pinned: Vec::new(),
        }
    }

    #[must_use]
    pub fn cached_action_dir(&self, key: &ActionCacheKey) -> Option<PathBuf> {
        let state = self.inner.borrow();
        let entry = key.entry_dir(&state.actions_dir);
        if entry.is_dir() && marker_path(&entry, ".completed").is_file() {
            let _ = write_last_used(&marker_path(&entry, ".last_used"), (state.clock)());
            return Some(entry);
        }
        None
    }

    /// Atomically moves extracted `staging_dir` into the shared cache entry for `key`.
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::Io`] on filesystem failure.
    pub fn store_extracted(
        &self,
        key: &ActionCacheKey,
        staging_dir: &Path,
    ) -> Result<PathBuf, CacheError> {
        let (actions_dir, clock) = {
            let state = self.inner.borrow();
            (state.actions_dir.clone(), state.clock)
        };
        let entry = key.entry_dir(&actions_dir);
        if let Some(parent) = entry.parent() {
            fs::create_dir_all(parent)?;
        }
        let completed = marker_path(&entry, ".completed");
        let last_used = marker_path(&entry, ".last_used");
        if entry.is_dir() && completed.is_file() {
            remove_tree(staging_dir);
            write_last_used(&last_used, clock())?;
            return Ok(entry);
        }
        if entry.exists() {
            remove_tree(&entry);
        }
        fs::rename(staging_dir, &entry)?;
        write_last_used(&last_used, clock())?;
        write_atomic(&completed, &[])?;
        Ok(entry)
    }

    /// Runs LRU eviction across unpinned action entries (and tool cache entries when idle).
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::Io`] when walking fails, and
    /// [`CacheError::NotRemoved`] with the entries that still exist after
    /// removal; their size still counts against the cap.
    pub fn evict_if_needed(&self) -> Result<(), CacheError> {
        let (actions_dir, tools_dir, max_bytes, active_jobs, pinned_keys) = {
            let state = self.inner.borrow();
            let pinned: HashSet<PathBuf> = state
                .pinned_actions
                .keys()
                .map(|k| k.entry_dir(&state.actions_dir))
                .collect();
            (
                state.actions_dir.clone(),
                state.tools_dir.clone(),
                state.max_bytes,
                state.active_jobs,
                pinned,
            )
        };
        let mut entries = collect_action_entries(&actions_dir, &pinned_keys)?;
        if active_jobs == 0 {
            entries.extend(collect_tool_entries(&tools_dir)?);
        }
        let kept = evict_oldest(&mut entries, max_bytes);
        if kept.is_empty() {
            Ok(())
        } else {
            Err(CacheError::NotRemoved(kept))
        }
    }
}

/// RAII pin holding a job's used cache keys protected until job end.
pub struct CacheLease {
    manager: CacheManager,
    pinned: Vec<ActionCacheKey>,
}

impl CacheLease {
    pub fn pin(&mut self, key: &ActionCacheKey) {
        let mut state = self.manager.inner.borrow_mut();
        *state.pinned_actions.entry(key.clone()).or_insert(0) += 1;
        self.pinned.push(key.clone());
    }
}

impl Drop for CacheLease {
    fn drop(&mut self) {
        let mut state = self.manager.inner.borrow_mut();
        state.active_jobs = state.active_jobs.saturating_sub(1);
        for key in &self.pinned {
            if let Some(count) = state.pinned_actions.get_mut(key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.pinned_actions.remove(key);
                }
            }
        }
        drop(state);
        let _ = self.manager.evict_if_needed();
    }
}

struct CacheItem {
    path: PathBuf,
    sidecars: Vec<PathBuf>,
    parent_roots: Vec<PathBuf>,
    bytes: u64,
    last_used_ns: u128,
}

/// Removes the least recently used entries until the total fits `max_bytes`.
/// An entry that still exists after removal keeps its size in the total and
/// is returned.
fn evict_oldest(entries: &mut [CacheItem], max_bytes: u64) -> Vec<PathBuf> {
    let mut total: u64 = entries.iter().map(|item| item.bytes).sum();
    let mut kept = Vec::new();
    if total <= max_bytes {
        return kept;
    }
    entries.sort_by_key(|item| item.last_used_ns);
    for item in entries {
        if total <= max_bytes {
            break;
        }
        remove_tree(&item.path);
        if fs::symlink_metadata(&item.path).is_ok() {
            kept.push(item.path.clone());
            continue;
        }
        for sidecar in &item.sidecars {
            let _ = fs::remove_file(sidecar);
        }
        for parent in &item.parent_roots {
            let _ = fs::remove_dir(parent);
        }
        total = total.saturating_sub(item.bytes);
    }
    kept
}

fn collect_action_entries(
    actions_dir: &Path,
    pinned: &HashSet<PathBuf>,
) -> Result<Vec<CacheItem>, CacheError> {
    let mut items = Vec::new();
    for repo_dir in child_dirs(actions_dir)? {
        if is_temp_dir(&repo_dir) {
            continue;
        }
        for entry_dir in child_dirs(&repo_dir)? {
            if pinned.contains(&entry_dir) {
                continue;
            }
            let completed = marker_path(&entry_dir, ".completed");
            let last_used = marker_path(&entry_dir, ".last_used");
            let bytes = dir_size(&entry_dir).saturating_add(file_size(&completed));
            let last_used_ns = read_last_used(&last_used).unwrap_or_else(|| mtime_ns(&entry_dir));
            items.push(CacheItem {
                path: entry_dir,
                sidecars: vec![completed, last_used],
                parent_roots: vec![repo_dir.clone()],
                bytes,
                last_used_ns,
            });
        }
    }
    Ok(items)
}

fn collect_tool_entries(tools_dir: &Path) -> Result<Vec<CacheItem>, CacheError> {
    let mut items = Vec::new();
    for tool_dir in child_dirs(tools_dir)? {
        if is_temp_dir(&tool_dir) {
            continue;
        }
        collect_tool_dir_entries(&tool_dir, &mut items)?;
    }
    Ok(items)
}

fn collect_tool_dir_entries(tool_dir: &Path, items: &mut Vec<CacheItem>) -> Result<(), CacheError> {
    for version_dir in child_dirs(tool_dir)? {
        for arch_dir in child_dirs(&version_dir)? {
            let complete = marker_path(&arch_dir, ".complete");
            let last_used = marker_path(&arch_dir, ".last_used");
            let bytes = dir_size(&arch_dir).saturating_add(file_size(&complete));
            let last_used_ns = read_last_used(&last_used)
                .or_else(|| complete.is_file().then(|| mtime_ns(&complete)))
                .unwrap_or_else(|| mtime_ns(&arch_dir));
            items.push(CacheItem {
                path: arch_dir,
                sidecars: vec![complete, last_used],
                parent_roots: vec![version_dir.clone(), tool_dir.to_path_buf()],
                bytes,
                last_used_ns,
            });
        }
    }
    Ok(())
}

fn child_dirs(dir: &Path) -> Result<Vec<PathBuf>, CacheError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_symlink() && meta.is_dir() {
            out.push(path);
        }
    }
    Ok(out)
}

fn is_temp_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with("_tmp_"))
}

fn marker_path(entry_dir: &Path, suffix: &str) -> PathBuf {
    let mut os = entry_dir.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn file_size(path: &Path) -> u64 {
    fs::symlink_metadata(path).map_or(0, |meta| meta.len())
}

/// The bytes of the files under `dir`. No link is followed, and what cannot
/// be read counts as empty.
#[must_use]
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return u64::try_from(fs::read_link(dir).map_or(0, |p| p.as_os_str().len())).unwrap_or(0);
    }
    if !meta.is_dir() {
        return meta.len();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .fold(0_u64, |acc, e| acc.saturating_add(dir_size(&e.path())))
}

fn write_last_used(path: &Path, now: SystemTime) -> io::Result<()> {
    let ns = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    write_atomic(path, ns.to_string().as_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path has no parent directory",
        ));
    };
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}", std::process::id()));
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

fn read_last_used(path: &Path) -> Option<u128> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn mtime_ns(path: &Path) -> u128 {
    fs::symlink_metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn remove_tree(path: &Path) {
    clean_temp(path);
    let _ = fs::remove_dir(path);
}

/// Mirrors `cached_dir` into `dest_dir` via hardlinks (copy fallback) and writes `.completed`.
///
/// # Errors
///
/// Refuses symlinks escaping `cached_dir` or filesystem failures.
pub fn materialize_action(cached_dir: &Path, dest_dir: &Path) -> Result<(), CacheError> {
    let completed = marker_path(dest_dir, ".completed");
    if dest_dir.exists() {
        remove_tree(dest_dir);
    }
    if completed.exists() {
        let _ = fs::remove_file(&completed);
    }
    let root = fs::canonicalize(cached_dir)?;
    fs::create_dir_all(dest_dir)?;
    copy_dir_tree(&root, cached_dir, dest_dir, 0)?;
    write_atomic(&completed, &[])?;
    Ok(())
}

fn copy_dir_tree(
    cache_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    depth: usize,
) -> Result<(), CacheError> {
    for entry in fs::read_dir(src_dir)? {
        copy_tree_entry(cache_root, &entry?, dst_dir, depth)?;
    }
    Ok(())
}

fn copy_tree_entry(
    cache_root: &Path,
    entry: &fs::DirEntry,
    dst_dir: &Path,
    depth: usize,
) -> Result<(), CacheError> {
    let src = entry.path();
    let dst = dst_dir.join(entry.file_name());
    let meta = fs::symlink_metadata(&src)?;
    if meta.file_type().is_symlink() {
        return copy_symlink(cache_root, &src, &dst, depth);
    }
    if meta.is_dir() {
        fs::create_dir_all(&dst)?;
        return copy_dir_tree(cache_root, &src, &dst, depth + 1);
    }
    if fs::hard_link(&src, &dst).is_err() {
        fs::copy(&src, &dst)?;
    }
    Ok(())
}

fn copy_symlink(cache_root: &Path, src: &Path, dst: &Path, depth: usize) -> Result<(), CacheError> {
    let link_target = fs::read_link(src)?;
    validate_cached_symlink(cache_root, src, &link_target, depth)?;
    std::os::unix::fs::symlink(link_target, dst)?;
    Ok(())
}

fn validate_cached_symlink(
    cache_root: &Path,
    src: &Path,
    link_target: &Path,
    depth: usize,
) -> Result<(), CacheError> {
    if link_target.is_absolute() {
        return Err(CacheError::UnsafeSymlink(src.display().to_string()));
    }
    let mut current = i64::try_from(depth).unwrap_or(i64::MAX);
    for comp in link_target.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => current += 1,
            Component::ParentDir => {
                current -= 1;
                if current < 0 {
                    return Err(CacheError::UnsafeSymlink(src.display().to_string()));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(CacheError::UnsafeSymlink(src.display().to_string()));
            }
        }
    }
    if let Ok(resolved) = fs::canonicalize(src)
        && !resolved.starts_with(cache_root)
    {
        return Err(CacheError::UnsafeSymlink(src.display().to_string()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
