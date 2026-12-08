use std::collections::HashMap;

use super::upper;

/// Field 12 of `UnicodeData.txt` 15.0.0, the data of .NET 8 and ICU 72.
const TABLE: &str = include_str!("../../../tests/fixtures/unicode/simple-uppercase.txt");

fn table() -> HashMap<u32, u32> {
    TABLE
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (from, to) = line.split_once(';').unwrap();
            (
                u32::from_str_radix(from, 16).unwrap(),
                u32::from_str_radix(to, 16).unwrap(),
            )
        })
        .collect()
}

#[test]
fn every_code_point_maps_as_unicode_15() {
    let table = table();
    assert!(table.len() > 1400, "{}", table.len());
    let mut wrong = Vec::new();
    for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
        let code = u32::from(c);
        // `pal_casing.c` leaves the dotless i and the long s unmapped.
        let expected = match code {
            0x0131 | 0x017F => code,
            _ => table.get(&code).copied().unwrap_or(code),
        };
        if u32::from(upper(c)) != expected {
            wrong.push(format!("{code:04X}"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:?}", wrong.len());
}
