use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use serde_json::Value;

use super::{WhichError, find_docker};

// The cases and what the runner's own `WhichUtil.Which` returned for them
// (`tools/expr-probe`, `which` mode, run as a user other than root).
const CASES: &str = include_str!("../../../tests/fixtures/docker/which-cases.jsonl");
const RESULTS: &str = include_str!("../../../tests/fixtures/docker/which-results.jsonl");
const ROOT: &str = "<root>";

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn fill(text: &str, root: &str) -> String {
    text.replace(ROOT, root)
}

fn entry_path(entry: &Value) -> &str {
    ["dir", "file", "link"]
        .iter()
        .find_map(|key| entry[key].as_str())
        .expect("an entry path")
}

fn mode(text: &str) -> fs::Permissions {
    fs::Permissions::from_mode(u32::from_str_radix(text, 8).expect("an octal mode"))
}

fn make(root: &str, entry: &Value) {
    let full = Path::new(root).join(entry_path(entry));
    fs::create_dir_all(full.parent().expect("a parent")).expect("the parent");
    if entry["dir"].is_string() {
        fs::create_dir_all(&full).expect("a directory");
    } else if entry["file"].is_string() {
        fs::write(&full, b"").expect("a file");
        fs::set_permissions(&full, mode("755")).expect("the file mode");
    } else {
        let target = fill(entry["target"].as_str().expect("a target"), root);
        symlink(target, &full).expect("a link");
    }
}

/// Builds the case's tree; modes are set after every entry exists, deepest
/// first, as the probe sets them.
fn build(root: &str, entries: &[Value]) {
    for entry in entries {
        make(root, entry);
    }
    for entry in entries.iter().rev() {
        if let Some(text) = entry["mode"].as_str() {
            fs::set_permissions(Path::new(root).join(entry_path(entry)), mode(text))
                .expect("a mode");
        }
    }
}

/// Opens every closed entry again, so the directory can be removed.
fn reopen(root: &str, entries: &[Value]) {
    for entry in entries.iter().filter(|entry| entry["mode"].is_string()) {
        fs::set_permissions(Path::new(root).join(entry_path(entry)), mode("755")).expect("a mode");
    }
}

fn variables(case: &Value, root: &str) -> HashMap<String, String> {
    let mut variables = HashMap::new();
    for key in ["env", "process_env"] {
        for (name, value) in case[key].as_object().into_iter().flatten() {
            let value = fill(value.as_str().expect("a value"), root);
            variables.insert(name.clone(), value);
        }
    }
    variables
}

fn run(case: &Value, root: &str) -> Result<String, WhichError> {
    let entries = case["entries"].as_array().expect("entries");
    build(root, entries);
    let variables = variables(case, root);
    let path = case["path"].as_str().map(|path| fill(path, root));
    let cwd = match case["cwd"].as_str() {
        Some(cwd) => format!("{root}/{cwd}"),
        None => root.to_owned(),
    };
    let found = find_docker(path.as_deref(), &cwd, &|name| variables.get(name).cloned());
    reopen(root, entries);
    found
}

fn check(case: &Value, expected: &Value) {
    let name = case["case"].as_str().expect("a case name");
    let dir = tempfile::tempdir().expect("a temporary directory");
    let uid = fs::metadata(dir.path()).expect("the directory").uid();
    assert_ne!(uid, 0, "the permission cases need a user other than root");
    let root = dir.path().to_str().expect("a UTF-8 path").to_owned();
    let found = run(case, &root);
    if let Some(path) = expected["found"].as_str() {
        assert_eq!(found.ok(), Some(fill(path, &root)), "{name}");
    } else {
        let message = expected["error"]["message"].as_str().expect("an error");
        let error = found.expect_err(name);
        assert!(matches!(error, WhichError::NotFound), "{name}: {error:?}");
        assert_eq!(error.to_string(), message, "{name}");
    }
    dir.close().expect("the temporary directory removed");
}

#[test]
fn every_case_finds_what_the_runner_found() {
    let cases = lines(CASES);
    let results = lines(RESULTS);
    let names = |lines: &[Value]| {
        lines
            .iter()
            .map(|line| line["case"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&cases), names(&results));
    for (case, expected) in cases.iter().zip(&results) {
        check(case, expected);
    }
}
