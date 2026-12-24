use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::time::Duration;

use tempfile::TempDir;

use super::*;

const MAIN: &str = "refs/heads/example";
const PULL: &str = "refs/pull/example/merge";

fn at(second: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(second)
}

fn record(scope: &str, key: &str, version: &str) -> Record {
    Record {
        repository: "1".to_owned(),
        scope: scope.to_owned(),
        key: key.to_owned(),
        version: version.to_owned(),
        size: 0,
        created: at(0),
    }
}

/// A store in a directory of its own.
struct Fixture {
    root: TempDir,
    store: Store,
}

impl Fixture {
    fn new(max_bytes: u64) -> Self {
        let root = TempDir::new().unwrap();
        let store = Store::load(root.path(), max_bytes).unwrap();
        Self { root, store }
    }

    /// The store as the next process reads it.
    fn restarted(self, max_bytes: u64) -> Self {
        let store = Store::load(self.root.path(), max_bytes).unwrap();
        Self { store, ..self }
    }

    fn open(&mut self, record: Record, name: &str) -> u64 {
        let (id, dir, removed) = self.store.reserve(record, name).unwrap();
        create_upload(&dir).unwrap();
        remove_dirs(&removed);
        id
    }

    /// Saves `bytes` as a whole entry at the time `second`.
    fn save(&mut self, record: Record, bytes: &[u8], second: u64) -> u64 {
        let id = self.open(record, &format!("entry-{second}"));
        let size = bytes.len() as u64;
        let (archive, removed) = self.store.begin_part(id, 0, size).unwrap();
        remove_dirs(&removed);
        fs::write(archive, bytes).unwrap();
        self.store.finish_part(id, 0);
        let finished = self.store.close(id, size, at(second)).unwrap();
        finished.keep().unwrap();
        self.store.add(id, finished);
        id
    }

    /// The key that a lookup in `scopes` finds.
    fn found(&mut self, scopes: &[&str], keys: &[&str], version: &str) -> Option<String> {
        let found = self.store.find("1", scopes, (keys, version), at(1000));
        found.map(|found| found.record.key)
    }

    /// The names under the directory of the repository `1`.
    fn on_disk(&self) -> Vec<String> {
        let entries = fs::read_dir(self.root.path().join("1")).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn remove_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        remove(dir).unwrap();
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The documentation of GitHub gives the order: the exact key, then the
/// newest key that starts with it, then the next key; the own branch before
/// the default one.
#[test]
fn a_lookup_takes_the_exact_key_then_the_newest_prefix_and_the_own_branch_first() {
    let mut file = Fixture::new(1000);
    file.save(record(MAIN, "npm-a", "v"), b"1", 1);
    file.save(record(MAIN, "npm-a-old", "v"), b"2", 2);
    file.save(record(MAIN, "npm-a-new", "v"), b"3", 3);
    let exact = file.found(&[MAIN], &["npm-a"], "v");
    assert_eq!(exact.as_deref(), Some("npm-a"));
    let newest = file.found(&[MAIN], &["npm-a-"], "v");
    assert_eq!(newest.as_deref(), Some("npm-a-new"));
    let next = file.found(&[MAIN], &["none", "npm-a-o"], "v");
    assert_eq!(next.as_deref(), Some("npm-a-old"));
    file.save(record(PULL, "npm-a-pull", "v"), b"4", 4);
    let own = file.found(&[PULL, MAIN], &["npm-a", "npm-"], "v");
    assert_eq!(own.as_deref(), Some("npm-a-pull"));
}

#[test]
fn a_lookup_finds_nothing_of_another_version_scope_or_repository() {
    let mut file = Fixture::new(1000);
    let id = file.save(record(MAIN, "key", "v1"), b"1", 1);
    assert_eq!(file.found(&[MAIN], &["key"], "v2"), None);
    assert_eq!(file.found(&[PULL], &["key"], "v1"), None);
    assert_eq!(file.found(&[], &["key"], "v1"), None);
    // An empty key would match each entry.
    assert_eq!(file.found(&[MAIN], &[""], "v1"), None);
    let other = file.store.find("2", &[MAIN], (&["key"], "v1"), at(5));
    assert_eq!(other, None);
    assert_eq!(file.store.get(id, "2", &[MAIN]), None);
    assert_eq!(file.store.get(id, "1", &[PULL]), None);
    assert_eq!(file.store.list("2", &[MAIN], ""), []);
    assert!(file.store.get(id, "1", &[MAIN]).is_some());
}

#[test]
fn a_key_that_is_saved_or_being_saved_is_taken() {
    let mut file = Fixture::new(1000);
    file.save(record(MAIN, "saved", "v"), b"old", 1);
    file.open(record(MAIN, "open", "v"), "open");
    for key in ["saved", "open"] {
        let again = file.store.reserve(record(MAIN, key, "v"), "again");
        assert_eq!(again.unwrap_err(), Refused::AlreadyExists, "{key}");
    }
    assert_eq!(file.on_disk(), ["entry-1"]);
    for free in [record(PULL, "saved", "v"), record(MAIN, "saved", "v2")] {
        assert!(file.store.reserve(free, "free").is_ok());
    }
}

/// The documentation of GitHub gives the limit of 512 characters and the
/// comma between keys.
#[test]
fn a_hostile_key_is_refused_or_never_becomes_a_path() {
    let mut file = Fixture::new(1000);
    let long = "k".repeat(513);
    for (key, version) in [
        ("", "v"),
        (long.as_str(), "v"),
        ("a,b", "v"),
        ("a", ""),
        ("a", long.as_str()),
    ] {
        let refused = file.store.reserve(record(MAIN, key, version), "bad");
        assert!(matches!(refused, Err(Refused::Invalid(_))), "{key:?}");
    }
    file.save(record("../../scope", "../../../escape", "../v"), b"1", 1);
    assert_eq!(file.on_disk(), ["entry-1"]);
    let root = file.root.path();
    let mut top = directories(root).unwrap();
    top.sort();
    assert_eq!(top, [root.join("1"), root.join(UPLOADS)]);
}

#[test]
fn an_upload_is_an_entry_only_when_its_parts_are_whole() {
    let mut file = Fixture::new(1000);
    let id = file.open(record(MAIN, "key", "v"), "upload");
    file.store.begin_part(id, 0, 10).unwrap();
    file.store.begin_part(id, 20, 30).unwrap();
    for (start, end) in [(5, 15), (0, 9), (0, 11), (15, 21), (25, 26), (7, 7)] {
        let part = file.store.begin_part(id, start, end);
        assert!(matches!(part, Err(Refused::Invalid(_))), "{start}-{end}");
    }
    // A client that got no answer sends the same part again.
    file.store.begin_part(id, 0, 10).unwrap();
    file.store.finish_part(id, 0);
    file.store.finish_part(id, 20);
    let close = |file: &mut Fixture, size| file.store.close(id, size, at(1)).map(|_| ());
    // There is a gap from 10 to 20.
    assert!(matches!(close(&mut file, 30), Err(Refused::Invalid(_))));
    file.store.begin_part(id, 10, 20).unwrap();
    // Its bytes are not written yet.
    assert!(matches!(close(&mut file, 30), Err(Refused::Invalid(_))));
    file.store.finish_part(id, 10);
    assert!(matches!(close(&mut file, 29), Err(Refused::Invalid(_))));
    assert_eq!(file.found(&[MAIN], &["key"], "v"), None);
    close(&mut file, 30).unwrap();
    // Nothing changes it after that.
    let late = file.store.begin_part(id, 30, 40);
    assert_eq!(late.unwrap_err(), Refused::Unknown);
}

#[test]
fn over_the_limit_the_entry_that_was_not_used_for_the_longest_time_goes() {
    let mut file = Fixture::new(10);
    file.save(record(MAIN, "a", "v"), b"aaaa", 1);
    file.save(record(MAIN, "b", "v"), b"bbbb", 2);
    // Now `b` is the one that was not used for the longest time.
    assert!(file.found(&[MAIN], &["a"], "v").is_some());
    file.save(record(MAIN, "c", "v"), b"cccc", 3);
    assert_eq!(file.on_disk(), ["entry-1", "entry-3"]);
    assert_eq!(file.found(&[MAIN], &["b"], "v"), None);
    let removed = file.store.set_max_bytes(4);
    remove_dirs(&removed);
    assert_eq!(file.on_disk(), ["entry-1"]);
}

#[test]
fn an_entry_over_the_limit_is_refused_and_takes_no_other_entry_away() {
    let mut file = Fixture::new(10);
    file.save(record(MAIN, "kept", "v"), b"kkkk", 1);
    let mut large = record(MAIN, "large", "v");
    large.size = 11;
    let refused = file.store.reserve(large.clone(), "large");
    assert_eq!(refused.unwrap_err(), Refused::TooLarge);
    // One that does not announce its size is refused with its bytes.
    large.size = 0;
    let id = file.open(large, "large");
    let part = file.store.begin_part(id, 0, 11);
    assert_eq!(part.unwrap_err(), Refused::TooLarge);
    let far = file.store.begin_part(id, u64::MAX - 1, u64::MAX);
    assert_eq!(far.unwrap_err(), Refused::TooLarge);
    // The bytes of open uploads count together.
    file.store.begin_part(id, 0, 5).unwrap();
    let mut half = record(MAIN, "half", "v");
    half.size = 6;
    let both = file.store.reserve(half, "half");
    assert_eq!(both.unwrap_err(), Refused::TooLarge);
    assert_eq!(file.on_disk(), ["entry-1"]);
    assert!(file.found(&[MAIN], &["kept"], "v").is_some());
}

#[test]
fn the_next_process_has_the_entries_with_their_use_and_no_open_upload() {
    let mut file = Fixture::new(100);
    file.save(record(MAIN, "a", "v"), b"aaaa", 1);
    file.save(record(MAIN, "b", "v"), b"bbbb", 2);
    file.open(record(MAIN, "open", "v"), "open");
    let mut file = file.restarted(100);
    assert!(!file.root.path().join("uploads/open").exists());
    assert_eq!(file.found(&[MAIN], &["open"], "v"), None);
    let removed = file.store.set_max_bytes(4);
    remove_dirs(&removed);
    assert_eq!(file.on_disk(), ["entry-2"]);
    let found = file.store.find("1", &[MAIN], (&["b"], "v"), at(9)).unwrap();
    assert_eq!(fs::read(found.archive).unwrap(), b"bbbb");
}

#[test]
fn what_is_no_whole_entry_is_removed_and_a_link_is_not_followed() {
    let mut file = Fixture::new(100);
    for second in 1..=4 {
        file.save(record(MAIN, &format!("k{second}"), "v"), b"aaaa", second);
    }
    let root = file.root.path().to_path_buf();
    fs::write(root.join("1/entry-1/archive"), b"aa").unwrap();
    fs::write(root.join("1/entry-2/entry.json"), b"{").unwrap();
    // The entry of one repository in the directory of another.
    fs::create_dir(root.join("2")).unwrap();
    fs::rename(root.join("1/entry-3"), root.join("2/entry-3")).unwrap();
    let outside = TempDir::new().unwrap();
    fs::create_dir(outside.path().join("kept")).unwrap();
    symlink(outside.path(), root.join("3")).unwrap();
    let mut file = file.restarted(100);
    assert_eq!(file.on_disk(), ["entry-4"]);
    assert!(!root.join("2/entry-3").exists());
    assert!(outside.path().join("kept").exists());
    assert_eq!(file.found(&[MAIN], &["k1", "k2", "k3"], "v"), None);
    assert!(file.found(&[MAIN], &["k4"], "v").is_some());
}

#[test]
fn only_the_user_of_the_service_reads_the_files() {
    let mut file = Fixture::new(100);
    file.save(record(MAIN, "key", "v"), b"1", 1);
    let repository = file.root.path().join("1");
    let entry = repository.join("entry-1");
    for dir in [&repository, &entry, &file.root.path().join(UPLOADS)] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    for name in [ARCHIVE, RECORD] {
        assert_eq!(mode(&entry.join(name)), 0o600, "{name}");
    }
}
