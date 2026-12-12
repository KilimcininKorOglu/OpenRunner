use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use serde_json::Value;

use super::{WhichError, find_command, find_docker};

// The cases and the recorded results for them (`tools/expr-probe`, `which`
// mode, run as a user other than root).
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
        assert!(
            matches!(error, WhichError::NotFound(_)),
            "{name}: {error:?}"
        );
        assert_eq!(error.to_string(), message, "{name}");
    }
    dir.close().expect("the temporary directory removed");
}

#[test]
fn every_case_finds_the_recorded_path() {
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

#[test]
fn find_command_finds_path_entries_and_rooted_files_and_rejects_directories_or_empty() {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let bin = dir.path().join("bin");
    let sub = bin.join("adir");
    assert!(fs::create_dir_all(&sub).is_ok());
    let bash_path = bin.join("bash");
    assert!(fs::write(&bash_path, b"#!/bin/sh\n").is_ok());
    let rooted = dir.path().join("hook_node");
    assert!(fs::write(&rooted, b"").is_ok());
    let cwd = dir.path().to_string_lossy();
    let bin_str = bin.to_string_lossy().into_owned();
    let no_var = |_: &str| None;

    assert_eq!(
        find_command("bash", Some(&bin_str), &cwd, &no_var).ok(),
        Some(bash_path.to_string_lossy().into_owned())
    );
    let rooted_str = rooted.to_string_lossy().into_owned();
    assert_eq!(
        find_command(&rooted_str, None, &cwd, &no_var).ok(),
        Some(rooted_str.clone())
    );

    let sub_str = sub.to_string_lossy().into_owned();
    let Err(err_dir) = find_command(&sub_str, None, &cwd, &no_var) else {
        panic!("directory must not count as command");
    };
    assert!(matches!(err_dir, WhichError::NotFound(_)));
    assert_eq!(err_dir.to_string(), format!("{sub_str}: command not found"));

    let missing = dir
        .path()
        .join("missing-bin")
        .to_string_lossy()
        .into_owned();
    let Err(err_missing) = find_command(&missing, None, &cwd, &no_var) else {
        panic!("missing rooted path must fail");
    };
    assert_eq!(
        err_missing.to_string(),
        format!("{missing}: command not found")
    );

    let Err(err_sh) = find_command("customsh", Some(&bin_str), &cwd, &no_var) else {
        panic!("missing command in PATH must fail");
    };
    assert_eq!(err_sh.to_string(), "customsh: command not found");

    let Err(err_empty) = find_command("", Some(&bin_str), &cwd, &no_var) else {
        panic!("empty command must fail");
    };
    assert!(matches!(err_empty, WhichError::NotFound(_)));
}
