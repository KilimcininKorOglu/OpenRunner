//! The live console feed text: each line as the feed queue keeps it, and the
//! JSON message sent for a batch of them.

use crate::mask::encode::json;

/// A line queued while this many wait is dropped.
pub const QUEUE_LIMIT: usize = 1024;

/// A longer line keeps this many UTF-16 units and gets `...`.
pub const LINE_UNITS: usize = 1024;

/// The line the queue keeps, or `None` for an empty one.
#[must_use]
pub fn kept(line: &str) -> Option<String> {
    (!line.is_empty()).then(|| truncated(line))
}

/// The first [`LINE_UNITS`] UTF-16 units and `...` for a longer line. A cut
/// inside a surrogate pair keeps its high half, which the message writes as
/// U+FFFD.
fn truncated(line: &str) -> String {
    if line.encode_utf16().count() <= LINE_UNITS {
        return line.to_owned();
    }
    let mut kept = String::with_capacity(LINE_UNITS + 3);
    let mut units = 0;
    for c in line.chars() {
        let width = c.len_utf16();
        if units + width > LINE_UNITS {
            if units < LINE_UNITS {
                kept.push(char::REPLACEMENT_CHARACTER);
            }
            break;
        }
        kept.push(c);
        units += width;
    }
    kept.push_str("...");
    kept
}

/// The feed message, JSON indented by two spaces with the members `value`,
/// `stepId`, `startLine` and `count` in this order. `lines` is a batch of the
/// queue, never empty; `step_id` is in the lower-case `D` form the job
/// message gives (`job_message::guid`).
pub(crate) fn message(step_id: &str, lines: &[&str], start_line: i64) -> String {
    let mut text = String::from("{\n  \"value\": [");
    for (index, line) in lines.iter().enumerate() {
        text.push_str(if index == 0 { "\n    \"" } else { ",\n    \"" });
        text.push_str(&json(line));
        text.push('"');
    }
    text.push_str("\n  ],\n  \"stepId\": \"");
    text.push_str(&json(step_id));
    text.push_str("\",\n  \"startLine\": ");
    text.push_str(&start_line.to_string());
    text.push_str(",\n  \"count\": ");
    text.push_str(&lines.len().to_string());
    text.push_str("\n}");
    text
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
