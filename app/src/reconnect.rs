//! When a session the host or the network closed is brought back by itself:
//! the schedule only. A paired host is resumed with the pinned identity (no
//! PIN is kept or sent), so a host that revoked this device simply refuses
//! every attempt and the schedule gives up. The user's own disconnect never
//! starts one (it replaces the session generation, `client.rs`).

use std::time::Duration;

/// Waits before each attempt: quick first, then settling at half a minute.
const DELAYS: [Duration; 8] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(30),
    Duration::from_secs(30),
];

/// Attempts made in one outage before giving up (about two and a half
/// minutes of waiting, plus the attempts' own time).
pub const MAX_ATTEMPTS: usize = DELAYS.len();

#[derive(Debug, Default)]
pub struct Reconnect {
    attempts: usize,
}

impl Reconnect {
    /// How long to wait before the next attempt; `None` once the schedule
    /// is spent.
    pub fn next_delay(&mut self) -> Option<Duration> {
        let delay = DELAYS.get(self.attempts).copied();
        if delay.is_some() {
            self.attempts += 1;
        }
        delay
    }

    pub fn attempts(&self) -> usize {
        self.attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_then_settles() {
        let mut schedule = Reconnect::default();
        let waits: Vec<u64> = std::iter::from_fn(|| schedule.next_delay())
            .map(|d| d.as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 15, 30, 30, 30]);
    }

    #[test]
    fn the_schedule_gives_up_and_stays_given_up() {
        let mut schedule = Reconnect::default();
        for _ in 0..MAX_ATTEMPTS {
            assert!(schedule.next_delay().is_some());
        }
        assert_eq!(schedule.next_delay(), None);
        assert_eq!(schedule.next_delay(), None);
        assert_eq!(schedule.attempts(), MAX_ATTEMPTS);
    }

    #[test]
    fn no_wait_is_zero_or_shrinks() {
        let mut schedule = Reconnect::default();
        let mut last = Duration::ZERO;
        while let Some(delay) = schedule.next_delay() {
            assert!(delay > Duration::ZERO && delay >= last);
            last = delay;
        }
    }
}
