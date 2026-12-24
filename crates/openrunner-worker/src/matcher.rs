//! Problem matcher config parser, multiline regex state machine, and issue path resolver.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use openrunner_protocol::run_service::AnnotationLevel;
use serde::{Deserialize, Deserializer};

use crate::container::JobContainer;
use crate::line_pattern::LinePattern;
use crate::timeline::Issue;

const DEFAULT_SERVER_URL: &str = "https://github.com";
const MAX_REPO_WALK_DEPTH: usize = 50;

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Top-level JSON document loaded from `::add-matcher::<file>`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct IssueMatchersConfig {
    #[serde(
        rename = "problemMatcher",
        default,
        deserialize_with = "null_as_default"
    )]
    pub matchers: Vec<IssueMatcherConfig>,
}

/// One named problem matcher definition containing one or more line patterns.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct IssueMatcherConfig {
    #[serde(default, deserialize_with = "null_as_default")]
    pub owner: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub severity: String,
    #[serde(rename = "fromPath", default, deserialize_with = "null_as_default")]
    pub from_path: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub pattern: Vec<IssuePatternConfig>,
}

/// Single regex pattern and capture group mapping inside a problem matcher.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct IssuePatternConfig {
    #[serde(default, deserialize_with = "null_as_default")]
    pub regexp: String,
    pub file: Option<i64>,
    pub line: Option<i64>,
    pub column: Option<i64>,
    pub severity: Option<i64>,
    pub code: Option<i64>,
    pub message: Option<i64>,
    #[serde(rename = "fromPath")]
    pub from_path: Option<i64>,
    #[serde(rename = "loop", default)]
    pub is_loop: bool,
}

/// Errors produced when parsing or validating a problem matcher config.
#[derive(Debug, thiserror::Error)]
pub enum MatcherError {
    #[error("failed to parse matcher config: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Owner must not be empty")]
    EmptyOwner,
    #[error("Duplicate owner name '{0}'")]
    DuplicateOwner(String),
    #[error("Matcher '{owner}' contains unexpected default severity '{severity}'")]
    InvalidSeverity { owner: String, severity: String },
    #[error("Matcher '{0}' does not contain any patterns")]
    NoPatterns(String),
    #[error("Only the last pattern in a multiline matcher may set 'loop'")]
    InvalidLoopPlacement,
    #[error("The loop pattern must set 'message'")]
    LoopMissingMessage,
    #[error("At least one pattern must set 'message'")]
    MissingMessage,
    #[error("The property '{0}' is set twice")]
    DuplicateProperty(&'static str),
    #[error("The property '{name}' is set to {value} which is out of range")]
    GroupOutOfRange { name: &'static str, value: i64 },
    #[error("Invalid matcher regex '{pattern}': {source}")]
    Regex {
        pattern: String,
        #[source]
        source: Box<fancy_regex::Error>,
    },
}

/// How a search in a line ended.
type Searched<T> = Result<Option<T>, Box<fancy_regex::Error>>;

fn compile(pattern: &str) -> Result<LinePattern, MatcherError> {
    LinePattern::new(pattern).map_err(|source| MatcherError::Regex {
        pattern: pattern.to_owned(),
        source,
    })
}

impl IssueMatchersConfig {
    /// Parses problem matchers from JSON and validates every matcher.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] when JSON is invalid or validation fails.
    pub fn parse_json(text: &str) -> Result<Self, MatcherError> {
        let config: Self = serde_json::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Parses problem matcher owner names from JSON without full regex validation.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] when JSON cannot be decoded.
    pub fn parse_json_owners(text: &str) -> Result<Vec<String>, MatcherError> {
        let config: Self = serde_json::from_str(text)?;
        Ok(config.matchers.into_iter().map(|m| m.owner).collect())
    }

    /// Validates all matchers and checks for duplicate case-insensitive owners.
    ///
    /// # Errors
    ///
    /// Fails if any matcher config is invalid or shares an owner name.
    pub fn validate(&self) -> Result<(), MatcherError> {
        let mut seen_owners = HashSet::new();
        for matcher in &self.matchers {
            matcher.validate()?;
            let lower = matcher.owner.to_ascii_lowercase();
            if !seen_owners.insert(lower) {
                return Err(MatcherError::DuplicateOwner(matcher.owner.clone()));
            }
        }
        Ok(())
    }
}

impl IssueMatcherConfig {
    /// Validates this matcher's owner, default severity, and pattern sequence.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] when any field or regex pattern violates rules.
    pub fn validate(&self) -> Result<(), MatcherError> {
        if self.owner.is_empty() {
            return Err(MatcherError::EmptyOwner);
        }
        if !is_allowed_default_severity(&self.severity) {
            return Err(MatcherError::InvalidSeverity {
                owner: self.owner.clone(),
                severity: self.severity.clone(),
            });
        }
        if self.pattern.is_empty() {
            return Err(MatcherError::NoPatterns(self.owner.clone()));
        }
        let mut seen = HashSet::new();
        let last = self.pattern.len() - 1;
        for (idx, pat) in self.pattern.iter().enumerate() {
            pat.validate(idx == 0, idx == last, &mut seen)?;
        }
        if !seen.contains("message") {
            return Err(MatcherError::MissingMessage);
        }
        Ok(())
    }
}

impl IssuePatternConfig {
    fn validate(
        &self,
        is_first: bool,
        is_last: bool,
        seen: &mut HashSet<&'static str>,
    ) -> Result<(), MatcherError> {
        if self.is_loop && (is_first || !is_last) {
            return Err(MatcherError::InvalidLoopPlacement);
        }
        if self.is_loop && self.message.is_none() {
            return Err(MatcherError::LoopMissingMessage);
        }
        let groups = compile(&self.regexp)?.groups();
        let fields = [
            ("file", self.file),
            ("line", self.line),
            ("column", self.column),
            ("severity", self.severity),
            ("code", self.code),
            ("message", self.message),
            ("fromPath", self.from_path),
        ];
        for (name, value) in fields {
            check_field(name, groups, value, seen)?;
        }
        Ok(())
    }
}

fn check_field(
    name: &'static str,
    group_count: usize,
    value: Option<i64>,
    seen: &mut HashSet<&'static str>,
) -> Result<(), MatcherError> {
    let Some(index) = value else {
        return Ok(());
    };
    if seen.contains(name) {
        return Err(MatcherError::DuplicateProperty(name));
    }
    let in_bounds = usize::try_from(index).is_ok_and(|idx| idx < group_count);
    if !in_bounds {
        return Err(MatcherError::GroupOutOfRange { name, value: index });
    }
    seen.insert(name);
    Ok(())
}

fn is_allowed_default_severity(severity: &str) -> bool {
    severity.is_empty()
        || severity.eq_ignore_ascii_case("ERROR")
        || severity.eq_ignore_ascii_case("WARNING")
        || severity.eq_ignore_ascii_case("NOTICE")
}

/// Raw capture fields extracted when a matcher completes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueMatch {
    pub file: Option<String>,
    pub line: Option<String>,
    pub column: Option<String>,
    pub severity: Option<String>,
    pub code: Option<String>,
    pub message: Option<String>,
    pub from_path: Option<String>,
}

struct CompiledPattern {
    file: Option<usize>,
    line: Option<usize>,
    column: Option<usize>,
    severity: Option<usize>,
    code: Option<usize>,
    message: Option<usize>,
    from_path: Option<usize>,
    is_loop: bool,
    regex: LinePattern,
}

impl CompiledPattern {
    fn from_config(cfg: &IssuePatternConfig) -> Result<Self, MatcherError> {
        let regex = compile(&cfg.regexp)?;
        Ok(Self {
            file: to_group_index(cfg.file),
            line: to_group_index(cfg.line),
            column: to_group_index(cfg.column),
            severity: to_group_index(cfg.severity),
            code: to_group_index(cfg.code),
            message: to_group_index(cfg.message),
            from_path: to_group_index(cfg.from_path),
            is_loop: cfg.is_loop,
            regex,
        })
    }

    fn extract(&self, base: Option<&IssueMatch>, caps: &[&str]) -> IssueMatch {
        IssueMatch {
            file: pick_field(base.and_then(|b| b.file.as_ref()), caps, self.file),
            line: pick_field(base.and_then(|b| b.line.as_ref()), caps, self.line),
            column: pick_field(base.and_then(|b| b.column.as_ref()), caps, self.column),
            severity: pick_field(base.and_then(|b| b.severity.as_ref()), caps, self.severity),
            code: pick_field(base.and_then(|b| b.code.as_ref()), caps, self.code),
            message: pick_field(base.and_then(|b| b.message.as_ref()), caps, self.message),
            from_path: pick_field(
                base.and_then(|b| b.from_path.as_ref()),
                caps,
                self.from_path,
            ),
        }
    }
}

fn to_group_index(value: Option<i64>) -> Option<usize> {
    value.and_then(|idx| usize::try_from(idx).ok())
}

fn pick_field(existing: Option<&String>, caps: &[&str], index: Option<usize>) -> Option<String> {
    if let Some(val) = existing {
        return Some(val.clone());
    }
    let group = caps.get(index?).copied();
    Some(group.unwrap_or_default().to_owned())
}

struct CompiledMatcher {
    owner: String,
    default_severity: String,
    default_from_path: String,
    patterns: Vec<CompiledPattern>,
    state: Vec<Option<IssueMatch>>,
}

impl CompiledMatcher {
    fn from_config(cfg: &IssueMatcherConfig) -> Result<Self, MatcherError> {
        let mut patterns = Vec::with_capacity(cfg.pattern.len());
        for pat in &cfg.pattern {
            patterns.push(CompiledPattern::from_config(pat)?);
        }
        let state_len = patterns.len().saturating_sub(1);
        Ok(Self {
            owner: cfg.owner.clone(),
            default_severity: cfg.severity.clone(),
            default_from_path: cfg.from_path.clone(),
            patterns,
            state: vec![None; state_len],
        })
    }

    fn reset(&mut self) {
        self.state.fill(None);
    }

    fn with_defaults(&self, mut found: IssueMatch) -> IssueMatch {
        if found.severity.as_deref().is_none_or(str::is_empty) && !self.default_severity.is_empty()
        {
            found.severity = Some(self.default_severity.clone());
        }
        if found.from_path.as_deref().is_none_or(str::is_empty)
            && !self.default_from_path.is_empty()
        {
            found.from_path = Some(self.default_from_path.clone());
        }
        found
    }

    /// Fails when a pattern backtracks over the limit on this line.
    fn match_line(&mut self, line: &str) -> Searched<IssueMatch> {
        if self.patterns.len() == 1 {
            let pat = &self.patterns[0];
            let caps = pat.regex.captures(line)?;
            return Ok(caps.map(|caps| self.with_defaults(pat.extract(None, &caps))));
        }
        self.match_multiline(line)
    }

    fn match_multiline(&mut self, line: &str) -> Searched<IssueMatch> {
        let last = self.patterns.len() - 1;
        for idx in (0..self.patterns.len()).rev() {
            let running = if idx > 0 {
                self.state[idx - 1].clone()
            } else {
                None
            };
            if idx > 0 && running.is_none() {
                continue;
            }
            if let Some(found) = self.step_pattern(idx, last, line, running)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn step_pattern(
        &mut self,
        idx: usize,
        last: usize,
        line: &str,
        running: Option<IssueMatch>,
    ) -> Searched<IssueMatch> {
        let pat = &self.patterns[idx];
        let Some(caps) = pat.regex.captures(line)? else {
            let clear_slot = if idx == last { idx - 1 } else { idx };
            self.state[clear_slot] = None;
            return Ok(None);
        };
        let next = pat.extract(running.as_ref(), &caps);
        if idx == last {
            let preserve = pat.is_loop;
            self.reset();
            if preserve {
                self.state[idx - 1] = running;
            }
            return Ok(Some(self.with_defaults(next)));
        }
        self.state[idx] = Some(next);
        Ok(None)
    }
}

/// Active ordered set of problem matchers for a job.
#[derive(Default)]
pub struct MatcherSet {
    matchers: Vec<CompiledMatcher>,
}

/// Context needed to resolve matched issue paths against workspace and `.git/config`.
pub struct MatchContext<'a> {
    pub container: Option<&'a JobContainer>,
    pub workspace: &'a str,
    pub server_url: &'a str,
    pub repository: &'a str,
}

/// Outcome of converting a matched output line into a structured [`Issue`].
pub struct ResolvedLine {
    /// One text for each matcher that this line removed.
    pub warnings: Vec<String>,
    pub debug: Vec<String>,
    pub issue: Option<Issue>,
}

impl MatcherSet {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.matchers.is_empty()
    }

    /// Prepends validated matchers, replacing any existing matcher with the
    /// same owner, and returns the owner names in config order.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] if any regex fails to compile.
    pub fn add_config(
        &mut self,
        config: &IssueMatchersConfig,
    ) -> Result<Vec<String>, MatcherError> {
        let mut added = Vec::with_capacity(config.matchers.len());
        for cfg in &config.matchers {
            added.push(cfg.owner.clone());
            self.matchers
                .retain(|existing| !existing.owner.eq_ignore_ascii_case(&cfg.owner));
            if !cfg.pattern.is_empty() {
                self.matchers.insert(0, CompiledMatcher::from_config(cfg)?);
            }
        }
        Ok(added)
    }

    /// Removes all active matchers matching any owner in `owners` without case,
    /// returning the owner names that were removed.
    pub fn remove_owners<S: AsRef<str>>(&mut self, owners: &[S]) -> Vec<String> {
        let mut removed = Vec::new();
        self.matchers.retain(|matcher| {
            let hit = owners
                .iter()
                .any(|owner| matcher.owner.eq_ignore_ascii_case(owner.as_ref()));
            if hit {
                removed.push(matcher.owner.clone());
            }
            !hit
        });
        removed
    }

    /// Strips ANSI color sequences and evaluates active matchers in order.
    /// When any matcher matches, all other matchers are reset. A matcher whose
    /// pattern backtracks over the limit is removed.
    #[must_use]
    pub fn match_line(&mut self, raw_line: &str, ctx: &MatchContext<'_>) -> ResolvedLine {
        let mut resolved = ResolvedLine {
            warnings: Vec::new(),
            debug: Vec::new(),
            issue: None,
        };
        if self.matchers.is_empty() {
            return resolved;
        }
        let stripped = strip_ansi(raw_line);
        let Some((winner, found)) = self.first_match(&stripped, &mut resolved.warnings) else {
            return resolved;
        };
        for (idx, matcher) in self.matchers.iter_mut().enumerate() {
            if idx != winner {
                matcher.reset();
            }
        }
        resolved.issue = convert_match(&found, &stripped, ctx, &mut resolved.debug);
        resolved
    }

    /// The first matcher that `line` completes, by its place.
    fn first_match(
        &mut self,
        line: &str,
        warnings: &mut Vec<String>,
    ) -> Option<(usize, IssueMatch)> {
        let mut idx = 0;
        while let Some(matcher) = self.matchers.get_mut(idx) {
            match matcher.match_line(line) {
                Ok(Some(found)) => return Some((idx, found)),
                Ok(None) => idx += 1,
                Err(error) => {
                    let owner = self.matchers.remove(idx).owner;
                    warnings.push(format!("Removing issue matcher '{owner}'. Error: {error}"));
                }
            }
        }
        None
    }
}

/// Strips CSI SGR escape sequences (`ESC [ <digits/;>* m?`) from `line`.
#[must_use]
pub fn strip_ansi(line: &str) -> Cow<'_, str> {
    if !line.contains("\x1b[") {
        return Cow::Borrowed(line);
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while let Some(rel) = line[i..].find("\x1b[") {
        out.push_str(&line[i..i + rel]);
        let mut j = i + rel + 2;
        while matches!(bytes.get(j), Some(b'0'..=b'9' | b';')) {
            j += 1;
        }
        if bytes.get(j) == Some(&b'm') {
            j += 1;
        }
        i = j;
    }
    out.push_str(&line[i..]);
    Cow::Owned(out)
}

fn convert_match(
    found: &IssueMatch,
    stripped: &str,
    ctx: &MatchContext<'_>,
    debug: &mut Vec<String>,
) -> Option<Issue> {
    let message = found.message.as_deref().unwrap_or("");
    if message.trim().is_empty() {
        debug.push(
            "Skipping logging an issue for the matched line because the message is empty."
                .to_owned(),
        );
        return None;
    }
    let Some(level) = parse_severity(found.severity.as_deref()) else {
        let raw = found.severity.as_deref().unwrap_or("");
        debug.push(format!(
            "Skipped logging an issue for the matched line because the severity '{raw}' is not supported."
        ));
        return None;
    };
    let start_line = parse_uint_field(found.line.as_deref(), "line number", debug);
    let start_column = parse_uint_field(found.column.as_deref(), "column number", debug);
    let file = found
        .file
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|raw| resolve_issue_file(raw, found.from_path.as_deref(), ctx, debug));
    Some(Issue {
        level,
        message: message.to_owned(),
        file,
        start_line,
        end_line: start_line,
        start_column,
        end_column: start_column,
        title: None,
        log_override: Some(stripped.to_owned()),
    })
}

fn parse_severity(raw: Option<&str>) -> Option<AnnotationLevel> {
    let text = raw.unwrap_or("");
    if text.is_empty() || text.eq_ignore_ascii_case("error") {
        Some(AnnotationLevel::Failure)
    } else if text.eq_ignore_ascii_case("warning") {
        Some(AnnotationLevel::Warning)
    } else if text.eq_ignore_ascii_case("notice") {
        Some(AnnotationLevel::Notice)
    } else {
        None
    }
}

fn parse_uint_field(raw: Option<&str>, kind: &str, debug: &mut Vec<String>) -> i64 {
    let Some(text) = raw.filter(|s| !s.is_empty()) else {
        return 0;
    };
    if text.bytes().all(|b| b.is_ascii_digit())
        && let Ok(parsed) = text.parse::<i64>()
    {
        return parsed;
    }
    debug.push(format!("Unable to parse {kind} '{text}'"));
    0
}

fn resolve_issue_file(
    raw_file: &str,
    from_path: Option<&str>,
    ctx: &MatchContext<'_>,
    debug: &mut Vec<String>,
) -> Option<String> {
    let (candidate, should_translate) = combine_candidate_path(raw_file, from_path, ctx);
    let mut host_path = normalize_lexical(&candidate);
    if should_translate && let Some(container) = ctx.container {
        let translated = container.translate_to_host(&host_path.to_string_lossy());
        host_path = normalize_lexical(Path::new(&translated));
    }
    if !host_path.is_file() {
        debug.push(format!(
            "Dropping file value '{}'. Path does not exist",
            host_path.display()
        ));
        return None;
    }
    let Some(repo_root) = find_repository_root(&host_path, ctx.server_url, ctx.repository, debug)
    else {
        debug.push(format!(
            "Dropping file value '{}'. Path is not under the workflow repo.",
            host_path.display()
        ));
        return None;
    };
    let rel = host_path.strip_prefix(&repo_root).ok()?;
    let joined: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(joined.join("/"))
}

fn combine_candidate_path(
    raw_file: &str,
    from_path: Option<&str>,
    ctx: &MatchContext<'_>,
) -> (PathBuf, bool) {
    let mut path = PathBuf::from(raw_file);
    let mut translate = ctx.container.is_some();
    if let Some(base_file) = from_path.filter(|s| !s.trim().is_empty())
        && !path.is_absolute()
        && let Some(parent) = Path::new(base_file).parent()
        && !parent.as_os_str().is_empty()
    {
        path = parent.join(path);
    }
    if !path.is_absolute() && !ctx.workspace.is_empty() {
        path = Path::new(ctx.workspace).join(path);
        translate = false;
    }
    (path, translate)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                has_root = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => pop_parent(&mut out, has_root),
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn pop_parent(out: &mut PathBuf, has_root: bool) {
    let can_pop = if has_root {
        out.parent().is_some() && out != Path::new("/")
    } else {
        out.components()
            .next_back()
            .is_some_and(|c| matches!(c, Component::Normal(_)))
    };
    if can_pop {
        out.pop();
    } else if !has_root {
        out.push("..");
    }
}

fn find_repository_root(
    file_path: &Path,
    server_url: &str,
    repository: &str,
    debug: &mut Vec<String>,
) -> Option<PathBuf> {
    if repository.is_empty() {
        return None;
    }
    let patterns = repo_git_patterns(server_url, repository);
    let mut current = file_path.parent();
    let mut depth = 0;
    while let Some(dir) = current {
        if depth > MAX_REPO_WALK_DEPTH {
            return None;
        }
        let git_config = dir.join(".git").join("config");
        if git_config.is_file() {
            return match fs::read_to_string(&git_config) {
                Ok(text) => matches_git_remote(&text, &patterns).then(|| dir.to_path_buf()),
                Err(err) => {
                    debug.push(format!(
                        "Error when attempting to determine whether the path '{}' is under the workflow repository: {err}",
                        file_path.display()
                    ));
                    None
                }
            };
        }
        current = dir.parent();
        depth += 1;
    }
    None
}

fn repo_git_patterns(server_url: &str, repository: &str) -> [String; 2] {
    let server = if server_url.is_empty() {
        DEFAULT_SERVER_URL
    } else {
        server_url.trim_end_matches('/')
    };
    let host = server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .split(['/', ':'])
        .next()
        .unwrap_or("github.com");
    [
        format!("url = {server}/{repository}"),
        format!("url = git@{host}:{repository}.git"),
    ]
}

fn matches_git_remote(config_text: &str, patterns: &[String; 2]) -> bool {
    config_text.lines().map(str::trim).any(|line| {
        patterns
            .iter()
            .any(|pattern| line.eq_ignore_ascii_case(pattern))
    })
}

#[cfg(test)]
#[path = "matcher_tests.rs"]
mod tests;
