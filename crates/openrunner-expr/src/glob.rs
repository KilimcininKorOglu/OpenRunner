//! File globbing with inclusion/exclusion patterns, implicit descendants, and
//! optional symlink following.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::error::EvalError;
use crate::glob_path::{HOST, Paths};

pub(crate) struct GlobOptions {
    pub follow_symlinks: bool,
    pub root: String,
    pub home: Option<String>,
    pub paths: Paths,
}

/// Finds files and directories under `options.root` matching the newline-separated
/// `patterns`.
pub(crate) fn glob_paths(patterns: &str, options: &GlobOptions) -> Result<Vec<String>, EvalError> {
    let base_patterns = parse_patterns(patterns, options)?;
    if base_patterns.is_empty() {
        return Ok(Vec::new());
    }
    let search_paths = collect_search_paths(&base_patterns, options.paths);
    let expanded = expand_implicit_descendants(base_patterns);
    let mut stack = init_stack(&search_paths)?;
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut results = Vec::new();
    while let Some((path, level)) = stack.pop() {
        visit_entry(
            &path,
            level,
            options.follow_symlinks,
            &expanded,
            &mut chain,
            &mut stack,
            &mut results,
        )?;
    }
    Ok(results)
}

fn visit_entry(
    path: &str,
    level: usize,
    follow_symlinks: bool,
    patterns: &[Pattern],
    chain: &mut Vec<PathBuf>,
    stack: &mut Vec<(String, usize)>,
    results: &mut Vec<String>,
) -> Result<(), EvalError> {
    let matched = match_patterns(patterns, path);
    let partial = has_partial_match(patterns, matched, path);
    if !partial {
        return Ok(());
    }
    let Some(is_dir) = stat_entry(path, level, follow_symlinks, chain)? else {
        return Ok(());
    };
    if is_dir {
        if matched.directory {
            results.push(path.to_owned());
        }
        push_children(path, level + 1, stack)?;
    } else if matched.file {
        results.push(path.to_owned());
    }
    Ok(())
}

fn has_partial_match(patterns: &[Pattern], matched: MatchKind, path: &str) -> bool {
    !matched.is_none() || patterns.iter().any(|p| !p.negate && p.partial_match(path))
}

fn push_children(
    dir: &str,
    child_level: usize,
    stack: &mut Vec<(String, usize)>,
) -> Result<(), EvalError> {
    let mut children = Vec::new();
    let entries = fs::read_dir(HOST.on_disk(dir))
        .map_err(|err| glob_err(format!("Failed to read '{dir}': {err}")))?;
    for entry in entries {
        let entry = entry.map_err(|err| glob_err(format!("Failed reading '{dir}': {err}")))?;
        let name = entry.file_name();
        let child = join_child(dir, &name.to_string_lossy());
        children.push((child, child_level));
    }
    // The order decides the hash. On Windows it is the one of the file
    // system, which does not look at the case of a name.
    if !HOST.windows {
        children.sort_by(|a, b| a.0.cmp(&b.0));
    }
    children.reverse();
    stack.extend(children);
    Ok(())
}

fn join_child(dir: &str, name: &str) -> String {
    let separator = HOST.separator();
    if dir.ends_with(separator) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{separator}{name}")
    }
}

fn stat_entry(
    path: &str,
    level: usize,
    follow_symlinks: bool,
    chain: &mut Vec<PathBuf>,
) -> Result<Option<bool>, EvalError> {
    let on_disk = HOST.on_disk(path);
    if !follow_symlinks {
        let meta = fs::symlink_metadata(on_disk)
            .map_err(|err| glob_err(format!("Failed to stat '{path}': {err}")))?;
        return Ok(Some(meta.is_dir()));
    }
    let meta = match fs::metadata(&on_disk) {
        Ok(meta) => meta,
        Err(err) if HOST.is_missing(&err) => return Ok(None),
        Err(err) => return Err(glob_err(format!("Failed to stat '{path}': {err}"))),
    };
    if !meta.is_dir() {
        return Ok(Some(false));
    }
    let real = fs::canonicalize(on_disk)
        .map_err(|err| glob_err(format!("Failed to resolve '{path}': {err}")))?;
    while chain.len() >= level {
        chain.pop();
    }
    if chain.contains(&real) {
        return Ok(None);
    }
    chain.push(real);
    Ok(Some(true))
}

fn init_stack(search_paths: &[String]) -> Result<Vec<(String, usize)>, EvalError> {
    let mut stack = Vec::new();
    for path in search_paths.iter().rev() {
        match fs::symlink_metadata(HOST.on_disk(path)) {
            Ok(_) => stack.push((path.clone(), 1)),
            Err(err) if HOST.is_missing(&err) => {}
            Err(err) => return Err(glob_err(format!("Failed to inspect '{path}': {err}"))),
        }
    }
    Ok(stack)
}

#[derive(Clone, Copy, Default)]
struct MatchKind {
    directory: bool,
    file: bool,
}

impl MatchKind {
    const NONE: Self = Self {
        directory: false,
        file: false,
    };
    const DIR: Self = Self {
        directory: true,
        file: false,
    };
    const ALL: Self = Self {
        directory: true,
        file: true,
    };

    fn is_none(self) -> bool {
        !self.directory && !self.file
    }

    fn apply(&mut self, other: Self, negate: bool) {
        if negate {
            self.directory &= !other.directory;
            self.file &= !other.file;
        } else {
            self.directory |= other.directory;
            self.file |= other.file;
        }
    }
}

#[derive(Clone)]
struct Pattern {
    negate: bool,
    trailing_separator: bool,
    is_implicit: bool,
    raw_segments: Vec<String>,
    match_segments: Vec<PatSegment>,
    search_path: String,
    root_segment: String,
    paths: Paths,
}

#[derive(Clone)]
enum PatSegment {
    GlobStar,
    Exact(String),
    Wildcard(Vec<GlobAtom>),
}

#[derive(Clone)]
enum GlobAtom {
    Star,
    Question,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        singles: Vec<char>,
    },
}

fn parse_patterns(input: &str, options: &GlobOptions) -> Result<Vec<Pattern>, EvalError> {
    let paths = options.paths;
    let root = paths.plain(&options.root);
    let root = paths.trimmed(&root);
    let home = options.home.as_deref().map(|home| paths.plain(home));
    let mut patterns = Vec::new();
    for raw in input.split(|ch| ch == '\n' || paths.windows && ch == '\r') {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        patterns.push(Pattern::parse(trimmed, root, home.as_deref(), paths)?);
    }
    Ok(patterns)
}

fn expand_implicit_descendants(base: Vec<Pattern>) -> Vec<Pattern> {
    let mut expanded = Vec::with_capacity(base.len() * 2);
    for pat in base {
        let needs_desc =
            pat.trailing_separator || pat.raw_segments.last().is_none_or(|seg| seg != "**");
        let (negate, paths) = (pat.negate, pat.paths);
        let mut child_segs = pat.raw_segments.clone();
        expanded.push(pat);
        if needs_desc {
            child_segs.push("**".to_owned());
            expanded.push(Pattern::build(negate, false, true, child_segs, paths));
        }
    }
    expanded
}

/// The paths where the search starts, as the system writes them.
fn collect_search_paths(patterns: &[Pattern], paths: Paths) -> Vec<String> {
    let mut candidates: HashMap<String, bool> = HashMap::new();
    for pat in patterns.iter().filter(|p| !p.negate) {
        candidates.insert(paths.key(&pat.search_path), false);
    }
    let mut result = Vec::new();
    for pat in patterns.iter().filter(|p| !p.negate) {
        let key = paths.key(&pat.search_path);
        if candidates.get(&key) == Some(&true) {
            continue;
        }
        if !has_ancestor_candidate(&key, &candidates, paths) {
            candidates.insert(key, true);
            result.push(paths.shown(&pat.search_path));
        }
    }
    result
}

fn has_ancestor_candidate(key: &str, candidates: &HashMap<String, bool>, paths: Paths) -> bool {
    let mut current = key;
    while let Some(parent) = paths.parent(current) {
        if candidates.contains_key(parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn match_patterns(patterns: &[Pattern], item_path: &str) -> MatchKind {
    let mut result = MatchKind::NONE;
    for pat in patterns {
        result.apply(pat.match_path(item_path), pat.negate);
    }
    result
}

impl Pattern {
    /// Reads `raw`; the directories `root` and `home` are plain paths.
    fn parse(raw: &str, root: &str, home: Option<&str>, paths: Paths) -> Result<Self, EvalError> {
        let (negate, pattern) = strip_negation(raw);
        if pattern.is_empty() {
            return Err(glob_err("pattern cannot be empty"));
        }
        validate_pattern(pattern, paths)?;
        let normalized = paths.plain(&expand_pattern_root(pattern, root, home, paths)?);
        let trailing_separator = normalized.ends_with('/');
        let segments = paths.segments(paths.trimmed(&normalized));
        let raw_segments = segments.into_iter().map(str::to_owned).collect();
        Ok(Self::build(
            negate,
            trailing_separator,
            false,
            raw_segments,
            paths,
        ))
    }

    fn build(
        negate: bool,
        trailing_separator: bool,
        is_implicit: bool,
        raw_segments: Vec<String>,
        paths: Paths,
    ) -> Self {
        let search_segments: Vec<String> = raw_segments
            .iter()
            .map(|seg| segment_literal(seg))
            .take_while(|lit| !lit.is_empty())
            .collect();
        let search_path = join_segments(&search_segments);
        let root_segment = search_segments.first().cloned().unwrap_or_default();
        let match_segments = raw_segments
            .iter()
            .map(|seg| parse_pat_segment(seg))
            .collect();
        Self {
            negate,
            trailing_separator,
            is_implicit,
            raw_segments,
            match_segments,
            search_path,
            root_segment,
            paths,
        }
    }

    fn match_path(&self, item_path: &str) -> MatchKind {
        let normalized = self.paths.plain(item_path);
        let prepared = if self.raw_segments.last().is_some_and(|s| s == "**") {
            if !normalized.ends_with('/') && !self.is_implicit {
                format!("{normalized}/")
            } else {
                normalized
            }
        } else {
            self.paths.trimmed(&normalized).to_owned()
        };
        let file_segs = self.paths.segments(&prepared);
        if match_segments(&file_segs, &self.match_segments, false, self.paths) {
            if self.trailing_separator {
                MatchKind::DIR
            } else {
                MatchKind::ALL
            }
        } else {
            MatchKind::NONE
        }
    }

    fn partial_match(&self, item_path: &str) -> bool {
        let slashed = self.paths.plain(item_path);
        let normalized = self.paths.trimmed(&slashed);
        if normalized.len() == self.paths.root_len(normalized) {
            return self.paths.same(&self.root_segment, normalized);
        }
        let file_segs = self.paths.segments(normalized);
        match_segments(&file_segs, &self.match_segments, true, self.paths)
    }
}

fn strip_negation(mut pattern: &str) -> (bool, &str) {
    let mut negate = false;
    while let Some(rest) = pattern.strip_prefix('!') {
        negate = !negate;
        pattern = rest.trim();
    }
    (negate, pattern)
}

fn validate_pattern(pattern: &str, paths: Paths) -> Result<(), EvalError> {
    let normalized = paths.plain(pattern);
    let segs = paths.segments(paths.trimmed(&normalized));
    let literals: Vec<String> = segs.iter().map(|s| segment_literal(s)).collect();
    for (idx, lit) in literals.iter().enumerate() {
        if (lit == "." && idx > 0) || lit == ".." {
            return Err(glob_err(format!(
                "Invalid pattern '{pattern}'. Relative pathing '.' and '..' is not allowed."
            )));
        }
    }
    if paths.root_len(&normalized) > 0 && literals.first().is_some_and(String::is_empty) {
        return Err(glob_err(format!(
            "Invalid pattern '{pattern}'. Root segment must not contain globs."
        )));
    }
    Ok(())
}

fn expand_pattern_root(
    pattern: &str,
    root: &str,
    home: Option<&str>,
    paths: Paths,
) -> Result<String, EvalError> {
    let norm = paths.plain(pattern);
    if let Some(rest) = below(&norm, '.') {
        return Ok(format!("{}{rest}", glob_escape(root)));
    }
    if let Some(rest) = below(&norm, '~') {
        let home = home
            .filter(|h| paths.is_absolute(h))
            .ok_or_else(|| glob_err("Unable to determine HOME directory"))?;
        return Ok(format!("{}{rest}", glob_escape(home)));
    }
    if paths.is_absolute(&norm) {
        return Ok(norm);
    }
    if let Some((base, rest)) = paths.drive_base(&norm, root) {
        return Ok(format!("{}{rest}", glob_escape(&base)));
    }
    if norm.starts_with('/') {
        return Err(glob_err(format!("'{root}' has no drive for '{pattern}'")));
    }
    let escaped_root = glob_escape(root);
    if escaped_root.ends_with('/') {
        Ok(format!("{escaped_root}{norm}"))
    } else {
        Ok(format!("{escaped_root}/{norm}"))
    }
}

/// What follows the first part of `path` when that part is only `mark`.
fn below(path: &str, mark: char) -> Option<&str> {
    let rest = path.strip_prefix(mark)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

fn join_segments(segments: &[String]) -> String {
    let Some((first, rest)) = segments.split_first() else {
        return String::new();
    };
    let mut out = first.clone();
    let mut skip_slash = first.ends_with('/');
    for seg in rest {
        if skip_slash {
            skip_slash = false;
        } else {
            out.push('/');
        }
        out.push_str(seg);
    }
    out
}

fn glob_escape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (idx, &ch) in chars.iter().enumerate() {
        match ch {
            '\\' | '?' | '*' => {
                if ch == '\\' {
                    out.push_str("\\\\");
                } else {
                    out.push('[');
                    out.push(ch);
                    out.push(']');
                }
            }
            '[' if has_closing_bracket_in_segment(&chars[idx + 1..]) => out.push_str("[[]"),
            other => out.push(other),
        }
    }
    out
}

fn has_closing_bracket_in_segment(rest: &[char]) -> bool {
    for &ch in rest {
        if ch == '/' {
            return false;
        }
        if ch == ']' {
            return true;
        }
    }
    false
}

/// Converts a single pattern segment into its unescaped literal if it contains
/// no wildcard constructs, or returns an empty string otherwise.
fn segment_literal(segment: &str) -> String {
    let chars: Vec<char> = segment.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '*' | '?' => return String::new(),
            '[' if i + 1 < chars.len() => {
                if let Some((single, end)) = try_single_char_set(&chars, i + 1) {
                    out.push(single);
                    i = end + 1;
                } else if has_closed_multi_set(&chars, i + 1) {
                    return String::new();
                } else {
                    out.push('[');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn try_single_char_set(chars: &[char], from: usize) -> Option<(char, usize)> {
    let mut single = None;
    let mut i = from;
    while i < chars.len() {
        let c = if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            chars[i]
        } else if chars[i] == ']' {
            return single.map(|ch| (ch, i));
        } else {
            chars[i]
        };
        if single.is_some() {
            return None;
        }
        single = Some(c);
        i += 1;
    }
    None
}

fn has_closed_multi_set(chars: &[char], from: usize) -> bool {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if chars[i] == ']' && i > from {
            return true;
        }
        i += 1;
    }
    false
}

fn parse_pat_segment(segment: &str) -> PatSegment {
    if segment == "**" {
        return PatSegment::GlobStar;
    }
    let lit = segment_literal(segment);
    if !lit.is_empty() || segment.is_empty() {
        return PatSegment::Exact(lit);
    }
    PatSegment::Wildcard(parse_glob_atoms(segment))
}

fn parse_glob_atoms(segment: &str) -> Vec<GlobAtom> {
    let chars: Vec<char> = segment.chars().collect();
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => atoms.push(GlobAtom::Star),
            '?' => atoms.push(GlobAtom::Question),
            '\\' if i + 1 < chars.len() => {
                atoms.push(GlobAtom::Literal(chars[i + 1]));
                i += 1;
            }
            '[' => {
                if let Some((atom, end)) = parse_char_class(&chars, i + 1) {
                    atoms.push(atom);
                    i = end;
                } else {
                    atoms.push(GlobAtom::Literal('['));
                }
            }
            c => atoms.push(GlobAtom::Literal(c)),
        }
        i += 1;
    }
    atoms
}

fn parse_char_class(chars: &[char], from: usize) -> Option<(GlobAtom, usize)> {
    let mut i = from;
    let negated = matches!(chars.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut singles = Vec::new();
    let mut ranges = Vec::new();
    while i < chars.len() {
        if chars[i] == ']' && i > from + usize::from(negated) {
            return Some((
                GlobAtom::Class {
                    negated,
                    ranges,
                    singles,
                },
                i,
            ));
        }
        let first = read_class_char(chars, &mut i)?;
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|&c| c != ']') {
            i += 1;
            let last = read_class_char(chars, &mut i)?;
            ranges.push((first, last));
        } else {
            singles.push(first);
        }
    }
    None
}

fn read_class_char(chars: &[char], idx: &mut usize) -> Option<char> {
    let c = *chars.get(*idx)?;
    *idx += 1;
    if c == '\\' && *idx < chars.len() {
        let escaped = chars[*idx];
        *idx += 1;
        return Some(escaped);
    }
    Some(c)
}

fn match_segments(file: &[&str], pattern: &[PatSegment], partial: bool, paths: Paths) -> bool {
    if pattern.is_empty() {
        return file.is_empty();
    }
    if matches!(pattern[0], PatSegment::GlobStar) {
        return match_globstar(file, &pattern[1..], partial, paths);
    }
    let Some((&head, rest_file)) = file.split_first() else {
        return partial;
    };
    if !segment_matches(&pattern[0], head, paths) {
        return false;
    }
    match_segments(rest_file, &pattern[1..], partial, paths)
}

fn match_globstar(file: &[&str], rest: &[PatSegment], partial: bool, paths: Paths) -> bool {
    if rest.is_empty() {
        return partial || !file.is_empty();
    }
    for start in 0..=file.len() {
        if match_segments(&file[start..], rest, partial, paths) {
            return true;
        }
    }
    false
}

fn segment_matches(pattern: &PatSegment, text: &str, paths: Paths) -> bool {
    match pattern {
        PatSegment::GlobStar => true,
        PatSegment::Exact(lit) => paths.same(text, lit),
        PatSegment::Wildcard(atoms) => {
            if text.is_empty() {
                return false;
            }
            let chars: Vec<char> = text.chars().collect();
            match_atoms(atoms, &chars, paths)
        }
    }
}

fn match_atoms(atoms: &[GlobAtom], chars: &[char], paths: Paths) -> bool {
    let mut ai = 0;
    let mut ci = 0;
    let mut star: Option<(usize, usize)> = None;
    while ci < chars.len() {
        if ai < atoms.len() && atom_matches_char(&atoms[ai], chars[ci], paths) {
            ai += 1;
            ci += 1;
        } else if ai < atoms.len() && matches!(atoms[ai], GlobAtom::Star) {
            star = Some((ai, ci));
            ai += 1;
        } else if let Some((s_ai, s_ci)) = star {
            let next_ci = s_ci + 1;
            star = Some((s_ai, next_ci));
            ci = next_ci;
            ai = s_ai + 1;
        } else {
            return false;
        }
    }
    atoms[ai..]
        .iter()
        .all(|atom| matches!(atom, GlobAtom::Star))
}

fn atom_matches_char(atom: &GlobAtom, ch: char, paths: Paths) -> bool {
    match atom {
        GlobAtom::Question => true,
        GlobAtom::Literal(lit) => paths.letters(ch).contains(lit),
        GlobAtom::Class {
            negated,
            ranges,
            singles,
        } => {
            let in_set = paths.letters(ch).iter().any(|ch| {
                singles.contains(ch) || ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(ch))
            });
            in_set ^ *negated
        }
        GlobAtom::Star => false,
    }
}

fn glob_err(message: impl Into<String>) -> EvalError {
    EvalError::HashFiles(message.into())
}

#[cfg(test)]
#[path = "glob_tests.rs"]
mod tests;
