use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;

const SECOND: Duration = Duration::from_secs(1);

fn credentials(endpoint: Option<&str>, v2: Option<&str>) -> OAuthCredentials {
    OAuthCredentials {
        client_id: "client".to_owned(),
        authorization_url: "https://token.example.com/v1".to_owned(),
        oauth_endpoint_url: endpoint.map(str::to_owned),
        require_fips_cryptography: false,
        enable_auth_migration_by_default: false,
        authorization_url_v2: v2.map(str::to_owned),
    }
}

/// A token whose payload is `payload`; the header and signature are not
/// read.
fn jwt(payload: &str) -> String {
    format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(payload))
}

fn claims(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// The trace of a report, without its time.
fn trace(report: Option<String>) -> Option<String> {
    report.map(|report| report.split_once(": ").unwrap().1.to_owned())
}

#[test]
fn the_migration_starts_off_and_an_enable_allows_it() {
    // HostContext.cs:80: new ManualResetEventSlim(false); :252-254 sets it.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    assert!(!migration.allowed(now));
    migration.enable(now, "a");
    assert!(migration.allowed(now));
}

#[test]
fn a_deferral_ends_only_after_its_time_has_passed() {
    // HostContext.cs:234: DateTime.UtcNow > _deferredAuthMigrationTime.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable(now, "a");
    migration.defer(now, FAILURE_DEFERRAL, "b");
    assert!(!migration.allowed(now));
    assert!(!migration.allowed(now + FAILURE_DEFERRAL));
    assert!(migration.allowed(now + FAILURE_DEFERRAL + SECOND));
}

#[test]
fn without_an_enable_a_deferral_never_ends() {
    // The re-enable timer starts with the first EnableAuthMigration
    // (HostContext.cs:258-269); the updater may defer before any enable.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.defer(now, SECOND, "a");
    assert!(!migration.allowed(now + NO_V2_DEFERRAL));
}

#[test]
fn a_later_deferral_replaces_the_earlier_one() {
    // HostContext.cs:283 sets the time anew on each deferral.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable(now, "a");
    migration.defer(now, NO_V2_DEFERRAL, "b");
    migration.defer(now, FAILURE_DEFERRAL, "c");
    assert!(migration.allowed(now + FAILURE_DEFERRAL + SECOND));
}

#[test]
fn every_change_is_reported_once() {
    // AuthMigrationChanged fires on each enable and defer
    // (HostContext.cs:273, :287), the expired timer included (:237).
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    assert!(!migration.take_changed(now));
    migration.enable(now, "a");
    assert!(migration.take_changed(now));
    assert!(!migration.take_changed(now));
    migration.defer(now, FAILURE_DEFERRAL, "b");
    assert!(migration.take_changed(now));
    assert!(!migration.take_changed(now));
    assert!(migration.take_changed(now + FAILURE_DEFERRAL + SECOND));
    assert!(!migration.take_changed(now + FAILURE_DEFERRAL + SECOND));
}

#[test]
fn nothing_is_reported_or_checked_before_the_first_change() {
    // Runner.cs:928-943 starts both tasks on the first change only.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    let later = now + NO_V2_DEFERRAL;
    assert_eq!(migration.take_report(later), None);
    assert!(!migration.take_claims_check(later));
}

#[test]
fn reports_go_a_minute_after_the_first_change_and_ten_seconds_apart() {
    // Runner.cs:1069-1073 waits 60 s, :1101 10 s after each report.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable(now, "EnableAuthMigrationByDefault");
    migration.defer(now, FAILURE_DEFERRAL, "b");
    assert_eq!(migration.take_report(now + 59 * SECOND), None);
    let first = migration.take_report(now + 60 * SECOND);
    assert_eq!(
        trace(first),
        Some("EnableAuthMigrationByDefault".to_owned())
    );
    assert_eq!(migration.take_report(now + 69 * SECOND), None);
    assert_eq!(
        trace(migration.take_report(now + 70 * SECOND)),
        Some("b".to_owned())
    );
    assert_eq!(migration.take_report(now + 80 * SECOND), None);
    migration.enable(now, "c");
    assert_eq!(migration.take_report(now + 139 * SECOND), None);
    assert_eq!(
        trace(migration.take_report(now + 140 * SECOND)),
        Some("c".to_owned())
    );
}

#[test]
fn a_report_carries_the_round_trip_time_of_its_change() {
    // Runner.cs:926: $"{DateTime.UtcNow.ToString("O")}: {e.Trace}".
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    let before = round_trip_utc(SystemTime::now());
    migration.enable(now, "a");
    let after = round_trip_utc(SystemTime::now());
    let report = migration.take_report(now + REPORT_INTERVAL).unwrap();
    let (time, rest) = report.split_once(": ").unwrap();
    assert_eq!(rest, "a");
    assert!(before.as_str() <= time && time <= after.as_str(), "{time}");
}

#[test]
fn a_failed_report_goes_to_the_back_of_the_queue() {
    // Runner.cs:1093 enqueues it again.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable(now, "a");
    migration.defer(now, FAILURE_DEFERRAL, "b");
    let first = migration.take_report(now + REPORT_INTERVAL).unwrap();
    migration.report_failed(first);
    let mut next = |seconds| trace(migration.take_report(now + seconds * SECOND));
    assert_eq!(next(70), Some("b".to_owned()));
    assert_eq!(next(80), Some("a".to_owned()));
}

#[test]
fn an_oversized_trace_is_cut_at_a_character_boundary() {
    // A failure trace carries the server's error text.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.defer(now, FAILURE_DEFERRAL, &"ş".repeat(REPORT_LIMIT));
    let report = migration.take_report(now + REPORT_INTERVAL).unwrap();
    assert!(report.len() <= REPORT_LIMIT, "{}", report.len());
    assert!(report.len() > REPORT_LIMIT - "ş".len(), "{}", report.len());
}

#[test]
fn the_queue_keeps_only_the_newest_reports() {
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    for index in 0..=REPORTS_KEPT {
        migration.defer(now, FAILURE_DEFERRAL, &index.to_string());
    }
    let first = migration.take_report(now + REPORT_INTERVAL).unwrap();
    assert_eq!(trace(Some(first.clone())), Some("1".to_owned()));
    migration.report_failed(first.clone());
    migration.report_failed(first);
    let mut at = now + REPORT_INTERVAL;
    let mut traces = Vec::new();
    loop {
        at += REPORT_GAP;
        let Some(report) = migration.take_report(at) else {
            break;
        };
        traces.push(trace(Some(report)).unwrap());
    }
    assert_eq!(traces.len(), REPORTS_KEPT);
    assert_eq!(traces.last().map(String::as_str), Some("1"));
}

#[test]
fn the_claims_are_checked_every_hundred_minutes_after_the_first_change() {
    // Runner.cs:964 waits 100 min before each check.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable(now, "a");
    let at = |seconds| now + Duration::from_secs(seconds);
    assert!(!migration.take_claims_check(at(100 * 60 - 1)));
    assert!(migration.take_claims_check(at(100 * 60)));
    assert!(!migration.take_claims_check(at(100 * 60 + 1)));
    assert!(!migration.take_claims_check(at(200 * 60 - 1)));
    assert!(migration.take_claims_check(at(200 * 60)));
}

#[test]
fn claims_are_read_as_the_text_of_their_values() {
    // JsonWebTokenUtilities.cs:93: claim.Value.ToString(); a Json.NET bool
    // gives True or False, a number its digits.
    let token = jwt(r#"{"owner_id":7,"is_ephemeral":true,"labels":"x","other":false}"#);
    let mut read = token_claims(&token).unwrap();
    read.sort();
    let expected = claims(&[
        ("is_ephemeral", "True"),
        ("labels", "x"),
        ("other", "False"),
        ("owner_id", "7"),
    ]);
    assert_eq!(read, expected);
}

#[test]
fn a_token_that_is_not_a_jwt_with_claims_is_refused() {
    for token in [
        "no-dots".to_owned(),
        "e30.***.c2ln".to_owned(),
        jwt("[1,2]"),
        jwt("not json"),
        jwt(r#"{"owner_id":null}"#),
    ] {
        assert!(token_claims(&token).is_err(), "{token}");
    }
}

#[test]
fn the_same_expected_claims_pass() {
    let baseline = claims(&[("owner_id", "1"), ("runner_id", "7"), ("sub", "a")]);
    let v2 = claims(&[("runner_id", "7"), ("owner_id", "1"), ("sub", "b")]);
    assert_eq!(claim_mismatch(&baseline, &v2), None);
}

#[test]
fn the_first_differing_expected_claim_is_named() {
    // Runner.cs:1025-1043: owner_id comes first, and the check stops at
    // the first mismatch.
    let baseline = claims(&[("runner_id", "7"), ("owner_id", "1")]);
    let v2 = claims(&[("runner_id", "8"), ("owner_id", "2")]);
    assert_eq!(
        claim_mismatch(&baseline, &v2).as_deref(),
        Some("Expected claim owner_id:1 does not match owner_id:2")
    );
}

#[test]
fn a_claim_missing_from_the_v2_token_is_empty() {
    let baseline = claims(&[("labels", "x")]);
    assert_eq!(
        claim_mismatch(&baseline, &[]).as_deref(),
        Some("Expected claim labels:x does not match Empty:Empty")
    );
}

#[test]
fn claim_names_are_matched_without_regard_to_case() {
    // Runner.cs:1028, :1031: c.Type.ToLowerInvariant() == claim.
    let baseline = claims(&[("Owner_ID", "1")]);
    let v2 = claims(&[("OWNER_id", "2")]);
    assert_eq!(
        claim_mismatch(&baseline, &v2).as_deref(),
        Some("Expected claim Owner_ID:1 does not match OWNER_id:2")
    );
}

#[test]
fn a_claim_the_baseline_lacks_or_leaves_empty_is_not_checked() {
    // Runner.cs:1028-1029: only a baseline claim with a value counts.
    let v2 = claims(&[("owner_id", "2"), ("runner_id", "8")]);
    assert_eq!(claim_mismatch(&claims(&[("runner_id", "")]), &v2), None);
}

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

#[test]
fn the_v2_url_moves_the_audience_and_a_token_url_that_follows_it() {
    // OAuthCredential.cs:31-39: authorizationUrl becomes the V2 URL, and
    // oauthEndpointUrl falls back to it.
    let v2 = "https://token.example.com/v2";
    let moved = credentials_for(credentials(None, Some(v2)), true);
    assert_eq!(moved.authorization_url, v2);
    assert_eq!(moved.token_url(), v2);
    let endpoint = "https://token.example.com/endpoint";
    let kept = credentials_for(credentials(Some(endpoint), Some(v2)), true);
    assert_eq!(kept.authorization_url, v2);
    assert_eq!(kept.token_url(), endpoint);
}

#[test]
fn without_v2_use_or_a_v2_url_the_credentials_stay() {
    let v2 = "https://token.example.com/v2";
    let original = credentials(None, Some(v2));
    assert_eq!(credentials_for(original.clone(), false), original);
    let without = credentials(None, None);
    assert_eq!(credentials_for(without.clone(), true), without);
}
