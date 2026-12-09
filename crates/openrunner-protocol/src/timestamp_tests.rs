use std::time::{Duration, UNIX_EPOCH};

use super::*;

#[test]
fn the_round_trip_format_has_seven_fraction_digits() {
    // DateTime "O": yyyy-MM-ddTHH:mm:ss.fffffffZ for UTC. 951827696 s is
    // 2000-02-29 12:34:56 (11016 days and 45296 s after 1970-01-01);
    // 1735689600 s is 2025-01-01.
    assert_eq!(round_trip_utc(UNIX_EPOCH), "1970-01-01T00:00:00.0000000Z");
    let leap = UNIX_EPOCH + Duration::new(951_827_696, 789_123_456);
    assert_eq!(round_trip_utc(leap), "2000-02-29T12:34:56.7891234Z");
    let year_end = UNIX_EPOCH + Duration::from_secs(1_735_689_599);
    assert_eq!(round_trip_utc(year_end), "2024-12-31T23:59:59.0000000Z");
}
