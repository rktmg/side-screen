//! Getting to know each other: the comparison number, both users' answers,
//! remembering, revoking, and programs that sit in the middle.

mod common;

use common::*;
use sidescreen_base::Result;
use sidescreen_protocol::VideoConfig;
use sidescreen_security::trust::Comparison;
use sidescreen_security::{Admission, Identity, PublicKey, TrustStore};
use sidescreen_session::approval::Question;
use sidescreen_session::client::{Connection, Event, Failure, Me, Problem, Remote, VideoSink};
use sidescreen_session::host::Security;
use sidescreen_video::Codec;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

struct NoVideo;
impl VideoSink for NoVideo {
    fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> { panic!("video without trust") }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> { panic!("video without trust") }
}

/// A phone running in the background.
struct Phone {
    key: PublicKey,
    trusted_there: bool,
    remote: Remote,
    events: Receiver<Event>,
    end: JoinHandle<Result<(), Failure>>,
}

fn phone(c: Connection) -> Phone {
    let (tx, events) = mpsc::channel();
    let (key, trusted_there, remote) = (c.key, c.host.trusted, c.remote.clone());
    let end = std::thread::spawn(move || c.run(&mut NoVideo, &mut |e| { let _ = tx.send(e); }));
    Phone { key, trusted_there, remote, events, end }
}

impl Phone {
    fn join(addr: SocketAddr, me: &Me) -> Self {
        phone(dial(addr, me).unwrap())
    }

    /// The next event other than news about the Mac.
    fn next(&self) -> Event {
        loop {
            match self.events.recv_timeout(Duration::from_secs(5)).expect("an event") {
                Event::Host(_) => {}
                e => return e,
            }
        }
    }

    fn number(&self) -> Comparison {
        self.remote.request_trust();
        match self.next() {
            Event::Number(n) => n,
            other => panic!("{other:?} instead of a number"),
        }
    }

    fn quiet_for(&self, ms: u64) -> bool {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while let Ok(e) = self.events.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            if !matches!(e, Event::Host(_)) {
                return false;
            }
        }
        true
    }
}

fn question(security: &Security) -> Question {
    eventually("a question on the Mac", || security.approvals.question().is_some());
    security.approvals.question().unwrap()
}

#[test]
fn both_screens_show_the_same_number_and_both_must_confirm() {
    // Whoever answers first, trust begins only with the second answer.
    for mac_first in [true, false] {
        let host = start_host(100);
        let me = stranger("Sita's phone");
        let p = Phone::join(host.addr, &me);
        assert!(!p.trusted_there);
        assert_eq!(p.key, host.security.identity.public());
        let number = p.number();
        let q = question(&host.security);
        assert_eq!((q.device.as_str(), q.number.as_str()), ("Sita's phone", number.number()));

        let mac = || host.security.approvals.answer(&q, true);
        let phone = || p.remote.confirm(&number);
        if mac_first { mac() } else { phone() }
        assert!(p.quiet_for(700), "one answer must not be enough");
        assert!(!host.security.trusted.is_trusted(&me.identity.public()));
        if mac_first { phone() } else { mac() }
        let Event::Trusted(admission) = p.next() else { panic!("not trusted") };
        eventually("the Mac trusts the phone", || host.security.trusted.is_trusted(&me.identity.public()));
        assert_eq!(host.security.trusted.list()[0].name, "Sita's phone");
        assert_eq!(host.security.trusted.list()[0].admission, admission, "both keep the same secret");
        assert_eq!(host.security.approvals.question(), None);
        p.remote.disconnect();
        p.end.join().unwrap().unwrap();

        // From now on nothing is asked.
        let c = dial(host.addr, &me).unwrap();
        assert!(c.host.trusted);
        c.remote.start();
        let remote = c.remote.clone();
        let count = AtomicUsize::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                eventually("pictures", || count.load(Ordering::Acquire) > 5);
                remote.disconnect();
            });
            c.run(&mut Sink::new(100, &count), &mut ignore).unwrap();
        });
        assert_eq!(host.security.approvals.question(), None);
    }
}

#[test]
fn streaming_can_begin_on_the_connection_that_established_trust() {
    let host = start_host(100);
    let c = dial(host.addr, &stranger("p")).unwrap();
    let remote = c.remote.clone();
    remote.request_trust();
    let count = AtomicUsize::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            host.security.approvals.answer(&question(&host.security), true);
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            remote.disconnect();
        });
        let (mut known, mut told) = (false, false);
        c.run(&mut Sink::new(100, &count), &mut |e| {
            match e {
                Event::Number(n) => remote.confirm(&n),
                Event::Trusted(_) => known = true,
                Event::Host(h) => told = h.trusted,
                _ => {}
            }
            if known && told {
                known = false;
                remote.start();
            }
        })
        .unwrap();
    });
}

#[test]
fn a_refusal_on_either_side_ends_it() {
    let host = start_host(100);
    let me = stranger("p");
    let p = Phone::join(host.addr, &me);
    p.remote.confirm(&p.number());
    host.security.approvals.answer(&question(&host.security), false);
    assert!(matches!(p.next(), Event::TrustFailed { why, attempted: true } if why.contains("did not allow")));
    p.end.join().unwrap().unwrap(); // the connection had its one attempt
    assert!(host.security.trusted.list().is_empty());

    // The next question has to wait, and the phone is told so.
    let p = Phone::join(host.addr, &me);
    p.remote.request_trust();
    assert!(matches!(p.next(), Event::TrustFailed { why, attempted: false } if why.contains("Try again in")));
    p.end.join().unwrap().unwrap();
    assert_eq!(host.security.approvals.question(), None);

    // Refused on the phone: the question disappears from the Mac.
    let host = start_host(100);
    let p = Phone::join(host.addr, &me);
    p.number();
    let q = question(&host.security);
    p.remote.disconnect();
    eventually("the question is withdrawn", || host.security.approvals.question().is_none());
    host.security.approvals.answer(&q, true); // too late
    p.end.join().unwrap().unwrap();
    assert!(host.security.trusted.list().is_empty());
}

#[test]
fn leaving_withdraws_the_question() {
    let host = start_host(100);
    let p = Phone::join(host.addr, &stranger("p"));
    p.number();
    question(&host.security);
    p.remote.disconnect();
    eventually("the question is withdrawn", || host.security.approvals.question().is_none());
}

#[test]
fn only_one_phone_can_ask_at_a_time() {
    let host = start_host(100);
    let a = Phone::join(host.addr, &stranger("a"));
    a.number();
    question(&host.security);
    let b = Phone::join(host.addr, &stranger("b"));
    b.remote.request_trust();
    assert!(matches!(b.next(), Event::TrustFailed { why, .. } if why.contains("another phone")));
    assert_eq!(question(&host.security).device, "a", "the question must not change under the user's hand");
}

/// A program between phone and Mac runs one handshake with each of them. It
/// can pass everything on, but the two screens then show different numbers.
#[test]
fn a_program_in_the_middle_is_exposed_by_the_numbers() {
    let mut same = 0;
    for _ in 0..20 {
        let mac = start_host(100);
        // The program poses as the Mac, using the genuine host code…
        let program = start_host(100);
        let victim = Phone::join(program.addr, &stranger("Sita's phone"));
        let on_phone = victim.number();
        // …and as the phone, under its name.
        let posing = Phone::join(mac.addr, &stranger("Sita's phone"));
        posing.number();
        let on_mac = question(&mac.security);
        assert_eq!(on_mac.device, "Sita's phone", "names prove nothing");
        assert_ne!(victim.key, mac.security.identity.public());
        same += usize::from(on_mac.number == on_phone.number());
    }
    assert!(same <= 1, "{same} of 20 numbers were equal");
}

/// A Mac (or a program posing as one) that waits for the phone's random value
/// before it chooses its own could make the numbers match by trying many. The
/// phone notices, because the choice was sealed beforehand.
#[test]
fn changing_the_random_value_afterwards_is_noticed() {
    use sidescreen_protocol::{json_payload, parse_json, read_frame, write_frame, DeviceInfo, Hello, HelloAck, HostInfo, MessageKind, PROTOCOL_VERSION};
    use sidescreen_security::{handshake, seal, trust::commitment, SealedReader, Secured};
    use std::io::Write;
    for honest in [true, false] {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let mac = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let mut hs = handshake(&Identity::generate(), false);
            let hello: Hello = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
            hs.read(&hello.handshake).unwrap();
            let ack = HelloAck { protocol_version: PROTOCOL_VERSION, accepted: true, message: String::new(), handshake: hs.write(&[]).unwrap() };
            write_frame(&mut s, MessageKind::HelloAck, &json_payload(&ack).unwrap()).unwrap();
            let info: DeviceInfo = parse_json(&hs.read(&read_frame(&mut s).unwrap().1).unwrap()).unwrap();
            assert_eq!(info.name, "p");
            let mut me = Secured::new(hs, false).unwrap();
            let mut send = |s: &mut std::net::TcpStream, kind, payload: &[u8]| {
                let mut frame = Vec::new();
                write_frame(&mut frame, kind, payload).unwrap();
                s.write_all(&seal(&mut me.keys.send, &frame).unwrap()).unwrap();
            };
            let host = HostInfo { name: "Mac".into(), trusted: false, busy: false, limits: false };
            send(&mut s, MessageKind::HostInfo, &json_payload(&host).unwrap());
            let mut reader = SealedReader::new();
            let mut receive = |s: &mut std::net::TcpStream, wanted| loop {
                let plain = reader.poll(s, &mut me.keys.recv).unwrap().unwrap();
                let (kind, payload) = read_frame(&mut plain.as_slice()).unwrap();
                if kind == wanted { return payload; }
            };
            receive(&mut s, MessageKind::TrustRequest);
            send(&mut s, MessageKind::TrustCommit, &commitment(&me.transcript, &[1; 32]));
            assert_eq!(receive(&mut s, MessageKind::TrustNonce).len(), 32);
            send(&mut s, MessageKind::TrustReveal, &if honest { [1; 32] } else { [2; 32] });
            std::thread::sleep(Duration::from_millis(300));
        });
        let p = Phone::join(addr, &stranger("p"));
        p.remote.request_trust();
        if honest {
            assert!(matches!(p.next(), Event::Number(_)));
        } else {
            let failure = p.end.join().unwrap().unwrap_err();
            assert!(failure.to_string().contains("not secure"), "{failure}");
            assert!(p.events.try_iter().all(|e| !matches!(e, Event::Number(_))), "no number may be shown");
        }
        mac.join().unwrap();
    }
}

/// Knowing a trusted phone's name or public key does not help.
#[test]
fn trust_belongs_to_the_key_not_to_the_name() {
    let host = start_host(100);
    trusted(&host.security, "Sita's phone");
    assert!(!Phone::join(host.addr, &stranger("Sita's phone")).trusted_there);
}

#[test]
fn a_revoked_phone_is_disconnected_at_once_and_must_ask_again() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let other = trusted(&host.security, "other");
    let key = me.identity.public();
    let c = dial_and_start(host.addr, &me);
    let remote = c.remote.clone();
    let count = AtomicUsize::new(0);
    let failure = std::thread::scope(|s| {
        s.spawn(|| {
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            // Revoking another phone does not disturb this one.
            host.security.revoke(&other.identity.public(), &host.active).unwrap();
            let before = count.load(Ordering::Acquire);
            eventually("more pictures", || count.load(Ordering::Acquire) > before + 5);
            host.security.revoke(&key, &host.active).unwrap();
            // Ends the test if revoking did not end the connection.
            std::thread::sleep(Duration::from_secs(2));
            remote.disconnect();
        });
        c.run(&mut Sink::new(100, &count), &mut ignore).unwrap_err()
    });
    assert_eq!(failure.problem, Problem::Lost);
    wait_idle(&host);

    // Asking for the screen anyway gets nothing.
    let p = Phone::join(host.addr, &me);
    assert!(!p.trusted_there);
    p.remote.start();
    assert!(p.quiet_for(500));
    assert_eq!(host.active.name(), None);
}

/// Trust can also be taken away in the file, for example by deleting it.
#[test]
fn a_running_picture_ends_when_the_list_of_trusted_phones_is_deleted() {
    let dir = std::env::temp_dir().join(format!("sidescreen-deleted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let identity = Identity::generate();
    let trusted_phones = TrustStore::open(&dir.join("trusted.json"), &identity);
    let host = start_host_with(Security::new(identity, trusted_phones));
    let me = trusted(&host.security, "p");
    let c = dial_and_start(host.addr, &me);
    let remote = c.remote.clone();
    let count = AtomicUsize::new(0);
    let failure = std::thread::scope(|s| {
        s.spawn(|| {
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            std::fs::remove_file(dir.join("trusted.json")).unwrap();
            std::thread::sleep(Duration::from_secs(4));
            remote.disconnect(); // ends the test if nothing happened
        });
        c.run(&mut Sink::new(100, &count), &mut ignore)
    });
    assert!(failure.unwrap_err().to_string().contains("no longer trusts"));
    assert!(!dial(host.addr, &me).unwrap().host.trusted);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Quitting the Mac app is an ending, not a broken cable.
#[test]
fn the_mac_can_end_the_connection_properly() {
    let host = start_host(100);
    let c = dial_and_start(host.addr, &trusted(&host.security, "p"));
    let count = AtomicUsize::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            host.active.end();
        });
        c.run(&mut Sink::new(100, &count), &mut ignore).unwrap();
    });
    wait_idle(&host);
}

/// A phone that waits in the list learns immediately that trust is gone.
#[test]
fn a_waiting_phone_hears_about_changes() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let p = Phone::join(host.addr, &me);
    host.security.revoke(&me.identity.public(), &host.active).unwrap();
    let Event::Host(h) = p.events.recv_timeout(Duration::from_secs(2)).unwrap() else { panic!() };
    assert!(!h.trusted && h.name == "Test Mac");
    p.remote.start();
    assert!(p.quiet_for(400));
    assert_eq!(host.active.name(), None);
}

#[test]
fn trust_survives_restarting_the_mac_app() {
    let dir = std::env::temp_dir().join(format!("sidescreen-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let open = || {
        let identity = Identity::load_or_create(&dir.join("identity.json")).unwrap();
        let trusted = TrustStore::open(&dir.join("trusted.json"), &identity);
        Security::new(identity, trusted)
    };
    let me = stranger("p");
    let first = open();
    first.trusted.trust(me.identity.public(), "p", Admission::random()).unwrap();
    let again = open();
    assert_eq!(first.identity.public(), again.identity.public());
    let host = start_host_with(again);
    let c = dial(host.addr, &me).unwrap();
    assert!(c.host.trusted && c.key == first.identity.public());
    std::fs::remove_dir_all(dir).unwrap();
}

fn start_host_with(security: Security) -> Host {
    start_host_secured(100, Arc::new(security))
}
