//! The lines of a step process's output as the runner reads them.
//!
//! `ProcessInvoker.StartReadStream` (`Runner.Sdk/ProcessInvoker.cs:507-519`)
//! calls `ReadLine` on a .NET `StreamReader` over each output stream of
//! `docker exec`, one reader for stdout and one for stderr. On Linux the step
//! host gives no output encoding (`Runner.Worker/Handlers/StepHost.cs:276-279`),
//! so the reader decodes UTF-8 with no preamble check and looks for a byte
//! order mark at the start of each read until one read holds three bytes or
//! more. The rules below are measured through a real process
//! (`tests/fixtures/output/`, `tools/expr-probe/OutputProbe.cs`).

use std::mem;

/// The encodings a byte order mark selects.
#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16 { big_endian: bool },
    Utf32 { big_endian: bool },
}

/// Turns the reads of one output stream into lines. Its state holds output
/// text that is not masked yet, so it has no `Debug`.
pub struct LineReader {
    /// The next read of two bytes or more is checked for a byte order mark.
    detecting: bool,
    encoding: Encoding,
    /// The bytes of a character that a later read completes.
    held: Vec<u8>,
    line: String,
    /// The last character was a `\r` that ended a line; a `\n` next is part
    /// of the same line end.
    after_cr: bool,
}

impl Default for LineReader {
    fn default() -> Self {
        Self {
            detecting: true,
            encoding: Encoding::Utf8,
            held: Vec::new(),
            line: String::new(),
            after_cr: false,
        }
    }
}

impl LineReader {
    /// Adds the lines that one read of the stream ends to `lines`. A line
    /// ends at `\n`, `\r` or `\r\n`, and has no length limit.
    pub fn read(&mut self, bytes: &[u8], lines: &mut Vec<String>) {
        let bytes = self.detect(bytes);
        let joined;
        let bytes = if self.held.is_empty() {
            bytes
        } else {
            joined = [mem::take(&mut self.held).as_slice(), bytes].concat();
            joined.as_slice()
        };
        match self.encoding {
            Encoding::Utf8 => self.utf8(bytes, lines),
            Encoding::Utf16 { big_endian } => {
                let text = self.utf16(bytes, big_endian);
                self.split(&text, lines);
            }
            Encoding::Utf32 { big_endian } => {
                let text = self.utf32(bytes, big_endian);
                self.split(&text, lines);
            }
        }
    }

    /// Adds the last lines once the stream ends: a character left incomplete
    /// becomes U+FFFD, and a line with no end is kept unless it is empty.
    pub fn finish(mut self, lines: &mut Vec<String>) {
        let replacements = match self.encoding {
            // A held high surrogate and a held odd byte are one each.
            Encoding::Utf16 { .. } => self.held.len() / 2 + self.held.len() % 2,
            Encoding::Utf8 | Encoding::Utf32 { .. } => usize::from(!self.held.is_empty()),
        };
        for _ in 0..replacements {
            self.split("\u{FFFD}", lines);
        }
        if !self.line.is_empty() {
            lines.push(mem::take(&mut self.line));
        }
    }

    /// `StreamReader.DetectEncoding`: a read of two bytes or more is checked
    /// once, except that two bytes with no mark leave the check for the next
    /// read. A mark starts a new decoder, which drops any held bytes.
    fn detect<'a>(&mut self, bytes: &'a [u8]) -> &'a [u8] {
        if !self.detecting || bytes.len() < 2 {
            return bytes;
        }
        self.detecting = false;
        let (encoding, mark) = match bytes {
            [0xFE, 0xFF, ..] => (Encoding::Utf16 { big_endian: true }, 2),
            [0xFF, 0xFE, 0, 0, ..] => (Encoding::Utf32 { big_endian: false }, 4),
            [0xFF, 0xFE, ..] => (Encoding::Utf16 { big_endian: false }, 2),
            [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
            [0, 0, 0xFE, 0xFF, ..] => (Encoding::Utf32 { big_endian: true }, 4),
            [_, _] => {
                self.detecting = true;
                return bytes;
            }
            _ => return bytes,
        };
        self.encoding = encoding;
        self.held.clear();
        &bytes[mark..]
    }

    /// Each invalid sequence is one U+FFFD; an incomplete one at the end of
    /// the read waits for the next read.
    fn utf8(&mut self, bytes: &[u8], lines: &mut Vec<String>) {
        let mut chunks = bytes.utf8_chunks().peekable();
        while let Some(chunk) = chunks.next() {
            self.split(chunk.valid(), lines);
            let invalid = chunk.invalid();
            if chunks.peek().is_none() && incomplete(invalid) {
                self.held.extend_from_slice(invalid);
            } else if !invalid.is_empty() {
                self.split("\u{FFFD}", lines);
            }
        }
    }

    /// A lone surrogate is U+FFFD; a high surrogate at the end of the read
    /// and an odd byte wait for the next read.
    fn utf16(&mut self, bytes: &[u8], big_endian: bool) -> String {
        let value = |pair: &[u8; 2]| {
            if big_endian {
                u16::from_be_bytes(*pair)
            } else {
                u16::from_le_bytes(*pair)
            }
        };
        let (mut pairs, _) = bytes.as_chunks::<2>();
        if let Some((last, rest)) = pairs.split_last()
            && (0xD800..0xDC00).contains(&value(last))
        {
            pairs = rest;
        }
        self.held.extend_from_slice(&bytes[pairs.len() * 2..]);
        char::decode_utf16(pairs.iter().map(value))
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }

    /// A value that is no scalar value is U+FFFD; an incomplete one waits for
    /// the next read.
    fn utf32(&mut self, bytes: &[u8], big_endian: bool) -> String {
        let (quads, rest) = bytes.as_chunks::<4>();
        self.held.extend_from_slice(rest);
        quads
            .iter()
            .map(|quad| {
                let value = if big_endian {
                    u32::from_be_bytes(*quad)
                } else {
                    u32::from_le_bytes(*quad)
                };
                char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER)
            })
            .collect()
    }

    /// `StreamReader.ReadLine` over the decoded text.
    fn split(&mut self, mut text: &str, lines: &mut Vec<String>) {
        if text.is_empty() {
            return;
        }
        if mem::take(&mut self.after_cr) {
            text = text.strip_prefix('\n').unwrap_or(text);
        }
        while let Some(at) = text.find(['\r', '\n']) {
            self.line.push_str(&text[..at]);
            lines.push(mem::take(&mut self.line));
            let cr = text[at..].starts_with('\r');
            text = &text[at + 1..];
            if cr {
                match text.strip_prefix('\n') {
                    Some(rest) => text = rest,
                    None => self.after_cr = text.is_empty(),
                }
            }
        }
        self.line.push_str(text);
    }
}

/// The bytes start a UTF-8 sequence that more bytes can complete.
fn incomplete(bytes: &[u8]) -> bool {
    !bytes.is_empty() && std::str::from_utf8(bytes).is_err_and(|error| error.error_len().is_none())
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
