//! The retry loop of the GitHub API calls during
//! configuration: every error but a 404 is retried, with a random wait of one
//! to five seconds between attempts.

use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::time::Duration;

use reqwest::RequestBuilder;

/// The wait between attempts in milliseconds,
/// a random wait from 1 s up to but not including 5 s.
const WAIT_MS: Range<u64> = 1_000..5_000;

/// The shortest wait between attempts, and the bound every wait stays below.
pub const MIN_WAIT: Duration = Duration::from_millis(WAIT_MS.start);
pub const MAX_WAIT: Duration = Duration::from_millis(WAIT_MS.end);

/// An error that tells whether another attempt can help.
pub trait Retryable {
    /// True when the server answered 404, which is not retried.
    fn is_not_found(&self) -> bool;
}

/// The header that marks a request as a repeated one.
const IS_RETRY: &str = "x-is-retry";

/// `request` with `X-Is-Retry: 1` when `attempt`, counted from 1, is not the
/// first.
pub fn marked(request: RequestBuilder, attempt: u32) -> RequestBuilder {
    if attempt > 1 {
        request.header(IS_RETRY, "1")
    } else {
        request
    }
}

/// Runs `attempt` up to `attempts` times and returns the first success, or the
/// last error. `attempt` gets its number, from 1 on, for [`marked`]. A 404
/// ends the loop at once. `wait` gives the pause before each new attempt;
/// production passes [`random_wait`].
///
/// # Errors
///
/// Returns the error of the last attempt.
pub async fn with_retries<T, E, W, F>(attempts: u32, mut wait: W, mut attempt: F) -> Result<T, E>
where
    E: Retryable,
    W: FnMut() -> Duration,
    F: AsyncFnMut(u32) -> Result<T, E>,
{
    let mut tried = 1;
    loop {
        match attempt(tried).await {
            Ok(value) => return Ok(value),
            Err(error) if error.is_not_found() || tried >= attempts => return Err(error),
            Err(_) => {
                tried += 1;
                tokio::time::sleep(wait()).await;
            }
        }
    }
}

/// A random wait from [`MIN_WAIT`] up to, not including, [`MAX_WAIT`], to the
/// millisecond. The randomness comes from the standard library's per-process
/// random hash keys, which is enough to spread retries and cannot fail.
#[must_use]
pub fn random_wait() -> Duration {
    Duration::from_millis(random_millis(WAIT_MS))
}

/// The retry sends a listener or run service call at most five times.
pub const REQUEST_ATTEMPTS: u32 = 5;
/// The wait between those attempts in milliseconds,
/// a random wait from 5 s up to but not including 15 s.
pub const REQUEST_WAIT_MS: Range<u64> = 5_000..15_000;

/// The request retry: runs `attempt` up to [`REQUEST_ATTEMPTS`]
/// times while `should_retry` accepts the error, with a random wait of
/// [`REQUEST_WAIT_MS`] between attempts. `pause` turns each wait into the
/// time actually slept.
///
/// # Errors
///
/// Returns the last error, or the first one `should_retry` refuses.
pub async fn retry_request<T, E, S, P, F, Fut>(
    should_retry: S,
    mut pause: P,
    mut attempt: F,
) -> Result<T, E>
where
    S: Fn(&E) -> bool,
    P: FnMut(Duration) -> Duration,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut tried = 1;
    loop {
        match attempt().await {
            Err(error) if should_retry(&error) && tried < REQUEST_ATTEMPTS => {
                let wait = Duration::from_millis(random_millis(REQUEST_WAIT_MS));
                tokio::time::sleep(pause(wait)).await;
                tried += 1;
            }
            outcome => return outcome,
        }
    }
}

/// A random number in `range` (`range.start` when it is empty).
#[must_use]
pub fn random_millis(range: Range<u64>) -> u64 {
    let span = range.end.saturating_sub(range.start).max(1);
    range.start + RandomState::new().hash_one(()) % span
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashSet;

    use super::*;

    #[derive(Debug, PartialEq)]
    struct Failure(u16);

    impl Retryable for Failure {
        fn is_not_found(&self) -> bool {
            self.0 == 404
        }
    }

    async fn run(attempts: u32, answers: &[Result<u8, Failure>]) -> (Result<u8, Failure>, usize) {
        let calls = Cell::new(0);
        let result = with_retries(attempts, random_wait, |_| {
            let index = calls.get();
            calls.set(index + 1);
            let answer = match &answers[index] {
                Ok(value) => Ok(*value),
                Err(Failure(status)) => Err(Failure(*status)),
            };
            async move { answer }
        })
        .await;
        (result, calls.get())
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_failure_is_retried_until_it_succeeds() {
        let (result, calls) = run(3, &[Err(Failure(500)), Ok(7)]).await;
        assert_eq!(result, Ok(7));
        assert_eq!(calls, 2);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn three_attempts_end_with_the_last_error() {
        let answers = [
            Err(Failure(500)),
            Err(Failure(502)),
            Err(Failure(503)),
            Ok(1),
        ];
        let (result, calls) = run(3, &answers).await;
        assert_eq!(result, Err(Failure(503)));
        assert_eq!(calls, 3);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn not_found_is_not_retried() {
        let (result, calls) = run(3, &[Err(Failure(404)), Ok(1)]).await;
        assert_eq!(result, Err(Failure(404)));
        assert_eq!(calls, 1);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_wait_between_attempts_is_one_to_five_seconds() {
        for _ in 0..50 {
            let started = tokio::time::Instant::now();
            run(2, &[Err(Failure(500)), Ok(1)]).await.0.unwrap();
            let waited = started.elapsed();
            assert!((MIN_WAIT..MAX_WAIT).contains(&waited), "{waited:?}");
        }
    }

    #[test]
    fn the_wait_never_reaches_five_seconds() {
        // A whole number of milliseconds from 1000 up to 5000.
        assert_eq!(WAIT_MS, 1_000..5_000);
    }

    #[test]
    fn the_wait_is_random() {
        // Every attempt gets a new random wait.
        let waits: HashSet<Duration> = (0..50).map(|_| random_wait()).collect();
        assert!(waits.len() > 10, "{waits:?}");
    }

    #[test]
    fn random_millis_stays_in_the_half_open_range() {
        // The draw: min <= result < max, and min when the
        // range is empty.
        for _ in 0..1_000 {
            let value = random_millis(800..1_200);
            assert!((800..1_200).contains(&value), "{value}");
        }
        assert_eq!(random_millis(5..5), 5);
    }
}
