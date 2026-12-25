//! The searches of `tests/fixtures/hash-files/windows-results.json`, recorded
//! on Windows.

use std::collections::BTreeSet;

use serde_json::{Map, Value as Json};

use super::*;

const WINDOWS: Paths = Paths { windows: true };

/// The file trees and the recorded searches.
fn recorded() -> (Map<String, Json>, Vec<Json>) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/hash-files/windows-results.json"
    );
    let mut all: Json = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let Json::Object(trees) = all["trees"].take() else {
        panic!("no trees");
    };
    let Json::Array(cases) = all["cases"].take() else {
        panic!("no cases");
    };
    assert_ne!(cases.len(), 0);
    (trees, cases)
}

/// The texts of a list, with the workspace `root` in the place of its marks.
fn texts(list: &Json, root: &str) -> Vec<String> {
    let fill = |text: &str| {
        text.replace("<root/>", &root.replace('\\', "/"))
            .replace("<root>", root)
            .replace("<ROOT>", &root.to_uppercase())
            .replace("<rooted>", &root[2..])
            .replace("<drive>", &root[..1])
    };
    let list = list.as_array().unwrap();
    list.iter()
        .map(|text| fill(text.as_str().unwrap()))
        .collect()
}

fn options(case: &Json, root: &str) -> GlobOptions {
    GlobOptions {
        follow_symlinks: case["follow"] == true,
        root: root.to_owned(),
        home: Some(format!(r"{root}\sub")),
        paths: WINDOWS,
    }
}

/// The files of `names` that a search finds, in lower case, without a look at
/// the disk.
fn matching(patterns: &str, options: &GlobOptions, names: &[String]) -> Option<BTreeSet<String>> {
    let base = parse_patterns(patterns, options).ok()?;
    let starts = collect_search_paths(&base, WINDOWS).join("\n");
    let starts = starts.to_lowercase();
    let patterns = expand_implicit_descendants(base);
    let found = names.iter().filter(|name| {
        let lower = name.to_lowercase();
        let reached = starts
            .lines()
            .any(|start| lower == start || lower.starts_with(&format!("{start}\\")));
        reached && match_patterns(&patterns, name).file
    });
    Some(found.map(|name| name.to_lowercase()).collect())
}

#[test]
fn a_pattern_on_windows_matches_the_recorded_files() {
    let (trees, cases) = recorded();
    let root = r"C:\work\Some Dir\run";
    let mut checked = 0;
    // A share that is not there, a link and a letter that the file system
    // reads in its own way count only on the disk.
    let on_disk = |case: &&Json| {
        let text = case["patterns"].to_string();
        let tree = &case["tree"];
        text.contains("no-such") || text.contains("ςx") || tree != "plain" && tree != "greek"
    };
    for case in cases.iter().filter(|case| !on_disk(case)) {
        let tree = &trees[case["tree"].as_str().unwrap()];
        let files = tree.as_object().unwrap().keys();
        let names: Vec<String> = files
            .filter(|name| !name.ends_with('/'))
            .map(|name| format!(r"{root}\{}", name.replace('/', "\\")))
            .collect();
        let patterns = texts(&case["patterns"], root).join("\r\n");
        let expected = (case["exit"] == 0).then(|| {
            let lines = texts(&case["lines"], root).into_iter();
            let known: BTreeSet<String> = names.iter().map(|name| name.to_lowercase()).collect();
            lines
                .map(|line| line.to_lowercase())
                .filter(|line| known.contains(line))
                .collect()
        });
        let found = matching(&patterns, &options(case, root), &names);
        assert_eq!(found, expected, "{case}");
        checked += 1;
    }
    assert!(checked > 60, "{checked}");
}

/// The whole search over the same files, with its lines and its hash.
#[cfg(windows)]
#[test]
fn a_search_on_windows_gives_the_recorded_lines_and_hash() {
    let (trees, cases) = recorded();
    for case in &cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        fs::create_dir(&root).unwrap();
        for (name, entry) in trees[case["tree"].as_str().unwrap()].as_object().unwrap() {
            make(&root, name, entry);
        }
        let root = root.to_str().unwrap();
        let trace = Lines::default();
        let patterns = texts(&case["patterns"], root);
        let hash = crate::hash_files::hash_workspace(&options(case, root), &patterns, Some(&trace));
        if case["exit"] != 0 {
            assert!(hash.is_err(), "{case}: {hash:?}");
            continue;
        }
        assert_eq!(hash.unwrap(), case["hash"].as_str().unwrap(), "{case}");
        let mut expected = texts(&case["lines"], root);
        assert_eq!(expected.pop().as_deref(), Some("undefined"));
        assert_eq!(trace.0.into_inner(), expected, "{case}");
    }
}

#[cfg(windows)]
#[derive(Default)]
struct Lines(std::cell::RefCell<Vec<String>>);

#[cfg(windows)]
impl crate::Trace for Lines {
    fn mask(&self, text: &str) -> String {
        text.to_owned()
    }

    fn line(&self, text: &str) {
        self.0.borrow_mut().push(text.to_owned());
    }
}

/// Makes a file, a directory (its name ends with `/`) or a link.
#[cfg(windows)]
fn make(root: &std::path::Path, name: &str, entry: &Json) {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let path = root.join(name.replace('/', "\\"));
    if name.ends_with('/') {
        return fs::create_dir_all(path).unwrap();
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(text) = entry.as_str() {
        return fs::write(path, text).unwrap();
    }
    let target = root.join(entry["link"].as_str().unwrap());
    match entry["type"].as_str().unwrap() {
        "file" => symlink_file(target, path).unwrap(),
        "dir" => symlink_dir(target, path).unwrap(),
        _ => {
            let mut link = std::process::Command::new("cmd");
            link.args(["/C", "mklink", "/J"]).arg(path).arg(target);
            assert!(link.output().unwrap().status.success());
        }
    }
}
