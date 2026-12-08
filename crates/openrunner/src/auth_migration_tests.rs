use std::time::{Duration, Instant};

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

#[test]
fn the_migration_starts_off_and_an_enable_allows_it() {
    // HostContext.cs:80: new ManualResetEventSlim(false); :252-254 sets it.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    assert!(!migration.allowed(now));
    migration.enable();
    assert!(migration.allowed(now));
}

#[test]
fn a_deferral_ends_only_after_its_time_has_passed() {
    // HostContext.cs:234: DateTime.UtcNow > _deferredAuthMigrationTime.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable();
    migration.defer(now, FAILURE_DEFERRAL);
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
    migration.defer(now, SECOND);
    assert!(!migration.allowed(now + NO_V2_DEFERRAL));
}

#[test]
fn a_later_deferral_replaces_the_earlier_one() {
    // HostContext.cs:283 sets the time anew on each deferral.
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    migration.enable();
    migration.defer(now, NO_V2_DEFERRAL);
    migration.defer(now, FAILURE_DEFERRAL);
    assert!(migration.allowed(now + FAILURE_DEFERRAL + SECOND));
}

#[test]
fn every_change_is_reported_once() {
    // AuthMigrationChanged fires on each enable and defer
    // (HostContext.cs:273, :287), the expired timer included (:237).
    let now = Instant::now();
    let mut migration = AuthMigration::default();
    assert!(!migration.take_changed(now));
    migration.enable();
    assert!(migration.take_changed(now));
    assert!(!migration.take_changed(now));
    migration.defer(now, FAILURE_DEFERRAL);
    assert!(migration.take_changed(now));
    assert!(!migration.take_changed(now));
    assert!(migration.take_changed(now + FAILURE_DEFERRAL + SECOND));
    assert!(!migration.take_changed(now + FAILURE_DEFERRAL + SECOND));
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
