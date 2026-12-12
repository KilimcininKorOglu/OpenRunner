use std::fs;
use std::path::PathBuf;

use openrunner_protocol::proxy::Proxies;
use openrunner_protocol::run_service::AnnotationLevel;
use tempfile::TempDir;

use super::*;
use crate::container::{Directories, JobContainer, Names, Spec};

fn repo_fixture() -> (TempDir, PathBuf, JobContainer) {
    let Ok(dir) = TempDir::new() else {
        panic!("create temp dir");
    };
    let work = dir.path().join("work");
    let workspace = work.join("owner").join("repo");
    assert!(fs::create_dir_all(workspace.join(".git")).is_ok());
    assert!(
        fs::write(
            workspace.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = https://github.com/owner/repo\n"
        )
        .is_ok()
    );
    let dirs = Directories::new(work, dir.path().join("ext"), &|_| None);
    let Ok(names) = Names::new("ubuntu:24.04") else {
        panic!("names");
    };
    let container = JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "a1b2c3",
        names: &names,
        directories: &dirs,
        workspace: &workspace,
        proxies: &Proxies::default(),
    });
    (dir, workspace, container)
}

#[test]
fn parses_validates_and_rejects_hostile_matcher_configs() {
    let bad_empty_owner =
        r#"{"problemMatcher":[{"owner":"","pattern":[{"regexp":"(.*)","message":1}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_empty_owner),
        Err(MatcherError::EmptyOwner)
    ));

    let bad_dup_owner = r#"{"problemMatcher":[
        {"owner":"dup","pattern":[{"regexp":"(.*)","message":1}]},
        {"owner":"DUP","pattern":[{"regexp":"(.*)","message":1}]}
    ]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_dup_owner),
        Err(MatcherError::DuplicateOwner(_))
    ));

    let bad_severity = r#"{"problemMatcher":[{"owner":"m","severity":"fatal","pattern":[{"regexp":"(.*)","message":1}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_severity),
        Err(MatcherError::InvalidSeverity { .. })
    ));

    let bad_loop = r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"(.*)","message":1,"loop":true}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_loop),
        Err(MatcherError::InvalidLoopPlacement)
    ));

    let bad_range =
        r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"(.*)","message":2}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_range),
        Err(MatcherError::GroupOutOfRange {
            name: "message",
            value: 2
        })
    ));

    let bad_negative =
        r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"(.*)","file":-1,"message":1}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_negative),
        Err(MatcherError::GroupOutOfRange {
            name: "file",
            value: -1
        })
    ));

    let bad_dup_prop = r#"{"problemMatcher":[{"owner":"m","pattern":[
        {"regexp":"^a (.*)$","message":1},
        {"regexp":"^b (.*)$","message":1}
    ]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_dup_prop),
        Err(MatcherError::DuplicateProperty("message"))
    ));

    let bad_regex =
        r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"([unclosed","message":1}]}]}"#;
    assert!(matches!(
        IssueMatchersConfig::parse_json(bad_regex),
        Err(MatcherError::Regex { .. })
    ));
}

#[test]
fn multiline_loop_ansi_strip_from_path_and_repo_guard_work_end_to_end() {
    let (tmp, workspace, container) = repo_fixture();
    assert!(fs::create_dir_all(workspace.join("sub").join("src")).is_ok());
    assert!(
        fs::write(
            workspace.join("sub").join("src").join("lib.rs"),
            "fn main() {}\n"
        )
        .is_ok()
    );

    let outside = tmp.path().join("outside.rs");
    assert!(fs::write(&outside, "outside\n").is_ok());

    let cfg_json = r#"{
        "problemMatcher": [{
            "owner": "rust-like",
            "severity": "warning",
            "pattern": [
                { "regexp": "^FILE (.+)$", "file": 1 },
                { "regexp": "^  (\\d+):(\\d+) (.*)$", "line": 1, "column": 2, "message": 3, "loop": true }
            ]
        }]
    }"#;
    let Ok(cfg) = IssueMatchersConfig::parse_json(cfg_json) else {
        panic!("valid config");
    };
    let mut set = MatcherSet::default();
    assert!(set.add_config(&cfg).is_ok());

    let workspace_str = workspace.to_string_lossy().into_owned();
    let ctx = MatchContext {
        container: Some(&container),
        workspace: &workspace_str,
        server_url: "https://github.com",
        repository: "owner/repo",
    };

    let mut cfg_with_from = cfg.clone();
    cfg_with_from.matchers[0].from_path = "sub/Cargo.toml".to_owned();
    let mut set_from = MatcherSet::default();
    assert!(set_from.add_config(&cfg_with_from).is_ok());

    let header = "\x1b[36mFILE src/lib.rs\x1b[0m";
    let first_err = "  \x1b[31m12:4 unused\x1b[0m";
    let second_err = "  18:9 dead code";
    assert!(set_from.match_line(header, &ctx).issue.is_none());

    let res1 = set_from.match_line(first_err, &ctx);
    let Some(issue1) = res1.issue else {
        panic!("expected first looped issue");
    };
    assert_eq!(issue1.level, AnnotationLevel::Warning);
    assert_eq!(issue1.file.as_deref(), Some("sub/src/lib.rs"));
    assert_eq!(issue1.start_line, 12);
    assert_eq!(issue1.start_column, 4);
    assert_eq!(issue1.message, "unused");
    assert_eq!(issue1.log_override.as_deref(), Some("  12:4 unused"));

    let res2 = set_from.match_line(second_err, &ctx);
    let Some(issue2) = res2.issue else {
        panic!("expected second looped issue");
    };
    assert_eq!(issue2.file.as_deref(), Some("sub/src/lib.rs"));
    assert_eq!(issue2.start_line, 18);
    assert_eq!(issue2.message, "dead code");

    let traversal_header = format!("FILE {}", outside.display());
    assert!(set.match_line(&traversal_header, &ctx).issue.is_none());
    let outside_res = set.match_line("  5:1 leaked outside", &ctx);
    let Some(outside_issue) = outside_res.issue else {
        panic!("issue without file still emits");
    };
    assert_eq!(outside_issue.file, None);
    assert!(
        outside_res
            .debug
            .iter()
            .any(|msg| msg.contains("Path is not under the workflow repo.")),
        "{:?}",
        outside_res.debug
    );

    assert_eq!(
        set.remove_owners(&["RUST-LIKE"]),
        vec!["rust-like".to_owned()]
    );
    assert!(set.is_empty());
}

#[test]
fn winning_matcher_resets_other_multiline_matchers() {
    let (_tmp, workspace, container) = repo_fixture();
    let cfg_json = r#"{
        "problemMatcher": [
            {
                "owner": "multi",
                "pattern": [
                    { "regexp": "^START (.+)$", "file": 1 },
                    { "regexp": "^END (.+)$", "message": 1 }
                ]
            },
            {
                "owner": "single",
                "pattern": [
                    { "regexp": "^ERR (.+)$", "message": 1 }
                ]
            }
        ]
    }"#;
    let Ok(cfg) = IssueMatchersConfig::parse_json(cfg_json) else {
        panic!("valid config");
    };
    let mut set = MatcherSet::default();
    assert!(set.add_config(&cfg).is_ok());
    let workspace_str = workspace.to_string_lossy().into_owned();
    let ctx = MatchContext {
        container: Some(&container),
        workspace: &workspace_str,
        server_url: "https://github.com",
        repository: "owner/repo",
    };

    assert!(set.match_line("START missing.rs", &ctx).issue.is_none());
    assert!(set.match_line("ERR single hit", &ctx).issue.is_some());
    assert!(set.match_line("END orphaned", &ctx).issue.is_none());
}
