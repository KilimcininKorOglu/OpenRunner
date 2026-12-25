//! Hashing workspace files matching glob patterns with SHA-256.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::Read;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{Context, SHA256};

use crate::casing::eq_ignore_case;
use crate::error::EvalError;
use crate::eval::Evaluator;
use crate::glob::{GlobOptions, glob_paths};
use crate::glob_path::HOST;
use crate::node::Node;
use crate::trace::{Trace, note};
use crate::value::{Data, DataKind, Value};

const HASH_TIMEOUT: Duration = Duration::from_secs(120);
const CHUNK_BYTES: usize = 65_536;
const HEX: &[u8; 16] = b"0123456789abcdef";

impl<'v, 'd: 'v, D: Data<'d>> Evaluator<'v, '_, D> {
    /// Evaluates `hashFiles(pattern, ...)` over files under `github.workspace`.
    pub(crate) fn eval_hash_files(
        &mut self,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let workspace = self.workspace_root()?;
        let (follow_symlinks, patterns) = self.read_hash_args(arguments, level)?;
        let trace = self.tracer.as_ref().map(|tracer| tracer.out);
        note_search(trace, &workspace, follow_symlinks, &patterns);
        let options = GlobOptions {
            follow_symlinks,
            root: workspace,
            home: std::env::home_dir().map(|home| home.to_string_lossy().into_owned()),
            paths: HOST,
        };
        let digest = hash_workspace(&options, &patterns, trace)?;
        note(trace, format_args!("Hash result: '{digest}'"));
        note(trace, format_args!("undefined"));
        Ok(Value::String(Cow::Owned(digest)))
    }

    fn workspace_root(&self) -> Result<String, EvalError> {
        let github = self
            .contexts
            .iter()
            .find(|(name, _)| eq_ignore_case(name, "github"))
            .map(|&(_, data)| data)
            .ok_or_else(|| EvalError::HashFiles("missing github context".to_owned()))?;
        let candidate = match github.member("host-workspace")? {
            Some(host) => Some(host),
            None => github.member("workspace")?,
        };
        let Some(ws) = candidate else {
            return Err(EvalError::HashFiles("missing github.workspace".to_owned()));
        };
        match ws.kind() {
            DataKind::String(text) if !text.is_empty() => Ok(text.to_owned()),
            _ => Err(EvalError::HashFiles("invalid github.workspace".to_owned())),
        }
    }

    fn read_hash_args(
        &mut self,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<(bool, Vec<String>), EvalError> {
        let mut follow_symlinks = false;
        let mut patterns = Vec::with_capacity(arguments.len());
        for (idx, arg) in arguments.iter().enumerate() {
            let text = self.evaluate(arg, level)?.value.to_text().into_owned();
            if idx == 0 && text.starts_with("--") {
                if eq_ignore_case(&text, "--follow-symbolic-links") {
                    follow_symlinks = true;
                    continue;
                }
                return Err(EvalError::HashFiles(format!(
                    "Invalid glob option {text}, avaliable option: '--follow-symbolic-links'."
                )));
            }
            patterns.push(text);
        }
        Ok((follow_symlinks, patterns))
    }
}

/// The lines before a search: where it looks and for what.
fn note_search(
    trace: Option<&dyn Trace>,
    workspace: &str,
    follow_symlinks: bool,
    patterns: &[String],
) {
    note(trace, format_args!("Search root directory: '{workspace}'"));
    let listed = patterns.join(", ");
    note(trace, format_args!("Search pattern: '{listed}'"));
    if follow_symlinks {
        note(trace, format_args!("Follow symbolic links"));
    }
    let given = patterns.join("\n");
    note(trace, format_args!("Match Pattern: {given}"));
}

pub(crate) fn hash_workspace(
    options: &GlobOptions,
    patterns: &[String],
    trace: Option<&dyn Trace>,
) -> Result<String, EvalError> {
    let deadline = Instant::now() + HASH_TIMEOUT;
    let workspace = &options.root;
    let joined = patterns.join("\n");
    // The comparison with it looks at the case, also on Windows.
    let mut boundary = HOST.shown(HOST.trimmed(&HOST.plain(workspace)));
    if !boundary.ends_with(HOST.separator()) {
        boundary.push(HOST.separator());
    }
    let paths = glob_paths(&joined, options)?;
    let mut outer = Context::new(&SHA256);
    let mut count = 0_usize;
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    for file in paths {
        if Instant::now() > deadline {
            return Err(timeout_error(patterns));
        }
        note(trace, format_args!("{file}"));
        if !file.starts_with(&boundary) {
            let reason = "since it is not under GITHUB_WORKSPACE.";
            note(trace, format_args!("Ignore '{file}' {reason}"));
            continue;
        }
        if hash_one_file(&file, &mut buffer, &mut outer, workspace, patterns)? {
            count += 1;
        } else {
            note(trace, format_args!("Skip directory '{file}'."));
        }
    }
    if count == 0 {
        return Ok(String::new());
    }
    note(trace, format_args!("Found {count} files to hash."));
    Ok(hex_lower(outer.finish().as_ref()))
}

fn hash_one_file(
    path: &str,
    buffer: &mut [u8],
    outer: &mut Context,
    workspace: &str,
    patterns: &[String],
) -> Result<bool, EvalError> {
    let on_disk = HOST.on_disk(path);
    let meta = fs::metadata(&on_disk).map_err(|_| fail_error(patterns, workspace))?;
    if meta.is_dir() {
        return Ok(false);
    }
    let mut file = File::open(on_disk).map_err(|_| fail_error(patterns, workspace))?;
    let mut inner = Context::new(&SHA256);
    loop {
        let read = file
            .read(buffer)
            .map_err(|_| fail_error(patterns, workspace))?;
        if read == 0 {
            break;
        }
        inner.update(&buffer[..read]);
    }
    outer.update(inner.finish().as_ref());
    Ok(true)
}

fn fail_error(patterns: &[String], workspace: &str) -> EvalError {
    let joined = patterns.join(", ").replace('\'', "''");
    EvalError::HashFiles(format!(
        "hashFiles('{joined}') failed. Fail to hash files under directory '{workspace}'"
    ))
}

fn timeout_error(patterns: &[String]) -> EvalError {
    let joined = patterns.join(", ").replace('\'', "''");
    EvalError::HashFiles(format!(
        "hashFiles('{joined}') couldn't finish within 120 seconds."
    ))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0F)]));
    }
    out
}
