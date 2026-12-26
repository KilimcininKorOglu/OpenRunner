//! The environment block of a process: its variables as `NAME=value` texts of
//! UTF-16 units. A zero ends each text, and an empty text ends the block.

use std::io;

/// The size of a memory page. A page can be read as a whole or not at all.
const PAGE: usize = 4096;
/// The most bytes that are read for one block.
const LIMIT: usize = 16 << 20;

/// The block at the address `start`, up to the empty text that ends it.
/// `read` fills a buffer with the memory at an address. It gets one page at
/// a time and none after the end of the block, because the process can give
/// back the memory there at any moment.
///
/// # Errors
///
/// A page of the block could not be read, or the block has no end within the
/// limit.
pub fn block(
    start: usize,
    mut read: impl FnMut(usize, &mut [u8]) -> io::Result<()>,
) -> io::Result<Vec<u16>> {
    let mut units = Vec::new();
    let mut buffer = [0_u8; PAGE];
    let mut address = start;
    while address - start < LIMIT {
        let page = &mut buffer[..PAGE - address % PAGE];
        read(address, page)?;
        if take_units(page, &mut units) {
            return Ok(units);
        }
        address = address
            .checked_add(page.len())
            .ok_or(io::ErrorKind::InvalidData)?;
    }
    Err(io::ErrorKind::InvalidData.into())
}

/// Adds the units of `page` to `units`, up to the empty text that ends the
/// block. Returns whether it was there.
fn take_units(page: &[u8], units: &mut Vec<u16>) -> bool {
    let (pairs, _) = page.as_chunks::<2>();
    for unit in pairs.iter().copied().map(u16::from_le_bytes) {
        let text_starts = units.last().is_none_or(|last| *last == 0);
        units.push(unit);
        if unit == 0 && text_starts {
            return true;
        }
    }
    false
}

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
