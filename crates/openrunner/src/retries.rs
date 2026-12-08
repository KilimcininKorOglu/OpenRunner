//! The retry rules of the broker listener (`BrokerMessageListener.cs`): how
//! often a failed session is opened again, and how long a failed poll waits.
//! These hold no I/O; the listener feeds them each failure and acts on the
//! answer.

use std::ops::Range;
use std::time::Duration;

use openrunner_protocol::retry::random_millis;

/// The wait between session attempts (`_sessionCreationRetryInterval`).
pub const SESSION_RETRY_WAIT: Duration = Duration::from_secs(30);

/// Session conflicts stop once they have been retried this long
/// (`_sessionConflictRetryLimit`).
const CONFLICT_LIMIT: Duration = Duration::from_mins(4);

/// Clock-skew token errors stop once they have been retried this long
/// (`_clockSkewRetryLimit`).
const CLOCK_SKEW_LIMIT: Duration = Duration::from_mins(30);

/// The first poll errors wait 15 to 30 seconds; later ones 30 to 60
/// (`GetNextMessageAsync`, `GetRandomBackoff` calls `Random.Next(min, max)`).
const SHORT_WAIT_MS: Range<u64> = 15_000..30_000;
const LONG_WAIT_MS: Range<u64> = 30_000..60_000;

/// How many poll errors wait the short time.
const SHORT_WAITS: u32 = 5;

/// The poll error that ends the listener (`maxRetryCount`).
const POLL_ERROR_LIMIT: u32 = 10;

/// What a failed session attempt was (`IsSessionCreationExceptionRetriable`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionFailure {
    /// `TaskAgentSessionConflictException`: a session for the runner exists.
    Conflict,
    /// The token server says the local clock is off.
    ClockSkew,
    /// Denied access, a refused token or a bad setting: retrying cannot help.
    Fatal,
    /// Anything else; retried without end.
    Other,
}

/// The step after a failed session attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStep {
    /// Wait [`SESSION_RETRY_WAIT`] and try again.
    Retry,
    GiveUp,
}

/// The counts of `_sessionCreationExceptionTracker`. They add up across
/// attempts and clear only when a session is opened.
#[derive(Debug, Default)]
pub struct SessionRetries {
    conflicts: u64,
    clock_skews: u64,
}

impl SessionRetries {
    pub fn failed(&mut self, failure: SessionFailure) -> SessionStep {
        match failure {
            SessionFailure::Conflict => count(&mut self.conflicts, CONFLICT_LIMIT),
            SessionFailure::ClockSkew => count(&mut self.clock_skews, CLOCK_SKEW_LIMIT),
            SessionFailure::Fatal => SessionStep::GiveUp,
            SessionFailure::Other => SessionStep::Retry,
        }
    }

    /// A session was opened (`_sessionCreationExceptionTracker.Clear()`).
    pub fn opened(&mut self) {
        *self = Self::default();
    }
}

/// One more failure of a counted kind: give up once the failures times the
/// retry wait reach `limit`.
fn count(failures: &mut u64, limit: Duration) -> SessionStep {
    *failures += 1;
    if *failures * SESSION_RETRY_WAIT.as_secs() >= limit.as_secs() {
        SessionStep::GiveUp
    } else {
        SessionStep::Retry
    }
}

/// The step after a failed poll that is worth another try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollStep {
    Wait(Duration),
    GiveUp,
}

/// The consecutive poll errors (`continuousError`). The count lives until a
/// message arrives: an empty poll does not clear it.
#[derive(Debug, Default)]
pub struct PollRetries {
    errors: u32,
}

impl PollRetries {
    pub fn failed(&mut self) -> PollStep {
        self.errors += 1;
        if self.errors <= SHORT_WAITS {
            PollStep::Wait(random_wait(SHORT_WAIT_MS))
        } else if self.errors >= POLL_ERROR_LIMIT {
            PollStep::GiveUp
        } else {
            PollStep::Wait(random_wait(LONG_WAIT_MS))
        }
    }

    /// A message arrived.
    pub fn delivered(&mut self) {
        self.errors = 0;
    }

    /// True while an error has not been followed by a message; the source
    /// prints the error line only for the first error.
    #[must_use]
    pub fn is_failing(&self) -> bool {
        self.errors > 0
    }
}

/// `ErrorThrottler.MinBackoff`, `MaxBackoff` and `BackoffCoefficient`.
const THROTTLE_MIN_MS: u64 = 1_000;
const THROTTLE_MAX_MS: u64 = 60_000;
/// `Random.Next(0.8 * coefficient, 1.2 * coefficient)`.
const THROTTLE_DELTA_MS: Range<u64> = 800..1_200;

/// The wait after a job request the run service refused with 404, 409 or
/// 422 (`ErrorThrottler`, `Runner.cs:735-740`): none after the first
/// refusal, then `GetExponentialBackoff` with a growing attempt.
#[derive(Debug, Default)]
pub struct AcquireThrottle {
    refusals: u32,
}

impl AcquireThrottle {
    /// Counts a refusal and returns the wait before the next message.
    pub fn refused(&mut self) -> Option<Duration> {
        self.refusals = self.refusals.saturating_add(1);
        let attempt = self.refusals.checked_sub(2)?;
        let delta = random_millis(THROTTLE_DELTA_MS);
        let growth = 2_u64
            .checked_pow(attempt)
            .map_or(u64::MAX, |power| power - 1);
        let wait = THROTTLE_MIN_MS.saturating_add(growth.saturating_mul(delta));
        Some(Duration::from_millis(wait.min(THROTTLE_MAX_MS)))
    }

    /// A job was acquired (`_acquireJobThrottler.Reset`).
    pub fn acquired(&mut self) {
        self.refusals = 0;
    }
}

fn random_wait(range: Range<u64>) -> Duration {
    Duration::from_millis(random_millis(range))
}

#[cfg(test)]
#[path = "retries_tests.rs"]
mod tests;
