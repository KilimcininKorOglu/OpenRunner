//! The entries of the local cache server: an index in memory over one
//! directory per entry, with one size limit for all of them.
//!
//! An upload is written under `uploads/` and moves to the directory of its
//! repository once it is complete, so a directory there is always a whole
//! entry. The time an archive was last changed is the time its entry was last
//! used.
//!
//! The index never waits for the disk. A method that takes files away returns
//! their directories, and the caller removes them.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

const UPLOADS: &str = "uploads";
const ARCHIVE: &str = "archive";
const RECORD: &str = "entry.json";

/// The longest key and version.
const MAX_TEXT: usize = 512;

/// The most entries, so that many small ones cannot fill the memory.
const MAX_ENTRIES: usize = 20_000;

/// The most uploads that are open at the same time.
const MAX_UPLOADS: usize = 1024;

/// What the file of an entry tells about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub repository: String,
    /// The Git ref the entry belongs to.
    pub scope: String,
    pub key: String,
    pub version: String,
    pub size: u64,
    pub created: SystemTime,
}

#[derive(Debug)]
struct Entry {
    record: Record,
    dir: PathBuf,
    used: SystemTime,
}

/// An entry that is not complete.
#[derive(Debug)]
struct Upload {
    record: Record,
    dir: PathBuf,
    /// The end of each part by its start, and whether it was written.
    parts: BTreeMap<u64, (u64, bool)>,
    is_closed: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Refused {
    #[error("the cache entry already exists")]
    AlreadyExists,
    #[error("there is no such cache entry")]
    Unknown,
    #[error("the cache entry is larger than the limit of the cache server")]
    TooLarge,
    #[error("too many cache entries are written at the same time")]
    TooMany,
    #[error("the request is not valid: {0}")]
    Invalid(&'static str),
}

/// An entry that a lookup found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: u64,
    pub record: Record,
    pub archive: PathBuf,
}

/// The files of an upload that is complete.
#[derive(Debug)]
pub struct Finished {
    record: Record,
    from: PathBuf,
    to: PathBuf,
}

/// The index of the entries.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    max_bytes: u64,
    last_id: u64,
    entries: BTreeMap<u64, Entry>,
    uploads: BTreeMap<u64, Upload>,
}

impl Store {
    /// Reads the entries under `dir` and removes the uploads that an earlier
    /// process did not complete and what is no whole entry. It waits for the
    /// disk.
    ///
    /// # Errors
    ///
    /// Fails when a directory cannot be read or something cannot be removed.
    pub fn load(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let mut store = Self {
            dir: dir.to_path_buf(),
            max_bytes,
            last_id: 0,
            entries: BTreeMap::new(),
            uploads: BTreeMap::new(),
        };
        private_dirs(dir)?;
        remove_uploads(dir)?;
        for repository in directories(dir)? {
            for dir in directories(&repository)? {
                store.add_from_disk(dir)?;
            }
        }
        Ok(store)
    }

    fn add_from_disk(&mut self, dir: PathBuf) -> io::Result<()> {
        let Some((record, used)) = read_entry(&dir)? else {
            return fs::remove_dir_all(dir);
        };
        let id = self.next_id();
        self.entries.insert(id, Entry { record, dir, used });
        Ok(())
    }

    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Puts another limit in use and returns the directories of the entries
    /// that are over it.
    pub fn set_max_bytes(&mut self, max_bytes: u64) -> Vec<PathBuf> {
        self.max_bytes = max_bytes;
        self.make_room(0)
    }

    /// The entry of `repository` for the first of `keys` that has one. Every
    /// key is looked for in one scope before the next scope; a key takes the
    /// entry with the same key, else the newest one whose key starts with it.
    /// The entry counts as used at `now`.
    pub fn find(
        &mut self,
        repository: &str,
        scopes: &[&str],
        (keys, version): (&[&str], &str),
        now: SystemTime,
    ) -> Option<Found> {
        let id = scopes.iter().find_map(|scope| {
            keys.iter()
                .filter(|key| !key.is_empty())
                .find_map(|key| self.best(repository, scope, key, version))
        })?;
        let entry = self.entries.get_mut(&id)?;
        entry.used = now;
        Some(found(id, entry))
    }

    fn best(&self, repository: &str, scope: &str, key: &str, version: &str) -> Option<u64> {
        self.entries
            .iter()
            .filter(|(_, Entry { record, .. })| {
                record.repository == repository
                    && record.scope == scope
                    && record.version == version
                    && record.key.starts_with(key)
            })
            .max_by_key(|(id, Entry { record, .. })| (record.key == key, record.created, **id))
            .map(|(id, _)| *id)
    }

    /// The entry `id` when it belongs to `repository` and one of `scopes`.
    #[must_use]
    pub fn get(&self, id: u64, repository: &str, scopes: &[&str]) -> Option<Found> {
        let entry = self.entries.get(&id)?;
        let is_open =
            entry.record.repository == repository && scopes.contains(&entry.record.scope.as_str());
        is_open.then(|| found(id, entry))
    }

    /// The entries of `repository` in `scopes` whose key starts with `key`.
    #[must_use]
    pub fn list(&self, repository: &str, scopes: &[&str], key: &str) -> Vec<Record> {
        self.entries
            .values()
            .map(|entry| &entry.record)
            .filter(|record| {
                record.repository == repository
                    && scopes.contains(&record.scope.as_str())
                    && record.key.starts_with(key)
            })
            .cloned()
            .collect()
    }

    /// Opens an upload for `record`, whose size is the announced one or zero.
    /// Returns its id, its directory, which the caller makes with
    /// [`create_upload`], and the directories of the entries that made room.
    ///
    /// # Errors
    ///
    /// Fails when the key is taken or not valid, or there is no room.
    pub fn reserve(
        &mut self,
        record: Record,
        name: &str,
    ) -> Result<(u64, PathBuf, Vec<PathBuf>), Refused> {
        check_text(&record)?;
        if self.is_taken(&record) {
            return Err(Refused::AlreadyExists);
        }
        if self.uploads.len() >= MAX_UPLOADS {
            return Err(Refused::TooMany);
        }
        self.check_room(record.size)?;
        let removed = self.make_room(record.size);
        let id = self.next_id();
        let dir = self.dir.join(UPLOADS).join(name);
        let upload = Upload {
            record,
            dir: dir.clone(),
            parts: BTreeMap::new(),
            is_closed: false,
        };
        self.uploads.insert(id, upload);
        Ok((id, dir, removed))
    }

    fn is_taken(&self, wanted: &Record) -> bool {
        let entries = self.entries.values().map(|entry| &entry.record);
        let uploads = self.uploads.values().map(|upload| &upload.record);
        entries.chain(uploads).any(|record| {
            record.repository == wanted.repository
                && record.scope == wanted.scope
                && record.key == wanted.key
                && record.version == wanted.version
        })
    }

    /// Takes the bytes from `start` up to `end` of the upload `id` into
    /// account before they are written. Returns the archive and the
    /// directories of the entries that made room. The same part may come
    /// again, because a client that got no answer sends it again.
    ///
    /// # Errors
    ///
    /// Fails when the part overlaps another one or there is no room.
    pub fn begin_part(
        &mut self,
        id: u64,
        start: u64,
        end: u64,
    ) -> Result<(PathBuf, Vec<PathBuf>), Refused> {
        let upload = self.uploads.get(&id).filter(|upload| !upload.is_closed);
        let upload = upload.ok_or(Refused::Unknown)?;
        if start >= end || upload.overlaps(start, end) {
            return Err(Refused::Invalid("the range overlaps another one"));
        }
        let more = end.saturating_sub(upload.record.size);
        self.check_room(more)?;
        let removed = self.make_room(more);
        let upload = self.uploads.get_mut(&id).ok_or(Refused::Unknown)?;
        upload.record.size = upload.record.size.max(end);
        upload.parts.insert(start, (end, false));
        Ok((upload.dir.join(ARCHIVE), removed))
    }

    /// Notes that the part at `start` of the upload `id` is written.
    pub fn finish_part(&mut self, id: u64, start: u64) {
        let upload = self.uploads.get_mut(&id);
        if let Some(part) = upload.and_then(|upload| upload.parts.get_mut(&start)) {
            part.1 = true;
        }
    }

    /// Closes the upload `id` when its parts are exactly `size` bytes without
    /// a gap. The caller moves the files with [`Finished::keep`] and then
    /// calls [`Store::add`] or [`Store::drop_upload`].
    ///
    /// # Errors
    ///
    /// Fails when the parts are not complete.
    pub fn close(&mut self, id: u64, size: u64, now: SystemTime) -> Result<Finished, Refused> {
        let upload = self.uploads.get_mut(&id).filter(|open| !open.is_closed);
        let upload = upload.ok_or(Refused::Unknown)?;
        if upload.written() != Some(size) {
            return Err(Refused::Invalid(
                "the size is not the one of the uploaded parts",
            ));
        }
        upload.is_closed = true;
        upload.record.size = size;
        upload.record.created = now;
        let name = upload.dir.file_name().unwrap_or_default();
        Ok(Finished {
            record: upload.record.clone(),
            from: upload.dir.clone(),
            to: self.dir.join(&upload.record.repository).join(name),
        })
    }

    /// Makes the upload `id` an entry; its files are `finished`.
    pub fn add(&mut self, id: u64, finished: Finished) {
        self.uploads.remove(&id);
        let entry = Entry {
            used: finished.record.created,
            record: finished.record,
            dir: finished.to,
        };
        self.entries.insert(id, entry);
    }

    /// Forgets the upload `id` and returns its directory.
    pub fn drop_upload(&mut self, id: u64) -> Option<PathBuf> {
        self.uploads.remove(&id).map(|upload| upload.dir)
    }

    fn total(&self) -> u64 {
        let entries = self.entries.values().map(|entry| entry.record.size);
        entries.fold(self.uploading(), u64::saturating_add)
    }

    fn uploading(&self) -> u64 {
        let sizes = self.uploads.values().map(|upload| upload.record.size);
        sizes.fold(0, u64::saturating_add)
    }

    /// Fails when `more` bytes do not fit even without any entry.
    fn check_room(&self, more: u64) -> Result<(), Refused> {
        if self.uploading().saturating_add(more) > self.max_bytes {
            return Err(Refused::TooLarge);
        }
        Ok(())
    }

    /// Forgets the entries that were not used for the longest time until
    /// `more` bytes and one more entry fit, and returns their directories.
    fn make_room(&mut self, more: u64) -> Vec<PathBuf> {
        let mut total = self.total().saturating_add(more);
        let mut removed = Vec::new();
        while total > self.max_bytes || self.entries.len() >= MAX_ENTRIES {
            let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.used);
            let Some(id) = oldest.map(|(id, _)| *id) else {
                break;
            };
            if let Some(entry) = self.entries.remove(&id) {
                total = total.saturating_sub(entry.record.size);
                removed.push(entry.dir);
            }
        }
        removed
    }
}

impl Upload {
    /// Whether a part other than exactly this one has bytes from `start` up
    /// to `end`.
    fn overlaps(&self, start: u64, end: u64) -> bool {
        let before = self.parts.range(..end).next_back();
        before.is_some_and(|(at, (until, _))| *until > start && (*at, *until) != (start, end))
    }

    /// The size of the archive when every part is written and none is
    /// missing.
    fn written(&self) -> Option<u64> {
        self.parts
            .iter()
            .try_fold(0, |at, (start, (end, is_done))| {
                (*start == at && *is_done).then_some(*end)
            })
    }
}

impl Finished {
    /// Puts the files of the upload in their place. It waits for the disk.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be written or moved.
    pub fn keep(&self) -> io::Result<()> {
        let archive = OpenOptions::new()
            .write(true)
            .open(self.from.join(ARCHIVE))?;
        archive.set_len(self.record.size)?;
        archive.set_modified(self.record.created)?;
        archive.sync_all()?;
        // A directory with an open file cannot be moved on every system.
        drop(archive);
        self.write_record()?;
        if let Some(repository) = self.to.parent() {
            private_dirs(repository)?;
        }
        fs::rename(&self.from, &self.to)
    }

    fn write_record(&self) -> io::Result<()> {
        let mut file = private_file(&self.from.join(RECORD))?;
        file.write_all(&serde_json::to_vec(&self.record)?)?;
        file.sync_all()
    }
}

/// Makes the directory `dir` of an upload with an empty archive. It waits for
/// the disk.
///
/// # Errors
///
/// Fails when they cannot be made.
pub fn create_upload(dir: &Path) -> io::Result<()> {
    private_dirs(dir)?;
    private_file(&dir.join(ARCHIVE)).map(|_| ())
}

/// Removes the uploads under `dir`, the directory of a store. It waits for the
/// disk.
///
/// # Errors
///
/// Fails when they cannot be removed.
pub fn remove_uploads(dir: &Path) -> io::Result<()> {
    remove(&dir.join(UPLOADS))
}

/// Removes the directory `dir`; one that is gone already is no failure. It
/// waits for the disk.
///
/// # Errors
///
/// Fails when it cannot be removed.
pub fn remove(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn found(id: u64, entry: &Entry) -> Found {
    Found {
        id,
        record: entry.record.clone(),
        archive: entry.dir.join(ARCHIVE),
    }
}

fn check_text(record: &Record) -> Result<(), Refused> {
    let is_valid = |text: &str| !text.is_empty() && text.len() <= MAX_TEXT;
    if !is_valid(&record.key) || record.key.contains(',') {
        return Err(Refused::Invalid("a key has 1 to 512 bytes and no comma"));
    }
    if !is_valid(&record.version) {
        return Err(Refused::Invalid("a version has 1 to 512 bytes"));
    }
    Ok(())
}

/// The record of the entry in `dir` and when it was last used; none when it is
/// no whole entry.
fn read_entry(dir: &Path) -> io::Result<Option<(Record, SystemTime)>> {
    let (text, archive) = match (fs::read(dir.join(RECORD)), fs::metadata(dir.join(ARCHIVE))) {
        (Ok(text), Ok(archive)) => (text, archive),
        (Err(error), _) | (_, Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };
    let Ok(record) = serde_json::from_slice::<Record>(&text) else {
        return Ok(None);
    };
    let is_in_place = dir.parent().and_then(Path::file_name) == Some(record.repository.as_ref());
    if !is_in_place || archive.len() != record.size {
        return Ok(None);
    }
    Ok(Some((record, archive.modified()?)))
}

/// The directories in `dir`, without following a link.
fn directories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Creates `dir` and its missing parents for the owner only. On Windows
/// they take the access list of the directory they are in.
fn private_dirs(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)
}

/// Creates the file `path` for the owner only. On Windows it takes the
/// access list of its directory.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

#[cfg(test)]
#[path = "cache_store_tests.rs"]
mod tests;
