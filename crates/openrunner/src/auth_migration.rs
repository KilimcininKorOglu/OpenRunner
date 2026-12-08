//! Whether a registration may take its broker tokens from
//! `authorizationUrlV2` (`HostContext.cs:80-287`, `OAuthCredential.cs:25-53`),
//! with the telemetry and the token claims check of `Runner.cs:924-1114`.
//! The official runner keeps one state per process, which is one runner;
//! here each registration keeps its own.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

use crate::registration::OAuthCredentials;

/// `DeferAuthMigration` after a failed session, poll, acquire or claims
/// check (`BrokerMessageListener.cs:223-227, :384-390`, `Runner.cs:751-755,
/// :1040`).
pub const FAILURE_DEFERRAL: Duration = Duration::from_mins(60);

/// `DeferAuthMigration` after a refreshed `.credentials` without
/// `authorizationUrlV2` (`RunnerConfigUpdater.cs:220-223`).
pub const NO_V2_DEFERRAL: Duration = Duration::from_hours(365 * 24);

/// The telemetry task waits this long before it reports the queue
/// (`Runner.cs:1069-1073`).
pub const REPORT_INTERVAL: Duration = Duration::from_secs(60);

/// The telemetry task waits this long after each report (`Runner.cs:1101`).
pub const REPORT_GAP: Duration = Duration::from_secs(10);

/// The claims check runs this long after the first change and then again
/// (`Runner.cs:964`).
pub const CLAIMS_INTERVAL: Duration = Duration::from_mins(100);

/// The longest telemetry text kept. The source sends `ex.ToString()`
/// whatever its length and puts a failed text back forever; a server error
/// text must not grow the queue without end.
pub const REPORT_LIMIT: usize = 2048;

/// The most telemetry texts kept; the oldest go first.
pub const REPORTS_KEPT: usize = 100;

/// The claims both issuers must agree on (`Runner.cs:948-956`).
const EXPECTED_CLAIMS: [&str; 6] = [
    "owner_id",
    "runner_id",
    "runner_group_id",
    "scale_set_id",
    "is_ephemeral",
    "labels",
];

/// `AllowAuthMigration`, the deferral that ends it, and the telemetry of
/// its changes.
#[derive(Debug, Default)]
pub struct AuthMigration {
    allowed: bool,
    /// The first `EnableAuthMigration` starts the timer that allows the
    /// migration again after a deferral (`HostContext.cs:258-269`).
    reenables: bool,
    /// `_deferredAuthMigrationTime`; `None` is `DateTime.MaxValue`.
    deferred_until: Option<Instant>,
    /// `AuthMigrationChanged` fired since it was last taken.
    changed: bool,
    /// `_authMigrationTelemetries`.
    reports: VecDeque<String>,
    /// When the telemetry is next reported; the first change starts it.
    report_at: Option<Instant>,
    /// When the claims are next checked; the first change starts it.
    claims_at: Option<Instant>,
}

impl AuthMigration {
    /// `EnableAuthMigration`.
    pub fn enable(&mut self, now: Instant, trace: &str) {
        self.allowed = true;
        self.reenables = true;
        self.changed(now, trace);
    }

    /// `DeferAuthMigration`: no migration until `now + deferral`.
    pub fn defer(&mut self, now: Instant, deferral: Duration, trace: &str) {
        self.allowed = false;
        self.deferred_until = now.checked_add(deferral);
        self.changed(now, trace);
    }

    /// `AuthMigrationChanged`: the listener reconnects, and the runner
    /// queues `"{DateTime.UtcNow:O}: {trace}"` and starts its telemetry and
    /// claims tasks once (`Runner.cs:924-944`).
    fn changed(&mut self, now: Instant, trace: &str) {
        self.changed = true;
        let mut report = format!("{}: {trace}", round_trip_utc(SystemTime::now()));
        report.truncate(report.floor_char_boundary(REPORT_LIMIT));
        if self.reports.len() == REPORTS_KEPT {
            self.reports.pop_front();
        }
        self.reports.push_back(report);
        self.report_at.get_or_insert(now + REPORT_INTERVAL);
        self.claims_at.get_or_insert(now + CLAIMS_INTERVAL);
    }

    /// `AllowAuthMigration`. The source's timer allows the migration again
    /// within 60 s after the deferral ends; here that happens when the state
    /// is read after the deferral ends.
    pub fn allowed(&mut self, now: Instant) -> bool {
        let expired = self.deferred_until.is_some_and(|until| now > until);
        if !self.allowed && self.reenables && expired {
            self.enable(now, "Auth migration defer timer expired.");
        }
        self.allowed
    }

    /// After a failed broker or run service call: with the migration
    /// allowed, defers it for an hour and returns true.
    pub fn defer_after_failure(&mut self, now: Instant, trace: &str) -> bool {
        let allowed = self.allowed(now);
        if allowed {
            self.defer(now, FAILURE_DEFERRAL, trace);
        }
        allowed
    }

    /// Forgets the changes so far: the listener registers its handler only
    /// after its first session (`BrokerMessageListener.cs:148-153`). The
    /// telemetry keeps them.
    pub fn forget_changes(&mut self) {
        self.changed = false;
    }

    /// Whether the state changed since the last call; a change makes the
    /// broker connection reload its credentials before the next poll
    /// (`BrokerMessageListener.cs:292-297, :547-551`).
    pub fn take_changed(&mut self, now: Instant) -> bool {
        self.allowed(now);
        std::mem::take(&mut self.changed)
    }

    /// The next telemetry text when one is due: each report is followed by
    /// a 10 s wait, an empty queue by a 60 s one (`Runner.cs:1064-1114`).
    pub fn take_report(&mut self, now: Instant) -> Option<String> {
        if self.report_at.is_none_or(|at| now < at) {
            return None;
        }
        let report = self.reports.pop_front();
        let wait = if report.is_some() {
            REPORT_GAP
        } else {
            REPORT_INTERVAL
        };
        self.report_at = Some(now + wait);
        report
    }

    /// A report that failed goes back to the end of the queue
    /// (`Runner.cs:1093`).
    pub fn report_failed(&mut self, report: String) {
        if self.reports.len() < REPORTS_KEPT {
            self.reports.push_back(report);
        }
    }

    /// Makes the next report due at `now`, for tests of the poll loop, which
    /// reads the clock itself.
    #[cfg(test)]
    pub(crate) fn report_due(&mut self, now: Instant) {
        self.report_at = Some(now);
    }

    /// Whether the claims check is due; it then waits 100 min again,
    /// whatever it finds (`Runner.cs:958-976`).
    pub fn take_claims_check(&mut self, now: Instant) -> bool {
        if self.claims_at.is_none_or(|at| now < at) {
            return false;
        }
        self.claims_at = Some(now + CLAIMS_INTERVAL);
        true
    }
}

/// `OAuthCredential.GetVssCredentials`: with `use_v2`, a non-empty
/// `authorizationUrlV2` replaces `authorizationUrl`, which is the JWT
/// audience and, without `oauthEndpointUrl`, the token URL.
#[must_use]
pub fn credentials_for(mut credentials: OAuthCredentials, use_v2: bool) -> OAuthCredentials {
    if use_v2 && let Some(url) = credentials.authorization_url_v2.clone() {
        credentials.authorization_url = url;
    }
    credentials
}

/// The claims of an access token as `ExtractClaims` gives them: each name
/// with the `ToString()` of its value. The signature is not checked; the
/// source only compares the claims of two tokens it has just received.
///
/// # Errors
///
/// Fails when the token is not a JWT with a JSON object payload, or a claim
/// is null, whose `ToString()` throws in the source.
pub fn token_claims(token: &str) -> Result<Vec<(String, String)>, String> {
    let payload = token.split('.').nth(1).ok_or("the token is not a JWT")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .map_err(|error| format!("the token payload is not base64url: {error}"))?;
    let Ok(Value::Object(claims)) = serde_json::from_slice(&bytes) else {
        return Err("the token payload is not a JSON object".to_owned());
    };
    claims
        .into_iter()
        .map(|(name, value)| match claim_text(&value) {
            Some(text) => Ok((name, text)),
            None => Err(format!("the token claim {name} is null")),
        })
        .collect()
}

/// `object.ToString()` of a Json.NET value: text as is, `True`/`False`.
fn claim_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(true) => Some("True".to_owned()),
        Value::Bool(false) => Some("False".to_owned()),
        other => Some(other.to_string()),
    }
}

/// The trace of the first expected claim the baseline token has with a
/// value and the V2 token does not have with the same value
/// (`Runner.cs:1025-1043`).
#[must_use]
pub fn claim_mismatch(baseline: &[(String, String)], v2: &[(String, String)]) -> Option<String> {
    EXPECTED_CLAIMS.iter().find_map(|claim| {
        let (name, value) = first_claim(baseline, claim).filter(|(_, value)| !value.is_empty())?;
        let other = first_claim(v2, claim);
        if other.is_some_and(|(_, other)| other == value) {
            return None;
        }
        let (other_name, other_value) =
            other.map_or(("Empty", "Empty"), |(name, value)| (name, value));
        Some(format!(
            "Expected claim {name}:{value} does not match {other_name}:{other_value}"
        ))
    })
}

fn first_claim<'a>(claims: &'a [(String, String)], claim: &str) -> Option<(&'a str, &'a str)> {
    claims
        .iter()
        .find(|(name, _)| name.to_lowercase() == claim)
        .map(|(name, value)| (name.as_str(), value.as_str()))
}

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
#[path = "auth_migration_tests.rs"]
mod tests;
