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
use sidescreen_base::Result;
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

/// How much a message matters, and with that how long it stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Good to know. Stays until the user does something, or a Mac appears.
    Info,
    /// Something does not work. Goes away as soon as it works again.
    Problem,
    /// About trust or security. Only what settles the matter takes it away: a new
    /// attempt by the user, or trust. It cannot be dismissed.
    Security,
}

/// Something to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub kind: Kind,
    /// It is no longer true after that.
    until: Option<Instant>,
}

/// What the phone itself knows about the cable. Without a Mac at the other end
/// that is all there is; everything else would be a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usb {
    /// USB debugging is switched on in the phone's settings.
    pub debugging: Option<bool>,
    /// The phone gets power through a cable, from whatever is at the other end.
    pub power: Option<bool>,
}

/// Why there is no Mac, as far as the phone can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// USB debugging is off, so nothing else can work.
    Debugging,
    /// There is no cable at all.
    Cable,
    /// Nothing came through the cable. SideScreen may not be open on the Mac, it
    /// may find no adb there, or the question on this phone was not answered with
    /// Allow. The phone cannot tell these apart, but the Mac's window can.
    Mac,
    /// The way to the Mac exists, but SideScreen does not answer there.
    Answer,
}

impl Missing {
    /// `last`: how the last attempt to connect ended.
    pub fn after(last: Problem, usb: Usb) -> Self {
        match usb {
            _ if last == Problem::NoAnswer => Self::Answer,
            Usb { debugging: Some(false), .. } => Self::Debugging,
            Usb { power: Some(false), .. } => Self::Cable,
            _ => Self::Mac,
        }
    }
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
    /// Stays here until it is settled, so that the screen can be left and shown
    /// again without losing it.
    notice: Option<Notice>,
    /// The user has read this and does not want to see it again and again.
    dismissed: Option<String>,
}

impl Macs {
    pub fn new(trusted: Arc<TrustStore>) -> Self {
        Self { trusted, here: None, intent: Intent::Nothing, connected: false, may_ask: false, asking: false, throttle: Throttle::default(), notice: None, dismissed: None }
    }

    fn tell(&mut self, text: impl Into<String>, kind: Kind) {
        let text = text.into();
        let is = |k| self.notice.as_ref().is_some_and(|n| n.kind == k);
        // Nothing less important hides a warning, and what the user has dismissed
        // comes back only after something else has happened.
        if (is(Kind::Security) && kind != Kind::Security) || self.dismissed.as_ref() == Some(&text) {
            return;
        }
        self.dismissed = None;
        self.notice = Some(Notice { text, kind, until: None });
    }

    /// The message that is true now.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// Tell the user something harmless, such as the result of a button.
    pub fn say(&mut self, text: impl Into<String>) {
        self.tell(text, Kind::Info);
    }

    /// Does the Mac at the other end let the phone choose the picture size?
    /// Nobody needs to update anything while there is none.
    pub fn host_limits(&self) -> bool {
        self.here.as_ref().is_none_or(|h| h.host.limits)
    }

    /// Something about the app itself does not work.
    pub fn complain(&mut self, text: impl Into<String>) {
        self.dismissed = None;
        self.tell(text, Kind::Problem);
    }

    /// This complaint is settled.
    pub fn take_back(&mut self, text: &str) {
        self.notice.take_if(|n| n.text == text);
    }

    /// The user has read the message. A warning stays.
    pub fn dismiss(&mut self) {
        if self.notice.as_ref().is_some_and(|n| n.kind != Kind::Security) {
            self.dismissed = self.notice.take().map(|n| n.text);
        }
    }

    /// Whatever did not work, works now.
    fn solved(&mut self) {
        self.dismissed = None;
        self.notice.take_if(|n| n.kind == Kind::Problem);
    }

    fn all_is_well(&mut self) {
        self.dismissed = None;
        self.notice = None;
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
        if self.here.as_ref().is_none_or(|h| h.key != key) {
            // Whatever was said about the time before is over.
            self.dismissed = None;
            self.notice.take_if(|n| n.kind != Kind::Security);
        }
        self.here = Some(Here { key, host, renewed_by: None, started: false });
        self.proceed()
    }

    /// The Mac's name or state changed.
    pub fn changed(&mut self, host: HostInfo) -> Do {
        let Some(h) = &mut self.here else { return Do::Nothing };
        let is_free = std::mem::replace(&mut h.host, host).busy && !h.host.busy;
        if is_free {
            self.solved();
        }
        self.proceed()
    }

    /// Both users confirmed the number, and the Mac has been saved.
    pub fn trusted(&mut self) -> Do {
        self.all_is_well();
        self.proceed()
    }

    /// `attempted`: a commitment was received, so this counts as an attempt.
    pub fn trust_failed(&mut self, why: &str, attempted: bool, now: Instant) {
        self.asking &= attempted;
        self.stop_asking(now);
        self.intent = Intent::Nothing;
        self.tell(why, Kind::Security);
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
        self.all_is_well();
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
                self.tell(format!("{name} no longer trusts this phone. Connect again to ask it."), Kind::Security);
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
                self.tell(format!("{name} is showing its screen on another phone."), Kind::Problem);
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
                if let (Problem::Other | Problem::Picture | Problem::Insecure, Intent::Nothing) = (f.problem, self.intent) {
                    self.tell(f.to_string(), kind(f));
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
            (Err(f), Intent::Connect(_) | Intent::Nothing) if f.problem == Problem::Lost => {
                self.intent = Intent::Nothing;
                self.tell(format!("The connection to {name} broke. Check the cable."), Kind::Problem);
            }
            (Err(f), _) => {
                self.intent = Intent::Nothing;
                self.tell(f.to_string(), kind(f));
            }
            (Ok(()), _) if was_connected || was_asking => {
                self.intent = Intent::Nothing;
                self.tell(format!("{name} ended the connection."), if was_asking { Kind::Problem } else { Kind::Info });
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
        if self.notice.as_ref().and_then(|n| n.until).is_some_and(|t| now >= t) {
            self.notice = None;
        }
        if self.here.as_ref().and_then(|h| h.renewed_by).is_some_and(|t| now >= t) {
            self.here = None;
        }
        match self.intent {
            Intent::Reconnect(_, until) if now >= until => {
                self.intent = Intent::Nothing;
                self.tell("The connection to the Mac is gone. Check the cable.", Kind::Problem);
            }
            Intent::Connect(_) if self.here.is_none() && !self.connected => {
                self.intent = Intent::Nothing;
                self.tell("The Mac is not connected any more. Check the cable.", Kind::Problem);
            }
            _ => {}
        }
    }

    /// When [`tick`](Self::tick) has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        let renewal = self.here.as_ref().and_then(|h| h.renewed_by);
        let reconnect = if let Intent::Reconnect(_, t) = self.intent { Some(t) } else { None };
        let notice = self.notice.as_ref().and_then(|n| n.until);
        renewal.into_iter().chain(reconnect).chain(notice).min()
    }

    /// Connect once more by itself, after the app has changed what it asks for.
    pub fn try_again(&mut self, key: &PublicKey, why: impl Into<String>, now: Instant) {
        if self.trust_is_mutual() && self.here.as_ref().is_some_and(|h| h.key == *key) {
            self.intent = Intent::Reconnect(*key, now + RECONNECT_FOR);
        }
        self.complain(why);
    }

    /// There is no use in going on: say why, and ask for nothing more.
    pub fn give_up(&mut self, why: impl Into<String>) {
        self.intent = Intent::Nothing;
        self.complain(why);
    }

    // ── What the user does ────────────────────────────────────────────────

    /// A tap on a Mac in the list.
    pub fn tap(&mut self, key: &PublicKey, now: Instant) -> Do {
        self.dismissed = None;
        let mutual = self.trust_is_mutual();
        match &self.here {
            Some(h) if h.key == *key => {
                // A new attempt: whatever was wrong before is told again if it
                // still is.
                self.notice = None;
                let ready = h.renewed_by.is_none();
                if !mutual {
                    if let Some(wait) = self.throttle.wait(now) {
                        let seconds = wait.as_secs() + 1;
                        self.tell(format!("The last attempt did not succeed. Try again in {seconds} seconds."), Kind::Problem);
                        if let Some(n) = &mut self.notice {
                            n.until = Some(now + wait);
                        }
                        return Do::Nothing;
                    }
                }
                self.may_ask = !mutual;
                self.intent = Intent::Connect(*key);
                // While the connection is renewed, it goes on in `found`.
                if ready { self.proceed() } else { Do::Nothing }
            }
            _ => {
                self.tell("This Mac is not connected. Plug in its USB cable.", Kind::Problem);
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
    /// The app must end a connection to it first.
    pub fn forget(&mut self, key: &PublicKey) {
        let name = self.trusted.list().into_iter().find(|p| p.key == *key).map(|p| p.name);
        let result = self.trusted.revoke(key);
        self.forgotten(name, result);
    }

    fn forgotten(&mut self, name: Option<String>, result: Result<bool>) {
        self.dismissed = None;
        match (result, name) {
            (Ok(true), Some(name)) => self.tell(format!("{name} is no longer trusted."), Kind::Info),
            (Ok(_), _) => {}
            (Err(e), _) => self.tell(e.to_string(), Kind::Security),
        }
    }
}

fn kind(f: &Failure) -> Kind {
    if f.problem == Problem::Insecure { Kind::Security } else { Kind::Problem }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidescreen_security::Admission;

    const A: PublicKey = PublicKey([1; 32]);
    const B: PublicKey = PublicKey([2; 32]);
    const S: Duration = Duration::from_secs(1);

    fn host(name: &str, trusted: bool) -> HostInfo {
        HostInfo { name: name.into(), trusted, busy: false, limits: true }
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
        assert!(m.entries().is_empty() && m.notice().is_none(), "no cable is not an error");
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
        assert!(m.notice().unwrap().text.contains("not connected"));
        assert_eq!(m.phase(), Phase::List);
        m.forget(&A);
        assert_eq!(m.entries().len(), 1);
        assert_eq!(m.notice().unwrap().text, "Air is no longer trusted.");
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
        assert_eq!(m.notice().unwrap().kind, Kind::Security);
        m.gone(&Ok(()), now);
        assert_eq!(m.notice().unwrap().text, "The Mac did not allow this phone.", "the reason stays on the screen");
        assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing, "nothing is asked without a tap");
        assert_eq!(m.tap(&A, now + 4 * S), Do::Nothing);
        assert!(m.notice().unwrap().text.contains("Try again in 2 seconds"));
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
        assert!(m.notice().unwrap().text.contains("no longer trusts"));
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
        assert_eq!((m.phase(), m.notice()), (Phase::Connected, None));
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
        assert_eq!(m.notice().unwrap().kind, Kind::Problem);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Nothing);
    }

    #[test]
    fn a_revoked_phone_does_not_get_back_in() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        assert_eq!(m.found(A, host("MacBook", false)), Do::Nothing);
        assert_eq!(m.phase(), Phase::List);
        assert!(m.notice().unwrap().text.contains("no longer trusts"));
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
        assert!(m.notice().is_some());
        assert_eq!(list(&m)[0].1, Status::Disconnected);
    }

    #[test]
    fn the_mac_ending_it_is_not_an_error() {
        let (mut m, now) = connected();
        m.gone(&Ok(()), now);
        assert_eq!(m.phase(), Phase::List);
        assert_eq!(m.notice().unwrap().kind, Kind::Info);
    }

    #[test]
    fn a_busy_mac_says_so() {
        let mut m = macs(&[(A, "MacBook")]);
        m.found(A, HostInfo { busy: true, ..host("MacBook", true) });
        assert_eq!(m.tap(&A, Instant::now()), Do::Nothing);
        assert!(m.notice().unwrap().text.contains("another phone"));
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
        assert_eq!(m.notice().unwrap().text, "reason");
    }

    fn text(m: &Macs) -> Option<&str> {
        m.notice().map(|n| n.text.as_str())
    }

    #[test]
    fn a_problem_disappears_once_it_is_solved() {
        // The cable was pulled while nothing was going on.
        let (mut m, now) = (macs(&[(A, "MacBook")]), Instant::now());
        m.found(A, host("MacBook", true));
        m.gone(&fail(Problem::Lost), now);
        assert_eq!(text(&m), Some("The connection to MacBook broke. Check the cable."));
        m.gone(&fail(Problem::NoCable), now + S);
        assert!(m.notice().is_some(), "still true");
        m.found(A, host("MacBook", true));
        assert_eq!(text(&m), None, "the Mac is back");

        // Reconnecting took too long, but later the Mac comes back.
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Lost), now);
        m.tick(now + RECONNECT_FOR);
        assert!(m.notice().is_some());
        m.found(A, host("MacBook", true));
        assert_eq!(text(&m), None);

        // Another phone was using it.
        let mut m = macs(&[(A, "MacBook")]);
        m.found(A, HostInfo { busy: true, ..host("MacBook", true) });
        m.tap(&A, now);
        assert!(text(&m).unwrap().contains("another phone"));
        m.changed(host("MacBook", true));
        assert_eq!(text(&m), None);

        // The user disconnected, and later another Mac is there.
        let (mut m, now) = connected();
        m.stop(now);
        m.say("Disconnected.");
        m.found(A, host("MacBook", true));
        assert!(m.notice().is_some(), "the same connection, renewed");
        m.found(B, host("Other", true));
        assert_eq!(text(&m), None);

        // Different versions, until one of the apps was updated.
        let mut m = macs(&[]);
        m.gone(&fail(Problem::Other), now);
        m.gone(&fail(Problem::Other), now + S);
        assert_eq!(text(&m), Some("reason"));
        m.found(A, host("MacBook", false));
        assert_eq!(text(&m), None);
    }

    #[test]
    fn a_warning_stays_until_the_matter_is_settled() {
        let refused = || {
            let (mut m, now) = (macs(&[]), Instant::now());
            m.found(A, host("MacBook", false));
            m.tap(&A, now);
            m.trust_failed("The Mac did not allow this phone.", true, now);
            m.gone(&Ok(()), now);
            (m, now)
        };
        let (mut m, now) = refused();
        // Not by itself, not by a lesser message, and not by dismissing it.
        m.found(A, host("MacBook", false));
        m.gone(&fail(Problem::Lost), now + S);
        m.gone(&fail(Problem::NoCable), now + 2 * S);
        m.found(A, host("MacBook", false));
        m.tap(&B, now + 3 * S);
        m.say("Something harmless.");
        m.dismiss();
        assert_eq!(text(&m), Some("The Mac did not allow this phone."));
        // A new attempt, and trust, settle it.
        assert_eq!(m.tap(&A, now + 6 * S), Do::RequestTrust);
        assert_eq!(text(&m), None);

        for problem in [Problem::Insecure, Problem::Other] {
            let mut m = macs(&[]);
            m.gone(&fail(problem), now);
            m.found(A, host("MacBook", false));
            assert_eq!(m.notice().is_some(), problem == Problem::Insecure, "{problem:?}");
        }
        let (mut m, _) = refused();
        m.trusted.trust(A, "MacBook", Admission::random()).unwrap();
        m.trusted();
        assert_eq!(text(&m), None);
    }

    #[test]
    fn a_new_message_replaces_the_old_one() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.gone(&fail(Problem::Other), now);
        m.gone(&Err(Failure::new(Problem::Other, "another reason")), now);
        assert_eq!(text(&m), Some("another reason"));
        m.gone(&Err(Failure::new(Problem::Insecure, "not secure")), now);
        assert_eq!(text(&m), Some("not secure"));
    }

    #[test]
    fn a_dismissed_message_needs_a_new_event_to_come_back() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.gone(&fail(Problem::Other), now);
        m.dismiss();
        // The app tries again every second, with the same result.
        for i in 1..5 {
            m.gone(&fail(Problem::Other), now + i * S);
            assert_eq!(text(&m), None);
        }
        m.gone(&Err(Failure::new(Problem::Other, "another reason")), now);
        assert_eq!(text(&m), Some("another reason"));
        m.dismiss();
        m.found(A, host("MacBook", false));
        m.gone(&fail(Problem::Lost), now);
        m.gone(&Err(Failure::new(Problem::Other, "another reason")), now);
        assert_eq!(text(&m), Some("another reason"), "it worked in between");
    }

    #[test]
    fn a_complaint_can_be_taken_back() {
        let mut m = macs(&[]);
        m.complain("Could not save.");
        m.take_back("Something else.");
        assert_eq!(text(&m), Some("Could not save."));
        m.dismiss();
        m.complain("Could not save.");
        assert_eq!(text(&m), Some("Could not save."), "it failed again");
        m.take_back("Could not save.");
        assert_eq!(text(&m), None);
    }

    #[test]
    fn a_message_with_a_time_in_it_ends_with_that_time() {
        let (mut m, now) = (macs(&[]), Instant::now());
        m.found(A, host("MacBook", false));
        m.tap(&A, now);
        m.trust_failed("Refused.", true, now);
        m.tap(&A, now + S);
        assert!(text(&m).unwrap().contains("Try again in 5 seconds"), "{:?}", text(&m));
        let end = m.deadline().unwrap();
        assert!(end > now + 4 * S && end <= now + 6 * S);
        m.tick(end);
        assert_eq!(text(&m), None);
        assert_eq!(m.tap(&A, end), Do::RequestTrust);
    }

    #[test]
    fn a_mac_that_could_not_be_forgotten_for_good_is_not_reported_as_forgotten() {
        let mut m = macs(&[(A, "Air")]);
        m.forgotten(Some("Air".into()), Err(sidescreen_base::Error::new("it would be trusted again after a restart")));
        let n = m.notice().unwrap();
        assert_eq!((n.text.as_str(), n.kind), ("it would be trusted again after a restart", Kind::Security));
        m.dismiss();
        assert!(m.notice().is_some(), "and it stays");
        m.forget(&B);
        assert!(text(&m).unwrap().contains("after a restart"), "nothing to say about a Mac that was not trusted");
    }

    /// The phone says no more than it knows.
    #[test]
    fn what_is_missing_is_never_a_guess() {
        let all = [None, Some(false), Some(true)];
        for (debugging, power) in all.into_iter().flat_map(|d| all.map(|p| (d, p))) {
            let usb = Usb { debugging, power };
            assert_eq!(Missing::after(Problem::NoAnswer, usb), Missing::Answer, "the way to the Mac exists: {usb:?}");
            let missing = Missing::after(Problem::NoCable, usb);
            assert_eq!(missing == Missing::Debugging, debugging == Some(false), "{usb:?}");
            assert_eq!(missing == Missing::Cable, debugging != Some(false) && power == Some(false), "{usb:?}");
        }
        // These look the same to the phone: the Mac app is not open, adb is
        // missing on the Mac, or the question on the phone waits or was refused.
        let usb = Usb { debugging: Some(true), power: Some(true) };
        assert_eq!(Missing::after(Problem::NoCable, usb), Missing::Mac);
    }

    #[test]
    fn a_picture_too_large_is_tried_again_smaller_without_a_tap() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Picture), now);
        m.try_again(&A, "smaller", now);
        assert_eq!(m.phase(), Phase::Reconnecting);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Start);
    }

    #[test]
    fn once_nothing_is_left_nothing_more_is_asked_for() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Picture), now);
        m.give_up("nothing works");
        assert_eq!(m.phase(), Phase::List);
        assert_eq!(m.found(A, host("MacBook", true)), Do::Nothing);
        assert_eq!(m.notice().map(|n| n.text.as_str()), Some("nothing works"));
    }

    #[test]
    fn it_does_not_try_again_with_a_mac_that_is_gone() {
        let (mut m, now) = connected();
        m.gone(&fail(Problem::Picture), now);
        m.try_again(&B, "smaller", now);
        assert_eq!(m.phase(), Phase::List);
    }
}
