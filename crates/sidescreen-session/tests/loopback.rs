//! Complete sessions over a real TCP loopback connection.

mod common;

use common::*;
use sidescreen_base::Result;
use sidescreen_protocol::{
    json_payload, parse_json, read_frame, write_frame, DeviceInfo, Hello, HelloAck, InputEvent, MessageKind,
    PointerAction, StreamLimit, VideoConfig, PROTOCOL_VERSION,
};
use sidescreen_security::{handshake, seal, Identity, Secured, SessionKeys, TrustStore};
use sidescreen_session::client::{connect, Cancel, Event, Me, Problem, VideoSink};
use sidescreen_session::host::{InputSink, Platform, Restart, Security, VideoOutput, VideoStream, MAX_NEW, MAX_PER_PHONE, MAX_STRANGERS};
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

fn run_client(host: &Host, me: &Me, fail_at: Option<usize>, size: usize, until: usize) -> (usize, usize) {
    let conn = dial_and_start(host.addr, me);
    assert_eq!(conn.host.name, "Test Mac");
    assert_eq!(conn.key, host.security.identity.public());
    let remote = conn.remote.clone();
    let count = AtomicUsize::new(0);
    let mut sink = Sink { fail_at, ..Sink::new(size, &count) };
    let (active, count, remote) = (&host.active, &count, &remote);
    let mut events = Vec::new();
    std::thread::scope(|s| {
        s.spawn(move || {
            let t = Instant::now();
            while count.load(Ordering::Acquire) < until && t.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(active.name().as_deref(), Some("Test Phone"));
            remote.send_input(InputEvent::Pointer { x: 0.5, y: 0.25, action: PointerAction::Down, pointer_id: 0 });
            remote.send_input(InputEvent::Key { key_code: 29, pressed: true });
            std::thread::sleep(Duration::from_millis(50));
            remote.disconnect();
        });
        conn.run(&mut sink, &mut |e| events.push(e)).unwrap();
    });
    assert!(sink.frames >= until, "only {} frames", sink.frames);
    assert_eq!(events.iter().filter(|e| **e == Event::Streaming).count(), 1, "{events:?}");
    (sink.configured, sink.frames)
}

#[test]
fn streams_video_and_input_then_reconnects() {
    let host = start_host(5_000);
    let me = trusted(&host.security, "Test Phone");
    for _ in 0..2 {
        run_client(&host, &me, None, 5_000, 200);
        assert!(matches!(host.input.recv_timeout(Duration::from_secs(1)).unwrap(),
            InputEvent::Pointer { action: PointerAction::Down, .. }));
        assert_eq!(host.input.recv_timeout(Duration::from_secs(1)).unwrap(),
            InputEvent::Key { key_code: 29, pressed: true });
        wait_idle(&host);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn frames_larger_than_one_chunk_arrive_intact() {
    let host = start_host(9_000_000);
    run_client(&host, &trusted(&host.security, "Test Phone"), None, 9_000_000, 3);
}

#[test]
fn decoder_error_recovers_with_new_keyframe() {
    let host = start_host(2_000);
    let (configured, _) = run_client(&host, &trusted(&host.security, "Test Phone"), Some(20), 2_000, 100);
    assert!(configured >= 2, "stream must be reconfigured after an error");
}

#[test]
fn switching_displays_restarts_the_video_in_place() {
    let host = start_host(2_000);
    let restart = host.restart.clone();
    restart.request(); // no session yet: must be harmless
    std::thread::spawn(move || {
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(60));
            restart.request();
        }
    });
    // `Sink` asserts that every restart begins with a keyframe.
    let (configured, _) = run_client(&host, &trusted(&host.security, "Test Phone"), None, 2_000, 250);
    assert!(configured >= 3, "configured {configured} times");
}

/// A slow phone must see recent pictures, not a growing backlog, and
/// disconnecting must not wait for old frames.
#[test]
fn slow_decoder_does_not_build_up_delay() {
    let host = start_host(1_000);
    let conn = dial_and_start(host.addr, &trusted(&host.security, "Slow"));
    let remote = conn.remote.clone();
    let count = AtomicUsize::new(0);
    let mut sink = Sink {
        delay: Duration::from_millis(20), produced: Some(Arc::clone(&host.produced)), ..Sink::new(1_000, &count)
    };
    let stopped = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        remote.disconnect();
        Instant::now()
    });
    conn.run(&mut sink, &mut ignore).unwrap();
    assert!(stopped.join().unwrap().elapsed() < Duration::from_millis(300));
    assert!(sink.frames > 20);
    assert!(sink.max_lag <= 6, "phone was {} frames behind", sink.max_lag);
}

#[test]
fn garbage_does_not_take_the_host_down() {
    let host = start_host(100);
    TcpStream::connect(host.addr).unwrap().write_all(&[0xff; 4096]).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(dial(host.addr, &stranger("p")).is_ok());
}

// ── Limits for devices that are not trusted ───────────────────────────────

/// True once the host has closed the connection.
fn closed_within(stream: &mut TcpStream, limit: Duration) -> bool {
    stream.set_read_timeout(Some(limit)).unwrap();
    let mut buf = [0; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) => return e.kind() == std::io::ErrorKind::ConnectionReset,
        }
    }
}

#[test]
fn oversized_first_messages_are_refused_without_waiting_for_the_data() {
    let host = start_host(100);
    for (kind, claim) in [(MessageKind::Hello, 5_000u32), (MessageKind::Hello, 1 << 20), (MessageKind::VideoFrame, 32 << 20)] {
        let mut s = TcpStream::connect(host.addr).unwrap();
        let mut header = Vec::new();
        write_frame(&mut header, kind, &[]).unwrap();
        header[7..11].copy_from_slice(&claim.to_be_bytes());
        s.write_all(&header).unwrap();
        assert!(closed_within(&mut s, Duration::from_secs(2)), "{kind:?} claiming {claim} bytes");
    }
    assert!(dial(host.addr, &stranger("p")).is_ok());
}

#[test]
fn strangers_are_limited_but_never_keep_a_trusted_phone_out_for_long() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    // Connections that say nothing: only so many stay open.
    let mut idle: Vec<TcpStream> = (0..MAX_NEW + 50).map(|_| TcpStream::connect(host.addr).unwrap()).collect();
    for old in &mut idle[..50] {
        assert!(closed_within(old, Duration::from_secs(2)));
    }
    assert!(dial(host.addr, &me).is_ok(), "while all of them are open");
    // Unknown devices: a few, and the next has to wait.
    let strangers: Vec<_> = (0..MAX_STRANGERS).map(|_| dial(host.addr, &stranger("s")).unwrap()).collect();
    assert!(dial(host.addr, &stranger("s")).is_err());
    // Trusted phones need none of these places, but one phone cannot open any
    // number of connections either. The newest ones stay.
    let waiting: Vec<_> = (0..MAX_PER_PHONE + 3).map(|_| dial(host.addr, &me).unwrap()).collect();
    let ends: Vec<_> = waiting.into_iter().map(|c| std::thread::spawn(move || {
        let remote = c.remote.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(1)); remote.disconnect(); });
        c.run(&mut Sink::new(0, &AtomicUsize::new(0)), &mut ignore).is_ok()
    })).collect();
    let stayed: Vec<bool> = ends.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(stayed.iter().filter(|s| **s).count(), MAX_PER_PHONE, "{stayed:?}");
    assert!(!stayed[0] && stayed[MAX_PER_PHONE + 2]);
    drop((idle, strangers));
}

#[test]
fn connection_flood_does_not_disturb_a_running_session() {
    let host = start_host(2_000);
    let addr = host.addr;
    let conn = dial_and_start(addr, &trusted(&host.security, "Test Phone"));
    let remote = conn.remote.clone();
    let flood = std::thread::spawn(move || {
        let open: Vec<_> = (0..300).filter_map(|_| {
            std::thread::sleep(Duration::from_millis(2));
            TcpStream::connect(addr).ok()
        }).collect();
        remote.disconnect();
        open.len()
    });
    let count = AtomicUsize::new(0);
    let mut sink = Sink::new(2_000, &count);
    conn.run(&mut sink, &mut ignore).unwrap();
    assert!(flood.join().unwrap() > 100);
    assert!(sink.frames > 100, "{} frames", sink.frames);
}

/// Greet by hand so that the test can misbehave afterwards.
fn raw(host: &Host, me: &Me) -> (TcpStream, SessionKeys) {
    let mut s = TcpStream::connect(host.addr).unwrap();
    let mut hs = handshake(&me.identity, true);
    let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), handshake: hs.write(&[]).unwrap(), passes: vec![0; 256] };
    write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
    let ack: HelloAck = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
    hs.read(&ack.handshake).unwrap();
    let info = DeviceInfo { name: "Raw\n\u{202e}".to_string() + &"x".repeat(500), app_version: "t".into() };
    let last = hs.write(&json_payload(&info).unwrap()).unwrap();
    write_frame(&mut s, MessageKind::Handshake, &last).unwrap();
    (s, Secured::new(hs, true).unwrap().keys)
}

fn send(s: &mut TcpStream, keys: &mut SessionKeys, kind: MessageKind, payload: &[u8]) {
    let mut frame = Vec::new();
    write_frame(&mut frame, kind, payload).unwrap();
    s.write_all(&seal(&mut keys.send, &frame).unwrap()).unwrap();
}

const CLICK: &[u8] = br#"{"type":"pointer","x":0.5,"y":0.5,"action":"down","pointer_id":0}"#;

#[test]
fn oversized_message_from_a_streaming_phone_ends_only_its_session() {
    let host = start_host(100);
    let me = trusted(&host.security, "p");
    let (mut s, mut keys) = raw(&host, &me);
    send(&mut s, &mut keys, MessageKind::StartStream, &[]);
    eventually("streaming", || host.active.name().is_some());
    let name = host.active.name().unwrap();
    assert!(name.starts_with("Rawx") && name.len() == 64, "{name:?}");
    send(&mut s, &mut keys, MessageKind::InputEvent, &vec![b' '; 100 * 1024]);
    assert!(closed_within(&mut s, Duration::from_secs(3)));
    wait_idle(&host);
    assert!(dial(host.addr, &me).is_ok());
}

/// A device that is not trusted can neither see nor touch anything, whatever
/// it sends.
#[test]
fn a_stranger_gets_no_picture_and_no_input() {
    let host = start_host(100);
    // Asking for the screen is answered with "not trusted", nothing more.
    let (mut s, mut keys) = raw(&host, &stranger("s"));
    for _ in 0..3 {
        send(&mut s, &mut keys, MessageKind::StartStream, &[]);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((host.active.name(), host.produced.load(Ordering::Acquire)), (None, 0));
    // Input ends the connection, and is not carried out.
    for me in [stranger("s"), trusted(&host.security, "p")] {
        let (mut s, mut keys) = raw(&host, &me);
        send(&mut s, &mut keys, MessageKind::InputEvent, CLICK);
        assert!(closed_within(&mut s, Duration::from_secs(3)), "input before streaming");
    }
    assert!(host.input.try_recv().is_err());
    // The same input does work for a trusted phone that is streaming.
    let (mut s, mut keys) = raw(&host, &trusted(&host.security, "p"));
    send(&mut s, &mut keys, MessageKind::StartStream, &[]);
    send(&mut s, &mut keys, MessageKind::InputEvent, CLICK);
    assert!(host.input.recv_timeout(Duration::from_secs(2)).is_ok());
}

#[test]
fn broken_and_abandoned_attempts_do_not_block_the_user() {
    let host = start_host(100);
    for i in 0..40 {
        let mut s = TcpStream::connect(host.addr).unwrap();
        let mut hs = handshake(&Identity::generate(), true);
        // Malformed key exchange, or a valid one that is never finished.
        let message = if i % 2 == 0 { vec![0; 32] } else { hs.write(&[]).unwrap() };
        let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), handshake: message, passes: vec![0; 256] };
        write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
        let _ = read_frame(&mut s);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(dial(host.addr, &stranger("p")).is_ok());
}

/// Older apps get a sentence that they can show, in the form they expect.
#[test]
fn another_version_is_told_to_update() {
    let host = start_host(100);
    let v4 = format!(
        r#"{{"protocol_version":4,"app_version":"0.5.1","device_name":"Old","client_nonce":"{}","pake_message":"{}"}}"#,
        "ab".repeat(32), "cd".repeat(32)
    );
    let mut s = TcpStream::connect(host.addr).unwrap();
    write_frame(&mut s, MessageKind::Hello, v4.as_bytes()).unwrap();
    let answer = String::from_utf8(read_frame(&mut s).unwrap().1).unwrap();
    assert!(answer.contains(r#""accepted":false"#) && answer.contains("Update both"), "{answer}");
    for field in ["host_name", "host_nonce", "pake_message"] {
        assert!(answer.contains(field), "version 4 needs {field}: {answer}");
    }
}

// ── Display changes while streaming ───────────────────────────────────────

/// A Mac whose display takes another size each time the stream has run a while.
struct ResizingMac(std::sync::Mutex<Vec<(u32, u32)>>, mpsc::Sender<InputEvent>);

impl Platform for ResizingMac {
    fn host_name(&self) -> String { "Test Mac".into() }
    fn input(&self) -> Box<dyn InputSink> { Box::new(FakeInput(self.1.clone(), Arc::default())) }
    fn start(&self, out: VideoOutput, _: StreamLimit) -> Result<Box<dyn VideoStream>> {
        let mut sizes = self.0.lock().unwrap();
        let (width, height) = sizes[0];
        let last = sizes.len() == 1;
        if !last { sizes.remove(0); }
        let format = VideoFormat { width, height, ..FORMAT };
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || {
            out.codec_config(CodecConfig { codec: Codec::H264, data: PARAMS.to_vec() });
            for n in 0u64.. {
                while out.congested() && !stopped.load(Ordering::Acquire) { std::thread::yield_now(); }
                if stopped.load(Ordering::Acquire) { return; }
                out.frame(EncodedFrame { timestamp_micros: n, sequence: n, keyframe: n == 0, format, bytes: vec![1; 500] });
                if n == 30 && !last { out.restart(); }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Ok(Box::new(SizedVideo(format, stop)))
    }
}
struct SizedVideo(VideoFormat, Arc<AtomicBool>);
impl VideoStream for SizedVideo {
    fn format(&self) -> VideoFormat { self.0 }
    fn request_keyframe(&self) {}
}
impl Drop for SizedVideo {
    fn drop(&mut self) { self.1.store(true, Ordering::Release); }
}

#[test]
fn display_size_changes_reach_the_phone_without_reconnecting() {
    const SIZES: [(u32, u32); 3] = [(1920, 1080), (1024, 768), (1080, 1920)];
    struct Sizes(Vec<(u32, u32)>, usize, sidescreen_session::client::Remote);
    impl VideoSink for Sizes {
        fn configure(&mut self, c: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
            self.0.push((c.width, c.height));
            self.1 = 0;
            Ok(())
        }
        fn decode(&mut self, _: &[u8], _: u64, keyframe: bool) -> Result<()> {
            assert_eq!(keyframe, self.1 == 0, "each size must start with a keyframe");
            self.1 += 1;
            if self.0.len() == SIZES.len() && self.1 == 50 { self.2.disconnect(); }
            Ok(())
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let security = Arc::new(Security::new(Identity::generate(), TrustStore::in_memory()));
    let me = trusted(&security, "p");
    let mac = ResizingMac(std::sync::Mutex::new(SIZES.to_vec()), mpsc::channel().0);
    serve_on(listener, mac, security, Arc::default(), Restart::default());
    let conn = dial_and_start(addr, &me);
    let mut sink = Sizes(Vec::new(), 0, conn.remote.clone());
    conn.run(&mut sink, &mut ignore).unwrap();
    assert_eq!(sink.0, SIZES);
}

/// However two phones race, exactly one may stream; the other is told why.
#[test]
fn only_one_of_two_racing_phones_streams() {
    for _ in 0..20 {
        let host = start_host(100);
        let outcomes: Vec<(usize, bool)> = std::thread::scope(|s| {
            let all: Vec<_> = ["a", "b"].map(|name| s.spawn({
                let (addr, security) = (host.addr, &host.security);
                move || {
                    let conn = dial_and_start(addr, &trusted(security, name));
                    let remote = conn.remote.clone();
                    let count = AtomicUsize::new(0);
                    let mut sink = Sink::new(100, &count);
                    std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(500)); remote.disconnect(); });
                    let mut told_busy = false;
                    conn.run(&mut sink, &mut |e| told_busy |= matches!(e, Event::Host(h) if h.busy)).unwrap();
                    (sink.frames, told_busy)
                }
            })).into_iter().collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let streamed = outcomes.iter().filter(|(n, busy)| *n > 0 && !busy).count();
        let refused = outcomes.iter().filter(|(n, busy)| *n == 0 && *busy).count();
        assert_eq!((streamed, refused), (1, 1), "{outcomes:?}");
    }
}

// ── The cable ─────────────────────────────────────────────────────────────

#[test]
fn failures_say_what_is_missing() {
    let me = stranger("p");
    // Nothing listens there any more.
    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    assert_eq!(dial(free, &me).err().unwrap().problem, Problem::NoCable);
    // An adb tunnel without the Mac app: connects, then closes.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let t = std::thread::spawn(move || drop(l.accept()));
    assert_eq!(dial(addr, &me).err().unwrap().problem, Problem::NoAnswer);
    t.join().unwrap();
}

#[test]
fn an_attempt_can_be_cancelled_while_the_mac_is_silent() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let cancel = Cancel::default();
    let other = cancel.clone();
    let started = Instant::now();
    let t = std::thread::spawn(move || connect(addr, &stranger("p"), &other).err().unwrap().problem);
    let _silent = l.accept().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.cancel();
    assert_eq!(t.join().unwrap(), Problem::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3));

    // Cancelled before it even started.
    assert_eq!(connect(addr, &stranger("p"), &cancel).err().unwrap().problem, Problem::Cancelled);
}

#[test]
fn a_pulled_cable_is_reported_as_lost_and_the_phone_gets_back_in() {
    let host = start_host(100);
    let cable = Cable::new(host.addr);
    let me = trusted(&host.security, "p");
    let count = AtomicUsize::new(0);

    let conn = dial_and_start(cable.addr, &me);
    let failure = std::thread::scope(|s| {
        s.spawn(|| {
            while count.load(Ordering::Acquire) < 20 { std::thread::sleep(Duration::from_millis(2)); }
            cable.unplug();
        });
        conn.run(&mut Sink::new(100, &count), &mut ignore).unwrap_err()
    });
    assert_eq!(failure.problem, Problem::Lost, "{failure}");
    assert_eq!(dial(cable.addr, &me).err().unwrap().problem, Problem::NoAnswer);

    cable.plugged.store(true, Ordering::Release);
    wait_idle(&host);
    let conn = dial_and_start(cable.addr, &me);
    let remote = conn.remote.clone();
    let before = count.load(Ordering::Acquire);
    std::thread::scope(|s| {
        s.spawn(|| {
            while count.load(Ordering::Acquire) < before + 20 { std::thread::sleep(Duration::from_millis(2)); }
            remote.disconnect();
        });
        conn.run(&mut Sink::new(100, &count), &mut ignore).unwrap();
    });
}

// ── The picture size that the phone asks for ──────────────────────────────

/// A Mac with a 2560x1600 screen.
struct RetinaMac(Arc<AtomicUsize>);

impl Platform for RetinaMac {
    fn host_name(&self) -> String { "Test Mac".into() }
    fn input(&self) -> Box<dyn InputSink> { Box::new(FakeInput(mpsc::channel().0, Arc::default())) }
    fn start(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        self.0.fetch_add(1, Ordering::AcqRel);
        let (width, height) = sidescreen_display::fit_stream_size(2560, 1600, limit.width, limit.height);
        let format = VideoFormat { width, height, ..FORMAT };
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || {
            for n in 0u64.. {
                while out.congested() && !stopped.load(Ordering::Acquire) { std::thread::yield_now(); }
                if stopped.load(Ordering::Acquire) { return; }
                // Parameters and a keyframe again and again, for a phone that lost the thread.
                if n % 10 == 0 { out.codec_config(CodecConfig { codec: Codec::H264, data: PARAMS.to_vec() }); }
                out.frame(EncodedFrame { timestamp_micros: n, sequence: n, keyframe: n % 10 == 0, format, bytes: vec![1; 500] });
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Ok(Box::new(SizedVideo(format, stop)))
    }
}

fn retina() -> (std::net::SocketAddr, Me, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let security = Arc::new(Security::new(Identity::generate(), TrustStore::in_memory()));
    let me = trusted(&security, "p");
    let starts = Arc::new(AtomicUsize::new(0));
    serve_on(listener, RetinaMac(Arc::clone(&starts)), security, Arc::default(), Restart::default());
    (addr, me, starts)
}

/// Remembers each size; `too_large` pictures cannot be played.
struct Sizes {
    seen: Vec<(u32, u32)>,
    frames: usize,
    next: Vec<StreamLimit>,
    remote: sidescreen_session::client::Remote,
    too_large: Option<(&'static str, u32)>,
}
impl VideoSink for Sizes {
    fn configure(&mut self, c: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
        if matches!(self.too_large, Some(("configure", w)) if c.width > w) { sidescreen_base::bail!("error -1010"); }
        if self.seen.last() != Some(&(c.width, c.height)) {
            self.seen.push((c.width, c.height));
            self.frames = 0;
        }
        Ok(())
    }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
        if matches!((self.too_large, self.seen.last()), (Some(("decode", w)), Some(s)) if s.0 > w) { sidescreen_base::bail!("decoder error"); }
        self.frames += 1;
        if self.frames == 40 {
            if self.next.is_empty() { self.remote.disconnect(); } else { self.remote.limit(self.next.remove(0)); }
        }
        Ok(())
    }
}

const HD: StreamLimit = StreamLimit { width: 1280, height: 720 };
const FULL_HD: StreamLimit = StreamLimit { width: 1920, height: 1080 };
const QHD: StreamLimit = StreamLimit { width: 2560, height: 1440 };

#[test]
fn the_phone_chooses_the_picture_size_before_and_during_the_stream() {
    let (addr, me, starts) = retina();
    let conn = dial(addr, &me).unwrap();
    assert!(conn.host.limits, "the Mac says that it can");
    conn.remote.limit(HD);
    conn.remote.start();
    let mut sink = Sizes { seen: Vec::new(), frames: 0, next: vec![QHD, FULL_HD], remote: conn.remote.clone(), too_large: None };
    let mut streaming = 0;
    conn.run(&mut sink, &mut |e| streaming += usize::from(e == Event::Streaming)).unwrap();
    // Always in the shape of the Mac's screen.
    assert_eq!(sink.seen, [(1152, 720), (2304, 1440), (1728, 1080)]);
    assert_eq!((streaming, starts.load(Ordering::Acquire)), (1, 3), "one connection, no needless start");
}

#[test]
fn without_a_wish_the_size_is_as_it_always_was() {
    let (addr, me, starts) = retina();
    let conn = dial_and_start(addr, &me);
    // The limit in use changes nothing.
    let mut sink = Sizes { seen: Vec::new(), frames: 0, next: vec![FULL_HD], remote: conn.remote.clone(), too_large: None };
    let remote = conn.remote.clone();
    std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(600)); remote.disconnect(); });
    conn.run(&mut sink, &mut ignore).unwrap();
    assert_eq!((sink.seen, starts.load(Ordering::Acquire)), (vec![(1728, 1080)], 1));
}

#[test]
fn a_picture_that_is_too_large_for_the_phone_is_reported_as_that() {
    for how in ["configure", "decode"] {
        let (addr, me, _) = retina();
        let conn = dial(addr, &me).unwrap();
        conn.remote.limit(QHD);
        conn.remote.start();
        let mut sink = Sizes { seen: Vec::new(), frames: 0, next: Vec::new(), remote: conn.remote.clone(), too_large: Some((how, 1920)) };
        let end = conn.run(&mut sink, &mut ignore).unwrap_err();
        assert_eq!(end.problem, Problem::Picture, "{how}: {end}");
    }
}

/// Before the stream and during it, for a phone that is trusted or not.
#[test]
fn a_size_that_no_app_asks_for_ends_the_connection() {
    for payload in [vec![], vec![0; 8], vec![0xff; 8], vec![1; 9]] {
        let host = start_host(100);
        let mut phone = ByHand::phone(host.addr, &trusted(&host.security, "p"));
        phone.send(MessageKind::StreamLimit, &payload);
        while phone.next().is_some_and(|(k, _)| k != MessageKind::Goodbye) {}
        let mut phone = ByHand::phone(host.addr, &trusted(&host.security, "q"));
        phone.send(MessageKind::StartStream, &[]);
        phone.wait_for(MessageKind::StreamStarted);
        phone.send(MessageKind::StreamLimit, &payload);
        while phone.next().is_some_and(|(k, _)| k != MessageKind::Goodbye) {}
        wait_idle(&host);
    }
}
