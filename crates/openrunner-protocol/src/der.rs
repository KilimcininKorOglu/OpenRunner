//! The small part of DER (ITU-T X.690) the RSA key code needs: writing an
//! `RSAPrivateKey` (RFC 8017 appendix A.1.2) and reading the PKCS#8 structure
//! aws-lc-rs exports.

pub const INTEGER: u8 = 0x02;
pub const OCTET_STRING: u8 = 0x04;
pub const SEQUENCE: u8 = 0x30;

/// A length field this reader accepts: up to two length bytes, which covers
/// any RSA key up to 16384 bits.
const MAX_LENGTH_BYTES: usize = 2;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DerError {
    #[error("the DER input ends early")]
    Truncated,
    #[error("expected DER tag {expected:#04x}, found {found:#04x}")]
    UnexpectedTag { expected: u8, found: u8 },
    #[error("the DER length form is not supported")]
    Length,
    #[error("the DER input has bytes after the value")]
    TrailingData,
    #[error("a DER INTEGER is empty or negative")]
    BadInteger,
}

/// A SEQUENCE holding `contents`, which are already encoded values.
pub fn sequence(contents: &[u8]) -> Vec<u8> {
    tlv(SEQUENCE, contents)
}

/// An INTEGER holding the unsigned big-endian value `unsigned`. Leading zero
/// bytes are dropped and a zero byte is added when the top bit is set, as
/// X.690 8.3.2 requires for the shortest two's complement form.
pub fn integer(unsigned: &[u8]) -> Vec<u8> {
    let digits = strip_leading_zeros(unsigned);
    let mut contents = Vec::with_capacity(digits.len() + 1);
    if digits.first().is_none_or(|&byte| byte & 0x80 != 0) {
        contents.push(0);
    }
    contents.extend_from_slice(digits);
    tlv(INTEGER, &contents)
}

/// `bytes` without its leading zero bytes.
pub fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn tlv(tag: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(contents.len() + 4);
    out.push(tag);
    push_length(&mut out, contents.len());
    out.extend_from_slice(contents);
    out
}

/// The definite length form of X.690 8.1.3: one byte below 128, otherwise a
/// count byte and the big-endian length.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a usize has at most eight bytes"
)]
fn push_length(out: &mut Vec<u8>, length: usize) {
    let bytes = length.to_be_bytes();
    if length < 0x80 {
        out.push(bytes[bytes.len() - 1]);
        return;
    }
    let significant = strip_leading_zeros(&bytes);
    out.push(0x80 | significant.len() as u8);
    out.extend_from_slice(significant);
}

/// Reads DER values one after another.
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self { rest: input }
    }

    /// The contents of the next value, which must carry `tag`.
    pub fn read(&mut self, tag: u8) -> Result<&'a [u8], DerError> {
        let (&found, after_tag) = self.rest.split_first().ok_or(DerError::Truncated)?;
        if found != tag {
            return Err(DerError::UnexpectedTag {
                expected: tag,
                found,
            });
        }
        let (length, after_length) = read_length(after_tag)?;
        if after_length.len() < length {
            return Err(DerError::Truncated);
        }
        let (value, rest) = after_length.split_at(length);
        self.rest = rest;
        Ok(value)
    }

    /// The next INTEGER as an unsigned big-endian value without leading zeros.
    pub fn integer(&mut self) -> Result<&'a [u8], DerError> {
        let value = self.read(INTEGER)?;
        match value.first() {
            None => Err(DerError::BadInteger),
            Some(&byte) if byte & 0x80 != 0 => Err(DerError::BadInteger),
            Some(_) => Ok(strip_leading_zeros(value)),
        }
    }

    /// Succeeds when every byte was read.
    pub fn finish(&self) -> Result<(), DerError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(DerError::TrailingData)
        }
    }
}

fn read_length(input: &[u8]) -> Result<(usize, &[u8]), DerError> {
    let (&first, rest) = input.split_first().ok_or(DerError::Truncated)?;
    if first < 0x80 {
        return Ok((usize::from(first), rest));
    }
    // 0x80 alone is the indefinite form, which DER does not allow.
    let count = usize::from(first & 0x7f);
    if count == 0 || count > MAX_LENGTH_BYTES {
        return Err(DerError::Length);
    }
    if rest.len() < count {
        return Err(DerError::Truncated);
    }
    let (digits, rest) = rest.split_at(count);
    let length = digits
        .iter()
        .fold(0, |length, &byte| (length << 8) | usize::from(byte));
    Ok((length, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected encodings follow ITU-T X.690: 8.3.2 (shortest INTEGER form) and
    // 8.1.3 (definite length forms).

    #[test]
    fn integer_drops_leading_zeros() {
        assert_eq!(integer(&[0, 0, 1, 0, 1]), [0x02, 0x03, 1, 0, 1]);
    }

    #[test]
    fn integer_adds_a_zero_byte_when_the_top_bit_is_set() {
        assert_eq!(integer(&[0, 0x80]), [0x02, 0x02, 0, 0x80]);
    }

    #[test]
    fn integer_zero_is_one_zero_byte() {
        assert_eq!(integer(&[]), [0x02, 0x01, 0]);
        assert_eq!(integer(&[0, 0]), [0x02, 0x01, 0]);
    }

    #[test]
    fn length_of_128_and_more_uses_the_long_form() {
        let long = sequence(&[0; 0x80]);
        assert_eq!(long[..3], [0x30, 0x81, 0x80]);
        let longer = sequence(&[0; 0x0100]);
        assert_eq!(longer[..4], [0x30, 0x82, 0x01, 0x00]);
    }

    #[test]
    fn reader_reads_back_what_was_written() {
        let encoded = sequence(&[integer(&[0x80]), integer(&[1])].concat());
        let mut outer = Reader::new(&encoded);
        let mut fields = Reader::new(outer.read(SEQUENCE).unwrap());
        outer.finish().unwrap();
        assert_eq!(fields.integer().unwrap(), [0x80]);
        assert_eq!(fields.integer().unwrap(), [1]);
        fields.finish().unwrap();
    }

    #[test]
    fn reader_refuses_a_value_longer_than_the_input() {
        assert_eq!(
            Reader::new(&[0x02, 0x03, 1]).read(INTEGER),
            Err(DerError::Truncated)
        );
        assert_eq!(
            Reader::new(&[0x02, 0x82, 1]).read(INTEGER),
            Err(DerError::Truncated)
        );
    }

    #[test]
    fn reader_refuses_another_tag() {
        assert_eq!(
            Reader::new(&[0x04, 0x01, 0]).read(INTEGER),
            Err(DerError::UnexpectedTag {
                expected: INTEGER,
                found: OCTET_STRING
            })
        );
    }

    #[test]
    fn reader_refuses_the_indefinite_length_form() {
        assert_eq!(
            Reader::new(&[0x30, 0x80, 0, 0]).read(SEQUENCE),
            Err(DerError::Length)
        );
    }

    #[test]
    fn reader_refuses_a_negative_or_empty_integer() {
        assert_eq!(
            Reader::new(&[0x02, 0x01, 0x80]).integer(),
            Err(DerError::BadInteger)
        );
        assert_eq!(
            Reader::new(&[0x02, 0x00]).integer(),
            Err(DerError::BadInteger)
        );
    }

    #[test]
    fn finish_refuses_trailing_bytes() {
        let mut reader = Reader::new(&[0x02, 0x01, 1, 0xff]);
        reader.integer().unwrap();
        assert_eq!(reader.finish(), Err(DerError::TrailingData));
    }
}
