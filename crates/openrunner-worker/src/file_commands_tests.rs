use std::fs;
use std::path::PathBuf;

use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Result<Self, io::Error> {
        let path =
            std::env::temp_dir().join(format!("openrunner-filecmd-{}-{name}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parse_env_file_handles_single_line_and_heredoc() {
    let input = "\nFOO=bar=baz\nMULTI<<EOF\nline1\nline2\nEOF\nEMPTY<<END\nEND";
    let Ok(pairs) = parse_env_file(input) else {
        panic!("parse_env_file failed");
    };
    assert_eq!(
        pairs,
        vec![
            ("FOO".to_owned(), "bar=baz".to_owned()),
            ("MULTI".to_owned(), "line1\nline2".to_owned()),
            ("EMPTY".to_owned(), String::new()),
        ]
    );
}

#[test]
fn parse_env_file_picks_first_delimiter_when_both_appear() {
    let input = "URL=https://example.com?q=a<<b\nHD<<EOF\na=b\nEOF\n";
    let Ok(pairs) = parse_env_file(input) else {
        panic!("parse_env_file failed");
    };
    assert_eq!(
        pairs,
        vec![
            ("URL".to_owned(), "https://example.com?q=a<<b".to_owned()),
            ("HD".to_owned(), "a=b".to_owned()),
        ]
    );
}

#[test]
fn parse_env_file_rejects_malformed_and_unterminated_inputs() {
    assert_eq!(
        parse_env_file("NO_SEPARATOR\n"),
        Err(FileCommandError::InvalidFormat {
            line: "NO_SEPARATOR".to_owned()
        })
    );
    assert_eq!(
        parse_env_file("KEY<<\nval\n"),
        Err(FileCommandError::EmptyHeredocPart {
            line: "KEY<<".to_owned()
        })
    );
    assert_eq!(
        parse_env_file("<<EOF\nval\nEOF\n"),
        Err(FileCommandError::EmptyHeredocPart {
            line: "<<EOF".to_owned()
        })
    );
    assert_eq!(
        parse_env_file("KEY<<EOF\nval\n"),
        Err(FileCommandError::DelimiterNotFound {
            delimiter: "EOF".to_owned()
        })
    );
    assert_eq!(
        parse_env_file("KEY<<EOF\nval_without_newline"),
        Err(FileCommandError::MissingNewline)
    );
}

#[test]
fn blocked_env_matches_case_insensitively() {
    assert!(is_blocked_env("NODE_OPTIONS"));
    assert!(is_blocked_env("node_options"));
    assert!(!is_blocked_env("OTHER_VAR"));
    assert_eq!(
        blocked_env_message("NODE_OPTIONS"),
        "Can't store NODE_OPTIONS output parameter using '$GITHUB_ENV' command."
    );
}

#[test]
fn path_file_parsing_and_prepend_ordering() {
    let parsed = parse_path_file("/opt/a\n\r\n/opt/b\r/opt/c\n");
    assert_eq!(parsed, vec!["/opt/a", "/opt/b", "/opt/c"]);

    let mut prepended = Vec::new();
    for item in parsed {
        append_prepend_path(&mut prepended, &item);
    }
    append_prepend_path(&mut prepended, "/opt/a");
    assert_eq!(prepended, vec!["/opt/b", "/opt/c", "/opt/a"]);

    let exact = EnvNames::Exact;
    assert_eq!(
        format_prepend_path(exact, &prepended, Some("/usr/bin:/bin")),
        Some("/opt/a:/opt/c:/opt/b:/usr/bin:/bin".to_owned())
    );
    assert_eq!(
        format_prepend_path(exact, &prepended, Some("")),
        Some("/opt/a:/opt/c:/opt/b".to_owned())
    );
    assert_eq!(format_prepend_path(exact, &[], Some("/usr/bin")), None);
}

#[test]
fn a_path_with_drives_is_joined_by_semicolons() {
    let paths = ["C:\\a".to_owned(), "D:\\b".to_owned()];
    assert_eq!(
        format_prepend_path(EnvNames::IgnoreCase, &paths, Some("C:\\Windows")).as_deref(),
        Some("D:\\b;C:\\a;C:\\Windows")
    );
}

#[test]
fn scrub_summary_masks_lines_and_skips_empty() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("summary")?;
    let missing = dir.0.join("missing");
    let dst = dir.0.join("out-scrubbed");
    assert_eq!(
        scrub_summary_file(&missing, &dst, str::to_owned)?,
        SummaryOutcome::Empty
    );

    let empty = dir.0.join("empty");
    fs::write(&empty, b"")?;
    assert_eq!(
        scrub_summary_file(&empty, &dst, str::to_owned)?,
        SummaryOutcome::Empty
    );

    let small = dir.0.join("small");
    fs::write(&small, b"hello secret\r\nworld")?;
    let outcome = scrub_summary_file(&small, &dst, |line| line.replace("secret", "***"))?;
    let written = fs::read_to_string(&dst)?;
    assert_eq!(written, "hello ***\nworld\n");
    assert_eq!(
        outcome,
        SummaryOutcome::Written {
            size: written.len() as u64
        }
    );
    Ok(())
}

#[test]
fn scrub_summary_rejects_oversized_file() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("summary-limit")?;
    let dst = dir.0.join("out-scrubbed");
    let big = dir.0.join("big");
    let oversized = vec![b'x'; usize::try_from(SUMMARY_SIZE_LIMIT)? + 1];
    fs::write(&big, oversized)?;
    assert_eq!(
        scrub_summary_file(&big, &dst, str::to_owned)?,
        SummaryOutcome::TooLarge {
            limit_kib: 1024,
            actual_kib: 1024,
        }
    );
    assert_eq!(
        summary_size_error(1024, 1025),
        "$GITHUB_STEP_SUMMARY upload aborted, supports content up to a size of 1024k, got 1025k. For more information see: https://docs.github.com/actions/using-workflows/workflow-commands-for-github-actions#adding-a-markdown-summary"
    );
    Ok(())
}
