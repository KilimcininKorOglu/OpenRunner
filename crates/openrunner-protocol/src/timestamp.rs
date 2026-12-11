//! UTC times in the text forms the services send and read.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn utc_parts(time: SystemTime) -> (u64, u64, u64, u64, u64, u64, u32) {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    let (year, month, day) = civil_from_days(seconds / 86_400);
    let rest = seconds % 86_400;
    (
        year,
        month,
        day,
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60,
        since.subsec_nanos(),
    )
}

/// The current UTC time in the round-trip format, seven fraction digits:
/// `2026-12-08T20:44:00.1234567Z`.
#[must_use]
pub fn round_trip_utc(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second, nanos) = utc_parts(time);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:07}Z",
        nanos / 100
    )
}

/// The current UTC time in the format `yyyy-MM-dd'T'HH:mm:ss.fffK`, the time
/// format of the results service:
/// `2026-12-08T20:44:00.123Z`. `fff` keeps the first three fraction digits;
/// it does not round.
#[must_use]
pub fn millisecond_utc(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second, nanos) = utc_parts(time);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        nanos / 1_000_000
    )
}

/// The current UTC time in ISO 8601 format with up to seven trimmed fraction digits:
/// `2026-12-08T20:44:00Z` when ticks are zero, or `2026-12-08T20:44:00.12345Z`.
#[must_use]
pub fn iso_utc(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second, nanos) = utc_parts(time);
    let ticks = nanos / 100;
    if ticks == 0 {
        return format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z");
    }
    let fraction = format!("{ticks:07}");
    let trimmed = fraction.trim_end_matches('0');
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{trimmed}Z")
}

/// An ISO 8601 time, in the form the run service writes
/// (`2026-12-09T15:07:00.123456789Z`): date,
/// `T`, time with an optional fraction of any length (digits past the
/// ninth are dropped), then `Z`, an offset `±HH:mm` or no zone, which
/// counts as UTC. `None` for any other text or a date that does not exist.
#[must_use]
pub fn parse_utc(text: &str) -> Option<SystemTime> {
    let (date, time) = text.split_once('T')?;
    let (clock, offset) = split_zone(time)?;
    let (seconds, nanos) = clock_time(clock)?;
    let total = date_days(date)? * 86_400 + seconds - offset;
    let whole = Duration::from_secs(total.unsigned_abs());
    let start = if total < 0 {
        UNIX_EPOCH.checked_sub(whole)?
    } else {
        UNIX_EPOCH.checked_add(whole)?
    };
    start.checked_add(Duration::from_nanos(u64::from(nanos)))
}

/// The time without its zone, and the zone's offset from UTC in seconds.
/// Offsets reach 14 hours.
fn split_zone(time: &str) -> Option<(&str, i64)> {
    if let Some(clock) = time.strip_suffix('Z') {
        return Some((clock, 0));
    }
    let at = time.len().saturating_sub(6);
    let (clock, zone) = (time.get(..at)?, time.get(at..)?);
    let [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] = *zone.as_bytes() else {
        return Some((time, 0));
    };
    let (hours, minutes) = (two_digits(h1, h2)?, two_digits(m1, m2)?);
    if hours > 14 || minutes > 59 {
        return None;
    }
    let offset = i64::from(hours * 3_600 + minutes * 60);
    Some((clock, if sign == b'-' { -offset } else { offset }))
}

/// `HH:mm:ss` with an optional fraction: seconds into the day and
/// nanoseconds.
fn clock_time(clock: &str) -> Option<(i64, u32)> {
    let (whole, fraction) = match clock.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (clock, None),
    };
    let [h1, h2, b':', m1, m2, b':', s1, s2] = *whole.as_bytes() else {
        return None;
    };
    let (hours, minutes) = (two_digits(h1, h2)?, two_digits(m1, m2)?);
    let seconds = two_digits(s1, s2)?;
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    let nanos = fraction.map_or(Some(0), nanoseconds)?;
    Some((i64::from(hours * 3_600 + minutes * 60 + seconds), nanos))
}

/// The first nine digits of a fraction of a second, as nanoseconds.
fn nanoseconds(fraction: &str) -> Option<u32> {
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let nine = fraction.bytes().chain(std::iter::repeat(b'0')).take(9);
    Some(nine.fold(0, |nanos, digit| nanos * 10 + u32::from(digit - b'0')))
}

/// Days from 1970-01-01 to a `yyyy-MM-dd` date of the years 1 to 9999.
fn date_days(date: &str) -> Option<i64> {
    let [y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2] = *date.as_bytes() else {
        return None;
    };
    let year = two_digits(y1, y2)? * 100 + two_digits(y3, y4)?;
    let (month, day) = (two_digits(m1, m2)?, two_digits(d1, d2)?);
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > month_days(year, month) {
        return None;
    }
    Some(days_from_civil(
        i64::from(year),
        i64::from(month),
        i64::from(day),
    ))
}

fn month_days(year: u32, month: u32) -> u32 {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Two ASCII digits as a number.
fn two_digits(tens: u8, ones: u8) -> Option<u32> {
    (tens.is_ascii_digit() && ones.is_ascii_digit())
        .then(|| u32::from(tens - b'0') * 10 + u32::from(ones - b'0'))
}

/// Days from 1970-01-01 to a date (the `days_from_civil` algorithm of
/// Howard Hinnant's date library).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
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
