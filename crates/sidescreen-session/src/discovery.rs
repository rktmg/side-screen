//! Which Macs the phone's list shows, and when to connect by itself.
//!
//! A Mac is "found" when a secure connection through the cable to it exists;
//! its name comes from that connection, never from a guess. Trusted Macs that
//! are not at the other end of the cable now stay in the list as disconnected.
//! One cable leads to one Mac, so at most one can be available at a time.
//!
//! This is only the bookkeeping. The app opens the connections, reports what
//! happens, and does what the returned [`Do`] says.

use crate::approval::Throttle;
use crate::client::{Failure, HostInfo, Problem};
use sidescreen_security::{PublicKey, TrustStore};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long to try to get a broken connection back.
pub const RECONNECT_FOR: Duration = Duration::from_secs(60);
/// A Mac stays in the list this long while its connection is being renewed.
const RENEWAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Available,
    Connecting,
    Connected,
    Disconnected,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: PublicKey,
    pub name: String,
    pub status: Status,
    /// Both devices trust each other: a tap is enough.
    pub trusted: bool,
}

/// What the app must do on the current connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Nothing,
    RequestTrust,
    Start,
}

/// What is going on, for choosing the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    List,
    Connecting,
    Reconnecting,
    Connected,
}

/// Something to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

struct Here {
    key: PublicKey,
    host: HostInfo,
    /// The connection ended normally and is being renewed until then.
    renewed_by: Option<Instant>,
    /// The screen was asked for on this connection.
    started: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    Nothing,
    /// The user tapped it.
    Connect(PublicKey),
    /// The connection broke; get it back.
    Reconnect(PublicKey, Instant),
}

pub struct Macs {
    trusted: Arc<TrustStore>,
    here: Option<Here>,
    intent: Intent,
    connected: bool,
    /// The user tapped a Mac without mutual trust. Used up by the one request
    /// that follows, so nothing is ever asked without a new tap.
    may_ask: bool,
    /// An attempt at trust is under way.
    asking: bool,
    throttle: Throttle,
    notice: Option<Notice>,
}

impl Macs {
    pub fn new(trusted: Arc<TrustStore>) -> Self {
        Self { trusted, here: None, intent: Intent::Nothing, connected: false, may_ask: false, asking: false, throttle: Throttle::default(), notice: None }
    }

    fn tell(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(Notice { text: text.into(), is_error });
    }

    /// The newest message for the user, once.
    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notice.take()
    }

    pub fn phase(&self) -> Phase {
        match self.intent {
            _ if self.connected => Phase::Connected,
            Intent::Nothing => Phase::List,
            Intent::Connect(_) => Phase::Connecting,
            Intent::Reconnect(..) => Phase::Reconnecting,
        }
    }

    /// The Mac at the other end of the cable, or the one that was there last.
    pub fn name(&self) -> String {
        if let Some(h) = &self.here {
            return h.host.name.clone();
        }
        let wanted = if let Intent::Connect(k) | Intent::Reconnect(k, _) = self.intent { Some(k) } else { None };
        self.trusted.list().into_iter().find(|p| Some(p.key) == wanted).map_or_else(|| "the Mac".into(), |p| p.name)
    }

    fn trust_is_mutual(&self) -> bool {
        self.here.as_ref().is_some_and(|h| h.host.trusted && self.trusted.is_trusted(&h.key))
    }

    /// The Mac at the other end of the cable first, then the other trusted
    /// ones by name.
    pub fn entries(&self) -> Vec<Entry> {
        let here = self.here.as_ref();
        let status = |key: &PublicKey| match self.intent {
            _ if self.connected => Status::Connected,
            Intent::Connect(k) | Intent::Reconnect(k, _) if k == *key => Status::Connecting,
            _ => Status::Available,
        };
        let mut others: Vec<_> = self
            .trusted
            .list()
            .into_iter()
            .filter(|p| here.is_none_or(|h| h.key != p.key))
            .map(|p| Entry { key: p.key, name: p.name, status: Status::Disconnected, trusted: true })
            .collect();
        others.sort_by(|a, b| a.name.cmp(&b.name));
        here.map(|h| Entry { key: h.key, name: h.host.name.clone(), status: status(&h.key), trusted: self.trust_is_mutual() })
            .into_iter()
            .chain(others)
            .collect()
    }

    // ── What the connection reports ───────────────────────────────────────

    /// A connection to a Mac exists now.
    pub fn found(&mut self, key: PublicKey, host: HostInfo) -> Do {
        self.here = Some(Here { key, host, renewed_by: None, started: false });
        self.proceed()
    }

    /// The Mac's name or state changed.
    pub fn changed(&mut self, host: HostInfo) -> Do {
        let Some(h) = &mut self.here else { return Do::Nothing };
        h.host = host;
        self.proceed()
    }

    /// Both users confirmed the number, and the Mac has been saved.
    pub fn trusted(&mut self) -> Do {
        self.proceed()
    }

    /// `attempted`: a commitment was received, so this counts as an attempt.
    pub fn trust_failed(&mut self, why: &str, attempted: bool, now: Instant) {
        self.asking &= attempted;
        self.stop_asking(now);
        self.intent = Intent::Nothing;
        self.tell(why, true);
    }

    /// Whatever ended it: without trust, the next attempt has to wait. Returns
    /// whether there was one.
    fn stop_asking(&mut self, now: Instant) -> bool {
        self.may_ask = false;
        let was_asking = std::mem::take(&mut self.asking);
        if was_asking {
            self.throttle.failed(now);
        }
        was_asking
    }

    /// The picture is coming.
    pub fn streaming(&mut self) {
        self.connected = true;
        if let Some(h) = &self.here {
            self.intent = Intent::Connect(h.key);
        }
    }

    /// Take the next step towards what the user wants, if it is possible now.
    fn proceed(&mut self) -> Do {
        let mutual = self.trust_is_mutual();
        let Some(h) = &mut self.here else { return Do::Nothing };
        self.trusted.update_name(&h.key, &h.host.name);
        let reconnecting = match self.intent {
            Intent::Connect(k) if k == h.key => false,
            Intent::Reconnect(k, _) if k == h.key => true,
            _ => return Do::Nothing,
        };
        if self.connected {
            return Do::Nothing;
        }
        let name = h.host.name.clone();
        if !mutual {
            if std::mem::take(&mut self.may_ask) {
                self.asking = true;
                return Do::RequestTrust;
            }
            if !self.asking {
                h.started = false;
                self.intent = Intent::Nothing;
                self.tell(format!("{name} no longer trusts this phone. Tap its name to ask again."), true);
            }
            return Do::Nothing; // or the numbers are still being compared
        }
        self.may_ask = false;
        if std::mem::take(&mut self.asking) {
            self.throttle.succeeded();
        }
        if h.host.busy {
            h.started = false;
            if !reconnecting {
                self.intent = Intent::Nothing;
                self.tell(format!("{name} is showing its screen on another phone."), true);
            }
            return Do::Nothing;
        }
        if std::mem::replace(&mut h.started, true) { Do::Nothing } else { Do::Start }
    }

    /// The connection ended, or there was none to be had. `Ok`: the Mac ended
    /// it.
    pub fn gone(&mut self, result: &Result<(), Failure>, now: Instant) {
        let was_connected = std::mem::take(&mut self.connected);
        // A tap for the next connection survives, an attempt on this one not.
        let was_asking = self.asking && self.stop_asking(now);
        let name = self.here.as_ref().map_or_else(|| "the Mac".into(), |h| h.host.name.clone());
        let renewing = match result {
            // Nothing new while there was no connection anyway.
            Err(f) if self.here.is_none() || matches!(f.problem, Problem::NoCable | Problem::NoAnswer) => {
                self.here = None;
                if let (Problem::Other, Intent::Nothing) = (f.problem, self.intent) {
                    self.tell(f.to_string(), true);
                }
                return self.tick(now);
            }
            Ok(()) => true,
            Err(f) => f.problem != Problem::Lost,
        };
        match (result, self.intent) {
            (Err(f), Intent::Connect(k)) if was_connected && f.problem == Problem::Lost => {
                self.intent = Intent::Reconnect(k, now + RECONNECT_FOR);
            }
            (Err(f), Intent::Reconnect(..)) if f.problem == Problem::Lost => {}
            (Err(f), Intent::Connect(_)) if f.problem == Problem::Lost => {
                self.intent = Intent::Nothing;
                self.tell(format!("The connection to {name} broke. Check the cable."), true);
            }
            (Err(f), _) => {
                self.intent = Intent::Nothing;
                self.tell(f.to_string(), true);
            }
            (Ok(()), _) if was_connected || was_asking => {
                self.intent = Intent::Nothing;
                self.tell(format!("{name} ended the connection."), was_asking);
            }
            (Ok(()), _) => {} // renewed; a tap in the meantime still counts
        }
        if renewing {
            if let Some(h) = &mut self.here {
                h.renewed_by = Some(now + RENEWAL);
                h.started = false;
            }
        } else {
            self.here = None;
        }
        self.tick(now);
    }

    /// Give up what has taken too long.
    pub fn tick(&mut self, now: Instant) {
        if self.here.as_ref().and_then(|h| h.renewed_by).is_some_and(|t| now >= t) {
            self.here = None;
        }
        match self.intent {
            Intent::Reconnect(_, until) if now >= until => {
                self.intent = Intent::Nothing;
                self.tell("The connection to the Mac is gone. Check the cable.", true);
            }
            Intent::Connect(_) if self.here.is_none() && !self.connected => {
                self.intent = Intent::Nothing;
                self.tell("The Mac is not connected any more. Check the cable.", true);
            }
            _ => {}
        }
    }

    /// When [`tick`](Self::tick) has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        let renewal = self.here.as_ref().and_then(|h| h.renewed_by);
        let reconnect = if let Intent::Reconnect(_, t) = self.intent { Some(t) } else { None };
        renewal.into_iter().chain(reconnect).min()
    }

    // ── What the user does ────────────────────────────────────────────────

    /// A tap on a Mac in the list.
    pub fn tap(&mut self, key: &PublicKey, now: Instant) -> Do {
        let mutual = self.trust_is_mutual();
        match &self.here {
            Some(h) if h.key == *key => {
                let ready = h.renewed_by.is_none();
                if !mutual {
                    if let Some(wait) = self.throttle.wait(now) {
                        let seconds = wait.as_secs() + 1;
                        self.tell(format!("The last attempt did not succeed. Try again in {seconds} seconds."), true);
                        return Do::Nothing;
                    }
                }
                self.may_ask = !mutual;
                self.intent = Intent::Connect(*key);
                // While the connection is renewed, it goes on in `found`.
                if ready { self.proceed() } else { Do::Nothing }
            }
            _ => {
                self.tell("This Mac is not connected. Plug in its USB cable.", false);
                Do::Nothing
            }
        }
    }

    /// Cancel, or disconnect. The app must close the connection if streaming
    /// was asked for.
    pub fn stop(&mut self, now: Instant) {
        self.stop_asking(now);
        self.intent = Intent::Nothing;
        self.connected = false;
        if let Some(h) = &mut self.here {
            h.renewed_by = Some(now + RENEWAL);
            h.started = false;
        }
    }

    /// Remove a Mac from the trusted ones. It asks again next time.
    pub fn forget(&mut self, key: &PublicKey) {
        if let Err(e) = self.trusted.revoke(key) {
            self.tell(e.to_string(), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidescreen_security::Admission;

    const A: PublicKey = PublicKey([1; 32]);
    const B: PublicKey = PublicKey([2; 32]);
    const S: Duration = Duration::from_secs(1);

    fn host(name: &str, trusted: bool) -> HostInfo {
        HostInfo { name: name.into(), trusted, busy: false }
    }
    fn fail(p: Problem) -> Result<(), Failure> {
        Err(Failure::new(p, "reason"))
    }
    fn macs(trusted: &[(PublicKey, &str)]) -> Macs {
        let store = TrustStore::in_memory();
        for (k, n) in trusted {
            store.trust(*k, n, Admission::random()).unwrap();
        }
        Macs::new(Arc::new(store))
    }
    fn list(m: &Macs) -> Vec<(String, Status, bool)> {
        m.entries().into_iter().map(|e| (e.name, e.status, e.trusted)).collect()
    }
    fn connected() -> (Macs, Instant) {
        let mut m = macs(&[(A, "MacBook")]);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Nothing, "never starts without a tap");
        assert_eq!(m.tap(&A, Instant::now()), Do::Start);
        assert_eq!(m.phase(), Phase::Connecting);
        m.streaming();
        assert_eq!(m.phase(), Phase::Connected);
        (m, Instant::now())
    }

    #[test]
    fn nothing_is_listed_that_is_not_there() {
        let mut m = macs(&[]);
        assert!(m.entries().is_empty());
        m.gone(&fail(Problem::NoCable), Instant::now());
        assert!(m.entries().is_empty() && m.take_notice().is_none(), "no cable is not an error");
        m.found(A, host("Ram's MacBook Pro", false));
        assert_eq!(list(&m), [("Ram's MacBook Pro".into(), Status::Available, false)]);
        m.gone(&fail(Problem::Lost), Instant::now());
        assert!(m.entries().is_empty(), "an unknown Mac disappears with its cable");
    }

    #[test]
    fn trusted_macs_stay_listed_as_disconnected() {
        let mut m = macs(&[(B, "Studio"), (A, "Air")]);
        assert_eq!(list(&m), [("Air".into(), Status::Disconnected, true), ("Studio".into(), Status::Disconnected, true)]);
        m.found(B, host("Studio renamed", true));
        assert_eq!(list(&m)[0], ("Studio renamed".into(), Status::Available, true));
        assert_eq!(list(&m)[1], ("Air".into(), Status::Disconnected, true));
        assert_eq!(m.tap(&A, Instant::now()), Do::Nothing);
        assert!(m.take_notice().unwrap().text.contains("not connected"));
        assert_eq!(m.phase(), Phase::List);
        m.forget(&A);
        assert_eq!(m.entries().len(), 1);
    }

    #[test]
    fn the_first_time_needs_trust_from_both_sides() {
        // Neither side alone is enough, whichever it is.
        for (phone, mac) in [(false, false), (true, false), (false, true)] {
            let mut m = macs(if phone { &[(A, "MacBook")] } else { &[] });
            m.found(A, host("MacBook", mac));
            assert_eq!(m.tap(&A, Instant::now()), Do::RequestTrust, "phone {phone}, mac {mac}");
            assert_eq!(m.phase(), Phase::Connecting);
            assert_eq!(m.changed(host("MacBook", mac)), Do::Nothing);
            // Confirmed: the two halves arrive in either order.
            m.trusted.trust(A, "MacBook", Admission::random()).unwrap();
            let first = m.trusted();
            let second = m.changed(host("MacBook", true));
            assert!([first, second].contains(&Do::Start) && first != second);
        }
    }

    #[test]
    fn refused_trust_goes_back_to_the_list() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.found(A, host("MacBook", false));
        m.tap(&A, now);
        m.trust_failed("The Mac did not allow this phone.", true, now);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.take_notice().unwrap().is_error);
        m.gone(&Ok(()), now);
        assert_eq!(m.take_notice(), None, "the reason stays on the screen");
        assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing, "nothing is asked without a tap");
        assert_eq!(m.tap(&A, now + 4 * S), Do::Nothing);
        assert!(m.take_notice().unwrap().text.contains("Try again in 2 seconds"));
        assert_eq!(m.phase(), Phase::List);
        assert_eq!(m.tap(&A, now + 5 * S), Do::RequestTrust, "can be tried again");
    }

    #[test]
    fn one_tap_is_one_request_however_the_attempt_ends() {
        type End = fn(&mut Macs, Instant);
        let ends: [(&str, End); 5] = [
            ("cancelled", |m, now| m.stop(now)),
            ("the Mac hung up", |m, now| m.gone(&Ok(()), now)),
            ("the cable was pulled", |m, now| m.gone(&fail(Problem::Lost), now)),
            ("a breach of the protocol", |m, now| m.gone(&fail(Problem::Other), now)),
            ("the Mac app ended", |m, now| m.gone(&fail(Problem::NoAnswer), now)),
        ];
        for (what, end) in ends {
            let (mut m, now) = (macs(&[]), Instant::now());
            m.found(A, host("MacBook", false));
            assert_eq!(m.tap(&A, now), Do::RequestTrust);
            assert_eq!(m.changed(host("MacBook", false)), Do::Nothing, "{what}");
            end(&mut m, now);
            assert_eq!(m.phase(), Phase::List, "{what}");
            for _ in 0..3 {
                assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing, "{what}");
                assert_eq!(m.changed(host("MacBook", false)), Do::Nothing, "{what}");
            }
            assert_eq!(m.tap(&A, now + S), Do::Nothing, "{what}: has to wait");
            assert_eq!(m.tap(&A, now + 5 * S), Do::RequestTrust, "{what}");
            end(&mut m, now + 5 * S);
            m.found(A, host("MacBook", false));
            assert_eq!(m.tap(&A, now + 34 * S), Do::Nothing, "{what}: waits longer the second time");
        }
    }

    /// The user tapped to see the screen, not to begin a comparison.
    #[test]
    fn a_tap_on_a_trusted_mac_never_turns_into_a_request_for_trust() {
        let (mut m, now) = connected();
        m.stop(now);
        assert_eq!(m.tap(&A, now), Do::Nothing);
        assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.take_notice().unwrap().text.contains("no longer trusts"));
    }

    #[test]
    fn a_mac_that_does_not_begin_uses_up_no_attempt() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.found(A, host("MacBook", false));
        m.tap(&A, now);
        m.trust_failed("Try again in 5 seconds.", false, now);
        m.gone(&Ok(()), now);
        m.found(A, host("MacBook", false));
        assert_eq!(m.tap(&A, now), Do::RequestTrust);
    }

    #[test]
    fn a_first_tap_during_renewal_asks_once_the_connection_is_there() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.found(A, host("MacBook", false));
        m.gone(&Ok(()), now);
        assert_eq!(m.tap(&A, now), Do::Nothing);
        assert_eq!(m.found(A, host("MacBook", false)), Do::RequestTrust);
        // Meant for A, so another Mac in its place is not asked.
        let mut m = macs(&[]);
        m.found(A, host("MacBook", false));
        m.gone(&Ok(()), now);
        m.tap(&A, now);
        assert_eq!(m.found(B, host("MacBook", false)), Do::Nothing);
    }

    #[test]
    fn a_pulled_cable_reconnects_the_same_mac_only() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        assert_eq!(m.phase(), Phase::Reconnecting);
        for i in 0..5 {
            m.gone(&fail(Problem::NoCable), now + i * S);
            assert_eq!(m.phase(), Phase::Reconnecting);
        }
        assert_eq!(m.found(B, host("Other", true)), Do::Nothing);
        m.gone(&fail(Problem::Lost), now + 6 * S);
        assert_eq!(m.phase(), Phase::Reconnecting, "another Mac does not end it");
        assert_eq!(m.found(A, host("MacBook", true)), Do::Start);
        m.streaming();
        assert_eq!((m.phase(), m.take_notice()), (Phase::Connected, None));
    }

    #[test]
    fn while_the_mac_still_holds_the_old_connection_it_waits() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        let busy = HostInfo { busy: true, ..host("MacBook", true) };
        assert_eq!(m.found(A, busy), Do::Nothing);
        assert_eq!(m.phase(), Phase::Reconnecting);
        assert_eq!(m.changed(host("MacBook", true)), Do::Start);
    }

    #[test]
    fn reconnecting_ends_after_a_minute() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        assert_eq!(m.deadline(), Some(now + RECONNECT_FOR));
        m.tick(now + RECONNECT_FOR);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.take_notice().unwrap().is_error);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Nothing);
    }

    #[test]
    fn a_revoked_phone_does_not_get_back_in() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.take_notice().unwrap().text.contains("no longer trusts"));
        assert_eq!(m.tap(&A, Instant::now()), Do::RequestTrust);
    }

    #[test]
    fn disconnecting_is_final_and_the_mac_stays_available() {
        let (mut m, now) = connected();
        m.stop(now);
        assert_eq!(m.phase(), Phase::List);
        assert_eq!(list(&m)[0].1, Status::Available, "no flicker while the connection is renewed");
        assert_eq!(m.found(A, host("MacBook", true)), Do::Nothing, "does not reconnect by itself");
        assert_eq!(m.tap(&A, Instant::now()), Do::Start);
    }

    #[test]
    fn a_tap_during_renewal_counts() {
        let (mut m, now) = connected();
        m.stop(now);
        assert_eq!(m.tap(&A, Instant::now()), Do::Nothing);
        assert_eq!(m.phase(), Phase::Connecting);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Start);
        // But if the Mac does not come back, it ends with a message.
        let (mut m, now) = connected();
        m.stop(now);
        m.tap(&A, Instant::now());
        m.tick(now + RENEWAL);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.take_notice().is_some());
        assert_eq!(list(&m)[0].1, Status::Disconnected);
    }

    #[test]
    fn the_mac_ending_it_is_not_an_error() {
        let (mut m, now) = connected();
        m.gone(&Ok(()), now);
        assert_eq!(m.phase(), Phase::List);
        assert!(!m.take_notice().unwrap().is_error);
    }

    #[test]
    fn a_busy_mac_says_so() {
        let mut m = macs(&[(A, "MacBook")]);
        m.found(A, HostInfo { busy: true, ..host("MacBook", true) });
        assert_eq!(m.tap(&A, Instant::now()), Do::Nothing);
        assert!(m.take_notice().unwrap().text.contains("another phone"));
        assert_eq!(m.phase(), Phase::List);
        // It became busy between the tap and the request.
        assert_eq!(m.changed(host("MacBook", true)), Do::Nothing);
        assert_eq!(m.tap(&A, Instant::now()), Do::Start);
        assert_eq!(m.changed(HostInfo { busy: true, ..host("MacBook", true) }), Do::Nothing);
        assert_eq!(m.phase(), Phase::List);
        assert_eq!(m.changed(host("MacBook", true)), Do::Nothing);
        assert_eq!(m.tap(&A, Instant::now()), Do::Start, "and can be asked again");
    }

    #[test]
    fn an_unusable_mac_app_is_explained() {
        let mut m = macs(&[]);
        m.gone(&fail(Problem::Other), Instant::now());
        assert_eq!(m.take_notice().unwrap().text, "reason");
    }
}
