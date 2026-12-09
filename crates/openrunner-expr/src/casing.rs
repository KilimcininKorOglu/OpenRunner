//! `StringComparison.OrdinalIgnoreCase` as .NET 8 runs it on Linux.
//!
//! `OrdinalCasing.CompareStringIgnoreCase` (`OrdinalCasing.Icu.cs`) compares
//! one character at a time after a simple uppercase mapping: ICU `u_toupper`
//! for a character of the Basic Multilingual Plane, with U+0131 and U+017F
//! left unmapped (`pal_casing.c`, `InitOrdinalCasingPage`), and
//! `CharUnicodeInfo.ToUpper` for a surrogate pair. A BMP character sorts
//! before a surrogate pair, so the order is the code point order; equal
//! prefixes compare by length. Both tables carry Unicode 15.0 data (.NET 8,
//! ICU 72).

use std::cmp::Ordering;

/// Code points whose simple uppercase mapping exists in Rust's Unicode tables
/// but not in Unicode 15.0 (additions of the later versions the pinned
/// toolchain carries). They stay unmapped.
/// Measured against `UnicodeData.txt` 15.0.0; the test
/// `every_code_point_maps_as_unicode_15` keeps this list in step with the
/// toolchain.
const NEWER_MAPPINGS: &[(u32, u32)] = &[
    (0x019B, 0x019B),
    (0x0264, 0x0264),
    (0x0277, 0x0277),
    (0x027C, 0x027C),
    (0x1C8A, 0x1C8A),
    (0xA7CD, 0xA7CD),
    (0xA7CF, 0xA7CF),
    (0xA7D3, 0xA7D3),
    (0xA7D5, 0xA7D5),
    (0xA7DB, 0xA7DB),
    (0xAB4B, 0xAB4C),
    (0x10D70, 0x10D85),
    (0x16EBB, 0x16ED3),
    (0x1DF41, 0x1DF41),
    (0x1DF49, 0x1DF49),
    (0x1DF4B, 0x1DF4B),
    (0x1DF4E, 0x1DF4E),
    (0x1DF52, 0x1DF52),
    (0x1DF69, 0x1DF69),
    (0x1DF6B, 0x1DF6B),
    (0x1DF6D, 0x1DF6D),
    (0x1DF6F, 0x1DF6F),
    (0x1DF73, 0x1DF73),
    (0x1DF75, 0x1DF75),
    (0x1DF77, 0x1DF77),
    (0x1DF79, 0x1DF79),
    (0x1DF7B, 0x1DF7B),
    (0x1DF7D, 0x1DF7D),
    (0x1DF7F, 0x1DF7F),
];

/// The simple uppercase mapping of `c` used by the ordinal comparison; a
/// hash key for `StringComparer.OrdinalIgnoreCase` maps each character
/// through it.
#[must_use]
pub fn upper(c: char) -> char {
    if let Some(mapped) = exception(c) {
        return mapped;
    }
    let mut full = c.to_uppercase();
    match (full.next(), full.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

fn exception(c: char) -> Option<char> {
    let code = u32::from(c);
    match code {
        // `pal_casing.c`: "Disable Turkish I behavior on Ordinal operations".
        0x0131 | 0x017F => Some(c),
        // Greek letters with ypogegrammeni: Rust's full mapping gives two
        // characters, the simple mapping gives the titlecase letter.
        0x1F80..=0x1F87 | 0x1F90..=0x1F97 | 0x1FA0..=0x1FA7 => char::from_u32(code + 8),
        0x1FB3 | 0x1FC3 | 0x1FF3 => char::from_u32(code + 9),
        _ if NEWER_MAPPINGS
            .iter()
            .any(|&(first, last)| (first..=last).contains(&code)) =>
        {
            Some(c)
        }
        _ => None,
    }
}

/// Compares two strings as `String.Compare(a, b, OrdinalIgnoreCase)`.
#[must_use]
pub fn compare_ignore_case(a: &str, b: &str) -> Ordering {
    a.chars().map(upper).cmp(b.chars().map(upper))
}

/// Tests two strings for equality as `String.Equals(a, b, OrdinalIgnoreCase)`;
/// dictionary keys of the runner's contexts compare this way.
#[must_use]
pub fn eq_ignore_case(a: &str, b: &str) -> bool {
    compare_ignore_case(a, b) == Ordering::Equal
}

#[cfg(test)]
#[path = "casing_tests.rs"]
mod tests;
