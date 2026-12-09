//! Regex mask hints. The runner compiles them with the .NET engine
//! (`RegexSecret.cs`); the masker accepts only the constructs whose .NET
//! results the probe recorded (`tests/fixtures/masking/results.jsonl`) and
//! the regex crate reproduces, and refuses every other construct.
//!
//! The regex crate counts more characters as word characters than .NET
//! does, which changes `\b`, `\B` and `\w`, and .NET sees a character outside
//! the BMP as two UTF-16 units that `.`, `\S`, `\D` and negated classes match
//! one at a time. A regex therefore searches a copy of the line in which each
//! such word character is replaced with a stand-in of the same UTF-8 length,
//! and each character outside the BMP with two 2-byte stand-ins, one per
//! unit. The copy keeps every offset of the line; a match edge between the
//! two stand-ins of one character moves out to the edge of the character.

use std::borrow::Cow;

use regex_syntax::ast::{
    self, AssertionKind, Ast, ClassBracketed, ClassPerl, ClassPerlKind, ClassSet, ClassSetItem,
    Flag, FlagsItemKind, GroupKind, HexLiteralKind, LiteralKind, SpecialLiteralKind,
};

use super::words;

/// The largest compiled program and lazy DFA cache of one mask regex.
const SIZE_LIMIT: usize = 1 << 20;
const DFA_SIZE_LIMIT: usize = 1 << 20;

/// Escaped punctuation without meaning in either engine, as the probe
/// recorded it (`\_` is an error in .NET).
const RECORDED_SUPERFLUOUS: &str = "!\"%',/:;=@`";

/// Stand-ins of two and three UTF-8 bytes that are no word, digit or space
/// character in the regex crate and in .NET, as a surrogate is not.
const STAND_IN_2: char = '\u{D7}';
const STAND_IN_3: char = '\u{E000}';

/// Why a regex mask hint was refused. No variant carries the pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the pattern does not parse")]
    Syntax,
    #[error("the compiled pattern is larger than the limit")]
    TooBig,
    #[error("the pattern uses {0}")]
    Construct(&'static str),
}

/// Checks and compiles a pattern.
pub(crate) fn compile(pattern: &str) -> Result<regex::Regex, Refusal> {
    let parsed = ast::parse::Parser::new()
        .parse(pattern)
        .map_err(|_| Refusal::Syntax)?;
    check(&parsed)?;
    regex::RegexBuilder::new(pattern)
        .size_limit(SIZE_LIMIT)
        .dfa_size_limit(DFA_SIZE_LIMIT)
        .build()
        .map_err(|error| match error {
            regex::Error::CompiledTooBig(_) => Refusal::TooBig,
            _ => Refusal::Syntax,
        })
}

/// The line to search with a regex, with stand-ins for each character the
/// regex crate counts as a word character and .NET does not, and for each
/// character outside the BMP.
pub(crate) fn stand_in(line: &str) -> Cow<'_, str> {
    if line.is_ascii() || !line.chars().any(needs_stand_in) {
        return Cow::Borrowed(line);
    }
    let mut copy = String::with_capacity(line.len());
    for c in line.chars() {
        push_stand_in(&mut copy, c);
    }
    Cow::Owned(copy)
}

pub(crate) fn needs_stand_in(c: char) -> bool {
    c.len_utf8() == 4 || (regex_syntax::is_word_character(c) && !words::net_word(c))
}

fn push_stand_in(copy: &mut String, c: char) {
    if !needs_stand_in(c) {
        copy.push(c);
        return;
    }
    match c.len_utf8() {
        2 => copy.push(STAND_IN_2),
        3 => copy.push(STAND_IN_3),
        _ => {
            copy.push(STAND_IN_2);
            copy.push(STAND_IN_2);
        }
    }
}

fn refuse(construct: &'static str) -> Refusal {
    Refusal::Construct(construct)
}

fn check(node: &Ast) -> Result<(), Refusal> {
    match node {
        Ast::Repetition(repetition) => check(&repetition.ast),
        Ast::Group(group) => check_group(group),
        Ast::Alternation(alternation) => alternation.asts.iter().try_for_each(check),
        Ast::Concat(concat) => concat.asts.iter().try_for_each(check),
        _ => check_leaf(node),
    }
}

fn check_leaf(node: &Ast) -> Result<(), Refusal> {
    match node {
        Ast::Literal(literal) => check_literal(literal),
        Ast::Assertion(assertion) => check_assertion(&assertion.kind),
        Ast::ClassPerl(class) => check_perl(class),
        Ast::ClassBracketed(class) => check_bracketed(class),
        Ast::Flags(set) => check_flags(&set.flags),
        Ast::Empty(_) | Ast::Dot(_) => Ok(()),
        Ast::ClassUnicode(_) => Err(refuse("a Unicode property class")),
        _ => Err(refuse("a construct the probe did not record")),
    }
}

fn check_group(group: &ast::Group) -> Result<(), Refusal> {
    match &group.kind {
        GroupKind::CaptureName {
            starts_with_p: true,
            ..
        } => {
            return Err(refuse("a (?P<name>) group"));
        }
        GroupKind::NonCapturing(flags) => check_flags(flags)?,
        GroupKind::CaptureIndex(_) | GroupKind::CaptureName { .. } => {}
    }
    check(&group.ast)
}

/// Only `i`: `m`, `s` and `x` change `^`, `$`, `.` and spaces differently in
/// the two engines, and the probe recorded no negation.
fn check_flags(flags: &ast::Flags) -> Result<(), Refusal> {
    flags.items.iter().try_for_each(|item| match item.kind {
        FlagsItemKind::Flag(Flag::CaseInsensitive) => Ok(()),
        _ => Err(refuse("a flag other than i")),
    })
}

/// Literals are ASCII: a non-ASCII literal could name a character that the
/// stand-in copy replaces.
fn check_literal(literal: &ast::Literal) -> Result<(), Refusal> {
    if !literal.c.is_ascii() {
        return Err(refuse("a non-ASCII character"));
    }
    match &literal.kind {
        LiteralKind::Verbatim
        | LiteralKind::Meta
        | LiteralKind::HexFixed(HexLiteralKind::X | HexLiteralKind::UnicodeShort) => Ok(()),
        LiteralKind::Superfluous if RECORDED_SUPERFLUOUS.contains(literal.c) => Ok(()),
        LiteralKind::Special(kind) if *kind != SpecialLiteralKind::Space => Ok(()),
        _ => Err(refuse("an escape the probe did not record")),
    }
}

/// `^` means the start of the text, because the `m` flag is refused. `$`
/// also matches before a final line feed in .NET, so it is refused.
fn check_assertion(kind: &AssertionKind) -> Result<(), Refusal> {
    match kind {
        AssertionKind::StartLine
        | AssertionKind::StartText
        | AssertionKind::EndText
        | AssertionKind::WordBoundary
        | AssertionKind::NotWordBoundary => Ok(()),
        _ => Err(refuse("an end-of-line or word-start assertion")),
    }
}

/// `\d`, `\s`, `\w`, `\D` and `\S`; the probe recorded no `\W`.
fn check_perl(class: &ClassPerl) -> Result<(), Refusal> {
    if class.negated && class.kind == ClassPerlKind::Word {
        return Err(refuse("a negated word class"));
    }
    Ok(())
}

/// A negated class that holds `\w` is refused as `\W` is: the regex crate's
/// `\w` holds characters .NET's does not (U+200C), so the complement would
/// leave them unmasked.
fn check_bracketed(class: &ClassBracketed) -> Result<(), Refusal> {
    match &class.kind {
        ClassSet::Item(item) if class.negated && holds_word(item) => {
            Err(refuse("a negated word class"))
        }
        ClassSet::Item(item) => check_class_item(item),
        ClassSet::BinaryOp(_) => Err(refuse("a class set operation")),
    }
}

fn holds_word(item: &ClassSetItem) -> bool {
    match item {
        ClassSetItem::Perl(class) => class.kind == ClassPerlKind::Word,
        ClassSetItem::Union(union) => union.items.iter().any(holds_word),
        _ => false,
    }
}

fn check_class_item(item: &ClassSetItem) -> Result<(), Refusal> {
    match item {
        ClassSetItem::Literal(literal) => check_literal(literal),
        ClassSetItem::Range(range) => {
            check_literal(&range.start)?;
            check_literal(&range.end)
        }
        ClassSetItem::Perl(class) if !class.negated => Ok(()),
        ClassSetItem::Union(union) => union.items.iter().try_for_each(check_class_item),
        _ => Err(refuse("a nested, POSIX, Unicode or negated class item")),
    }
}
