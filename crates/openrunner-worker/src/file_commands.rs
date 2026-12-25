//! Parsers and helpers for workflow file commands.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::env_names::EnvNames;
use crate::output::LineReader;
use crate::script::LINE_END;

/// Environment variable names blocked from modification through file or
/// workflow commands.
pub const SET_ENV_BLOCKLIST: [&str; 1] = ["NODE_OPTIONS"];

/// Maximum allowed size in bytes for a step summary file (1 MiB).
pub const SUMMARY_SIZE_LIMIT: u64 = 1024 * 1024;

/// Errors returned while reading a `NAME=VALUE` or heredoc file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileCommandError {
    #[error("Invalid format '{line}'. Name must not be empty and delimiter must not be empty")]
    EmptyHeredocPart { line: String },
    #[error("Invalid value. Matching delimiter not found '{delimiter}'")]
    DelimiterNotFound { delimiter: String },
    #[error("Invalid value. EOF marker missing new line.")]
    MissingNewline,
    #[error("Invalid format '{line}'")]
    InvalidFormat { line: String },
}

/// Errors returned while preparing a scrubbed step summary file.
#[derive(Debug, thiserror::Error)]
pub enum SummaryError {
    #[error("could not read summary file")]
    Io(#[from] io::Error),
}

/// Result of preparing a step summary file for upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryOutcome {
    Empty,
    TooLarge { limit_kib: u64, actual_kib: u64 },
    Written { size: u64 },
}

/// Whether `name` is blocked from updates via env commands.
#[must_use]
pub fn is_blocked_env(name: &str) -> bool {
    SET_ENV_BLOCKLIST
        .iter()
        .any(|blocked| blocked.eq_ignore_ascii_case(name))
}

/// Formats the message shown when a blocked variable name is encountered.
#[must_use]
pub fn blocked_env_message(blocked: &str) -> String {
    format!("Can't store {blocked} output parameter using '$GITHUB_ENV' command.")
}

/// Parses `NAME=VALUE` and `NAME<<EOF` heredoc entries. A line ends with LF;
/// with a `line_end` of CRLF, a CR before that LF is part of the line end.
///
/// # Errors
///
/// Fails on a malformed line, empty heredoc name or delimiter, missing closing
/// delimiter, or missing newline before EOF while reading a heredoc value.
pub fn parse_env_file(
    contents: &str,
    line_end: &str,
) -> Result<Vec<(String, String)>, FileCommandError> {
    let mut pairs = Vec::new();
    for_each_env_entry(contents, line_end, |key, value| pairs.push((key, value)))?;
    Ok(pairs)
}

/// Streams the entries of [`parse_env_file`] in file order, invoking `visit`
/// for each entry as soon as it finishes parsing.
///
/// # Errors
///
/// Stops at and returns the first malformed line or unterminated heredoc.
pub fn for_each_env_entry(
    contents: &str,
    line_end: &str,
    mut visit: impl FnMut(String, String),
) -> Result<(), FileCommandError> {
    let mut index = 0;
    while let Some((line, _)) = read_line(contents, line_end, &mut index) {
        if line.is_empty() {
            continue;
        }
        let (key, value) = parse_env_entry(contents, line_end, line, &mut index)?;
        visit(key, value);
    }
    Ok(())
}

fn parse_env_entry(
    contents: &str,
    line_end: &str,
    line: &str,
    index: &mut usize,
) -> Result<(String, String), FileCommandError> {
    let eq_idx = line.find('=');
    let heredoc_idx = line.find("<<");
    if let Some(eq) = eq_idx
        && heredoc_idx.is_none_or(|hd| eq < hd)
    {
        let (key, value) = line.split_at(eq);
        return Ok((key.to_owned(), value[1..].to_owned()));
    }
    if let Some(hd) = heredoc_idx
        && eq_idx.is_none_or(|eq| hd < eq)
    {
        return parse_heredoc_entry(contents, line_end, line, hd, index);
    }
    Err(FileCommandError::InvalidFormat {
        line: line.to_owned(),
    })
}

fn parse_heredoc_entry(
    contents: &str,
    line_end: &str,
    line: &str,
    heredoc_idx: usize,
    index: &mut usize,
) -> Result<(String, String), FileCommandError> {
    let key = &line[..heredoc_idx];
    let delimiter = &line[heredoc_idx + 2..];
    if key.is_empty() || delimiter.is_empty() {
        return Err(FileCommandError::EmptyHeredocPart {
            line: line.to_owned(),
        });
    }
    let start = *index;
    let mut end = *index;
    loop {
        let Some((temp_line, newline_len)) = read_line(contents, line_end, index) else {
            return Err(FileCommandError::DelimiterNotFound {
                delimiter: delimiter.to_owned(),
            });
        };
        if temp_line == delimiter {
            break;
        }
        if newline_len == 0 {
            return Err(FileCommandError::MissingNewline);
        }
        end = *index - newline_len;
    }
    let value = if end > start {
        &contents[start..end]
    } else {
        ""
    };
    Ok((key.to_owned(), value.to_owned()))
}

/// The line at `index` and the length of its line end.
fn read_line<'a>(text: &'a str, line_end: &str, index: &mut usize) -> Option<(&'a str, usize)> {
    if *index >= text.len() {
        return None;
    }
    let start = *index;
    if let Some(offset) = text[start..].find('\n') {
        let end = start + offset;
        *index = end + 1;
        let line = &text[start..end];
        return match line.strip_suffix('\r') {
            Some(line) if line_end == "\r\n" => Some((line, 2)),
            _ => Some((line, 1)),
        };
    }
    *index = text.len();
    Some((&text[start..], 0))
}

/// Parses non-empty lines from a `GITHUB_PATH` file.
#[must_use]
pub fn parse_path_file(contents: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut rest = contents;
    while !rest.is_empty() {
        let (line, tail) = next_any_line(rest);
        rest = tail;
        if !line.is_empty() {
            entries.push(line.to_owned());
        }
    }
    entries
}

fn next_any_line(text: &str) -> (&str, &str) {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            return (&text[..idx], &text[idx + 1..]);
        }
        if b == b'\r' {
            let skip = if bytes.get(idx + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            return (&text[..idx], &text[idx + skip..]);
        }
    }
    (text, "")
}

/// Appends `entry` to `paths`, removing any exact earlier copy first.
pub fn append_prepend_path(paths: &mut Vec<String>, entry: &str) {
    paths.retain(|existing| existing != entry);
    paths.push(entry.to_owned());
}

/// Formats `paths` in reverse order joined by the path separator of `names`,
/// followed by `runtime_path` when present and non-empty.
#[must_use]
pub fn format_prepend_path(
    names: EnvNames,
    paths: &[String],
    runtime_path: Option<&str>,
) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let separator = names.path_separator();
    let joined: Vec<&str> = paths.iter().rev().map(String::as_str).collect();
    let prepended = joined.join(&separator.to_string());
    match runtime_path.filter(|path| !path.is_empty()) {
        Some(runtime) => Some(format!("{prepended}{separator}{runtime}")),
        None => Some(prepended),
    }
}

/// Masks each line of `src` into `dst` when non-empty and within
/// [`SUMMARY_SIZE_LIMIT`].
///
/// # Errors
///
/// Returns an I/O error if reading `src` or writing `dst` fails.
pub fn scrub_summary_file(
    src: &Path,
    dst: &Path,
    mask: impl Fn(&str) -> String,
) -> Result<SummaryOutcome, SummaryError> {
    let meta = match fs::metadata(src) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(SummaryOutcome::Empty),
        Err(err) => return Err(err.into()),
    };
    let len = meta.len();
    if len == 0 {
        return Ok(SummaryOutcome::Empty);
    }
    if len > SUMMARY_SIZE_LIMIT {
        return Ok(SummaryOutcome::TooLarge {
            limit_kib: SUMMARY_SIZE_LIMIT / 1024,
            actual_kib: len / 1024,
        });
    }
    write_masked_lines(src, dst, mask)?;
    let size = fs::metadata(dst)?.len();
    Ok(SummaryOutcome::Written { size })
}

fn write_masked_lines(
    src: &Path,
    dst: &Path,
    mask: impl Fn(&str) -> String,
) -> Result<(), io::Error> {
    let mut lines = Vec::new();
    let mut reader = LineReader::default();
    reader.read(&fs::read(src)?, &mut lines);
    reader.finish(&mut lines);
    let mut writer = BufWriter::new(File::create(dst)?);
    for line in lines {
        writer.write_all(mask(&line).as_bytes())?;
        writer.write_all(LINE_END.as_bytes())?;
    }
    writer.flush()
}

/// Formats the error text for an oversized summary file.
#[must_use]
pub fn summary_size_error(limit_kib: u64, actual_kib: u64) -> String {
    format!(
        "$GITHUB_STEP_SUMMARY upload aborted, supports content up to a size of {limit_kib}k, got {actual_kib}k. For more information see: https://docs.github.com/actions/using-workflows/workflow-commands-for-github-actions#adding-a-markdown-summary"
    )
}

#[cfg(test)]
#[path = "file_commands_tests.rs"]
mod tests;
