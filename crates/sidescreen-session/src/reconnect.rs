//! When to try again after a connection broke.
//!
//! Only a phone that was paired before tries again, and only for a while. A
//! wrong code always ends it: the Mac shows a new code after a restart, and
//! guessing would only make the Mac pause.

use crate::client::{Failure, Problem};
use std::time::{Duration, Instant};

/// How long to keep trying after the connection broke.
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(60);
const PAUSE: Duration = Duration::from_secs(2);
/// A connection that lasted this long was fine; the next loss starts afresh.
const STABLE_AFTER: Duration = Duration::from_secs(10);

/// One pairing with a Mac, from the first connection until the user or the
/// Mac ends it. Holds the code in memory for exactly that long.
pub struct Pairing {
    code: String,
    paired_at: Option<Instant>,
    give_up_at: Option<Instant>,
}

impl Pairing {
    pub fn new(code: String) -> Self {
        Self { code, paired_at: None, give_up_at: None }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// Trying again after a loss, as opposed to connecting for the first time.
    pub fn is_reconnecting(&self) -> bool {
        self.give_up_at.is_some()
    }

    pub fn paired(&mut self, now: Instant) {
        self.paired_at = Some(now);
    }

    /// The connection or attempt failed. Returns when to try again, if at all.
    pub fn failed(&mut self, failure: &Failure, now: Instant) -> Option<Instant> {
        let paired_at = self.paired_at.take();
        if paired_at.is_none() && self.give_up_at.is_none() {
            return None; // never connected: the user must check what is wrong
        }
        if paired_at.is_some_and(|t| now.duration_since(t) >= STABLE_AFTER) {
            self.give_up_at = None;
        }
        match failure.problem {
            Problem::Lost | Problem::Unreachable | Problem::Busy => {
                let give_up_at = *self.give_up_at.get_or_insert(now + GIVE_UP_AFTER);
                (now + PAUSE < give_up_at).then_some(now + PAUSE)
            }
            Problem::WrongCode | Problem::TooManyTries | Problem::Cancelled | Problem::Other => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fail(p: Problem) -> Failure {
        Failure::new(p, "x")
    }
    const S: Duration = Duration::from_secs(1);

    #[test]
    fn a_first_attempt_is_never_repeated() {
        for p in [Problem::Unreachable, Problem::WrongCode, Problem::Busy, Problem::Other] {
            let mut c = Pairing::new("123456".into());
            assert_eq!(c.failed(&fail(p), Instant::now()), None, "{p:?}");
        }
    }

    #[test]
    fn a_lost_connection_is_retried_for_a_minute() {
        let start = Instant::now();
        let mut c = Pairing::new("123456".into());
        c.paired(start);
        let mut now = start + 20 * S;
        let lost = now;
        let mut next = c.failed(&fail(Problem::Lost), now);
        let mut tries = 0;
        while let Some(at) = next {
            assert!(c.is_reconnecting() && at > now);
            now = at;
            tries += 1;
            next = c.failed(&fail(if tries % 2 == 0 { Problem::Busy } else { Problem::Unreachable }), now);
        }
        assert!((25..=30).contains(&tries), "{tries}");
        assert!(now - lost <= GIVE_UP_AFTER);
    }

    #[test]
    fn a_new_code_on_the_mac_ends_it_at_once() {
        for p in [Problem::WrongCode, Problem::TooManyTries, Problem::Cancelled, Problem::Other] {
            let now = Instant::now();
            let mut c = Pairing::new("123456".into());
            c.paired(now);
            assert!(c.failed(&fail(Problem::Lost), now + S).is_some());
            assert_eq!(c.failed(&fail(p), now + 3 * S), None, "{p:?}");
        }
    }

    #[test]
    fn a_stable_connection_starts_a_new_minute_a_flapping_one_does_not() {
        let mut now = Instant::now();
        let mut c = Pairing::new("123456".into());
        for _ in 0..5 {
            c.paired(now);
            now += 40 * S; // stable
            assert!(c.failed(&fail(Problem::Lost), now).is_some());
            now += 2 * S;
        }
        let mut losses = 0;
        loop {
            c.paired(now);
            now += S; // breaks again after a second
            losses += 1;
            match c.failed(&fail(Problem::Lost), now) {
                Some(at) => now = at,
                None => break,
            }
        }
        assert!(losses < 30, "{losses}");
    }
}
