use std::collections::HashMap;
use std::fs;
use std::os::windows::fs::{symlink_dir, symlink_file};
use std::path::Path;

use serde_json::Value;

use super::find_command;

// The cases and the recorded results for them (`tools/expr-probe/windows`).
const CASES: &str = include_str!("../../../tests/fixtures/which/windows-cases.jsonl");
const RESULTS: &str = include_str!("../../../tests/fixtures/which/windows-results.jsonl");
const ROOT: &str = "<root>";

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn fill(value: &Value, root: &str) -> Option<String> {
    value.as_str().map(|text| text.replace(ROOT, root))
}

fn make(root: &str, entry: &Value) {
    let relative = ["dir", "file", "link"]
        .iter()
        .find_map(|key| entry[key].as_str())
        .expect("an entry path");
    let full = Path::new(root).join(relative);
    let parent = full.parent().expect("a parent");
    fs::create_dir_all(parent).expect("the parent");
    if entry["dir"].is_string() {
        fs::create_dir_all(&full).expect("a directory");
    } else if entry["file"].is_string() {
        fs::write(&full, b"").expect("a file");
    } else {
        let target = fill(&entry["target"], root).expect("a target");
        if parent.join(&target).is_dir() {
            symlink_dir(target, &full).expect("a link to a directory");
        } else {
            symlink_file(target, &full).expect("a link");
        }
    }
}

fn check(case: &Value, expected: &Value) {
    let name = case["case"].as_str().expect("a case name");
    let dir = tempfile::tempdir().expect("a temporary directory");
    let root = dir.path().to_str().expect("a UTF-8 path");
    for entry in case["entries"].as_array().expect("entries") {
        make(root, entry);
    }
    let mut variables: HashMap<String, String> = case["env"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.clone(), fill(value, root).expect("a value")))
        .collect();
    if let Some(extensions) = fill(&case["pathext"], root) {
        variables.insert("PATHEXT".to_owned(), extensions);
    }
    let variable = |name: &str| variables.get(&name.to_ascii_uppercase()).cloned();
    let cwd = match case["cwd"].as_str() {
        Some(cwd) => format!("{root}\\{cwd}"),
        None => root.to_owned(),
    };
    let command = fill(&case["command"], root).expect("a command");
    let path = fill(&case["path"], root);
    let found = find_command(&command, path.as_deref(), &cwd, &variable);
    let expected = match fill(&expected["found"], root) {
        Some(path) => Ok(path),
        None => Err(fill(&expected["error"]["message"], root).expect("an error")),
    };
    assert_eq!(found.map_err(|error| error.to_string()), expected, "{name}");
}

#[test]
fn every_case_finds_the_recorded_path() {
    let (cases, results) = (lines(CASES), lines(RESULTS));
    assert_eq!(cases.len(), results.len());
    for (case, expected) in cases.iter().zip(&results) {
        assert_eq!(case["case"], expected["case"]);
        check(case, expected);
    }
}
