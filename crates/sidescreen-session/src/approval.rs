//! Asks the user at the Mac whether to trust a phone.
//!
//! Any program on the phone or the Mac can ask, so questions are limited: one
//! at a time, and after a refusal the next one has to wait.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Pause after the first, second, and any further refusal in a row.
const PAUSES: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120)];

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

#[derive(Default)]
struct State {
    last_id: u64,
    pending: Option<(Question, Option<Reply>)>,
    refusals: usize,
    quiet_until: Option<Instant>,
}

#[derive(Default)]
pub struct Approvals(Mutex<State>);

/// Withdraws the question when dropped.
pub(crate) struct Asked {
    approvals: Arc<Approvals>,
    id: u64,
}

impl Drop for Asked {
    fn drop(&mut self) {
        let mut s = self.approvals.lock();
        if s.pending.as_ref().is_some_and(|(q, _)| q.id == self.id) {
            s.pending = None;
        }
    }
}

impl Approvals {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// May a phone ask now? The error is for the phone's user.
    pub(crate) fn may_ask(&self, now: Instant) -> Result<(), String> {
        let s = self.lock();
        if s.pending.is_some() {
            return Err("The Mac is asking about another phone. Answer that first.".into());
        }
        match s.quiet_until {
            Some(t) if now < t => {
                Err(format!("The Mac refused a moment ago. Try again in {} seconds.", (t - now).as_secs() + 1))
            }
            _ => Ok(()),
        }
    }

    /// Show a question. `reply` is called at most once, with the answer.
    pub(crate) fn ask(self: &Arc<Self>, device: &str, number: &str, reply: Reply) -> Result<Asked, String> {
        self.may_ask(Instant::now())?;
        let mut s = self.lock();
        if s.pending.is_some() {
            return Err("The Mac is asking about another phone. Answer that first.".into());
        }
        s.last_id += 1;
        let id = s.last_id;
        s.pending = Some((Question { id, device: device.into(), number: number.into() }, Some(reply)));
        Ok(Asked { approvals: Arc::clone(self), id })
    }

    /// The question to show now, until it is answered or the phone gives up.
    pub fn question(&self) -> Option<Question> {
        self.lock().pending.as_ref().filter(|(_, reply)| reply.is_some()).map(|(q, _)| q.clone())
    }

    /// The user's answer. Ignored if the question is not the current one.
    pub fn answer(&self, id: u64, accepted: bool) {
        self.answer_at(id, accepted, Instant::now());
    }

    fn answer_at(&self, id: u64, accepted: bool, now: Instant) {
        let reply = {
            let mut s = self.lock();
            let Some((_, reply)) = s.pending.as_mut().filter(|(q, _)| q.id == id) else { return };
            let Some(reply) = reply.take() else { return };
            if accepted {
                (s.refusals, s.quiet_until) = (0, None);
            } else {
                s.quiet_until = Some(now + PAUSES[s.refusals.min(PAUSES.len() - 1)]);
                s.refusals += 1;
            }
            reply
        };
        reply(accepted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn one_question_at_a_time_and_only_its_own_answer_counts() {
        let a = Arc::new(Approvals::default());
        let (tx, rx) = mpsc::channel();
        let asked = a.ask("Phone", "123456", Box::new(move |ok| tx.send(ok).unwrap())).unwrap_or_else(|e| panic!("{e}"));
        assert!(a.ask("Other", "1", Box::new(|_| panic!())).is_err());
        let q = a.question().unwrap();
        assert_eq!((q.device.as_str(), q.number.as_str()), ("Phone", "123456"));
        a.answer(q.id + 1, true);
        assert!(rx.try_recv().is_err(), "an answer to another question");
        a.answer(q.id, true);
        a.answer(q.id, false);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [true]);
        drop(asked);
        assert!(a.may_ask(Instant::now()).is_ok());
    }

    #[test]
    fn a_phone_that_gives_up_takes_its_question_along() {
        let a = Arc::new(Approvals::default());
        drop(a.ask("Phone", "1", Box::new(|_| panic!())).unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(a.question(), None);
        a.answer(1, true); // too late: must not call the closure
    }

    #[test]
    fn refusals_slow_further_questions_down() {
        let a = Arc::new(Approvals::default());
        let mut now = Instant::now();
        for pause in [5, 30, 120, 120] {
            // `ask` uses the real clock, so set the question directly.
            a.lock().pending = Some((Question { id: 9, device: String::new(), number: String::new() }, Some(Box::new(|_| {}))));
            a.answer_at(9, false, now);
            a.lock().pending = None;
            assert!(a.may_ask(now + Duration::from_secs(pause - 1)).is_err());
            now += Duration::from_secs(pause);
            assert!(a.may_ask(now).is_ok());
        }
    }
}
