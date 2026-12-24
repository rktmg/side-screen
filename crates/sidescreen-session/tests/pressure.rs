//! Any program on the Mac or the phone can connect to SideScreen's port. No
//! number of such connections may keep a trusted phone out.

mod common;

use common::*;
use sidescreen_protocol::{json_payload, write_frame, Hello, MessageKind, PROTOCOL_VERSION};
use sidescreen_security::{handshake, Identity};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Connects and says nothing.
fn idle(addr: SocketAddr) -> Option<TcpStream> {
    TcpStream::connect(addr).ok()
}

/// Begins a proper handshake and leaves it at that.
fn halfway(addr: SocketAddr) -> Option<TcpStream> {
    let mut s = TcpStream::connect(addr).ok()?;
    // Always the same one: that costs the sender nothing, but the Mac a lot.
    static FIRST: std::sync::LazyLock<Vec<u8>> =
        std::sync::LazyLock::new(|| handshake(&Identity::generate(), true).write(&[]).unwrap());
    let first = FIRST.clone();
    let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), handshake: first, passes: vec![0; 256] };
    write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).ok()?;
    Some(s)
}

/// A trusted phone that taps the Mac now gets a picture.
fn gets_a_picture(host: &Host, me: &sidescreen_session::client::Me, what: &str) {
    let begin = Instant::now();
    let c = dial(host.addr, me).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(c.host.trusted, "{what}");
    c.remote.start();
    let (remote, count) = (c.remote.clone(), AtomicUsize::new(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            remote.disconnect();
        });
        c.run(&mut Sink::new(100, &count), &mut ignore).unwrap_or_else(|e| panic!("{what}: {e}"));
    });
    assert!(begin.elapsed() < Duration::from_secs(3), "{what}: {:?}", begin.elapsed());
}

#[test]
fn a_trusted_phone_gets_in_while_others_hold_connections_open() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let silent: Vec<_> = (0..100).filter_map(|_| idle(host.addr)).collect();
    gets_a_picture(&host, &me, "with silent connections");
    let greeted: Vec<_> = (0..100).filter_map(|_| halfway(host.addr)).collect();
    gets_a_picture(&host, &me, "with unfinished handshakes");
    drop((silent, greeted));
}

#[test]
fn a_trusted_phone_gets_in_while_strangers_fill_their_places() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let strangers: Vec<_> = (0..40).filter_map(|_| dial(host.addr, &stranger("s")).ok()).collect();
    assert!(!strangers.is_empty() && strangers.len() <= sidescreen_session::host::MAX_STRANGERS + 1, "{}", strangers.len());
    gets_a_picture(&host, &me, "with strangers waiting");
}

/// The same while new connections keep coming as fast as they can.
#[test]
fn a_trusted_phone_gets_in_during_a_flood() {
    type Kind = fn(SocketAddr) -> Option<TcpStream>;
    for (what, kind) in [("silent", idle as Kind), ("unfinished", halfway)] {
        let host = start_host(100);
        let me = trusted(&host.security, "p");
        let (stop, made) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        // Several, because each is held up for a second whenever the queue is full.
        let flood: Vec<_> = (0..4).map(|_| {
            let (s, m, addr) = (Arc::clone(&stop), Arc::clone(&made), host.addr);
            std::thread::spawn(move || {
            let mut held = std::collections::VecDeque::new();
            while !s.load(Ordering::Acquire) {
                held.extend(kind(addr));
                m.fetch_add(1, Ordering::AcqRel);
                if held.len() > 100 { held.pop_front(); }
            }
            })
        }).collect();
        // Connections come faster than the system hands them over. The queue in
        // front of the app is full then, and it takes a second try to join it.
        eventually("a flood", || made.load(Ordering::Acquire) > 600);
        let mut tries = Vec::new();
        for _ in 0..10 {
            let begin = Instant::now();
            // The app tries again every second as long as it is open.
            let n = (1..).find(|_| dial(host.addr, &me).is_ok_and(|c| c.host.trusted)).unwrap();
            assert!(begin.elapsed() < Duration::from_secs(5), "{what}: {n} tries, {:?}", begin.elapsed());
            tries.push(n);
        }
        stop.store(true, Ordering::Release);
        flood.into_iter().for_each(|t| t.join().unwrap());
        println!("{what}: {} connections, tries {tries:?}", made.load(Ordering::Acquire));
    }
}

#[test]
fn a_flood_does_not_disturb_the_picture() {
    let host = start_host(100);
    let c = dial_and_start(host.addr, &trusted(&host.security, "p"));
    let (remote, count) = (c.remote.clone(), AtomicUsize::new(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            eventually("pictures", || count.load(Ordering::Acquire) > 5);
            let held: Vec<_> = (0..400).filter_map(|i| if i % 2 == 0 { idle(host.addr) } else { halfway(host.addr) }).collect();
            let before = count.load(Ordering::Acquire);
            eventually("more pictures", || count.load(Ordering::Acquire) > before + 50);
            drop(held);
            remote.disconnect();
        });
        c.run(&mut Sink::new(100, &count), &mut ignore).unwrap();
    });
}
