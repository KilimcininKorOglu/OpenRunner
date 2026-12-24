//! The environment block of a process: its variables as `NAME=value` texts of
//! UTF-16 units. A zero ends each text, and an empty text ends the block.

/// The value of the variable `name` in `block`. A name is the text before
/// the first `=`, and [`same_text`] compares it. Of several variables with
/// the name, the last one counts. A text without a name is no variable.
#[must_use]
pub fn value(block: &[u16], name: &str) -> Option<String> {
    let mut found = None;
    for text in block.split(|unit| *unit == 0) {
        if text.is_empty() {
            break;
        }
        let text = String::from_utf16_lossy(text);
        if let Some((candidate, value)) = text.split_once('=')
            && !candidate.is_empty()
            && same_text(candidate, name)
        {
            found = Some(value.to_owned());
        }
    }
    found
}

/// Whether two texts are equal when the case of their letters does not
/// count.
#[must_use]
pub fn same_text(left: &str, right: &str) -> bool {
    left.chars().map(upper).eq(right.chars().map(upper))
}

/// The upper-case letter of `letter` when it is one letter. A letter outside
/// ASCII never becomes an ASCII letter.
fn upper(letter: char) -> char {
    let mut mapped = letter.to_uppercase();
    match (mapped.next(), mapped.next()) {
        (Some(one), None) if letter.is_ascii() || !one.is_ascii() => one,
        _ => letter,
    }
}

#[cfg(test)]
#[path = "environment_tests.rs"]
mod tests;
