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
fn the_owner_of_a_matcher_has_no_case_in_any_alphabet() {
    let matcher = |owner: &str| {
        format!(r#"{{"owner":"{owner}","pattern":[{{"regexp":"(.*)","message":1}}]}}"#)
    };
    let config = |matchers: &str| {
        IssueMatchersConfig::parse_json(&format!(r#"{{"problemMatcher":[{matchers}]}}"#))
    };
    let (lower, upper) = (matcher("\u{e7}"), matcher("\u{c7}"));
    assert!(matches!(
        config(&format!("{lower},{upper}")),
        Err(MatcherError::DuplicateOwner(_))
    ));
    let mut set = MatcherSet::default();
    for one in [lower, upper] {
        let Ok(one) = config(&one) else {
            panic!("a config with one matcher");
        };
        assert!(set.add_config(&one).is_ok());
    }
    assert_eq!(set.remove_owners(&["\u{e7}"]), ["\u{c7}"]);
    assert!(set.is_empty());
}

#[test]
fn the_git_config_of_a_repository_is_read_in_every_encoding() {
    let text =
        "[user]\n\tname = \u{e7}\n[remote \"origin\"]\n\turl = https://github.com/owner/repo\n";
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let (_dir, workspace, _) = repo_fixture();
    let other = text.replace('\u{e7}', "?").into_bytes();
    let invalid = other.iter().map(|&b| if b == b'?' { 0xE7 } else { b });
    for contents in [utf16, invalid.collect()] {
        assert!(fs::write(workspace.join(".git").join("config"), contents).is_ok());
        let mut debug = Vec::new();
        let file = workspace.join("main.rs");
        let root = find_repository_root(&file, "https://github.com", "owner/repo", &mut debug);
        assert_eq!(root.as_ref(), Some(&workspace), "{debug:?}");
    }
}

#[test]
fn the_url_of_a_repository_has_no_case_in_any_alphabet() {
    let patterns = repo_git_patterns("https://github.com", "owner/\u{e7}i");
    let config = |name: &str| format!("[remote \"origin\"]\n\turl = https://github.com/{name}\n");
    assert!(matches_git_remote(&config("OWNER/\u{c7}I"), &patterns));
    assert!(!matches_git_remote(&config("owner/ci"), &patterns));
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
fn multiline_loop_from_path_and_repo_guard_work_end_to_end() {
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

    let header = "FILE src/lib.rs";
    let first_err = "  12:4 unused";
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

/// The matcher that the setup action of a compiler adds, as it is published.
const LOOK_BEHIND: &str = r#"{"problemMatcher":[{"owner":"csc","pattern":[{
    "regexp":"^\\s*(?:\\d+>\\s*)?([^\\s].*)\\((\\d+)(?:,(\\d+))?(?:,\\d+)*\\):\\s+(error|warning)\\s+([a-zA-Z]+(?<!MSB)\\d*):\\s*(.*?)\\s+\\[(.*?)\\]$",
    "file":1,"line":2,"column":3,"severity":4,"code":5,"message":6,"fromPath":7
}]}]}"#;

/// The match of `line` by the only matcher of `config`.
fn found(config: &str, line: &str) -> Option<IssueMatch> {
    let config = IssueMatchersConfig::parse_json(config).unwrap();
    let mut matcher = CompiledMatcher::from_config(&config.matchers[0]).unwrap();
    matcher.match_line(line).unwrap()
}

#[test]
fn a_pattern_that_looks_behind_reads_the_fields_of_a_compiler_error() {
    let text = |value: &str| Some(value.to_owned());
    let line = "    20>/w/some/SomeFile.cs(8,2): error CS1014: A get or set accessor expected [/w/some/Some.csproj]";
    let expected = IssueMatch {
        file: text("/w/some/SomeFile.cs"),
        line: text("8"),
        column: text("2"),
        severity: text("error"),
        code: text("CS1014"),
        message: text("A get or set accessor expected"),
        from_path: text("/w/some/Some.csproj"),
    };
    assert_eq!(found(LOOK_BEHIND, line), Some(expected));
    // The code that the pattern looks behind for is no error of the compiler.
    let other = line.replace("CS1014", "MSB3644");
    assert_eq!(found(LOOK_BEHIND, &other), None);
}

#[test]
fn a_pattern_that_backtracks_without_end_is_removed_and_the_others_stay() {
    let (_tmp, workspace, container) = repo_fixture();
    let config = r#"{"problemMatcher":[
        {"owner":"plain","pattern":[{"regexp":"^(a+)!$","message":1}]},
        {"owner":"endless","pattern":[{"regexp":"^((a|aa)+)(?<!a)$","message":1}]}
    ]}"#;
    let mut set = MatcherSet::default();
    let config = IssueMatchersConfig::parse_json(config).unwrap();
    set.add_config(&config).unwrap();
    let workspace = workspace.to_string_lossy().into_owned();
    let ctx = MatchContext {
        container: Some(&container),
        workspace: &workspace,
        server_url: "https://github.com",
        repository: "owner/repo",
    };
    let line = format!("{}!", "a".repeat(3000));
    let resolved = set.match_line(&line, &ctx);
    assert_eq!(resolved.warnings.len(), 1, "{:?}", resolved.warnings);
    assert!(resolved.warnings[0].starts_with("Removing issue matcher 'endless'."));
    assert!(resolved.issue.is_some());
    let next = set.match_line(&line, &ctx);
    assert!(next.warnings.is_empty() && next.issue.is_some());
}

#[test]
fn a_backtracking_pattern_searches_a_very_long_line() {
    let config =
        r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"(?<!x)(b)$","message":1}]}]}"#;
    let line = format!("{}b", "a".repeat(20_000));
    assert!(found(config, &line).is_some());
}

#[test]
fn a_match_without_an_issue_leaves_the_line_to_the_next_matcher() {
    let (_tmp, workspace, container) = repo_fixture();
    let config = r#"{"problemMatcher":[
        {"owner":"next","pattern":[{"regexp":"^E: (.*)$","message":1}]},
        {"owner":"severity","pattern":[{"regexp":"^(E): (.*)$","severity":1,"message":2}]},
        {"owner":"empty","pattern":[{"regexp":"^E:( )","message":1}]}
    ]}"#;
    let mut set = MatcherSet::default();
    let config = IssueMatchersConfig::parse_json(config).unwrap();
    set.add_config(&config).unwrap();
    let workspace = workspace.to_string_lossy().into_owned();
    let ctx = MatchContext {
        container: Some(&container),
        workspace: &workspace,
        server_url: "https://github.com",
        repository: "owner/repo",
    };
    let resolved = set.match_line("E: broken", &ctx);
    assert_eq!(resolved.issue.unwrap().message, "broken");
    assert_eq!(resolved.debug.len(), 2, "{:?}", resolved.debug);
}

#[test]
fn a_color_code_stays_in_the_line_that_the_pattern_reads() {
    let config =
        r#"{"problemMatcher":[{"owner":"m","pattern":[{"regexp":"^E: (.*)$","message":1}]}]}"#;
    let mut set = MatcherSet::default();
    let config = IssueMatchersConfig::parse_json(config).unwrap();
    set.add_config(&config).unwrap();
    let ctx = MatchContext {
        container: None,
        workspace: "/w",
        server_url: "https://github.com",
        repository: "owner/repo",
    };
    assert!(
        set.match_line("\x1b[31mE: red\x1b[0m", &ctx)
            .issue
            .is_none()
    );
    let line = "E: \x1b[31mred\x1b[0m";
    let issue = set.match_line(line, &ctx).issue.unwrap();
    assert_eq!(issue.message, "\x1b[31mred\x1b[0m");
    assert_eq!(issue.log_override.as_deref(), Some(line));
}

/// An annotation holds line and column numbers of 32 bits with a sign.
#[test]
fn a_line_or_column_number_over_32_bits_is_dropped() {
    let config = r#"{"problemMatcher":[{"owner":"m","pattern":[
        {"regexp":"^(\\d+):(\\d+): (.*)$","line":1,"column":2,"message":3}
    ]}]}"#;
    let mut set = MatcherSet::default();
    let config = IssueMatchersConfig::parse_json(config).unwrap();
    set.add_config(&config).unwrap();
    let ctx = MatchContext {
        container: None,
        workspace: "/w",
        server_url: "https://github.com",
        repository: "owner/repo",
    };
    let largest = set.match_line("2147483647:2147483647: broken", &ctx);
    let issue = largest.issue.unwrap();
    assert_eq!(issue.start_line, 2_147_483_647);
    assert_eq!(issue.start_column, 2_147_483_647);
    assert!(largest.debug.is_empty(), "{:?}", largest.debug);

    let larger = set.match_line("2147483648:2147483648: broken", &ctx);
    let issue = larger.issue.unwrap();
    assert_eq!((issue.start_line, issue.end_line), (0, 0));
    assert_eq!((issue.start_column, issue.end_column), (0, 0));
    let expected = [
        "Unable to parse line number '2147483648'",
        "Unable to parse column number '2147483648'",
    ];
    assert_eq!(larger.debug, expected);
}

/// Whether `pattern` finds something in `line`.
fn finds(pattern: &str, line: &str) -> bool {
    let found = LinePattern::new(pattern).unwrap().captures(line).unwrap();
    found.is_some()
}

/// The answers were read from the regex engine whose rules the patterns
/// follow. A look-behind that always holds picks the backtracking engine.
#[test]
fn the_character_classes_hold_only_ascii_in_both_engines() {
    let cases = [
        (r"^\d$", "7", true),
        (r"^\d$", "\u{663}", false),
        (r"^[\d]$", "\u{663}", false),
        (r"^\D$", "\u{663}", true),
        (r"^[^\d]$", "\u{663}", true),
        (r"^\w$", "_", true),
        (r"^\w$", "\u{e9}", false),
        (r"^\w$", "\u{130}", true),
        (r"^[\W]$", "\u{e9}", true),
        (r"^[\w-.]+$", "a-b.c", true),
        (r"^\s$", "\u{b}", true),
        (r"^\s$", "\u{a0}", false),
        (r"^\S$", "\u{a0}", true),
        (r"\bx", "\u{e9}x", true),
        (r"\Bx", "\u{e9}x", false),
        (r"\Bx", "ax", true),
        (r"\u{e9}\b", "\u{e9}", false),
        (r"^\\d$", r"\d", true),
        (r"^[[]$", "[", true),
        (r"^[]\d]+$", "]1", true),
        (r"^[^]\d]$", "]", false),
        (r"^[\w-[aeiou]]$", "b", true),
        (r"^[\w-[aeiou]]$", "a", false),
    ];
    for (pattern, line, expected) in cases {
        let pattern = pattern.replace(r"\u{e9}", "\u{e9}");
        assert_eq!(finds(&pattern, line), expected, "{pattern} {line:?}");
        let looks = format!("(?<!~){pattern}");
        assert_eq!(finds(&looks, line), expected, "{looks} {line:?}");
    }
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
