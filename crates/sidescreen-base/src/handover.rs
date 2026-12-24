//! Hands system objects from one thread to another, safely in both directions.
//!
//! Android gives the UI thread a window and an input queue and frees them as
//! soon as the matching "destroyed" callback returns. The render thread uses
//! them. [`Handover::request`] therefore blocks the UI thread until the render
//! thread has let go of the old objects and taken the new ones.
//!
//! The render thread sleeps in its event loop and must be woken for that. It
//! needs time to start, and objects may already be requested before its event
//! loop exists. [`Handover::attach`] covers that case: anything requested
//! earlier wakes the loop at once, so no request can be missed.

use std::sync::{Condvar, Mutex, MutexGuard};

/// Wakes the worker's event loop. A wake that arrives while the loop is not
/// sleeping must make the next sleep return immediately (`ALooper_wake`
/// guarantees this).
pub trait Wake {
    fn wake(&self);
}

struct State<R, W> {
    wanted: R,
    current: R,
    quit: bool,
    finished: bool,
    waker: Option<W>,
}

pub struct Handover<R, W> {
    state: Mutex<State<R, W>>,
    changed: Condvar,
}

impl<R: Copy + PartialEq, W: Wake> Handover<R, W> {
    pub fn new(initial: R) -> Self {
        Self {
            state: Mutex::new(State {
                wanted: initial,
                current: initial,
                quit: false,
                finished: false,
                waker: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<R, W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Owner: change the wanted resources and wait until the worker uses them.
    /// Returns at once if the worker has ended.
    pub fn request(&self, change: impl FnOnce(&mut R)) {
        let mut s = self.lock();
        change(&mut s.wanted);
        self.wake_and_wait(s);
    }

    /// Owner: like [`request`](Self::request), and ask the worker to end.
    pub fn quit(&self, last: R) {
        let mut s = self.lock();
        s.quit = true;
        s.wanted = last;
        self.wake_and_wait(s);
    }

    fn wake_and_wait(&self, mut s: MutexGuard<'_, State<R, W>>) {
        if let Some(w) = &s.waker {
            w.wake();
        }
        while !s.finished && s.current != s.wanted {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Worker: from now on requests wake the event loop through `waker`.
    pub fn attach(&self, waker: W) {
        let mut s = self.lock();
        if s.quit || s.current != s.wanted {
            waker.wake();
        }
        s.waker = Some(waker);
    }

    /// Worker: apply what was requested; `switch(old, new)` runs only if
    /// something changed. Returns the resources now in use, or `None` to end.
    pub fn sync(&self, switch: impl FnOnce(R, R)) -> Option<R> {
        let mut s = self.lock();
        if s.current != s.wanted {
            switch(s.current, s.wanted);
            s.current = s.wanted;
            self.changed.notify_all();
        }
        (!s.quit).then_some(s.current)
    }

    /// Worker: it has ended, for whatever reason. Releases a waiting owner.
    pub fn finish(&self) {
        let mut s = self.lock();
        s.waker = None;
        s.finished = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    /// Same contract as ALooper: `poll` sleeps until woken, and a wake before
    /// the sleep is remembered.
    #[derive(Clone, Default)]
    struct Loop(Arc<(Mutex<bool>, Condvar)>);

    impl Loop {
        fn poll(&self) {
            let mut woken = self.0 .0.lock().unwrap();
            while !*woken {
                woken = self.0 .1.wait(woken).unwrap();
            }
            *woken = false;
        }
    }
    impl Wake for Loop {
        fn wake(&self) {
            *self.0 .0.lock().unwrap() = true;
            self.0 .1.notify_all();
        }
    }

    type Shared = Arc<Handover<u32, Loop>>;

    /// The app's render loop, with a start-up phase of the given length.
    fn worker(
        h: &Shared,
        startup: Duration,
        in_use: mpsc::Sender<u32>,
    ) -> std::thread::JoinHandle<()> {
        let h = Arc::clone(h);
        std::thread::spawn(move || {
            std::thread::sleep(startup);
            let event_loop = Loop::default();
            h.attach(event_loop.clone());
            loop {
                event_loop.poll();
                if h.sync(|_, new| in_use.send(new).unwrap()).is_none() {
                    break;
                }
            }
            h.finish();
        })
    }

    /// Run `f`; fail instead of hanging forever if it deadlocks.
    fn within(limit: Duration, what: &str, f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(limit).is_ok(), "deadlock: {what}");
    }

    /// Regression: on a slow phone the window arrived while the render thread
    /// was still starting. Nobody woke it, and the app hung on a dark screen.
    #[test]
    fn window_that_arrives_before_the_worker_is_ready_is_not_missed() {
        let h: Shared = Arc::new(Handover::new(0));
        let (tx, rx) = mpsc::channel();
        let thread = worker(&h, Duration::from_millis(100), tx);
        let owner = Arc::clone(&h);
        within(Duration::from_secs(5), "first window", move || {
            owner.request(|r| *r = 1);
            owner.quit(0);
        });
        thread.join().unwrap();
        assert_eq!(rx.iter().collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn quit_before_the_worker_is_ready_ends_it() {
        let h: Shared = Arc::new(Handover::new(0));
        let (tx, _rx) = mpsc::channel();
        let thread = worker(&h, Duration::from_millis(50), tx);
        h.quit(0);
        within(Duration::from_secs(5), "early quit", move || {
            thread.join().unwrap()
        });
    }

    #[test]
    fn owner_is_released_if_the_worker_dies() {
        let h: Shared = Arc::new(Handover::new(0));
        let dying = Arc::clone(&h);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            dying.finish(); // e.g. no usable font
        });
        within(Duration::from_secs(5), "dead worker", move || {
            h.request(|r| *r = 1)
        });
    }

    /// The old resource must be out of use when `request` returns.
    #[test]
    fn request_returns_only_after_the_switch() {
        let h: Shared = Arc::new(Handover::new(0));
        let switched = Arc::new(AtomicBool::new(false));
        let (w, s) = (Arc::clone(&h), Arc::clone(&switched));
        std::thread::spawn(move || {
            let event_loop = Loop::default();
            w.attach(event_loop.clone());
            loop {
                event_loop.poll();
                w.sync(|_, _| {
                    std::thread::sleep(Duration::from_millis(50));
                    s.store(true, Ordering::Release);
                });
            }
        });
        h.request(|r| *r = 1);
        assert!(switched.load(Ordering::Acquire));
    }

    /// Many starts with the two threads racing at every possible offset.
    #[test]
    fn startup_race_at_many_offsets() {
        for i in 0..400u64 {
            let h: Shared = Arc::new(Handover::new(0));
            let (tx, rx) = mpsc::channel();
            let thread = worker(&h, Duration::from_micros(i % 20 * 25), tx);
            let owner = Arc::clone(&h);
            within(Duration::from_secs(5), "racing start", move || {
                std::thread::sleep(Duration::from_micros(i / 20 * 25));
                owner.request(|r| *r = 1);
                owner.request(|r| *r = 2);
                owner.quit(0);
            });
            thread.join().unwrap();
            assert_eq!(rx.iter().collect::<Vec<_>>(), [1, 2, 0]);
        }
    }
}
