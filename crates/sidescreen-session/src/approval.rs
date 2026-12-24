//! Asks the user at the Mac whether to trust a phone, and limits how often that
//! can be attempted.
//!
//! Any program on the phone or the Mac can ask, under as many names and keys as
//! it likes. The limits therefore count for all devices together.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Makes attempts at trust wait after one that did not lead to trust, however
/// it ended: refused, given up, timed out, or broken off. Both sides have one.
#[derive(Debug, Default)]
pub struct Throttle {
    failures: usize,
    last: Option<Instant>,
}

impl Throttle {
    /// Pause after the first, second, and any further failure in a row.
    const PAUSES: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120)];
    /// After this long without a failure the next one counts as the first.
    const FORGET: Duration = Duration::from_secs(600);

    /// How long to wait still.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let pause = Self::PAUSES[self.failures.checked_sub(1)?.min(Self::PAUSES.len() - 1)];
        let left = (self.last? + pause).saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }

    pub fn failed(&mut self, now: Instant) {
        if self.last.is_some_and(|t| now.saturating_duration_since(t) >= Self::FORGET) {
            self.failures = 0;
        }
        self.failures += 1;
        self.last = Some(now);
    }

    /// An attempt led to trust.
    pub fn succeeded(&mut self) {
        *self = Self::default();
    }
}

/// What to show on the Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: u64,
    /// The name the phone gives itself.
    pub device: String,
    /// Must be the number on the phone.
    pub number: String,
}

type Reply = Box<dyn FnOnce(bool) + Send>;

struct Current {
    id: u64,
    /// Once there is a number to show.
    question: Option<Question>,
    /// Until the user has answered.
    reply: Option<Reply>,
}

#[derive(Default)]
struct State {
    last_id: u64,
    current: Option<Current>,
    throttle: Throttle,
}

#[derive(Default)]
pub struct Approvals(Mutex<State>);

/// The right to one attempt. Nobody else can begin one while it exists. Unless
/// it [`succeeded`](Self::succeeded), the next one has to wait.
pub(crate) struct Attempt {
    approvals: Arc<Approvals>,
    id: u64,
}

impl Attempt {
    /// Show the question. `reply` is called at most once, with the answer.
    pub fn ask(&self, device: &str, number: &str, reply: Reply) {
        if let Some(c) = self.approvals.lock().current.as_mut().filter(|c| c.id == self.id && c.question.is_none()) {
            c.question = Some(Question { id: self.id, device: device.into(), number: number.into() });
            c.reply = Some(reply);
        }
    }

    pub fn succeeded(self) {
        let mut s = self.approvals.lock();
        s.current = None; // so that dropping `self` finds nothing to count
        s.throttle.succeeded();
    }

    fn failed_at(&self, now: Instant) {
        let mut s = self.approvals.lock();
        if s.current.as_ref().is_some_and(|c| c.id == self.id) {
            s.current = None;
            s.throttle.failed(now);
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.failed_at(Instant::now());
    }
}

impl Approvals {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Begin an attempt, if one is allowed now. The error is for the phone's
    /// user.
    pub(crate) fn begin(self: &Arc<Self>, now: Instant) -> Result<Attempt, String> {
        let mut s = self.lock();
        if s.current.is_some() {
            return Err("The Mac is asking about another phone. Answer that first.".into());
        }
        if let Some(wait) = s.throttle.wait(now) {
            return Err(format!("The last attempt did not succeed. Try again in {} seconds.", wait.as_secs() + 1));
        }
        s.last_id += 1;
        let id = s.last_id;
        s.current = Some(Current { id, question: None, reply: None });
        Ok(Attempt { approvals: Arc::clone(self), id })
    }

    /// The question to show now, until it is answered or the phone gives up.
    pub fn question(&self) -> Option<Question> {
        self.lock().current.as_ref().filter(|c| c.reply.is_some())?.question.clone()
    }

    /// The user's answer to the question that was on the screen. Ignored if
    /// that is not the current one, number included.
    pub fn answer(&self, shown: &Question, accepted: bool) {
        let reply = {
            let mut s = self.lock();
            s.current.as_mut().filter(|c| c.question.as_ref() == Some(shown)).and_then(|c| c.reply.take())
        };
        if let Some(reply) = reply {
            reply(accepted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn begin(a: &Arc<Approvals>, now: Instant) -> Attempt {
        a.begin(now).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn one_question_at_a_time_and_only_its_own_answer_counts() {
        let a = Arc::new(Approvals::default());
        let (tx, rx) = mpsc::channel();
        let now = Instant::now();
        let attempt = begin(&a, now);
        assert!(a.begin(now).is_err(), "already before there is a number");
        assert_eq!(a.question(), None);
        attempt.ask("Phone", "123456", Box::new(move |ok| tx.send(ok).unwrap()));
        attempt.ask("Phone", "654321", Box::new(|_| panic!()));
        let q = a.question().unwrap();
        assert_eq!((q.device.as_str(), q.number.as_str()), ("Phone", "123456"), "the number never changes");
        a.answer(&Question { id: q.id + 1, ..q.clone() }, true);
        a.answer(&Question { number: "123457".into(), ..q.clone() }, true);
        a.answer(&Question { device: "Other".into(), ..q.clone() }, true);
        assert!(rx.try_recv().is_err(), "an answer to another question");
        a.answer(&q, true);
        a.answer(&q, false);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [true]);
        assert!(a.begin(now).is_err(), "the phone's user has not answered yet");
        attempt.succeeded();
        drop(begin(&a, now));
    }

    #[test]
    fn a_phone_that_gives_up_takes_its_question_along_and_has_to_wait() {
        let a = Arc::new(Approvals::default());
        let attempt = begin(&a, Instant::now());
        attempt.ask("Phone", "1", Box::new(|_| panic!()));
        let q = a.question().unwrap();
        drop(attempt);
        assert_eq!(a.question(), None);
        a.answer(&q, true); // too late: must not call the closure
        assert!(a.begin(Instant::now()).is_err());
    }

    #[test]
    fn every_attempt_without_trust_slows_the_next_one_down() {
        let a = Arc::new(Approvals::default());
        let mut now = Instant::now();
        for (i, pause) in [5, 30, 120, 120].into_iter().enumerate() {
            let attempt = begin(&a, now);
            if i % 2 == 0 {
                attempt.ask("Phone", "1", Box::new(|_| {}));
                // Allowed on the Mac, but not on the phone: a failure, too.
                a.answer(&a.question().unwrap(), true);
            }
            attempt.failed_at(now);
            drop(attempt); // counted once
            assert!(a.begin(now + Duration::from_secs(pause) - Duration::from_millis(1)).is_err());
            now += Duration::from_secs(pause);
        }
        begin(&a, now).succeeded();
        let attempt = begin(&a, now);
        attempt.failed_at(now);
        assert!(a.begin(now + Duration::from_secs(5)).is_ok(), "success starts the count anew");
    }

    #[test]
    fn failures_are_forgotten_after_a_while() {
        let (mut t, now) = (Throttle::default(), Instant::now());
        assert_eq!(t.wait(now), None);
        for _ in 0..5 {
            t.failed(now);
        }
        assert_eq!(t.wait(now), Some(Duration::from_secs(120)));
        let later = now + Throttle::FORGET;
        t.failed(later);
        assert_eq!(t.wait(later), Some(Duration::from_secs(5)));
        t.failed(later);
        assert_eq!(t.wait(later), Some(Duration::from_secs(30)));
    }
}
