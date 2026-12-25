//! What a device can make the other side do before the user trusts it: little,
//! no matter how much it sends.

mod common;

use common::*;
use sidescreen_protocol::{json_payload, HostInfo, MessageKind as Kind, TrustAnswer};
use sidescreen_session::client::Event;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

/// Send without ever reading an answer, until the other side hangs up. Returns
/// how many messages it took.
fn send_until_closed(p: &mut ByHand, kind: Kind, payload: &[u8]) -> usize {
    p.stream.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    let begin = Instant::now();
    for n in 0.. {
        let wire = p.sealed(kind, payload);
        if p.stream.write_all(&wire).is_err() || begin.elapsed() > Duration::from_secs(4) {
            return n;
        }
    }
    unreachable!()
}

#[test]
fn a_device_that_sends_too_much_before_streaming_is_disconnected() {
    let host = start_host(100);
    // Strangers and trusted phones alike: the genuine app sends one message in
    // two seconds.
    for me in [stranger("s"), trusted(&host.security, "p")] {
        for (kind, payload) in [(Kind::Ping, &[][..]), (Kind::Pong, &[]), (Kind::StartStream, &[])] {
            if kind == Kind::StartStream && host.security.trusted.is_trusted(&me.identity.public()) {
                continue; // that is a different matter
            }
            let mut p = ByHand::phone(host.addr, &me);
            let begin = Instant::now();
            send_until_closed(&mut p, kind, payload);
            assert!(begin.elapsed() < Duration::from_secs(2), "{kind:?}: goes on for {:?}", begin.elapsed());
        }
    }
    // The genuine app is not affected.
    let c = dial(host.addr, &trusted(&host.security, "q")).unwrap();
    assert!(c.host.trusted);
}

#[test]
fn every_message_has_its_size() {
    let host = start_host(100);
    let long = json_payload(&TrustAnswer::no(&"x".repeat(900))).unwrap();
    let wrong: [(Kind, &[u8]); 9] = [
        (Kind::Ping, &[1; 65]),
        (Kind::Pong, &[1; 65]),
        (Kind::TrustRequest, &[1]),
        (Kind::TrustNonce, &[1; 31]),
        (Kind::TrustNonce, &[1; 33]),
        (Kind::TrustAnswer, &long),
        (Kind::StartStream, &[1]),
        (Kind::Goodbye, &[1]),
        (Kind::VideoFrame, &[1; 100]),
    ];
    for (kind, payload) in wrong {
        let mut p = ByHand::phone(host.addr, &stranger("s"));
        // So that a nonce of the right size would be in order.
        if kind == Kind::TrustNonce && host.security.approvals.question().is_none() {
            p.send(Kind::TrustRequest, &[]);
        }
        p.send(kind, payload);
        p.until_end();
    }
    // Nothing of a message is kept if its size is not allowed.
    let mut p = ByHand::phone(host.addr, &stranger("s"));
    p.stream.write_all(&2048u32.to_be_bytes()).unwrap();
    let begin = Instant::now();
    p.until_end();
    assert!(begin.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_mac_that_sends_too_much_is_left() {
    for kind in [Kind::HostInfo, Kind::Ping] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let mac = std::thread::spawn(move || {
            let mut mac = ByHand::mac(&l);
            for i in 0..5000 {
                let host = HostInfo { name: format!("Mac {i}"), trusted: false, busy: false, limits: false };
                let payload = if kind == Kind::HostInfo { json_payload(&host).unwrap() } else { Vec::new() };
                let wire = mac.sealed(kind, &payload);
                if mac.stream.write_all(&wire).is_err() { return; }
            }
            std::thread::sleep(Duration::from_secs(3));
        });
        let c = dial(addr, &stranger("p")).unwrap();
        let mut changes = 0;
        let count = AtomicUsize::new(0);
        let end = c.run(&mut Sink::new(0, &count), &mut |e| changes += usize::from(matches!(e, Event::Host(_))));
        assert!(end.unwrap_err().to_string().contains("not secure"), "{kind:?}");
        assert!(changes < 100, "{changes} changes reached the app");
        mac.join().unwrap();
    }
}
