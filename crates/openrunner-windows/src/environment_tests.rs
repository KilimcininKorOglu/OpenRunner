use std::io;

use super::{LIMIT, PAGE, block as read_block, same_text, value};

/// Where the memory of the tests starts, at the start of a page.
const BASE: usize = 0x10_0000;

/// Fills `into` from `memory`, which starts at `BASE`. Memory after its end
/// cannot be read.
fn read_from(memory: &[u8], address: usize, into: &mut [u8]) -> io::Result<()> {
    let start = address - BASE;
    let found = memory
        .get(start..start + into.len())
        .ok_or(io::ErrorKind::PermissionDenied)?;
    into.copy_from_slice(found);
    Ok(())
}

/// Whole pages of memory that end with the page in which `units` end, when
/// they start `offset` bytes after `BASE`.
fn pages(offset: usize, units: &[u16]) -> Vec<u8> {
    let mut memory = vec![0xff_u8; offset];
    memory.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
    memory.resize(memory.len().next_multiple_of(PAGE), 0xff);
    memory
}

#[test]
fn block_is_read_without_the_page_after_its_end() {
    let units = block(&["FIRST=1", "NAME=value"]);
    for offset in [0, 0x120, PAGE - 6, PAGE - units.len() * 2] {
        let memory = pages(offset, &units);
        let read = read_block(BASE + offset, |address, into| {
            read_from(&memory, address, into)
        });
        assert_eq!(read.unwrap(), units, "offset {offset}");
    }
}

#[test]
fn block_goes_on_over_the_end_of_a_page() {
    // The last zero is the first unit of the second page.
    let text = format!("NAME={}", "x".repeat(PAGE / 2 - 6));
    let units = block(&[&text]);
    assert_eq!(units.len() * 2, PAGE + 2);
    let memory = pages(0, &units);
    let read = read_block(BASE, |address, into| read_from(&memory, address, into));
    assert_eq!(read.unwrap(), units);
}

#[test]
fn block_without_variables_is_read() {
    let memory = pages(0, &[0]);
    let read = read_block(BASE, |address, into| read_from(&memory, address, into));
    assert_eq!(value(&read.unwrap(), "NAME"), None);
}

#[test]
fn block_that_cannot_be_read_is_an_error() {
    let missing = read_block(BASE, |address, into| read_from(&[], address, into));
    assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    let memory = vec![0xff_u8; PAGE];
    let cut = read_block(BASE, |address, into| read_from(&memory, address, into));
    assert_eq!(cut.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn block_without_an_end_is_refused_at_the_limit() {
    let mut count = 0;
    let read = read_block(BASE, |_, into| {
        count += into.len();
        if count > LIMIT {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        into.fill(0xff);
        Ok(())
    });
    assert_eq!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[test]
fn block_at_the_last_address_is_refused() {
    let read = read_block(usize::MAX - 1, |_, into| {
        into.fill(0xff);
        Ok(())
    });
    assert_eq!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

/// The block of `texts`: a zero after each one and one more at the end.
fn block(texts: &[&str]) -> Vec<u16> {
    let mut units = Vec::new();
    for text in texts {
        units.extend(text.encode_utf16());
        units.push(0);
    }
    units.push(0);
    units
}

#[test]
fn value_of_a_variable_is_the_text_after_the_first_equals_sign() {
    let block = block(&[
        "PATH=C:\\bin",
        "RUNNER_TRACKING_ID=github_1=2",
        "TEMP=C:\\t",
    ]);
    assert_eq!(
        value(&block, "RUNNER_TRACKING_ID").as_deref(),
        Some("github_1=2")
    );
    assert_eq!(value(&block, "MISSING"), None);
}

#[test]
fn name_of_a_variable_is_found_in_any_case() {
    let block = block(&["Runner_Tracking_Id=one"]);
    assert_eq!(value(&block, "RUNNER_TRACKING_ID").as_deref(), Some("one"));
}

#[test]
fn last_variable_of_a_name_counts() {
    let block = block(&["NAME=first", "name=second"]);
    assert_eq!(value(&block, "NAME").as_deref(), Some("second"));
}

#[test]
fn text_without_a_name_is_no_variable() {
    // The current directory of a drive is kept as a text that starts with
    // the equals sign.
    let block = block(&["=C:=C:\\work", "NAME=value"]);
    assert_eq!(value(&block, ""), None);
    assert_eq!(value(&block, "C:"), None);
    assert_eq!(value(&block, "NAME").as_deref(), Some("value"));
}

#[test]
fn text_after_the_end_of_the_block_is_not_read() {
    let mut units = block(&["FIRST=1"]);
    units.extend("RUNNER_TRACKING_ID=left over".encode_utf16());
    units.push(0);
    assert_eq!(value(&units, "FIRST").as_deref(), Some("1"));
    assert_eq!(value(&units, "RUNNER_TRACKING_ID"), None);
    assert_eq!(value(&[], "FIRST"), None);
    assert_eq!(value(&[0, 0], "FIRST"), None);
}

/// Pairs of texts and whether each pair is equal.
const PAIRS: &[(&str, &str, bool)] = &[
    ("runner_tracking_id", "RUNNER_TRACKING_ID", true),
    ("RUNNER_TRACK\u{131}NG_ID", "RUNNER_TRACKING_ID", false),
    ("\u{17f}", "S", false),
    ("\u{212a}", "k", false),
    ("\u{df}", "SS", false),
    ("\u{1c5}", "\u{1c4}", true),
    ("\u{1c5}", "\u{1c6}", true),
    ("\u{130}", "i", false),
    ("\u{b5}", "\u{39c}", true),
    ("\u{390}", "\u{390}", true),
    ("\u{10428}", "\u{10400}", true),
    ("a", "b", false),
];

#[test]
fn texts_are_equal_without_regard_to_the_case_of_their_letters() {
    for (left, right, equal) in PAIRS {
        assert_eq!(same_text(left, right), *equal, "{left:?} and {right:?}");
        assert_eq!(same_text(right, left), *equal, "{right:?} and {left:?}");
    }
}
