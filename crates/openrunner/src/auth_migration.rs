//! Whether a registration may take its broker tokens from
//! `authorizationUrlV2` (`HostContext.cs:80-287`, `OAuthCredential.cs:25-53`).
//! The official runner keeps one state per process, which is one runner;
//! here each registration keeps its own.

use std::time::{Duration, Instant};

use crate::registration::OAuthCredentials;

/// `DeferAuthMigration` after a failed session, poll or acquire
/// (`BrokerMessageListener.cs:223-227, :384-390`, `Runner.cs:751-755`).
pub const FAILURE_DEFERRAL: Duration = Duration::from_mins(60);

/// `DeferAuthMigration` after a refreshed `.credentials` without
/// `authorizationUrlV2` (`RunnerConfigUpdater.cs:220-223`).
pub const NO_V2_DEFERRAL: Duration = Duration::from_hours(365 * 24);

/// `AllowAuthMigration` and the deferral that ends it.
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
}

impl AuthMigration {
    /// `EnableAuthMigration`.
    pub fn enable(&mut self) {
        self.allowed = true;
        self.reenables = true;
        self.changed = true;
    }

    /// `DeferAuthMigration`: no migration until `now + deferral`.
    pub fn defer(&mut self, now: Instant, deferral: Duration) {
        self.allowed = false;
        self.deferred_until = now.checked_add(deferral);
        self.changed = true;
    }

    /// `AllowAuthMigration`. The source's timer allows the migration again
    /// within 60 s after the deferral ends; here that happens when the state
    /// is read after the deferral ends.
    pub fn allowed(&mut self, now: Instant) -> bool {
        let expired = self.deferred_until.is_some_and(|until| now > until);
        if !self.allowed && self.reenables && expired {
            self.enable();
        }
        self.allowed
    }

    /// After a failed broker or run service call: with the migration
    /// allowed, defers it for an hour and returns true.
    pub fn defer_after_failure(&mut self, now: Instant) -> bool {
        let allowed = self.allowed(now);
        if allowed {
            self.defer(now, FAILURE_DEFERRAL);
        }
        allowed
    }

    /// Forgets the changes so far: the listener registers its handler only
    /// after its first session (`BrokerMessageListener.cs:148-153`).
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

#[cfg(test)]
#[path = "auth_migration_tests.rs"]
mod tests;
