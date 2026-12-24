//! Who may be connected at the same time.
//!
//! Every program on the Mac or the phone can connect. Who it is becomes clear
//! only with the handshake, so before that nobody can be preferred, but nobody
//! can be allowed to block the others either. The rule is therefore never to
//! turn away the newest connection, but to close the one that has achieved the
//! least for the longest time:
//!
//! * **New** (no valid first message yet) and **greeted** (handshake not complete):
//!   a limited number of each. One more pushes out the oldest of its kind. The
//!   genuine app needs milliseconds for either.
//! * **Announced**: the first message carried a pass that only a trusted phone can
//!   make ([`Admission`](sidescreen_security::Admission)). It does not wait while the
//!   handshakes of others are calculated. But a first message can be copied, so this
//!   proves nothing yet: there are two places per phone, apart from those of proven
//!   connections, and whoever loses one goes on as an unknown device.
//! * **Strangers** (proven key, but not trusted): few places. They never count
//!   against trusted phones. A new one gets the place of one that has waited for a
//!   while without asking for trust.
//! * **Trusted phones** (proven key): only another proven connection of the same phone
//!   can take the place of one.

use crate::limits::{QuietLog, Rate};
use sidescreen_base::warn;
use sidescreen_security::PublicKey;
use std::collections::VecDeque;
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Connections that have not said anything valid.
pub const MAX_NEW: usize = 64;
/// Connections of unknown devices whose handshake is not complete.
pub const MAX_GREETED: usize = 32;
/// Connections from devices that are not trusted.
pub const MAX_STRANGERS: usize = 8;
/// Passes that were used, so that a copied first message is worth nothing.
const PASSES_KEPT: usize = 1024;
/// Connections with a pass of the same phone whose handshake is not complete. The
/// app makes one at a time.
const MAX_ANNOUNCED: usize = 2;
/// Proven connections of one trusted phone. It needs one; a pulled cable can leave
/// others behind for some seconds.
pub const MAX_PER_PHONE: usize = 8;
/// Connections that were pushed out, but whose thread still runs. It ends as
/// soon as it notices. New connections wait for that.
const MAX_LEAVING: usize = 32;
/// A stranger can be pushed out after this time.
const STRANGER_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// Nothing valid has arrived.
    New,
    /// The first message was valid.
    Greeted,
    /// And it came with a trusted phone's pass. Not proven yet.
    Announced(PhoneKey),
    Stranger,
    /// A stranger whose number is being compared.
    Asking,
    Trusted(PhoneKey),
    /// Has the screen.
    Streaming(PhoneKey),
}
/// Only to tell phones apart.
type PhoneKey = [u8; 32];

struct Entry {
    id: u64,
    stage: Stage,
    since: Instant,
    stream: TcpStream,
}

#[derive(Default)]
struct State {
    last_id: u64,
    inside: Vec<Entry>,
    leaving: usize,
    used: VecDeque<[u8; 32]>,
}

pub struct Door {
    state: Mutex<State>,
    somebody_left: Condvar,
    /// Unknown devices keep at most one processor busy with handshakes.
    turn: Mutex<()>,
    /// Messages of all strangers together.
    strangers: Mutex<Rate>,
    log: Mutex<QuietLog>,
}

/// So many messages all strangers together may send. The genuine app sends one
/// in two seconds, and there are [`MAX_STRANGERS`].
const STRANGERS_RATE: Rate = Rate::new(100, 25);

/// Permission to calculate a handshake.
pub struct Turn<'a>(#[allow(dead_code)] Option<MutexGuard<'a, ()>>);

/// Held as long as a connection is served.
pub struct Pass {
    door: Arc<Door>,
    id: u64,
}

impl State {
    fn make_room(&mut self, stage: Stage, max: usize) {
        if self.inside.iter().filter(|e| e.stage == stage).count() >= max {
            self.push_out(|e| e.stage == stage);
        }
    }

    /// The connection `id` has proven to be this phone.
    fn limit_phone(&mut self, key: PhoneKey, id: u64) {
        let is_other = |e: &Entry| e.id != id && matches!(e.stage, Stage::Trusted(k) | Stage::Streaming(k) if k == key);
        if self.inside.iter().filter(|e| is_other(e)).count() >= MAX_PER_PHONE {
            self.push_out(|e| e.id != id && e.stage == Stage::Trusted(key));
        }
    }

    /// One more connection claims to be this phone. If there are too many, the
    /// oldest claim loses its preference, but not its connection.
    fn limit_claims(&mut self, key: PhoneKey) {
        let claims = |e: &&Entry| e.stage == Stage::Announced(key);
        if self.inside.iter().filter(claims).count() >= MAX_ANNOUNCED {
            let oldest = self.inside.iter().filter(claims).map(|e| e.id).min();
            self.make_room(Stage::Greeted, MAX_GREETED);
            if let Some(e) = self.inside.iter_mut().find(|e| Some(e.id) == oldest) {
                e.stage = Stage::Greeted;
            }
        }
    }

    /// Close the oldest connection of the lowest stage among these.
    fn push_out(&mut self, is_candidate: impl Fn(&Entry) -> bool) -> bool {
        let first = self.inside.iter().filter(|e| is_candidate(e)).min_by_key(|e| (e.stage, e.id)).map(|e| e.id);
        let Some(i) = self.inside.iter().position(|e| Some(e.id) == first) else { return false };
        let e = self.inside.swap_remove(i);
        let _ = e.stream.shutdown(Shutdown::Both); // ends its thread
        self.leaving += 1;
        true
    }
}

impl Default for Door {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            somebody_left: Condvar::new(),
            turn: Mutex::default(),
            strangers: Mutex::new(STRANGERS_RATE),
            log: Mutex::default(),
        }
    }
}

impl Door {
    /// Write a message that any program can cause.
    pub fn warn(&self, text: &str) {
        match self.log.lock().unwrap_or_else(|e| e.into_inner()).allow(Instant::now()) {
            Some(0) => warn!("{text}"),
            Some(n) => warn!("{text} ({n} more messages like this were left out)"),
            None => {}
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Let a new connection in. There is always room.
    pub fn enter(self: &Arc<Self>, stream: &TcpStream) -> std::io::Result<Pass> {
        let stream = stream.try_clone()?;
        let mut s = self.lock();
        while s.leaving >= MAX_LEAVING {
            s = self.somebody_left.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        s.make_room(Stage::New, MAX_NEW);
        s.last_id += 1;
        let id = s.last_id;
        s.inside.push(Entry { id, stage: Stage::New, since: Instant::now(), stream });
        Ok(Pass { door: Arc::clone(self), id })
    }

    #[cfg(test)]
    fn inside(&self) -> Vec<(u64, Stage)> {
        self.lock().inside.iter().map(|e| (e.id, e.stage)).collect()
    }
}

impl Pass {
    /// False if this connection has been pushed out.
    fn set(&self, stage: Stage) -> bool {
        let mut s = self.door.lock();
        let Some(e) = s.inside.iter_mut().find(|e| e.id == self.id) else { return false };
        e.stage = stage;
        true
    }

    /// The first message was valid. `announced`: whose pass it carried, and the
    /// pass. `None` if this connection has been pushed out; otherwise the
    /// handshake may be calculated while the result is held.
    pub fn greeted(&self, announced: Option<(PublicKey, [u8; 32])>) -> Option<Turn<'_>> {
        {
            let mut s = self.door.lock();
            if !s.inside.iter().any(|e| e.id == self.id) {
                return None;
            }
            let known = announced.filter(|(_, pass)| !s.used.contains(pass));
            let stage = match known {
                Some((key, pass)) => {
                    if s.used.len() >= PASSES_KEPT {
                        s.used.pop_front();
                    }
                    s.used.push_back(pass);
                    s.limit_claims(key.0);
                    Stage::Announced(key.0)
                }
                None => {
                    s.make_room(Stage::Greeted, MAX_GREETED);
                    Stage::Greeted
                }
            };
            let e = s.inside.iter_mut().find(|e| e.id == self.id)?;
            e.stage = stage;
            if known.is_some() {
                return Some(Turn(None));
            }
        }
        let turn = self.door.turn.lock().unwrap_or_else(|e| e.into_inner());
        // It may have been its turn to leave meanwhile.
        self.is_inside().then_some(Turn(Some(turn)))
    }

    /// Call this for every message before the picture. A stranger is slowed down
    /// if all strangers together send too much.
    pub fn on_message(&self) {
        let is_stranger = self.door.lock().inside.iter().any(|e| e.id == self.id && matches!(e.stage, Stage::Stranger | Stage::Asking));
        if is_stranger {
            let wait = self.door.strangers.lock().unwrap_or_else(|e| e.into_inner()).take(Instant::now());
            std::thread::sleep(wait.min(Duration::from_secs(1)));
        }
    }

    /// Whether it has proven to be a trusted phone.
    pub fn is_trusted(&self) -> bool {
        self.door.lock().inside.iter().any(|e| e.id == self.id && matches!(e.stage, Stage::Trusted(_) | Stage::Streaming(_)))
    }

    fn is_inside(&self) -> bool {
        self.door.lock().inside.iter().any(|e| e.id == self.id)
    }

    /// The handshake has proven who it is, or its trust has changed. False if
    /// there is no place for it.
    pub fn identified(&self, key: &PublicKey, trusted: bool) -> bool {
        self.identified_at(key, trusted, Instant::now())
    }

    fn identified_at(&self, key: &PublicKey, trusted: bool, now: Instant) -> bool {
        let mut s = self.door.lock();
        if !s.inside.iter().any(|e| e.id == self.id) {
            return false;
        }
        let is_other = |e: &Entry| e.id != self.id;
        if trusted {
            s.limit_phone(key.0, self.id);
        } else {
            let is_stranger = |x: &Stage| matches!(x, Stage::Stranger | Stage::Asking);
            let is_full = s.inside.iter().filter(|e| is_other(e) && is_stranger(&e.stage)).count() >= MAX_STRANGERS;
            let has_waited = |e: &Entry| now.saturating_duration_since(e.since) >= STRANGER_GRACE;
            if is_full && !s.push_out(|e| is_other(e) && e.stage == Stage::Stranger && has_waited(e)) {
                return false;
            }
        }
        if let Some(e) = s.inside.iter_mut().find(|e| e.id == self.id) {
            e.stage = if trusted { Stage::Trusted(key.0) } else { Stage::Stranger };
            e.since = now;
        }
        true
    }

    /// Its number is on the screen: do not close it for another stranger.
    pub fn asking(&self) {
        let mut s = self.door.lock();
        if let Some(e) = s.inside.iter_mut().find(|e| e.id == self.id && e.stage == Stage::Stranger) {
            e.stage = Stage::Asking;
        }
    }

    pub fn streaming(&self, key: &PublicKey) -> bool {
        self.set(Stage::Streaming(key.0))
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        let mut s = self.door.lock();
        match s.inside.iter().position(|e| e.id == self.id) {
            Some(i) => drop(s.inside.swap_remove(i)),
            None => s.leaving -= 1, // was pushed out
        }
        self.door.somebody_left.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const A: PublicKey = PublicKey([1; 32]);
    const B: PublicKey = PublicKey([2; 32]);

    struct Test {
        door: Arc<Door>,
        listener: TcpListener,
        peers: Vec<TcpStream>,
    }
    impl Test {
        fn new() -> Self {
            Self { door: Arc::default(), listener: TcpListener::bind("127.0.0.1:0").unwrap(), peers: Vec::new() }
        }
        fn enter(&mut self) -> Pass {
            let s = TcpStream::connect(self.listener.local_addr().unwrap()).unwrap();
            self.peers.push(self.listener.accept().unwrap().0);
            self.door.enter(&s).unwrap()
        }
        fn has(&self, p: &Pass) -> bool {
            self.door.inside().iter().any(|(id, _)| *id == p.id)
        }
    }

    #[test]
    fn the_oldest_connection_of_each_kind_makes_room() {
        let mut t = Test::new();
        let silent: Vec<_> = (0..MAX_NEW).map(|_| t.enter()).collect();
        let next = t.enter();
        assert!(!t.has(&silent[0]) && t.has(&silent[1]) && t.has(&next));
        assert!(silent[0].greeted(None).is_none() && !silent[0].identified(&A, true), "too late");

        let greeted: Vec<_> = (0..MAX_GREETED).map(|_| { let p = t.enter(); assert!(p.greeted(None).is_some()); p }).collect();
        assert!(t.has(silent.last().unwrap()), "greeting does not cost the silent ones a place");
        let next = t.enter();
        assert!(t.has(&greeted[0]), "and entering costs those who have greeted none");
        assert!(next.greeted(None).is_some());
        assert!(!t.has(&greeted[0]) && t.has(&greeted[1]));
        drop((silent, greeted, next));
        assert_eq!(t.door.lock().leaving, 0);
    }

    /// A connection that is closed already must not cost another one its place.
    #[test]
    fn who_was_pushed_out_pushes_nobody() {
        let mut t = Test::new();
        let gone = t.enter();
        let _new: Vec<_> = (0..MAX_NEW).map(|_| t.enter()).collect();
        assert!(!t.has(&gone));
        let mut greeted = Vec::new();
        for _ in 0..MAX_GREETED {
            let p = t.enter();
            assert!(p.greeted(None).is_some());
            greeted.push(p);
        }
        assert!(gone.greeted(None).is_none());
        assert!(greeted.iter().all(|p| t.has(p)));
    }

    #[test]
    fn a_pass_works_once() {
        let mut t = Test::new();
        let (phone, copy) = (t.enter(), t.enter());
        assert!(phone.greeted(Some((A, [5; 32]))).is_some());
        assert!(copy.greeted(Some((A, [5; 32]))).is_some());
        let stages: Vec<_> = t.door.inside().iter().map(|e| e.1).collect();
        assert_eq!(stages, [Stage::Announced(A.0), Stage::Greeted]);
    }

    /// Whoever collects first messages of a phone can send them to the Mac, each
    /// with a pass that was never used. That must neither close the phone's own
    /// connections nor hold more than a few places.
    #[test]
    fn copies_of_first_messages_get_no_places_of_the_phone() {
        let mut t = Test::new();
        let mine: Vec<_> = (0..MAX_PER_PHONE).map(|_| { let p = t.enter(); assert!(p.identified(&A, true)); p }).collect();
        let genuine = t.enter();
        assert!(genuine.greeted(Some((A, [200; 32]))).is_some());
        let mut copies = Vec::new();
        for i in 0..20 {
            let p = t.enter();
            assert!(p.greeted(Some((A, [i; 32]))).is_some());
            copies.push(p);
        }
        let door = Arc::clone(&t.door);
        let count = |is_one: fn(&Stage) -> bool| door.inside().iter().filter(|e| is_one(&e.1)).count();
        assert!(mine.iter().all(|p| t.has(p)), "a proven connection was closed");
        assert!(t.has(&genuine), "the phone's own attempt was closed");
        assert_eq!(count(|s| matches!(s, Stage::Trusted(_))), MAX_PER_PHONE);
        assert!(count(|s| matches!(s, Stage::Announced(_))) <= 2);
        // The rest are ordinary unknown devices, of which there are not many.
        for i in 20..100 {
            let p = t.enter();
            let _ = p.greeted(Some((A, [i; 32])));
            copies.push(p);
            copies.retain(|p| t.has(p)); // the threads of the others end
        }
        assert!(count(|s| matches!(s, Stage::Greeted)) <= MAX_GREETED);
        assert!(mine.iter().all(|p| t.has(p)));
        // None of them counts as trusted, whatever it has announced.
        assert!(!copies.iter().any(|p| p.is_trusted()));
        // Proven with another key, it is a stranger.
        let p = t.enter();
        assert!(p.greeted(Some((A, [201; 32]))).is_some());
        assert!(p.identified(&PublicKey([9; 32]), false) && !p.is_trusted());
        assert_eq!(count(|s| matches!(s, Stage::Stranger)), 1);
    }

    /// While others keep the processor busy, a trusted phone is served at once.
    #[test]
    fn an_announced_phone_does_not_queue() {
        let mut t = Test::new();
        let (slow, phone, other) = (t.enter(), t.enter(), t.enter());
        let turn = slow.greeted(None).unwrap();
        assert!(phone.greeted(Some((A, [1; 32]))).is_some());
        std::thread::scope(|s| {
            let waiting = s.spawn(|| other.greeted(None).is_some());
            std::thread::sleep(Duration::from_millis(100));
            assert!(!waiting.is_finished());
            drop(turn);
            assert!(waiting.join().unwrap());
        });
    }

    #[test]
    fn those_who_are_known_are_never_pushed_out_by_others() {
        let mut t = Test::new();
        let (announced, phone, screen, stranger) = (t.enter(), t.enter(), t.enter(), t.enter());
        assert!(announced.greeted(Some((A, [1; 32]))).is_some());
        assert!(phone.identified(&A, true) && screen.identified(&B, true) && screen.streaming(&B));
        assert!(stranger.identified(&PublicKey([9; 32]), false));
        let mut waiting = VecDeque::new();
        for i in 0..500 {
            let p = t.enter();
            if i % 2 == 0 { drop(p.greeted(None)); }
            waiting.push_back(p);
            if waiting.len() > MAX_NEW { waiting.pop_front(); }
        }
        assert!([&announced, &phone, &screen, &stranger].iter().all(|p| t.has(p)));
    }

    #[test]
    fn strangers_have_few_places_and_trusted_phones_need_none_of_them() {
        let mut t = Test::new();
        let now = Instant::now();
        let key = |i: usize| PublicKey([i as u8 + 10; 32]);
        let strangers: Vec<_> = (0..MAX_STRANGERS).map(|i| { let p = t.enter(); assert!(p.identified_at(&key(i), false, now)); p }).collect();
        let next = t.enter();
        assert!(!next.identified_at(&key(50), false, now), "all have just come");
        let phone = t.enter();
        assert!(phone.identified_at(&A, true, now));
        // Later it gets the place of the oldest that is not comparing a number.
        strangers[0].asking();
        assert!(next.identified_at(&key(50), false, now + STRANGER_GRACE));
        assert!(t.has(&strangers[0]) && !t.has(&strangers[1]) && t.has(&strangers[2]) && t.has(&phone));
        // Losing trust means needing a place, too.
        assert!(!phone.identified_at(&A, false, now), "none is free");
    }

    #[test]
    fn a_trusted_phone_can_only_displace_itself() {
        let mut t = Test::new();
        let other = t.enter();
        assert!(other.identified(&B, true));
        let mine: Vec<_> = (0..MAX_PER_PHONE + 3).map(|i| {
            let p = t.enter();
            assert!(p.identified(&A, true));
            if i == 0 { p.streaming(&A); }
            p
        }).collect();
        assert!(t.has(&mine[0]), "the one with the screen stays");
        assert!(!t.has(&mine[1]) && t.has(mine.last().unwrap()) && t.has(&other));
        assert_eq!(t.door.inside().len(), MAX_PER_PHONE + 1);
    }

    /// Eight strangers that each stay just below their own limit still do not get
    /// more than all of them together may have.
    #[test]
    fn strangers_share_one_limit_that_trusted_phones_do_not_have() {
        let mut t = Test::new();
        let (a, b, phone) = (t.enter(), t.enter(), t.enter());
        assert!(a.identified(&PublicKey([8; 32]), false) && b.identified(&PublicKey([9; 32]), false) && phone.identified(&A, true));
        let time = |p: &Pass, n: u32| { let begin = Instant::now(); (0..n).for_each(|_| p.on_message()); begin.elapsed() };
        assert!(time(&a, 60) + time(&b, 40) < Duration::from_millis(100), "a burst");
        assert!(time(&a, 5) + time(&b, 5) > Duration::from_millis(250));
        assert!(time(&phone, 1000) < Duration::from_millis(200));
    }

    /// Pushing out faster than threads can end must not pile them up.
    #[test]
    fn new_connections_wait_until_the_old_ones_have_left() {
        let mut t = Test::new();
        let mut all: Vec<_> = (0..MAX_NEW + MAX_LEAVING).map(|_| t.enter()).collect();
        assert_eq!(t.door.lock().leaving, MAX_LEAVING);
        let (door, s) = (Arc::clone(&t.door), TcpStream::connect(t.listener.local_addr().unwrap()).unwrap());
        let next = std::thread::spawn(move || drop(door.enter(&s).unwrap()));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!next.is_finished());
        all.remove(0); // one thread has ended
        next.join().unwrap();
    }
}
