//! The body of a `JobCancellation` message, which is read and handed to the
//! job dispatcher.

use std::time::Duration;

use crate::guid::Guid;
use crate::json_tree::{Fields, Node};

/// The empty GUID, which stands for a missing `jobId`. No running
/// job has it, so such a cancellation is ignored.
const EMPTY: &str = "00000000-0000-0000-0000-000000000000";

/// Minimum cancellation grace window before forcefully ending a cancelled job.
pub const MIN_CANCEL_TIMEOUT: Duration = Duration::from_secs(60);

/// Buffer subtracted from the cancellation window so shutdown completes before
/// the deadline.
pub const CANCEL_GRACE: Duration = Duration::from_secs(15);

const TICKS_PER_SECOND: u64 = 10_000_000;
const MAX_TICKS: u64 = i64::MAX as u64;

/// What a `JobCancellation` body carries.
#[derive(Debug, PartialEq, Eq)]
pub struct Cancellation {
    pub job_id: String,
    pub timeout: Duration,
}

/// Why a cancellation body cannot be read. It names a JSON kind, never a
/// value or a member name of the body.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CancelError {
    #[error("it is not JSON")]
    NotJson,
    #[error("it is {0}, not an object")]
    NotObject(&'static str),
    /// The job message reader refuses a repeated name, and so does this
    /// one.
    #[error("a member name appears twice")]
    Repeated,
    #[error("its jobId is {0}, not a string")]
    NotString(&'static str),
    #[error("its jobId is not a GUID")]
    NotGuid,
    #[error("its timeout is {0}, not a string")]
    TimeoutNotString(&'static str),
    #[error("its timeout is not a valid duration")]
    InvalidTimeout,
}

/// Returns how long to wait after cancelling a job before cutting it off:
/// at least [`MIN_CANCEL_TIMEOUT`], minus [`CANCEL_GRACE`].
#[must_use]
pub fn kill_after(timeout: Duration) -> Duration {
    timeout.max(MIN_CANCEL_TIMEOUT).saturating_sub(CANCEL_GRACE)
}

/// Reads the `jobId` and optional `timeout` from a `JobCancellation` body.
/// Member names match without case; `jobId` is parsed as a GUID into its
/// lower-case `D` form. Missing `timeout` defaults to [`Duration::ZERO`].
///
/// # Errors
///
/// Fails on a body that is not a JSON object (`null` included), on repeated
/// member names, on a non-GUID `jobId`, or on a `timeout` that is not a
/// valid constant duration string.
pub fn parse(body: &str) -> Result<Cancellation, CancelError> {
    let members = match serde_json::from_str(body) {
        Ok(Node::Object(members)) => members,
        Ok(other) => return Err(CancelError::NotObject(other.kind())),
        Err(_) => return Err(CancelError::NotJson),
    };
    let mut fields = Fields::new(members).map_err(|_| CancelError::Repeated)?;
    let job_id = job_id(&mut fields)?;
    let timeout = timeout(&mut fields)?;
    Ok(Cancellation { job_id, timeout })
}

fn job_id(fields: &mut Fields) -> Result<String, CancelError> {
    match fields.take("jobId") {
        None => Ok(EMPTY.to_owned()),
        Some(Node::String(text)) => Guid::parse(&text)
            .map(|guid| guid.to_string())
            .ok_or(CancelError::NotGuid),
        Some(other) => Err(CancelError::NotString(other.kind())),
    }
}

fn timeout(fields: &mut Fields) -> Result<Duration, CancelError> {
    match fields.take("timeout") {
        None => Ok(Duration::ZERO),
        Some(Node::String(text)) => parse_timespan(&text).ok_or(CancelError::InvalidTimeout),
        Some(other) => Err(CancelError::TimeoutNotString(other.kind())),
    }
}

fn parse_timespan(text: &str) -> Option<Duration> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if body.is_empty() || body.starts_with('+') {
        return None;
    }
    let (total_secs, frac_ticks) = match body.split_once(':') {
        Some((head, tail)) => parse_hms(head, tail)?,
        None => (parse_digits(body)?.checked_mul(86_400)?, 0),
    };
    ticks_to_duration(total_secs, frac_ticks, negative)
}

fn ticks_to_duration(total_secs: u64, frac_ticks: u64, negative: bool) -> Option<Duration> {
    let total_ticks = total_secs
        .checked_mul(TICKS_PER_SECOND)?
        .checked_add(frac_ticks)?;
    if total_ticks > MAX_TICKS {
        return None;
    }
    if negative {
        return Some(Duration::ZERO);
    }
    Some(Duration::from_secs(total_secs) + Duration::from_nanos(frac_ticks * 100))
}

fn parse_hms(head: &str, tail: &str) -> Option<(u64, u64)> {
    let (days, hours) = parse_days_and_hours(head)?;
    let (minutes, seconds, frac_ticks) = parse_minutes_and_seconds(tail)?;
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hours * 3_600 + minutes * 60 + seconds)?;
    Some((total_secs, frac_ticks))
}

fn parse_days_and_hours(head: &str) -> Option<(u64, u64)> {
    let (days, hours_str) = match head.split_once('.') {
        Some((d, h)) => (parse_digits(d)?, h),
        None => (0, head),
    };
    let hours = parse_digits(hours_str)?;
    (hours <= 23).then_some((days, hours))
}

fn parse_minutes_and_seconds(tail: &str) -> Option<(u64, u64, u64)> {
    let (minutes_str, sec_part) = match tail.split_once(':') {
        Some((m, s)) => (m, Some(s)),
        None => (tail, None),
    };
    let minutes = parse_digits(minutes_str)?;
    if minutes > 59 {
        return None;
    }
    let (seconds, frac_ticks) = match sec_part {
        Some(part) => parse_seconds(part)?,
        None => (0, 0),
    };
    Some((minutes, seconds, frac_ticks))
}

fn parse_seconds(part: &str) -> Option<(u64, u64)> {
    let (sec, frac) = match part.split_once('.') {
        Some((s, f)) => (s, Some(f)),
        None => (part, None),
    };
    let seconds = parse_digits(sec)?;
    if seconds > 59 {
        return None;
    }
    let ticks = match frac {
        Some(f) => parse_fraction(f)?,
        None => 0,
    };
    Some((seconds, ticks))
}

fn parse_fraction(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > 7 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u64 = text.parse().ok()?;
    let scale = 10_u64.pow(7 - u32::try_from(text.len()).ok()?);
    Some(value * scale)
}

fn parse_digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
#[path = "job_cancel_tests.rs"]
mod tests;
