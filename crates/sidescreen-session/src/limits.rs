//! Keeps what others can make this app do and store within bounds.

use crate::{PING_LIMIT, SMALL_ANSWER};
use sidescreen_protocol::{MessageKind, StreamLimit};
use std::sync::mpsc::{self, RecvTimeoutError, SendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ── How often ─────────────────────────────────────────────────────────────

/// Allows `burst` events at once, and `per_second` in the long run.
#[derive(Debug, Clone)]
pub struct Rate {
    per_second: f64,
    burst: f64,
    left: f64,
    last: Option<Instant>,
}

impl Rate {
    pub const fn new(burst: u32, per_second: u32) -> Self {
        Self { per_second: per_second as f64, burst: burst as f64, left: burst as f64, last: None }
    }

    fn refill(&mut self, now: Instant) {
        if let Some(last) = self.last {
            let gained = now.saturating_duration_since(last).as_secs_f64() * self.per_second;
            self.left = (self.left + gained).min(self.burst);
        }
        self.last = Some(now);
    }

    pub fn allow(&mut self, now: Instant) -> bool {
        self.refill(now);
        let is_allowed = self.left >= 1.0;
        if is_allowed {
            self.left -= 1.0;
        }
        is_allowed
    }

    /// Take one in any case. Returns how long to wait before going on.
    pub fn take(&mut self, now: Instant) -> Duration {
        self.refill(now);
        self.left -= 1.0;
        Duration::from_secs_f64((-self.left / self.per_second).max(0.0))
    }
}

/// Messages of one device before the picture. The genuine apps send one every two
/// seconds and a few for each thing the user does.
pub const BEFORE_STREAMING: Rate = Rate::new(30, 10);

// ── How large ─────────────────────────────────────────────────────────────

/// Whether a phone's message can be genuine, going by its size alone. Only for
/// messages before the picture.
pub fn is_size_right(kind: MessageKind, size: usize) -> bool {
    match kind {
        MessageKind::TrustRequest | MessageKind::StartStream | MessageKind::Goodbye => size == 0,
        MessageKind::TrustNonce => size == 32,
        MessageKind::StreamLimit => size == StreamLimit::WIRE_LEN,
        MessageKind::TrustAnswer | MessageKind::Wishes => size <= SMALL_ANSWER,
        MessageKind::Ping | MessageKind::Pong => size <= PING_LIMIT,
        _ => false,
    }
}

// ── How many at the same time ─────────────────────────────────────────────

/// Messages from the other side that wait to be dealt with. If there are as many,
/// no more are read; the system then makes the sender wait, too.
const MAX_WAITING: usize = 32;

#[derive(Default)]
struct Waiting {
    count: Mutex<usize>,
    changed: Condvar,
}

/// One place in the queue.
struct Place(Arc<Waiting>);

impl Place {
    fn take(waiting: &Arc<Waiting>) -> Self {
        let mut count = waiting.count.lock().unwrap_or_else(|e| e.into_inner());
        while *count >= MAX_WAITING {
            count = waiting.changed.wait(count).unwrap_or_else(|e| e.into_inner());
        }
        *count += 1;
        Self(Arc::clone(waiting))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        *self.0.count.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.changed.notify_one();
    }
}

/// A queue for one connection. What this app itself puts in never waits; it is
/// limited in other ways. What the other side causes does.
pub fn queue<T>() -> (Queue<T>, Incoming<T>) {
    let (tx, rx) = mpsc::channel();
    (Queue { tx, waiting: Arc::default() }, Incoming(rx))
}

pub struct Queue<T> {
    tx: mpsc::Sender<(T, Option<Place>)>,
    waiting: Arc<Waiting>,
}

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone(), waiting: Arc::clone(&self.waiting) }
    }
}

impl<T> Queue<T> {
    pub fn send(&self, event: T) -> Result<(), SendError<()>> {
        self.tx.send((event, None)).map_err(|_| SendError(()))
    }

    /// Waits for a place. Ends with an error once nobody receives any more: the
    /// places are given back with the queue.
    pub fn send_from_peer(&self, event: T) -> Result<(), SendError<()>> {
        let place = Place::take(&self.waiting);
        self.tx.send((event, Some(place))).map_err(|_| SendError(()))
    }
}

pub struct Incoming<T>(mpsc::Receiver<(T, Option<Place>)>);

impl<T> Incoming<T> {
    pub fn recv_timeout(&self, time: Duration) -> Result<T, RecvTimeoutError> {
        self.0.recv_timeout(time).map(|(event, _place)| event)
    }
    pub fn try_recv(&self) -> Option<T> {
        self.0.try_recv().ok().map(|(event, _place)| event)
    }
}

// ── Log ───────────────────────────────────────────────────────────────────

/// Lets few messages through that anybody can cause, and counts the others.
#[derive(Debug)]
pub struct QuietLog {
    rate: Rate,
    left_out: u64,
}

impl Default for QuietLog {
    fn default() -> Self {
        Self { rate: Rate::new(10, 1), left_out: 0 }
    }
}

impl QuietLog {
    /// `Some(n)`: write it; `n` were left out before.
    pub fn allow(&mut self, now: Instant) -> Option<u64> {
        if self.rate.allow(now) {
            Some(std::mem::take(&mut self.left_out))
        } else {
            self.left_out += 1;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn a_rate_allows_a_burst_and_then_so_many_per_second() {
        let (mut r, now) = (Rate::new(5, 2), Instant::now());
        assert_eq!((0..100).filter(|_| r.allow(now)).count(), 5);
        assert_eq!((0..100).filter(|_| r.allow(now + S)).count(), 2);
        assert_eq!((0..100).filter(|_| r.allow(now + 100 * S)).count(), 5, "no more than a burst is saved up");
        assert_eq!((0..100).filter(|_| r.allow(now)).count(), 0, "the clock does not go back");
        let mut r = Rate::new(2, 10);
        assert_eq!([r.take(now), r.take(now), r.take(now), r.take(now)], [0, 0, 100, 200].map(Duration::from_millis));
    }

    #[test]
    fn the_other_side_cannot_fill_the_queue() {
        let (queue, incoming) = queue();
        let other = queue.clone();
        let reader = std::thread::spawn(move || (0..1000).take_while(|n| other.send_from_peer(*n).is_ok()).count());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!reader.is_finished());
        assert_eq!(*queue.waiting.count.lock().unwrap(), MAX_WAITING);
        // The app's own events get through at once.
        queue.send(5000).unwrap();
        let got: Vec<_> = std::iter::from_fn(|| incoming.recv_timeout(Duration::from_millis(200)).ok()).take(500).collect();
        assert!(got.contains(&5000) && got.iter().filter(|n| **n < 1000).is_sorted());
        // And if nobody receives any more, the reader does not wait for ever.
        std::thread::sleep(Duration::from_millis(50));
        drop(incoming);
        assert!(reader.join().unwrap() < 1000);
    }

    #[test]
    fn a_flood_leaves_few_lines_in_the_log() {
        let (mut log, now) = (QuietLog::default(), Instant::now());
        assert_eq!((0..1000).filter(|_| log.allow(now).is_some()).count(), 10);
        assert_eq!(log.allow(now + S), Some(990));
        assert_eq!(log.allow(now + 2 * S), Some(0));
    }
}
