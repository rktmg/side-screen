//! What a connection may claim before the handshake has proven it: nothing that
//! costs a trusted phone anything, and nothing that is believed.

mod common;

use common::*;
use sidescreen_protocol::{json_payload, parse_json, read_frame, write_frame, DeviceInfo, Hello, HelloAck, MessageKind as Kind, PROTOCOL_VERSION};
use sidescreen_security::{handshake, Identity};
use sidescreen_session::client::Me;
use sidescreen_session::host::{MAX_PER_PHONE, MAX_STRANGERS};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A first message as this phone's app sends it, with valid passes. Any program
/// that takes the Mac's port on the phone can collect such messages.
fn first_message(me: &Me) -> Vec<u8> {
    greeting(me, handshake(&me.identity, true).write(&[]).unwrap())
}

fn greeting(me: &Me, first: Vec<u8>) -> Vec<u8> {
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        app_version: "t".into(),
        passes: me.trusted.passes(&first).concat(),
        handshake: first,
    };
    let mut wire = Vec::new();
    write_frame(&mut wire, Kind::Hello, &json_payload(&hello).unwrap()).unwrap();
    wire
}

/// Sends it and leaves it at that, as somebody without the private key must.
fn copied(addr: SocketAddr, message: &[u8]) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(message).unwrap();
    s
}

/// Copied first messages, all with passes that were never used, must not cost the
/// phone a connection that it has proven to be its own.
#[test]
fn copied_first_messages_do_not_push_out_the_genuine_phone() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let c = dial(host.addr, &me).unwrap(); // waits in the list
    let copies: Vec<_> = (0..5 * MAX_PER_PHONE).map(|_| copied(host.addr, &first_message(&me))).collect();
    std::thread::sleep(Duration::from_millis(500));
    // The user taps the Mac now.
    c.remote.start();
    let (remote, count) = (c.remote.clone(), AtomicUsize::new(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(800));
            remote.disconnect();
        });
        c.run(&mut Sink::new(100, &count), &mut ignore).expect("the connection was closed");
    });
    assert!(count.load(Ordering::Acquire) > 5);
    // And it can come back while the copies are still open.
    assert!(dial(host.addr, &me).unwrap().host.trusted);
    drop(copies);
}

/// The same if the phone uses all the places it has.
#[test]
fn an_unproven_first_message_never_takes_a_proven_connections_place() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let mine: Vec<_> = (0..MAX_PER_PHONE).map(|_| dial(host.addr, &me).unwrap()).collect();
    let _copies: Vec<_> = (0..MAX_PER_PHONE).map(|_| copied(host.addr, &first_message(&me))).collect();
    std::thread::sleep(Duration::from_millis(500));
    let ends: Vec<_> = mine.into_iter().map(|c| std::thread::spawn(move || {
        let remote = c.remote.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(700)); remote.disconnect(); });
        c.run(&mut Sink::new(0, &AtomicUsize::new(0)), &mut ignore).is_ok()
    })).collect();
    let left = ends.into_iter().filter_map(|t| t.join().unwrap().then_some(())).count();
    assert_eq!(left, MAX_PER_PHONE, "proven connections were closed for unproven ones");
}

/// Somebody who has got hold of the secret for the passes, but not of the key.
#[test]
fn a_valid_pass_does_not_make_a_stranger_trusted() {
    let host = start_host(100);
    let phone = trusted(&host.security, "Sita's phone");
    // Another identity with the phone's name and its passes.
    let thief = || Me { identity: Identity::generate(), name: phone.name.clone(), app_version: "t".into(), trusted: phone.trusted.clone() };
    let mut inside = Vec::new();
    for _ in 0..MAX_STRANGERS {
        let c = dial(host.addr, &thief()).unwrap();
        assert!(!c.host.trusted);
        inside.push(c);
    }
    // They fill the strangers' places, like anybody else, and no others.
    assert!(dial(host.addr, &thief()).is_err());
    assert!(dial(host.addr, &phone).unwrap().host.trusted);
    // The screen is not for them.
    let c = inside.pop().unwrap();
    c.remote.start();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!((host.active.name(), host.produced.load(Ordering::Acquire)), (None, 0));
}

/// Everything the phone has sent in an earlier handshake, once more.
#[test]
fn a_recorded_handshake_proves_nothing() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    // The genuine handshake, recorded.
    let mut hs = handshake(&me.identity, true);
    let first = greeting(&me, hs.write(&[]).unwrap());
    let mut s = copied(host.addr, &first);
    let ack: HelloAck = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
    hs.read(&ack.handshake).unwrap();
    let info = DeviceInfo { name: "p".into(), app_version: "t".into() };
    let last = hs.write(&json_payload(&info).unwrap()).unwrap();
    let mut third = Vec::new();
    write_frame(&mut third, Kind::Handshake, &last).unwrap();
    s.write_all(&third).unwrap();
    // It was genuine: the Mac has something to say to it.
    let mut length = [0; 4];
    std::io::Read::read_exact(&mut s, &mut length).unwrap();

    let before = host.active.name();
    for _ in 0..3 {
        let mut again = copied(host.addr, &first);
        again.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ack: HelloAck = parse_json(&read_frame(&mut again).unwrap().1).unwrap();
        assert!(ack.accepted); // so far anybody gets
        again.write_all(&third).unwrap();
        assert!(std::io::Read::read(&mut again, &mut [0; 1]).map_or(true, |n| n == 0), "an answer to a replay");
    }
    assert_eq!(host.active.name(), before);
}

/// Passes that do not have exactly the genuine form end the connection.
#[test]
fn malformed_greetings_are_refused() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let first = handshake(&me.identity, true).write(&[]).unwrap();
    let passes = me.trusted.passes(&first).concat();
    let cases: [(&str, Vec<u8>, Vec<u8>); 7] = [
        ("no passes", first.clone(), Vec::new()),
        ("a pass too many", first.clone(), [&passes[..], &[0; 32]].concat()),
        ("a pass too few", first.clone(), passes[32..].to_vec()),
        ("half a pass", first.clone(), passes[..40].to_vec()),
        ("one byte less", first.clone(), passes[..passes.len() - 1].to_vec()),
        ("a longer first message", [&first[..], &[0]].concat(), passes.clone()),
        ("an empty first message", Vec::new(), passes.clone()),
    ];
    for (what, handshake, passes) in cases {
        let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), handshake, passes };
        let mut wire = Vec::new();
        write_frame(&mut wire, Kind::Hello, &json_payload(&hello).unwrap()).unwrap();
        let mut s = copied(host.addr, &wire);
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert!(read_frame(&mut s).is_err(), "{what} got an answer");
    }
}
