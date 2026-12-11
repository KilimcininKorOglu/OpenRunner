use std::time::{Duration, UNIX_EPOCH};

use super::*;

#[test]
fn the_round_trip_format_has_seven_fraction_digits() {
    // The round-trip format: yyyy-MM-ddTHH:mm:ss.fffffffZ for UTC. 951827696 s is
    // 2000-02-29 12:34:56 (11016 days and 45296 s after 1970-01-01);
    // 1735689600 s is 2025-01-01.
    assert_eq!(round_trip_utc(UNIX_EPOCH), "1970-01-01T00:00:00.0000000Z");
    let leap = UNIX_EPOCH + Duration::new(951_827_696, 789_123_456);
    assert_eq!(round_trip_utc(leap), "2000-02-29T12:34:56.7891234Z");
    let year_end = UNIX_EPOCH + Duration::from_secs(1_735_689_599);
    assert_eq!(round_trip_utc(year_end), "2024-12-31T23:59:59.0000000Z");
}

#[test]
fn a_run_service_time_reads_as_the_utc_instant_it_names() {
    // 951827696 s after 1970-01-01 is 2000-02-29 12:34:56 UTC (see above).
    // Recorded renew answers carry nine and eight fraction digits and `Z`.
    let leap = UNIX_EPOCH + Duration::new(951_827_696, 789_123_456);
    assert_eq!(parse_utc("2000-02-29T12:34:56.789123456Z"), Some(leap));
    let eight = UNIX_EPOCH + Duration::new(951_827_696, 789_123_450);
    assert_eq!(parse_utc("2000-02-29T12:34:56.78912345Z"), Some(eight));
    assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH));
    // No zone counts as UTC; an offset is subtracted to reach UTC.
    let whole = UNIX_EPOCH + Duration::from_secs(951_827_696);
    assert_eq!(parse_utc("2000-02-29T12:34:56"), Some(whole));
    assert_eq!(parse_utc("2000-02-29T15:34:56+03:00"), Some(whole));
    assert_eq!(parse_utc("2000-02-29T09:04:56-03:30"), Some(whole));
    // Digits past the ninth are dropped.
    assert_eq!(parse_utc("2000-02-29T12:34:56.7891234569Z"), Some(leap));
    // Before 1970 and the last instant a date can hold (9999-12-31, 2932896
    // days after 1970-01-01).
    let before = UNIX_EPOCH.checked_sub(Duration::from_secs(1));
    assert_eq!(parse_utc("1969-12-31T23:59:59Z"), before);
    let last = UNIX_EPOCH + Duration::new(2_932_896 * 86_400 + 86_399, 999_999_900);
    assert_eq!(parse_utc("9999-12-31T23:59:59.9999999Z"), Some(last));
}

#[test]
fn a_time_that_round_trips_reads_back() {
    let times = [
        UNIX_EPOCH + Duration::new(951_827_696, 789_123_400),
        UNIX_EPOCH + Duration::from_secs(1_735_689_599),
        UNIX_EPOCH + Duration::new(4_102_444_800, 100),
    ];
    for time in times {
        assert_eq!(parse_utc(&round_trip_utc(time)), Some(time));
    }
}

#[test]
fn a_text_that_is_not_such_a_time_is_refused() {
    let refused = [
        "",
        "2000-02-29",
        "2000-02-29 12:34:56Z",
        "2001-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2000-13-01T00:00:00Z",
        "2000-04-31T00:00:00Z",
        "2000-00-10T00:00:00Z",
        "2000-01-00T00:00:00Z",
        "0000-01-01T00:00:00Z",
        "2000-01-01T24:00:00Z",
        "2000-01-01T12:60:00Z",
        "2000-01-01T12:00:60Z",
        "2000-01-01T12:00:00.Z",
        "2000-01-01T12:00:00.1aZ",
        "2000-01-01T12:00:00+15:00",
        "2000-01-01T12:00:00+03:60",
        "2000-01-01T12:00:00ZZ",
        "2000-01-01T1:00:00Z",
        "+2000-01-01T12:00:00Z",
        "2000-01-01T12:00:00 Z",
        "２０００-01-01T12:00:00Z",
        "2000-01-01T12:00:0٣Z",
    ];
    for text in refused {
        assert_eq!(parse_utc(text), None, "{text}");
    }
}

#[test]
fn the_results_format_keeps_three_fraction_digits_without_rounding() {
    // yyyy-MM-dd'T'HH:mm:ss.fffK: "fff" is the three most significant
    // fraction digits, K is "Z" for UTC.
    // .7899999 s would round to .790.
    assert_eq!(millisecond_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    let leap = UNIX_EPOCH + Duration::new(951_827_696, 789_999_900);
    assert_eq!(millisecond_utc(leap), "2000-02-29T12:34:56.789Z");
    let year_end = UNIX_EPOCH + Duration::new(1_735_689_599, 999_999_999);
    assert_eq!(millisecond_utc(year_end), "2024-12-31T23:59:59.999Z");
}

#[test]
fn iso_utc_formats_trimmed_seven_digit_ticks() {
    assert_eq!(iso_utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
    let sub_tick = UNIX_EPOCH + Duration::new(951_827_696, 99);
    assert_eq!(iso_utc(sub_tick), "2000-02-29T12:34:56Z");
    let trimmed = UNIX_EPOCH + Duration::new(951_827_696, 789_000_000);
    assert_eq!(iso_utc(trimmed), "2000-02-29T12:34:56.789Z");
    let five = UNIX_EPOCH + Duration::new(951_827_696, 123_450_099);
    assert_eq!(iso_utc(five), "2000-02-29T12:34:56.12345Z");
    let seven = UNIX_EPOCH + Duration::new(951_827_696, 789_123_456);
    assert_eq!(iso_utc(seven), "2000-02-29T12:34:56.7891234Z");
}
