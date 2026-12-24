//! The comparison number is only worth something if there is exactly one per
//! connection, asked for by the user. Whatever arrives twice, out of turn or
//! without having been asked for ends the connection.

mod common;

use common::*;
use sidescreen_protocol::{json_payload, parse_json, MessageKind as Kind, TrustAnswer};
use sidescreen_security::trust::{commitment, Comparison, Side};
use sidescreen_session::client::{Connection, Event, Failure};
use std::net::TcpListener;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::thread::JoinHandle;

/// The real phone code, connected to a Mac that is operated by hand.
struct Phone {
    remote: sidescreen_session::client::Remote,
    events: mpsc::Receiver<Event>,
    end: JoinHandle<Result<(), Failure>>,
}

fn phone_and_mac() -> (Phone, ByHand) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let mac = std::thread::spawn(move || ByHand::mac(&l));
    let c: Connection = dial(addr, &stranger("p")).unwrap();
    let (tx, events) = mpsc::channel();
    let remote = c.remote.clone();
    let end = std::thread::spawn(move || {
        let count = AtomicUsize::new(0);
        c.run(&mut Sink::new(0, &count), &mut |e| { let _ = tx.send(e); })
    });
    (Phone { remote, events, end }, mac.join().unwrap())
}

impl Phone {
    /// It must have hung up because of a breach, having shown `numbers`
    /// numbers and trusted nobody.
    fn refused(self, what: &str, numbers: usize) {
        let failure = self.end.join().unwrap().expect_err(what);
        assert!(failure.to_string().contains("not secure"), "{what}: {failure}");
        let events: Vec<_> = self.events.try_iter().collect();
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Number(_))).count(), numbers, "{what}: {events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::Trusted(_))), "{what}");
    }
}

#[test]
fn a_commitment_that_was_not_asked_for_ends_the_connection() {
    let (phone, mut mac) = phone_and_mac();
    let c = commitment(&mac.secured.transcript, &[1; 32]);
    mac.send(Kind::TrustCommit, &c);
    assert!(!mac.until_end().contains(&Kind::TrustNonce), "nothing may be answered");
    phone.refused("unsolicited commitment", 0);
}

#[test]
fn the_phone_accepts_one_commitment_per_connection() {
    // A second one: at once, and while the number is on the screen.
    for shown in [false, true] {
        let (phone, mut mac) = phone_and_mac();
        phone.remote.request_trust();
        mac.wait_for(Kind::TrustRequest);
        let c = commitment(&mac.secured.transcript, &[1; 32]);
        mac.send(Kind::TrustCommit, &c);
        mac.wait_for(Kind::TrustNonce);
        if shown {
            mac.send(Kind::TrustReveal, &[1; 32]);
        }
        mac.send(Kind::TrustCommit, &c);
        assert!(!mac.until_end().contains(&Kind::TrustNonce), "a second nonce");
        phone.refused("second commitment", usize::from(shown));
    }
}

#[test]
fn the_mac_accepts_one_request_per_connection() {
    for shown in [false, true] {
        let host = start_host(100);
        let mut phone = ByHand::phone(host.addr, &stranger("p"));
        phone.send(Kind::TrustRequest, &[]);
        phone.wait_for(Kind::TrustCommit);
        if shown {
            phone.send(Kind::TrustNonce, &[1; 32]);
            phone.wait_for(Kind::TrustReveal);
        }
        phone.send(Kind::TrustRequest, &[]);
        assert!(!phone.until_end().contains(&Kind::TrustCommit), "a second commitment");
        eventually("the question is gone", || host.security.approvals.question().is_none());
    }
}

impl ByHand {
    /// As a Mac: take part up to the number. The nonce is always the same.
    fn show_number(&mut self) -> Comparison {
        self.wait_for(Kind::TrustRequest);
        let c = commitment(&self.secured.transcript, &[1; 32]);
        self.send(Kind::TrustCommit, &c);
        let theirs = self.wait_for(Kind::TrustNonce).try_into().unwrap();
        self.send(Kind::TrustReveal, &[1; 32]);
        Comparison::new(&self.secured.transcript, &[1; 32], &theirs)
    }

    /// As a phone, likewise.
    fn ask_for_number(&mut self) -> Comparison {
        self.send(Kind::TrustRequest, &[]);
        self.wait_for(Kind::TrustCommit);
        self.send(Kind::TrustNonce, &[1; 32]);
        let theirs = self.wait_for(Kind::TrustReveal).try_into().unwrap();
        Comparison::new(&self.secured.transcript, &theirs, &[1; 32])
    }

    fn answer(&mut self, a: &TrustAnswer) {
        self.send(Kind::TrustAnswer, &json_payload(a).unwrap());
    }
}

/// Everything else the Mac could send at the wrong moment.
#[test]
fn whatever_is_out_of_turn_ends_the_connection_on_the_phone() {
    type Breach = fn(&mut ByHand);
    let yes = |m: &mut ByHand| m.answer(&TrustAnswer::yes(&[0; 32]));
    let before: [(&str, Breach); 3] = [
        ("reveal", |m| m.send(Kind::TrustReveal, &[1; 32])),
        ("confirmation", yes),
        ("refusal", |m| m.answer(&TrustAnswer::no("No."))),
    ];
    for (what, breach) in before {
        let (phone, mut mac) = phone_and_mac();
        breach(&mut mac);
        phone.refused(&format!("{what} without a request"), 0);
    }
    for (what, breach) in &before[..2] {
        let (phone, mut mac) = phone_and_mac();
        phone.remote.request_trust();
        mac.wait_for(Kind::TrustRequest);
        breach(&mut mac);
        phone.refused(&format!("{what} before the commitment"), 0);
    }
    // Between the commitment and the nonce.
    let (phone, mut mac) = phone_and_mac();
    phone.remote.request_trust();
    mac.wait_for(Kind::TrustRequest);
    let c = commitment(&mac.secured.transcript, &[1; 32]);
    mac.send(Kind::TrustCommit, &c);
    yes(&mut mac);
    phone.refused("confirmation before the number", 0);
    // With the number on the screen.
    for (what, breach) in &before[..2] {
        let (phone, mut mac) = phone_and_mac();
        phone.remote.request_trust();
        mac.show_number();
        breach(&mut mac);
        phone.refused(&format!("wrong or second {what}"), 1);
    }
}

/// The user looks at one number. Another one must neither replace it nor be
/// confirmed in its place, before or after they press the button.
#[test]
fn the_phone_accepts_only_the_confirmation_of_the_number_it_shows() {
    for user_confirmed in [false, true] {
        let wrong: [(&str, fn(&Comparison, &ByHand) -> TrustAnswer); 4] = [
            ("another nonce", |_, m| {
                TrustAnswer::yes(Comparison::new(&m.secured.transcript, &[1; 32], &[8; 32]).confirmation(Side::Mac))
            }),
            ("another handshake", |_, _| TrustAnswer::yes(Comparison::new(&[7; 32], &[1; 32], &[8; 32]).confirmation(Side::Mac))),
            ("the phone's own", |c, _| TrustAnswer::yes(c.confirmation(Side::Phone))),
            ("none at all", |_, _| TrustAnswer { accepted: true, message: String::new(), confirmation: Vec::new() }),
        ];
        for (what, answer) in wrong {
            let (phone, mut mac) = phone_and_mac();
            phone.remote.request_trust();
            let c = mac.show_number();
            let Event::Number(shown) = phone.events.recv().unwrap() else { panic!() };
            assert_eq!(shown, c);
            if user_confirmed {
                phone.remote.confirm(&shown);
                let proof: TrustAnswer = parse_json(&mac.wait_for(Kind::TrustAnswer)).unwrap();
                assert!(proof.accepted && c.is_confirmation(Side::Phone, &proof.confirmation));
            }
            let a = answer(&c, &mac);
            mac.answer(&a);
            phone.refused(what, 0); // the number was taken from the channel above
        }
    }
}

#[test]
fn a_new_commitment_after_the_user_confirmed_changes_nothing() {
    let (phone, mut mac) = phone_and_mac();
    phone.remote.request_trust();
    let c = mac.show_number();
    let Event::Number(shown) = phone.events.recv().unwrap() else { panic!() };
    phone.remote.confirm(&shown);
    mac.wait_for(Kind::TrustAnswer);
    let again = commitment(&mac.secured.transcript, &[1; 32]);
    mac.send(Kind::TrustCommit, &again);
    mac.answer(&TrustAnswer::yes(c.confirmation(Side::Mac)));
    phone.refused("a commitment after the user's answer", 0);
}

/// The app can only confirm what this connection has put on the screen, once.
#[test]
fn the_app_cannot_confirm_another_number_or_ask_twice() {
    let (phone, mut mac) = phone_and_mac();
    let other = Comparison::new(&[7; 32], &[1; 32], &[8; 32]);
    phone.remote.confirm(&other); // nothing is shown yet
    phone.remote.request_trust();
    phone.remote.request_trust();
    let c = mac.show_number();
    let Event::Number(shown) = phone.events.recv().unwrap() else { panic!() };
    phone.remote.confirm(&other);
    phone.remote.request_trust();
    phone.remote.confirm(&shown);
    phone.remote.confirm(&shown);
    phone.remote.disconnect();
    let mut answers = 0;
    while let Some((kind, payload)) = mac.next() {
        assert_ne!(kind, Kind::TrustRequest);
        if kind == Kind::TrustAnswer {
            let a: TrustAnswer = parse_json(&payload).unwrap();
            assert!(c.is_confirmation(Side::Phone, &a.confirmation));
            answers += 1;
        }
    }
    assert_eq!(answers, 1);
}

#[test]
fn whatever_is_out_of_turn_ends_the_connection_on_the_mac() {
    type Breach = fn(&mut ByHand);
    let breaches: [(&str, Breach); 3] = [
        ("nonce", |p| p.send(Kind::TrustNonce, &[1; 32])),
        ("confirmation", |p| p.answer(&TrustAnswer::yes(&[0; 32]))),
        ("request", |p| p.send(Kind::TrustRequest, &[])),
    ];
    for (what, breach) in breaches {
        for stage in ["at first", "after the commitment", "with the number shown"] {
            // In these places the message is the right one.
            if matches!((what, stage), ("request", "at first") | ("nonce", "after the commitment")) {
                continue;
            }
            let host = start_host(100);
            let me = stranger("p");
            let mut phone = ByHand::phone(host.addr, &me);
            match stage {
                "at first" => {}
                "after the commitment" => {
                    phone.send(Kind::TrustRequest, &[]);
                    phone.wait_for(Kind::TrustCommit);
                }
                _ => {
                    phone.ask_for_number();
                    question(&host);
                }
            }
            breach(&mut phone);
            let rest = phone.until_end();
            assert!(!rest.contains(&Kind::TrustCommit) && !rest.contains(&Kind::TrustReveal), "{what} {stage}: {rest:?}");
            eventually("the question is gone", || host.security.approvals.question().is_none());
            assert!(host.security.trusted.list().is_empty(), "{what} {stage}");
        }
    }
}

fn question(host: &Host) -> sidescreen_session::approval::Question {
    eventually("a question", || host.security.approvals.question().is_some());
    host.security.approvals.question().unwrap()
}

/// The Mac's user has clicked Allow. That is worth nothing with a phone that
/// confirms something else.
#[test]
fn the_mac_accepts_only_the_confirmation_of_the_number_it_shows() {
    let wrong: [(&str, fn(&Comparison, &ByHand) -> Vec<u8>); 4] = [
        ("another nonce", |_, p| Comparison::new(&p.secured.transcript, &[8; 32], &[1; 32]).confirmation(Side::Phone).to_vec()),
        ("another handshake", |_, _| Comparison::new(&[7; 32], &[8; 32], &[1; 32]).confirmation(Side::Phone).to_vec()),
        ("the Mac's own", |c, _| c.confirmation(Side::Mac).to_vec()),
        ("none at all", |_, _| Vec::new()),
    ];
    for (what, confirmation) in wrong {
        let host = start_host(100);
        let mut phone = ByHand::phone(host.addr, &stranger("p"));
        let c = phone.ask_for_number();
        let q = question(&host);
        assert_eq!(q.number, c.number());
        host.security.approvals.answer(&q, true);
        let mac: TrustAnswer = parse_json(&phone.wait_for(Kind::TrustAnswer)).unwrap();
        assert!(mac.accepted && c.is_confirmation(Side::Mac, &mac.confirmation));
        let confirmation = confirmation(&c, &phone);
        phone.answer(&TrustAnswer { accepted: true, message: String::new(), confirmation });
        phone.until_end();
        assert!(host.security.trusted.list().is_empty(), "{what}");
    }
}

/// What was recorded on one connection is worth nothing on the next, not even
/// with the same keys on both sides.
#[test]
fn a_confirmation_cannot_be_replayed_on_another_connection() {
    let host = start_host(100);
    let me = stranger("p");
    let mut phone = ByHand::phone(host.addr, &me);
    let old = phone.ask_for_number();
    host.security.approvals.answer(&question(&host), true);
    phone.answer(&TrustAnswer::yes(old.confirmation(Side::Phone)));
    eventually("trust", || host.security.trusted.is_trusted(&me.identity.public()));
    host.security.revoke(&me.identity.public(), &host.active).unwrap();
    drop(phone);

    let mut phone = ByHand::phone(host.addr, &me);
    let new = phone.ask_for_number();
    assert_ne!(old, new);
    host.security.approvals.answer(&question(&host), true);
    phone.answer(&TrustAnswer::yes(old.confirmation(Side::Phone)));
    phone.until_end();
    assert!(host.security.trusted.list().is_empty());
}

/// Success makes the limits start anew, but not on the same connection.
#[test]
fn a_connection_that_led_to_trust_has_had_its_attempt() {
    for breach in [Kind::TrustRequest, Kind::TrustNonce, Kind::TrustAnswer] {
        let host = start_host(100);
        let me = stranger("p");
        let mut phone = ByHand::phone(host.addr, &me);
        let c = phone.ask_for_number();
        host.security.approvals.answer(&question(&host), true);
        let yes = json_payload(&TrustAnswer::yes(c.confirmation(Side::Phone))).unwrap();
        phone.send(Kind::TrustAnswer, &yes);
        eventually("trust", || host.security.trusted.is_trusted(&me.identity.public()));
        phone.wait_for(Kind::TrustAnswer);
        match breach {
            Kind::TrustAnswer => phone.send(breach, &yes),
            Kind::TrustNonce => phone.send(breach, &[1; 32]),
            _ => phone.send(breach, &[]),
        }
        let rest = phone.until_end();
        assert!(!rest.contains(&Kind::TrustCommit) && !rest.contains(&Kind::TrustReveal), "{breach:?}: {rest:?}");
    }
}

/// The same bytes again on the same connection.
#[test]
fn a_replayed_sealed_message_ends_the_connection() {
    let host = start_host(100);
    let mut phone = ByHand::phone(host.addr, &stranger("p"));
    let wire = phone.sealed(Kind::Ping, &[]);
    for _ in 0..2 {
        let _ = std::io::Write::write_all(&mut phone.stream, &wire);
    }
    phone.until_end();
}

/// Trust is settled before streaming; nothing about it may arrive later.
#[test]
fn trust_messages_while_streaming_end_the_connection() {
    for kind in [Kind::TrustRequest, Kind::TrustNonce, Kind::TrustAnswer] {
        let host = start_host(100);
        let mut phone = ByHand::phone(host.addr, &trusted(&host.security, "p"));
        phone.send(Kind::StartStream, &[]);
        eventually("streaming", || host.active.name().is_some());
        phone.send(kind, &[1; 32]);
        phone.until_end();
        wait_idle(&host);
        assert_eq!(host.security.approvals.question(), None);
    }
}

/// However an attempt ends, the next one has to wait: from any device, since
/// new keys and names cost nothing.
#[test]
fn every_failed_attempt_makes_the_next_one_wait() {
    type End = fn(&Host, ByHand);
    let ends: [(&str, End); 6] = [
        ("left after the commitment", |_, mut p| {
            p.send(Kind::TrustRequest, &[]);
            p.wait_for(Kind::TrustCommit);
        }),
        ("left with the number shown", |_, mut p| { p.ask_for_number(); }),
        ("withdrawn", |_, mut p| {
            p.ask_for_number();
            p.answer(&TrustAnswer::no(""));
            p.until_end();
        }),
        ("refused", |h, mut p| {
            p.ask_for_number();
            h.security.approvals.answer(&question(h), false);
            p.until_end();
        }),
        ("allowed on the Mac only", |h, mut p| {
            p.ask_for_number();
            h.security.approvals.answer(&question(h), true);
            p.wait_for(Kind::TrustAnswer);
        }),
        ("a breach", |_, mut p| {
            p.ask_for_number();
            p.send(Kind::TrustRequest, &[]);
            p.until_end();
        }),
    ];
    for (what, end) in ends {
        let host = start_host(100);
        end(&host, ByHand::phone(host.addr, &stranger("p")));
        std::thread::sleep(std::time::Duration::from_millis(400));
        let mut next = ByHand::phone(host.addr, &stranger("q"));
        next.send(Kind::TrustRequest, &[]);
        let a: TrustAnswer = parse_json(&next.wait_for(Kind::TrustAnswer)).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(!a.accepted && a.message.contains("Try again in"), "{what}: {}", a.message);
        next.until_end();
        assert!(host.security.trusted.list().is_empty(), "{what}");
    }
}

/// An unknown device that says nothing after the commitment cannot keep others
/// from asking, and it counts as a failed attempt.
#[test]
fn a_silent_phone_loses_its_attempt() {
    let host = start_host(100);
    let mut silent = ByHand::phone(host.addr, &stranger("p"));
    silent.send(Kind::TrustRequest, &[]);
    silent.wait_for(Kind::TrustCommit);
    let begin = std::time::Instant::now();
    // Stay in touch, so that only the time limit can end it.
    let mut again = 0;
    while begin.elapsed().as_secs() < 14 && again < 14 {
        silent.send(Kind::Ping, &[]);
        if silent.next().is_none() { break; }
        std::thread::sleep(std::time::Duration::from_secs(1));
        again += 1;
    }
    assert!((9..13).contains(&begin.elapsed().as_secs()), "{:?}", begin.elapsed());
}

/// Takes over a minute, so it runs only on request (`--ignored`).
#[test]
#[ignore]
fn a_number_nobody_confirms_expires_on_both_sides_and_counts_as_a_failure() {
    // The genuine Mac code with a silent phone…
    let host = start_host(100);
    let mut silent = ByHand::phone(host.addr, &stranger("p"));
    silent.ask_for_number();
    // …and the genuine phone code with a silent Mac.
    let (phone, mut mac) = phone_and_mac();
    phone.remote.request_trust();
    mac.show_number();
    let begin = std::time::Instant::now();
    let refusal = loop {
        silent.send(Kind::Ping, &[]);
        mac.send(Kind::Ping, &[]);
        match silent.next().expect("a refusal first") {
            (Kind::TrustAnswer, a) => break parse_json::<TrustAnswer>(&a).unwrap(),
            _ => std::thread::sleep(std::time::Duration::from_secs(1)),
        }
    };
    assert!((59..64).contains(&begin.elapsed().as_secs()), "{:?}", begin.elapsed());
    assert!(!refusal.accepted && refusal.message.contains("in time"));
    silent.until_end();
    assert_eq!(host.security.approvals.question(), None);
    let mut next = ByHand::phone(host.addr, &stranger("q"));
    next.send(Kind::TrustRequest, &[]);
    assert!(next.until_end().contains(&Kind::TrustAnswer));

    phone.end.join().unwrap().unwrap();
    let last = phone.events.try_iter().last().unwrap();
    assert!(matches!(last, Event::TrustFailed { attempted: true, .. }), "{last:?}");
}
