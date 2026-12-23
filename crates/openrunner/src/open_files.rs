//! How many files the process may have open at once. Every program that a job
//! starts on the host inherits the limit.

use rustix::io;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// The highest limit to ask for. macOS refuses a soft limit of "unlimited",
/// which its hard limit often is, and names this number as the most.
const MOST: Option<u64> = if cfg!(target_os = "macos") {
    Some(10_240)
} else {
    None
};

/// Raises the soft limit as far as the hard limit allows. A service manager
/// starts a process with a low one: 256 on macOS, 1024 on Linux.
///
/// # Errors
///
/// Fails when the system refuses the new limit; the old one then stays.
pub(crate) fn raise_limit() -> io::Result<()> {
    match raised(getrlimit(Resource::Nofile), MOST) {
        Some(limit) => setrlimit(Resource::Nofile, limit),
        None => Ok(()),
    }
}

/// `limit` with its soft limit raised to the hard one, but not above `most`.
/// Nothing when the soft limit is that high already. A missing number means
/// "unlimited".
fn raised(limit: Rlimit, most: Option<u64>) -> Option<Rlimit> {
    let goal = match (limit.maximum, most) {
        (Some(hard), Some(most)) => Some(hard.min(most)),
        (hard, most) => hard.or(most),
    };
    let is_low = |soft: u64| goal.is_none_or(|goal| soft < goal);
    limit.current.is_some_and(is_low).then_some(Rlimit {
        current: goal,
        maximum: limit.maximum,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_soft_limit_goes_up_to_the_hard_one_or_the_most_and_never_down() {
        for (current, maximum, most, expected) in [
            // The usual limits of a service on Linux and on macOS.
            (Some(1024), Some(524_288), None, Some(Some(524_288))),
            (Some(256), None, Some(10_240), Some(Some(10_240))),
            (Some(256), Some(4096), Some(10_240), Some(Some(4096))),
            (Some(256), None, None, Some(None)),
            (Some(4096), Some(4096), None, None),
            (Some(10_240), None, Some(10_240), None),
            (Some(1_048_576), None, Some(10_240), None),
            (None, None, Some(10_240), None),
            (None, None, None, None),
        ] {
            let limit = Rlimit { current, maximum };
            let expected = expected.map(|current| Rlimit { current, maximum });
            assert_eq!(raised(limit, most), expected, "{limit:?} {most:?}");
        }
    }
}
