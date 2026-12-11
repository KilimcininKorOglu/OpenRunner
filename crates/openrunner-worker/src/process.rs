//! The processes a job starts.
//!
//! A command is one argument text. It is split into arguments by these
//! rules: a space or a tab outside double quotes ends an argument, a double
//! quote opens or closes a quoted part and is dropped, two double quotes
//! inside a quoted part give one double quote, and backslashes are literal
//! unless a double quote follows them: then each pair gives one backslash,
//! and an odd one makes that double quote literal.

/// The arguments of `text`.
#[must_use]
pub fn split_arguments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut arguments = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        while chars.get(at).copied().is_some_and(is_blank) {
            at += 1;
        }
        if at == chars.len() {
            break;
        }
        arguments.push(next_argument(&chars, &mut at));
        // The blank that ended the argument.
        at += 1;
    }
    arguments
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// The argument that starts at `at`; `at` ends on the blank after it or
/// at the end.
fn next_argument(chars: &[char], at: &mut usize) -> String {
    let mut argument = String::new();
    let mut quoted = false;
    while let Some(&c) = chars.get(*at) {
        if c == '\\' {
            backslashes(chars, at, &mut argument);
        } else if c == '"' {
            quote(chars, at, &mut argument, &mut quoted);
        } else if is_blank(c) && !quoted {
            break;
        } else {
            argument.push(c);
            *at += 1;
        }
    }
    argument
}

/// A run of backslashes at `at`.
fn backslashes(chars: &[char], at: &mut usize, argument: &mut String) {
    let start = *at;
    while chars.get(*at) == Some(&'\\') {
        *at += 1;
    }
    let count = *at - start;
    if chars.get(*at) != Some(&'"') {
        argument.extend(std::iter::repeat_n('\\', count));
        return;
    }
    argument.extend(std::iter::repeat_n('\\', count / 2));
    if !count.is_multiple_of(2) {
        argument.push('"');
        *at += 1;
    }
}

/// A double quote at `at`.
fn quote(chars: &[char], at: &mut usize, argument: &mut String, quoted: &mut bool) {
    if *quoted && chars.get(*at + 1) == Some(&'"') {
        argument.push('"');
        *at += 1;
    } else {
        *quoted = !*quoted;
    }
    *at += 1;
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
