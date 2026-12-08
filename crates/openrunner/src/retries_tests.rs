use super::*;

/// The attempt on which `failure` makes the session loop give up.
fn give_up_attempt(failure: SessionFailure) -> Option<u32> {
    let mut retries = SessionRetries::default();
    (1..=1_000).find(|_| retries.failed(failure) == SessionStep::GiveUp)
}

#[test]
fn session_conflicts_stop_on_the_eighth() {
    // BrokerMessageListener.cs:479-492: count * 30 s >= 240 s.
    assert_eq!(give_up_attempt(SessionFailure::Conflict), Some(8));
}

#[test]
fn clock_skew_stops_on_the_sixtieth() {
    // BrokerMessageListener.cs:501-514: count * 30 s >= 1800 s.
    assert_eq!(give_up_attempt(SessionFailure::ClockSkew), Some(60));
}

#[test]
fn fatal_failures_stop_at_once_and_others_never() {
    // BrokerMessageListener.cs:519-536.
    assert_eq!(give_up_attempt(SessionFailure::Fatal), Some(1));
    assert_eq!(give_up_attempt(SessionFailure::Other), None);
}

#[test]
fn the_counts_add_up_across_other_failures_and_clear_on_a_session() {
    let mut retries = SessionRetries::default();
    for _ in 0..7 {
        assert_eq!(retries.failed(SessionFailure::Conflict), SessionStep::Retry);
        assert_eq!(retries.failed(SessionFailure::Other), SessionStep::Retry);
    }
    // Other failures in between do not clear the tracker.
    assert_eq!(
        retries.failed(SessionFailure::Conflict),
        SessionStep::GiveUp
    );

    let mut retries = SessionRetries::default();
    for _ in 0..7 {
        assert_eq!(retries.failed(SessionFailure::Conflict), SessionStep::Retry);
    }
    retries.opened();
    assert_eq!(retries.failed(SessionFailure::Conflict), SessionStep::Retry);
}

#[test]
fn the_two_counts_are_separate() {
    let mut retries = SessionRetries::default();
    for _ in 0..7 {
        retries.failed(SessionFailure::Conflict);
    }
    assert_eq!(
        retries.failed(SessionFailure::ClockSkew),
        SessionStep::Retry
    );
}

#[test]
fn the_session_retry_wait_is_thirty_seconds() {
    assert_eq!(SESSION_RETRY_WAIT, Duration::from_secs(30));
}

fn wait_of(step: PollStep) -> Duration {
    match step {
        PollStep::Wait(wait) => wait,
        PollStep::GiveUp => panic!("gave up"),
    }
}

#[test]
fn poll_errors_wait_short_then_long_and_the_tenth_stops() {
    // BrokerMessageListener.cs:361-377.
    let mut retries = PollRetries::default();
    for _ in 0..5 {
        let wait = wait_of(retries.failed());
        assert!(
            (Duration::from_secs(15)..Duration::from_secs(30)).contains(&wait),
            "{wait:?}"
        );
    }
    for _ in 0..4 {
        let wait = wait_of(retries.failed());
        assert!(
            (Duration::from_secs(30)..Duration::from_secs(60)).contains(&wait),
            "{wait:?}"
        );
    }
    assert_eq!(retries.failed(), PollStep::GiveUp);
}

#[test]
fn a_message_clears_the_poll_errors() {
    let mut retries = PollRetries::default();
    for _ in 0..9 {
        retries.failed();
    }
    assert!(retries.is_failing());
    retries.delivered();
    assert!(!retries.is_failing());
    let wait = wait_of(retries.failed());
    assert!(wait < Duration::from_secs(30), "{wait:?}");
}

#[test]
fn the_poll_wait_ranges_exclude_their_upper_bound() {
    // GetRandomBackoff calls Random.Next(min, max), which never returns max.
    assert_eq!(SHORT_WAIT_MS, 15_000..30_000);
    assert_eq!(LONG_WAIT_MS, 30_000..60_000);
}
