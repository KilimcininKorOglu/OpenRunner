//! UTC times in the text forms the official runner sends.

use std::time::{SystemTime, UNIX_EPOCH};

/// `DateTime.UtcNow.ToString("O")`: `2026-12-08T20:44:00.1234567Z`.
#[must_use]
pub fn round_trip_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    let (year, month, day) = civil_from_days(seconds / 86_400);
    let rest = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:07}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60,
        since.subsec_nanos() / 100
    )
}

/// `DateTime.UtcNow.ToString("yyyy-MM-dd'T'HH:mm:ss.fffK")`, the time format
/// of the results service (`ResultsHttpClient.cs:613`):
/// `2026-12-08T20:44:00.123Z`. `fff` keeps the first three fraction digits;
/// it does not round.
#[must_use]
pub fn millisecond_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    let (year, month, day) = civil_from_days(seconds / 86_400);
    let rest = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60,
        since.subsec_millis()
    )
}

/// The date of `days` after 1970-01-01 (the `civil_from_days` algorithm of
/// Howard Hinnant's date library).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (year_of_era + era * 400 + u64::from(month <= 2), month, day)
}

#[cfg(test)]
#[path = "timestamp_tests.rs"]
mod tests;
