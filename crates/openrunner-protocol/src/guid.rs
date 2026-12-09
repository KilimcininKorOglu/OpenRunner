//! The GUID parser of the official runner. Both registration paths read the
//! client id with .NET `Guid(String)`: the runner-admin path calls it directly
//! (`ConfigurationManager.cs:293,351`), the pipelines path through Json.NET
//! (`ConvertUtils.cs:471-473` at Json.NET commit
//! `0a2e291c0d9c0c7675d445703e51750363a549ef`). This is a port of
//! `TryParseGuid` in `Guid.cs:395-841` of dotnet/runtime commit
//! `8d6803926e5c9d407b1d71fd33b46cae5a1e0fca`, the runtime the runner targets.
//! It works on UTF-16 code units, so every position and length is the one
//! .NET sees.

use std::fmt;

/// A GUID in the field order of .NET `Guid`: `_a`, `_b`, `_c`, `_d` to `_k`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Guid {
    a: u32,
    b: u16,
    c: u16,
    rest: [u8; 8],
}

impl Guid {
    /// Parses `text` like `new Guid(text)`; `None` where .NET throws.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let trimmed = trim(&units);
        // The shortest form is N.
        if trimmed.len() < 32 {
            return None;
        }
        match trimmed[0] {
            OPEN_PAREN => exact_p(trimmed),
            OPEN_BRACE if trimmed[9] == DASH => exact_b(trimmed),
            OPEN_BRACE => exact_x(trimmed),
            _ if trimmed[8] == DASH => exact_d(trimmed),
            _ => exact_n(trimmed),
        }
    }

    /// `Guid.Empty`.
    pub(crate) fn is_empty(&self) -> bool {
        self.a == 0 && self.b == 0 && self.c == 0 && self.rest == [0; 8]
    }

    /// `NewGuid` on `bytes` (`Guid.Unix.cs` of the same commit): the bytes
    /// fill the fields in memory order on a little-endian machine, then
    /// the version nibble of `_c` becomes 4 and the top two bits of `_d`
    /// become `10`.
    fn from_random(bytes: [u8; 16]) -> Self {
        let [a0, a1, a2, a3, b0, b1, c0, c1, rest @ ..] = bytes;
        let mut rest = rest;
        rest[0] = (rest[0] & !0xC0) | 0x80;
        Self {
            a: u32::from_le_bytes([a0, a1, a2, a3]),
            b: u16::from_le_bytes([b0, b1]),
            c: (u16::from_le_bytes([c0, c1]) & !0xF000) | 0x4000,
            rest,
        }
    }
}

/// The system's secure random generator failed.
#[derive(Debug, thiserror::Error)]
#[error("the system random generator failed")]
pub struct RandomError;

/// A new random GUID in the lower-case `D` form, as `Guid.NewGuid` makes
/// it from the system's secure random generator.
///
/// # Errors
///
/// Fails when the random generator fails.
pub fn new_guid() -> Result<String, RandomError> {
    let mut bytes = [0; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| RandomError)?;
    Ok(Guid::from_random(bytes).to_string())
}

/// The `D` format with lower-case digits, as `ToString("D")` writes it.
impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = &self.rest;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.a, self.b, self.c, r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]
        )
    }
}

const DASH: u16 = b'-' as u16;
const PLUS: u16 = b'+' as u16;
const ZERO: u16 = b'0' as u16;
const COMMA: u16 = b',' as u16;
const OPEN_BRACE: u16 = b'{' as u16;
const CLOSE_BRACE: u16 = b'}' as u16;
const OPEN_PAREN: u16 = b'(' as u16;
const CLOSE_PAREN: u16 = b')' as u16;

/// `char.IsWhiteSpace` for one UTF-16 unit; a surrogate is not white space.
fn is_white(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_some_and(char::is_whitespace)
}

/// `ReadOnlySpan<char>.Trim()`.
fn trim(units: &[u16]) -> &[u16] {
    let start = units
        .iter()
        .position(|&u| !is_white(u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|&u| !is_white(u))
        .map_or(start, |i| i + 1);
    &units[start..end]
}

/// `HexConverter.FromChar`.
fn hex_value(unit: u16) -> Option<u32> {
    char::from_u32(u32::from(unit)).and_then(|c| c.to_digit(16))
}

/// The value of `units` when every unit is a hex digit.
fn plain_hex(units: &[u16]) -> Option<u32> {
    units.iter().try_fold(0u32, |value, &unit| {
        Some(value.wrapping_mul(16) | hex_value(unit)?)
    })
}

/// A number read by `TryParseHex` (`Guid.cs:766-804`): its value and whether it
/// had more than eight significant digits.
struct Hex {
    value: u32,
    overflow: bool,
}

/// `TryParseHex`: one optional `+`, then one optional `0x` or `0X`, leading
/// zeros, then hex digits. The value wraps like the unchecked C# loop.
fn parse_hex(units: &[u16]) -> Option<Hex> {
    let units = units.strip_prefix(&[PLUS]).unwrap_or(units);
    let units = if is_hex_prefix(units, 0) {
        &units[2..]
    } else {
        units
    };
    let start = units.iter().position(|&u| u != ZERO).unwrap_or(units.len());
    let digits = &units[start..];
    let value = plain_hex(digits)?;
    Some(Hex {
        value,
        overflow: digits.len() > 8,
    })
}

/// `IsHexPrefix`: `0x` or `0X` at `at`.
fn is_hex_prefix(units: &[u16], at: usize) -> bool {
    at + 1 < units.len() && units[at] == ZERO && (units[at + 1] | 0x20) == u16::from(b'x')
}

fn exact_n(units: &[u16]) -> Option<Guid> {
    if units.len() != 32 {
        return None;
    }
    let groups = [&units[0..8], &units[8..12], &units[12..16], &units[16..32]];
    from_groups(groups)
}

fn exact_b(units: &[u16]) -> Option<Guid> {
    enclosed(units, OPEN_BRACE, CLOSE_BRACE)
}

fn exact_p(units: &[u16]) -> Option<Guid> {
    enclosed(units, OPEN_PAREN, CLOSE_PAREN)
}

/// `B` and `P`: a `D` GUID between two matching characters.
fn enclosed(units: &[u16], open: u16, close: u16) -> Option<Guid> {
    let wrapped = units.len() == 38 && units[0] == open && units[37] == close;
    wrapped.then(|| exact_d(&units[1..37])).flatten()
}

fn exact_d(units: &[u16]) -> Option<Guid> {
    let dashed = units.len() == 36 && [8, 13, 18, 23].iter().all(|&i| units[i] == DASH);
    if !dashed {
        return None;
    }
    let tail: Vec<u16> = [&units[19..23], &units[24..36]].concat();
    let groups = [&units[0..8], &units[9..13], &units[14..18], &tail[..]];
    from_groups(groups).or_else(|| compat_d(units))
}

/// The fast path of `D` and `N`: `a`, `b`, `c` and the 16 digits of `_d` to `_k`.
fn from_groups(groups: [&[u16]; 4]) -> Option<Guid> {
    let mut rest = [0u8; 8];
    for (byte, pair) in rest.iter_mut().zip(groups[3].chunks(2)) {
        *byte = u8::try_from(plain_hex(pair)?).ok()?;
    }
    Some(Guid {
        a: plain_hex(groups[0])?,
        b: u16::try_from(plain_hex(groups[1])?).ok()?,
        c: u16::try_from(plain_hex(groups[2])?).ok()?,
        rest,
    })
}

/// The leftover `D` behaviour (`Guid.cs:469-513`): a group may start with `+`
/// and `0x` inside its fixed length; the last eight digits stay plain hex.
/// .NET runs it only when the text holds `+`, `x` or `X`; without them it
/// cannot succeed where the fast path failed, so the result is the same.
fn compat_d(units: &[u16]) -> Option<Guid> {
    let short =
        |range: std::ops::Range<usize>| parse_hex(&units[range]).map(|hex| low_16(hex.value));
    // `_de` and `_fg` keep their high byte first, like the last eight digits.
    let mut rest = [0u8; 8];
    rest[0..2].copy_from_slice(&short(19..23)?.to_be_bytes());
    rest[2..4].copy_from_slice(&short(24..28)?.to_be_bytes());
    rest[4..8].copy_from_slice(&plain_hex(&units[28..36])?.to_be_bytes());
    Some(Guid {
        a: parse_hex(&units[0..8])?.value,
        b: short(9..13)?,
        c: short(14..18)?,
        rest,
    })
}

/// The `X` format (`Guid.cs:572-735`), white space anywhere:
/// `{0xa,0xb,0xc,{0xd,0xe,0xf,0xg,0xh,0xi,0xj,0xk}}`.
fn exact_x(units: &[u16]) -> Option<Guid> {
    let units: Vec<u16> = units.iter().copied().filter(|&u| !is_white(u)).collect();
    if units.first() != Some(&OPEN_BRACE) {
        return None;
    }
    let (a, end) = x_number(&units, 1, COMMA)?;
    let (b, end) = x_number(&units, end + 1, COMMA)?;
    let (c, end) = x_number(&units, end + 1, COMMA)?;
    if units.get(end + 1) != Some(&OPEN_BRACE) {
        return None;
    }
    let (rest, end) = x_bytes(&units, end + 2)?;
    let closed = units.get(end + 1) == Some(&CLOSE_BRACE) && end + 2 == units.len();
    closed.then_some(Guid {
        a,
        // The short groups are read as 32 bits and cut (`Guid.cs:579`).
        b: low_16(b),
        c: low_16(c),
        rest,
    })
}

/// The `(ushort)` cast of a 32-bit group.
fn low_16(value: u32) -> u16 {
    let [_, _, high, low] = value.to_be_bytes();
    u16::from_be_bytes([high, low])
}

/// The eight byte groups of `X`; returns them and the position of the `}`
/// that closes them.
fn x_bytes(units: &[u16], mut at: usize) -> Option<([u8; 8], usize)> {
    let mut rest = [0u8; 8];
    let mut end = at;
    for (index, byte) in rest.iter_mut().enumerate() {
        let terminator = if index < 7 { COMMA } else { CLOSE_BRACE };
        let (value, next) = x_number(units, at, terminator)?;
        *byte = u8::try_from(value).ok()?;
        end = next;
        at = next + 1;
    }
    Some((rest, end))
}

/// One `X` group: `0x` at `at`, then a number up to the next `terminator`.
/// Returns the value and the position of the terminator. More than eight
/// significant digits is an overflow and fails.
fn x_number(units: &[u16], at: usize, terminator: u16) -> Option<(u32, usize)> {
    if !is_hex_prefix(units, at) {
        return None;
    }
    let start = at + 2;
    let length = units[start..].iter().position(|&u| u == terminator)?;
    if length == 0 {
        return None;
    }
    let hex = parse_hex(&units[start..start + length])?;
    (!hex.overflow).then_some((hex.value, start + length))
}

#[cfg(test)]
#[path = "guid_tests.rs"]
mod tests;
