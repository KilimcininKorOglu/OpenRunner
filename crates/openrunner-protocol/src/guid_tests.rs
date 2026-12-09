use super::*;

/// The example GUID of the `Guid.cs` parser comments.
const EXAMPLE: &str = "d85b1407-351d-4694-9392-03acc5870eb1";

fn parsed(text: &str) -> Option<String> {
    Guid::parse(text).map(|guid| guid.to_string())
}

fn assert_example(text: &str) {
    assert_eq!(parsed(text).as_deref(), Some(EXAMPLE), "{text:?}");
}

#[test]
fn the_five_formats_of_the_parser_comments_are_read() {
    // Guid.cs:419, 432, 518, 561, 574.
    for text in [
        "{d85b1407-351d-4694-9392-03acc5870eb1}",
        EXAMPLE,
        "d85b1407351d4694939203acc5870eb1",
        "(d85b1407-351d-4694-9392-03acc5870eb1)",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
    ] {
        assert_example(text);
    }
}

#[test]
fn digit_case_is_ignored_and_the_d_format_is_lower_case() {
    // "The alphabetic hexadecimal digits ... can be uppercase or lowercase."
    assert_example("D85B1407-351D-4694-9392-03ACC5870EB1");
    assert_example("{0XD85B1407,0X351D,0X4694,{0X93,0X92,0X03,0XAC,0XC5,0X87,0X0E,0XB1}}");
}

#[test]
fn white_space_at_both_ends_is_trimmed() {
    // Guid.cs:397; U+00A0 is white space for char.IsWhiteSpace.
    assert_example(" \t\r\n d85b1407-351d-4694-9392-03acc5870eb1 \u{a0}");
    assert_example("\u{3000}(d85b1407-351d-4694-9392-03acc5870eb1)\u{2028}");
}

#[test]
fn white_space_inside_is_refused_outside_the_x_format() {
    for text in [
        "d85b1407-351d-4694-9392 03acc5870eb1",
        "d85b1407 351d4694939203acc5870eb1",
        "{d85b1407-351d-4694-9392-03acc5870eb1 }",
        // U+200B is a format character, not white space.
        "\u{200b}d85b1407-351d-4694-9392-03acc5870eb1",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn the_x_format_ignores_white_space_and_leading_zeros() {
    // Guid.cs:577-587: short groups, any number of leading zeros, any white space.
    assert_example("{ 0xd85b1407 , 0x351d ,\t0x4694,\n{ 0x93,0x92,0x3,0xac,0xc5,0x87,0xe,0xb1 } }");
    assert_example("{0x00000000d85b1407,0x0351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}");
}

#[test]
fn x_groups_may_repeat_the_prefix_and_carry_a_sign() {
    // Guid.cs:582: "0x", "0x+", even "0x+0x".
    assert_example("{0x+d85b1407,0x+0x351d,0x4694,{0x93,0x+92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}");
}

#[test]
fn x_short_groups_keep_their_low_16_bits() {
    // Guid.cs:579 and 635-657: read as 32 bits, stored with a (ushort) cast.
    assert_example("{0xd85b1407,0x1351d,0xffff4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}");
}

#[test]
fn x_overflows_and_wide_bytes_are_refused() {
    for text in [
        // Nine significant digits overflow 32 bits (Guid.cs:613, 801).
        "{0x1d85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        "{0xd85b1407,0x10000351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        // A byte group above 0xff (Guid.cs:705).
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0x100}}",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn a_broken_x_format_is_refused() {
    for text in [
        // An empty group, a missing prefix, a missing inner brace.
        "{0x,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        "{0xd85b1407,351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        "{0xd85b1407,0x351d,0x4694,0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        // Another bracket in place of the inner `{` or the last `}` (Guid.cs:664, 721).
        "{0xd85b1407,0x351d,0x4694,[0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}]",
        // Seven bytes, nine bytes, no last brace, text after it.
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e}}",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1,0x1}}",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xb1}}x",
        "{0xd85b1407,0x351d,0x4694,{0x93,0x92,0x03,0xac,0xc5,0x87,0x0e,0xg1}}",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn d_groups_may_start_with_a_sign_or_a_prefix_inside_their_length() {
    // Guid.cs:470-473: "1234", "0x34", "+0x4" or "+234" for a four-digit group.
    assert_eq!(
        parsed("d85b1407-0x1d-+0x4-+392-0xacc5870eb1").as_deref(),
        Some("d85b1407-001d-0004-0392-00acc5870eb1")
    );
    assert_eq!(
        parsed("0X5b1407-351d-4694-9392-03acc5870eb1").as_deref(),
        Some("005b1407-351d-4694-9392-03acc5870eb1")
    );
    assert_eq!(
        parsed("{+85b1407-351d-4694-9392-03acc5870eb1}").as_deref(),
        Some("085b1407-351d-4694-9392-03acc5870eb1")
    );
}

#[test]
fn d_compatibility_stops_where_the_source_stops() {
    for text in [
        // The last eight digits never allowed a prefix (Guid.cs:501).
        "d85b1407-351d-4694-9392-03ac0x870eb1",
        // The sign comes before the prefix, never after it.
        "d85b1407-0x+d-4694-9392-03acc5870eb1",
        // A sign inside a group.
        "d85b1407-35+d-4694-9392-03acc5870eb1",
        // Not hex and no compatibility character.
        "z85b1407-351d-4694-9392-03acc5870eb1",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn wrong_lengths_dashes_and_brackets_are_refused() {
    for text in [
        "",
        "not-a-guid",
        "d85b1407-351d-4694-9392-03acc5870eb",
        "d85b1407-351d-4694-9392-03acc5870eb11",
        "d85b1407-351d4694-9392-03acc5870eb1-",
        "d85b1407351d4694939203acc5870eb",
        "d85b1407351d4694939203acc5870eb1a",
        "{d85b1407-351d-4694-9392-03acc5870eb1)",
        "(d85b1407-351d-4694-9392-03acc5870eb1}",
        "{d85b1407-351d-4694-9392-03acc5870eb1}}",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn digits_outside_ascii_are_refused() {
    for text in [
        // Fullwidth and Arabic-Indic digits are digits, but not hex for .NET.
        "\u{ff10}85b1407-351d-4694-9392-03acc5870eb1",
        "d85b1407-351d-4694-9392-03acc5870eb\u{661}",
        "d85b1407351d4694939203acc5870e\u{ff42}1",
    ] {
        assert_eq!(parsed(text), None, "{text:?}");
    }
}

#[test]
fn an_oversized_value_is_refused() {
    let text = format!("{{0x{}", "0".repeat(1 << 20));
    assert_eq!(parsed(&text), None);
    assert_eq!(parsed(&EXAMPLE.repeat(1 << 14)), None);
}

#[test]
fn a_new_guid_takes_the_random_bytes_in_field_order_with_version_4() {
    // Guid.Unix.cs: the bytes fill _a, _b, _c (little-endian) and _d to _k,
    // then _c = (_c & ~0xF000) | 0x4000 and _d = (_d & ~0xC0) | 0x80.
    let counting: [u8; 16] = std::array::from_fn(|index| u8::try_from(index).unwrap());
    assert_eq!(
        Guid::from_random(counting).to_string(),
        "03020100-0504-4706-8809-0a0b0c0d0e0f"
    );
    assert_eq!(
        Guid::from_random([0xFF; 16]).to_string(),
        "ffffffff-ffff-4fff-bfff-ffffffffffff"
    );
    assert_eq!(
        Guid::from_random([0; 16]).to_string(),
        "00000000-0000-4000-8000-000000000000"
    );
}

#[test]
fn new_guid_gives_a_different_version_4_guid_each_time() {
    let first = new_guid().unwrap();
    let second = new_guid().unwrap();
    assert_ne!(first, second);
    for guid in [&first, &second] {
        assert_eq!(parsed(guid).as_deref(), Some(guid.as_str()));
        assert_eq!(&guid[14..15], "4", "{guid}");
        assert!(matches!(&guid[19..20], "8" | "9" | "a" | "b"), "{guid}");
    }
}

#[test]
fn only_the_all_zero_guid_is_empty() {
    let empty = Guid::parse("00000000000000000000000000000000").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.to_string(), "00000000-0000-0000-0000-000000000000");
    for one in [
        "00000001-0000-0000-0000-000000000000",
        "00000000-0001-0000-0000-000000000000",
        "00000000-0000-0001-0000-000000000000",
        "00000000-0000-0000-0000-000000000001",
    ] {
        assert!(!Guid::parse(one).unwrap().is_empty(), "{one}");
    }
}
