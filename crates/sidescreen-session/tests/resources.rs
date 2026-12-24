//! Threads and memory under load. In a file of its own, because it looks at the
//! whole process.
#![cfg(target_os = "linux")]

mod common;

use common::*;
use sidescreen_protocol::MessageKind as Kind;
use std::io::Write;
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// A number from `/proc/self/status`.
fn status(name: &str) -> usize {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with(name)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn threads_and_memory_stay_within_bounds() {
    let host = start_host(100);
    let (threads, memory) = (status("Threads:"), status("VmRSS:"));
    let (mut most_threads, mut held) = (0, Vec::new());
    let begin = Instant::now();
    for i in 0..1500 {
        // More than a full queue would only wait for the system.
        if i % 50 == 0 { std::thread::sleep(Duration::from_millis(20)); }
        let mut s = TcpStream::connect(host.addr).unwrap();
        // Claims much and sends little.
        let _ = s.write_all(b"SSRN\x00\x04\x01\x00\x00\x0f\xff{\"protocol_version\":");
        held.push(s);
        most_threads = most_threads.max(status("Threads:"));
    }
    // Strangers that send as fast as they can and read nothing.
    for _ in 0..8 {
        let mut p = ByHand::phone(host.addr, &stranger("s"));
        p.stream.set_write_timeout(Some(Duration::from_millis(300))).unwrap();
        for _ in 0..20_000 {
            let wire = p.sealed(Kind::Ping, &[1; 64]);
            if p.stream.write_all(&wire).is_err() { break; }
        }
        most_threads = most_threads.max(status("Threads:"));
    }
    let grown = status("VmRSS:").saturating_sub(memory);
    println!("{} threads more, {grown} KB more, {:?}", most_threads - threads, begin.elapsed());
    assert!(most_threads - threads < 64 + 32 + 2 * 8 + 32 + 10, "{most_threads} threads");
    assert!(grown < 60_000, "{grown} KB");
    // And they are given back.
    drop(held);
    eventually("the threads end", || status("Threads:") <= threads + 2);
}
