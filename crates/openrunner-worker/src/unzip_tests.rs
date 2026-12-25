//! Expected trees come from the recordings in `tests/fixtures/zip/`.

use std::collections::BTreeMap;

use serde_json::Value;
use tempfile::tempdir;

use super::*;
use crate::zip::{ZipEntry, build_stored_zip};

const LIMIT: u64 = 1 << 20;

/// Cases where a damaged or odd archive is refused although the recording
/// unpacks it.
const STRICTER: [&str; 5] = [
    "a wrong checksum",
    "an encrypted entry",
    "a size that is too small",
    "a directory entry with a space at the end",
    "out and in again",
];

fn recordings() -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/zip/results.jsonl");
    let text = fs::read_to_string(path).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn bytes_of_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

/// Every path below `dir` with the text of its file, `None` for a directory.
fn tree(dir: &Path, start: &Path, found: &mut BTreeMap<String, Option<String>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(start).unwrap().to_str().unwrap();
        let name = name.replace('\\', "/");
        if fs::symlink_metadata(&path).unwrap().is_dir() {
            found.insert(name, None);
            tree(&path, start, found);
        } else {
            found.insert(name, Some(fs::read_to_string(&path).unwrap()));
        }
    }
}

fn recorded_tree(case: &Value) -> BTreeMap<String, Option<String>> {
    let entries = case["tree"].as_array().unwrap().iter();
    entries
        .map(|entry| {
            let text = entry["data"].as_str().map(str::to_owned);
            (entry["path"].as_str().unwrap().to_owned(), text)
        })
        .collect()
}

/// Extracts the archive of `case` to `a/b` of a new directory. Gives the
/// result and the tree of that directory.
fn extract(case: &Value) -> (Result<(), ArchiveError>, BTreeMap<String, Option<String>>) {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("archive.zip");
    let root = dir.path().join("root");
    fs::write(&archive, bytes_of_hex(case["zip"].as_str().unwrap())).unwrap();
    let result = extract_zip(&archive, &root.join("a/b"), LIMIT);
    let mut found = BTreeMap::new();
    tree(&root, &root, &mut found);
    (result, found)
}

/// Two names that differ in case are two files on Linux.
fn holds_here(name: &str) -> bool {
    !cfg!(target_os = "linux")
        || !["two names that differ in case", "the same directory twice"].contains(&name)
}

#[test]
fn an_archive_is_extracted_as_recorded() {
    let mut compared = 0;
    for case in recordings() {
        let name = case["case"].as_str().unwrap();
        if !holds_here(name) {
            continue;
        }
        let (result, found) = extract(&case);
        let refused = case["error"].is_string() || STRICTER.contains(&name);
        assert_eq!(result.is_err(), refused, "{name}: {result:?}");
        if refused {
            let inside = |path: &String| path == "a" || path == "a/b" || path.starts_with("a/b/");
            assert!(found.keys().all(inside), "{name}: {found:?}");
        } else {
            assert_eq!(found, recorded_tree(&case), "{name}");
        }
        compared += 1;
    }
    assert!(compared >= 60, "{compared}");
}

#[test]
fn a_damaged_archive_is_told_from_a_refused_entry() {
    for case in recordings() {
        let name = case["case"].as_str().unwrap();
        let Some(error) = case["error"].as_str() else {
            continue;
        };
        if !holds_here(name) {
            continue;
        }
        let (result, _) = extract(&case);
        let is_damaged = matches!(result, Err(ArchiveError::Damaged(_)));
        let recorded = error == "System.IO.InvalidDataException";
        assert_eq!(is_damaged, recorded, "{name}: {result:?}");
    }
}

fn stored(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let modified = std::time::UNIX_EPOCH;
    let entries: Vec<ZipEntry<'_>> = entries
        .iter()
        .map(|&(name, data)| ZipEntry {
            name,
            data,
            modified,
        })
        .collect();
    build_stored_zip(&entries).unwrap()
}

#[test]
fn the_files_together_stay_below_the_limit() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("archive.zip");
    fs::write(&archive, stored(&[("r/a", &[0; 60]), ("r/b", &[0; 60])])).unwrap();
    let result = extract_zip(&archive, &dir.path().join("small"), 119);
    assert!(matches!(result, Err(ArchiveError::TooLarge { limit: 119 })));
    assert!(!dir.path().join("small/r/b").exists());
    extract_zip(&archive, &dir.path().join("enough"), 120).unwrap();
}

/// The end record of a hostile archive announces 65,535 entries.
#[test]
fn more_entries_than_the_archive_holds_are_refused() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("archive.zip");
    let mut bytes = stored(&[("r/a", b"x")]);
    let end = bytes.len() - 22;
    bytes[end + 8..end + 12].fill(0xFF);
    fs::write(&archive, bytes).unwrap();
    let result = extract_zip(&archive, &dir.path().join("out"), LIMIT);
    assert!(
        matches!(result, Err(ArchiveError::Damaged(_))),
        "{result:?}"
    );
}

#[test]
fn an_archive_of_an_action_has_one_directory_at_its_top() {
    let dir = tempdir().unwrap();
    let archive = Path::new("a.zip");
    let count = |expected| {
        let result = single_directory(archive, dir.path());
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("'a.zip' contains '{expected}' directories")
        );
    };
    count(0);
    fs::write(dir.path().join("file"), "x").unwrap();
    fs::create_dir(dir.path().join("top")).unwrap();
    assert_eq!(
        single_directory(archive, dir.path()).unwrap(),
        dir.path().join("top")
    );
    fs::create_dir(dir.path().join("other")).unwrap();
    count(2);
}
