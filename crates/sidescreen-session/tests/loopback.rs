//! Complete host <-> client sessions over a real TCP loopback connection.

use sidescreen_base::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{InputEvent, PointerAction, VideoConfig};
use sidescreen_security::PairingCode;
use sidescreen_session::client::{connect, connect_cancellable, Cancel, Connection, Problem, VideoSink};
use sidescreen_session::host::{serve, ActiveDevice, InputSink, Platform, Restart, VideoOutput, VideoStream};
use sidescreen_session::reconnect::Pairing;
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const FORMAT: VideoFormat =
    VideoFormat { width: 1280, height: 720, fps: 60, bitrate_bps: 1_000_000, codec: Codec::H264 };
const PARAMS: &[u8] = &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];

/// Emits numbered frames; every `request_keyframe` yields config + keyframe.
struct FakeMac {
    input: mpsc::Sender<InputEvent>,
    released: Arc<AtomicBool>,
    frame_size: usize,
    produced: Arc<AtomicUsize>,
}
struct FakeVideo {
    keyframe: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}
struct FakeInput(mpsc::Sender<InputEvent>, Arc<AtomicBool>);

impl VideoStream for FakeVideo {
    fn format(&self) -> VideoFormat { FORMAT }
    fn request_keyframe(&self) { self.keyframe.store(true, Ordering::Release); }
}
impl Drop for FakeVideo {
    fn drop(&mut self) { self.stop.store(true, Ordering::Release); }
}
impl InputSink for FakeInput {
    fn inject(&mut self, event: &InputEvent) { let _ = self.0.send(event.clone()); }
}
impl Drop for FakeInput {
    fn drop(&mut self) { self.1.store(true, Ordering::Release); }
}
impl Platform for FakeMac {
    fn host_name(&self) -> String { "Test Mac".into() }
    fn start(&self, out: VideoOutput) -> Result<Box<dyn VideoStream>> {
        let (keyframe, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (k, s, size, produced) = (Arc::clone(&keyframe), Arc::clone(&stop), self.frame_size, Arc::clone(&self.produced));
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !s.load(Ordering::Acquire) {
                if !out.congested() {
                    let key = k.swap(false, Ordering::AcqRel);
                    if key { out.codec_config(CodecConfig { codec: Codec::H264, data: PARAMS.to_vec() }); }
                    let mut bytes = vec![0x41; size];
                    bytes[..8].copy_from_slice(&n.to_be_bytes());
                    out.frame(EncodedFrame { timestamp_micros: n, sequence: n, keyframe: key, format: FORMAT, bytes });
                    n += 1;
                    produced.store(n as usize, Ordering::Release);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Ok(Box::new(FakeVideo { keyframe, stop }))
    }
    fn input(&self) -> Box<dyn InputSink> {
        Box::new(FakeInput(self.input.clone(), Arc::clone(&self.released)))
    }
}

struct Host {
    addr: SocketAddr,
    code: String,
    pairing: PairingCode,
    input: mpsc::Receiver<InputEvent>,
    released: Arc<AtomicBool>,
    active: Arc<ActiveDevice>,
    restart: Restart,
    produced: Arc<AtomicUsize>,
}

fn start_host(frame_size: usize) -> Host {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let pairing = PairingCode::generate();
    let code = pairing.expose_for_local_ui().to_string();
    let limiter = pairing.clone();
    let (tx, input) = mpsc::channel();
    let released = Arc::new(AtomicBool::new(false));
    let active = Arc::new(ActiveDevice::default());
    let produced = Arc::new(AtomicUsize::new(0));
    let mac = FakeMac { input: tx, released: Arc::clone(&released), frame_size, produced: Arc::clone(&produced) };
    let a = Arc::clone(&active);
    let restart = Restart::default();
    let r = restart.clone();
    std::thread::spawn(move || serve(listener, mac, pairing, Arc::new(Diagnostics::default()), a, r));
    Host { addr, code, pairing: limiter, input, released, active, restart, produced }
}

fn other_code(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

/// Checks ordering; optionally fails once to exercise recovery.
struct Sink<'a> {
    configured: usize,
    frames: usize,
    last: Option<u64>,
    fail_at: Option<usize>,
    size: usize,
    count: &'a AtomicUsize,
    delay: Duration,
    /// Largest number of frames the host was ahead of this decoder.
    produced: Option<Arc<AtomicUsize>>,
    max_lag: usize,
}
impl VideoSink for Sink<'_> {
    fn configure(&mut self, c: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()> {
        assert_eq!((c.width, c.height, codec), (1280, 720, Codec::H264));
        assert_eq!(annexb, PARAMS);
        self.configured += 1;
        self.last = None;
        Ok(())
    }
    fn decode(&mut self, au: &[u8], ts: u64, keyframe: bool) -> Result<()> {
        assert_eq!(au.len(), self.size);
        assert_eq!(u64::from_be_bytes(au[..8].try_into().unwrap()), ts);
        match self.last {
            None => assert!(keyframe, "decoding must start at a keyframe"),
            Some(prev) => assert_eq!(ts, prev + 1, "no frame may be lost"),
        }
        self.last = Some(ts);
        std::thread::sleep(self.delay);
        if let Some(p) = &self.produced {
            self.max_lag = self.max_lag.max(p.load(Ordering::Acquire).saturating_sub(ts as usize));
        }
        self.frames += 1;
        self.count.fetch_add(1, Ordering::Release);
        if self.fail_at == Some(self.frames) { sidescreen_base::bail!("simulated decoder error"); }
        Ok(())
    }
}

fn run_client(host: &Host, fail_at: Option<usize>, size: usize, until: usize) -> (usize, usize) {
    let conn = connect(host.addr, &host.code, "Test Phone", "t").unwrap();
    assert_eq!(conn.host_name, "Test Mac");
    let remote = conn.remote.clone();
    let count = AtomicUsize::new(0);
    let mut sink = Sink { configured: 0, frames: 0, last: None, fail_at, size, count: &count, delay: Duration::ZERO, produced: None, max_lag: 0 };
    let (active, count, remote) = (&host.active, &count, &remote);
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
        conn.run(&mut sink).unwrap();
    });
    assert!(sink.frames >= until, "only {} frames", sink.frames);
    (sink.configured, sink.frames)
}

fn wait_idle(host: &Host) {
    let t = Instant::now();
    while !(host.released.load(Ordering::Acquire) && host.active.name().is_none()) {
        assert!(t.elapsed() < Duration::from_secs(5), "host did not clean up");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn streams_video_and_input_then_reconnects() {
    let host = start_host(5_000);
    for _ in 0..2 {
        run_client(&host, None, 5_000, 200);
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
    run_client(&start_host(9_000_000), None, 9_000_000, 3);
}

#[test]
fn decoder_error_recovers_with_new_keyframe() {
    let (configured, _) = run_client(&start_host(2_000), Some(20), 2_000, 100);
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
    let (configured, _) = run_client(&host, None, 2_000, 250);
    assert!(configured >= 3, "configured {configured} times");
}

/// A slow phone must see recent pictures, not a growing backlog, and
/// disconnecting must not wait for old frames.
#[test]
fn slow_decoder_does_not_build_up_delay() {
    let host = start_host(1_000);
    let conn = connect(host.addr, &host.code, "Slow", "t").unwrap();
    let remote = conn.remote.clone();
    let count = AtomicUsize::new(0);
    let mut sink = Sink {
        configured: 0, frames: 0, last: None, fail_at: None, size: 1_000, count: &count,
        delay: Duration::from_millis(20), produced: Some(Arc::clone(&host.produced)), max_lag: 0,
    };
    let stopped = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        remote.disconnect();
        Instant::now()
    });
    conn.run(&mut sink).unwrap();
    assert!(stopped.join().unwrap().elapsed() < Duration::from_millis(300));
    assert!(sink.frames > 20);
    assert!(sink.max_lag <= 6, "phone was {} frames behind", sink.max_lag);
}

#[test]
fn wrong_code_is_rejected_then_rate_limited() {
    let host = start_host(100);
    let wrong = other_code(&host.code);
    let mut messages = Vec::new();
    for _ in 0..5 {
        messages.push(connect(host.addr, &wrong, "p", "t").err().unwrap().to_string());
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(messages[0].contains("Wrong code"), "{messages:?}");
    assert!(messages[4].contains("Too many wrong codes"), "{messages:?}");
    // The right code works again after the back-off.
    std::thread::sleep(Duration::from_millis(2100));
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

#[test]
fn second_phone_is_told_the_mac_is_busy() {
    let host = start_host(100);
    let _first = connect(host.addr, &host.code, "a", "t").unwrap();
    let second = connect(host.addr, &host.code, "b", "t").err().unwrap().to_string();
    assert!(second.contains("Another device"), "{second}");
}

#[test]
fn garbage_does_not_take_the_host_down() {
    use std::io::Write;
    let host = start_host(100);
    std::net::TcpStream::connect(host.addr).unwrap().write_all(&[0xff; 4096]).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

// ── Limits for peers that have not paired ─────────────────────────────────

use sidescreen_protocol::{json_payload, parse_json, read_frame, write_frame, Hello, HelloAck, MessageKind, PROTOCOL_VERSION};
use sidescreen_security::{generate_nonce, pake_start, seal, SealedReader, SessionKeys, CLIENT_CONFIRM};
use sidescreen_session::host::MAX_PAIRING_CONNECTIONS;
use std::io::{Read, Write};
use std::net::TcpStream;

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
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

#[test]
fn unpaired_connections_are_limited_and_released() {
    let host = start_host(100);
    let idle: Vec<TcpStream> = (0..MAX_PAIRING_CONNECTIONS).map(|_| TcpStream::connect(host.addr).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(100));
    for _ in 0..50 {
        let mut extra = TcpStream::connect(host.addr).unwrap();
        assert!(closed_within(&mut extra, Duration::from_secs(2)));
    }
    drop(idle);
    std::thread::sleep(Duration::from_millis(100));
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

#[test]
fn connection_flood_does_not_disturb_a_running_session() {
    let host = start_host(2_000);
    let addr = host.addr;
    let conn = connect(addr, &host.code, "Test Phone", "t").unwrap();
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
    let mut sink = Sink { configured: 0, frames: 0, last: None, fail_at: None, size: 2_000, count: &count,
        delay: Duration::ZERO, produced: None, max_lag: 0 };
    conn.run(&mut sink).unwrap();
    assert!(flood.join().unwrap() > 100);
    assert!(sink.frames > 100, "{} frames", sink.frames);
}

/// Pair by hand so that the test can misbehave afterwards.
fn raw_pair(host: &Host) -> (TcpStream, SessionKeys) {
    let mut s = TcpStream::connect(host.addr).unwrap();
    let client_nonce = generate_nonce();
    let (pake, pake_message) = pake_start(&host.code);
    let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(),
        device_name: "Raw\n".to_string() + &"x".repeat(500), client_nonce, pake_message };
    write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
    let ack: HelloAck = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
    let mut keys = SessionKeys::for_client(&pake.finish(&ack.pake_message).unwrap(), &client_nonce, &ack.host_nonce);
    let mut confirm = Vec::new();
    write_frame(&mut confirm, MessageKind::PairingConfirm, CLIENT_CONFIRM).unwrap();
    s.write_all(&seal(&mut keys.send, &confirm).unwrap()).unwrap();
    let mut reader = SealedReader::new();
    reader.poll(&mut s, &mut keys.recv).unwrap().unwrap();
    (s, keys)
}

#[test]
fn oversized_message_from_a_paired_phone_ends_only_its_session() {
    let host = start_host(100);
    let (mut s, mut keys) = raw_pair(&host);
    std::thread::sleep(Duration::from_millis(50));
    let name = host.active.name().unwrap();
    assert!(name.starts_with("Rawx") && name.len() == 64, "{name:?}");
    let mut frame = Vec::new();
    write_frame(&mut frame, MessageKind::InputEvent, &vec![b' '; 100 * 1024]).unwrap();
    s.write_all(&seal(&mut keys.send, &frame).unwrap()).unwrap();
    assert!(closed_within(&mut s, Duration::from_secs(3)));
    wait_idle(&host);
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

// ── Pairing must not be a way to lock the user out ────────────────────────

#[test]
fn broken_and_abandoned_attempts_do_not_block_the_user() {
    let host = start_host(100);
    for i in 0..40 {
        let mut s = TcpStream::connect(host.addr).unwrap();
        let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), device_name: "x".into(),
            client_nonce: generate_nonce(),
            // Malformed key exchange, or a valid one that is never finished.
            pake_message: if i % 2 == 0 { vec![0; 32] } else { pake_start("000000").1 } };
        write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
        let _ = read_frame(&mut s);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(host.pairing.failures(), 0);
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

#[test]
fn parallel_connections_get_no_extra_guesses() {
    let host = start_host(100);
    let wrong = other_code(&host.code);
    let messages: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..MAX_PAIRING_CONNECTIONS)
            .map(|_| s.spawn(|| connect(host.addr, &wrong, "p", "t").err().unwrap().to_string()))
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let judged = messages.iter().filter(|m| m.contains("Wrong code")).count();
    assert_eq!(judged, 4, "{messages:?}");
    assert!(messages.iter().all(|m| m.contains("Wrong code") || m.contains("Too many wrong codes")), "{messages:?}");
    assert_eq!(host.pairing.failures(), 4);
    assert!(host.pairing.is_being_guessed());
}

#[test]
fn unfinished_pairing_does_not_make_the_mac_busy() {
    let host = start_host(100);
    let mut s = TcpStream::connect(host.addr).unwrap();
    let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), device_name: "x".into(),
        client_nonce: generate_nonce(), pake_message: pake_start("000000").1 };
    write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
    read_frame(&mut s).unwrap();
    // `s` stays open, half paired.
    assert!(connect(host.addr, &host.code, "p", "t").is_ok());
}

// ── Display changes while streaming ───────────────────────────────────────

/// A Mac whose display takes another size each time the stream has run a while.
struct ResizingMac(std::sync::Mutex<Vec<(u32, u32)>>, mpsc::Sender<InputEvent>);

impl Platform for ResizingMac {
    fn host_name(&self) -> String { "Test Mac".into() }
    fn input(&self) -> Box<dyn InputSink> { Box::new(FakeInput(self.1.clone(), Arc::default())) }
    fn start(&self, out: VideoOutput) -> Result<Box<dyn VideoStream>> {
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
    let pairing = PairingCode::generate();
    let code = pairing.expose_for_local_ui().to_string();
    let mac = ResizingMac(std::sync::Mutex::new(SIZES.to_vec()), mpsc::channel().0);
    std::thread::spawn(move || serve(listener, mac, pairing, Arc::default(), Arc::default(), Restart::default()));
    let conn = connect(addr, &code, "p", "t").unwrap();
    let mut sink = Sizes(Vec::new(), 0, conn.remote.clone());
    conn.run(&mut sink).unwrap();
    assert_eq!(sink.0, SIZES);
}

/// However two phones race, exactly one may stream; the other is told why.
#[test]
fn only_one_of_two_racing_phones_streams() {
    for _ in 0..20 {
        let host = start_host(100);
        let outcomes: Vec<std::result::Result<usize, String>> = std::thread::scope(|s| {
            let all: Vec<_> = (0..2).map(|_| s.spawn(|| {
                let conn = connect(host.addr, &host.code, "p", "t").map_err(|e| e.to_string())?;
                let remote = conn.remote.clone();
                let count = AtomicUsize::new(0);
                let mut sink = Sink { configured: 0, frames: 0, last: None, fail_at: None, size: 100, count: &count,
                    delay: Duration::ZERO, produced: None, max_lag: 0 };
                std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(150)); remote.disconnect(); });
                conn.run(&mut sink).map_err(|e| e.to_string())?;
                Ok(sink.frames)
            })).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let streamed = outcomes.iter().filter(|o| matches!(o, Ok(n) if *n > 0)).count();
        let refused = outcomes.iter().filter(|o| matches!(o, Err(e) if e.contains("Another device"))).count();
        assert_eq!((streamed, refused), (1, 1), "{outcomes:?}");
    }
}

#[test]
fn failures_say_what_to_do_next() {
    let host = start_host(100);
    let problem = |r: Result<_, sidescreen_session::client::Failure>| r.map(|_: Connection| ()).err().unwrap().problem;

    assert_eq!(problem(connect(host.addr, &other_code(&host.code), "p", "t")), Problem::WrongCode);
    let first = connect(host.addr, &host.code, "a", "t").unwrap();
    assert_eq!(problem(connect(host.addr, &host.code, "b", "t")), Problem::Busy);
    drop(first);

    // Nothing listens there any more.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    assert_eq!(problem(connect(free, "123456", "p", "t")), Problem::Unreachable);
    // An adb tunnel without the Mac app: connects, then closes.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let t = std::thread::spawn(move || drop(l.accept()));
    assert_eq!(problem(connect(addr, "123456", "p", "t")), Problem::Unreachable);
    t.join().unwrap();
}

#[test]
fn an_attempt_can_be_cancelled_while_the_mac_is_silent() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let cancel = Cancel::default();
    let other = cancel.clone();
    let started = Instant::now();
    let t = std::thread::spawn(move || connect_cancellable(addr, "123456", "p", "t", &other).err().unwrap().problem);
    let _silent = l.accept().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    cancel.cancel();
    assert_eq!(t.join().unwrap(), Problem::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3));

    // Cancelled before it even started.
    assert_eq!(connect_cancellable(addr, "123456", "p", "t", &cancel).err().unwrap().problem, Problem::Cancelled);
}

/// Stands in for the USB cable: forwards connections until it is unplugged.
struct Cable {
    addr: SocketAddr,
    plugged: Arc<AtomicBool>,
    open: Arc<std::sync::Mutex<Vec<std::net::TcpStream>>>,
}

impl Cable {
    fn new(mac: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let plugged = Arc::new(AtomicBool::new(true));
        let open = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (p, o) = (Arc::clone(&plugged), Arc::clone(&open));
        std::thread::spawn(move || {
            for phone in listener.incoming().map_while(Result::<_, std::io::Error>::ok) {
                if !p.load(Ordering::Acquire) { continue; } // closes it at once
                let mac = std::net::TcpStream::connect(mac).unwrap();
                for (from, to) in [(&phone, &mac), (&mac, &phone)] {
                    let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    });
                }
                o.lock().unwrap().extend([phone, mac]);
            }
        });
        Self { addr, plugged, open }
    }

    fn unplug(&self) {
        self.plugged.store(false, Ordering::Release);
        for s in self.open.lock().unwrap().drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[test]
fn a_pulled_cable_is_reported_as_lost_and_the_same_code_reconnects() {
    let host = start_host(100);
    let cable = Cable::new(host.addr);
    let mut pairing = Pairing::new(host.code.clone());
    let count = AtomicUsize::new(0);
    let sink = || Sink { configured: 0, frames: 0, last: None, fail_at: None, size: 100, count: &count, delay: Duration::ZERO, produced: None, max_lag: 0 };

    let conn = connect(cable.addr, pairing.code(), "p", "t").unwrap();
    pairing.paired(Instant::now());
    let failure = std::thread::scope(|s| {
        s.spawn(|| {
            while count.load(Ordering::Acquire) < 20 { std::thread::sleep(Duration::from_millis(2)); }
            cable.unplug();
        });
        conn.run(&mut sink()).unwrap_err()
    });
    assert_eq!(failure.problem, Problem::Lost, "{failure}");
    assert!(pairing.failed(&failure, Instant::now()).is_some());

    // Still unplugged: tried again, and allowed to go on trying.
    let failure = connect(cable.addr, pairing.code(), "p", "t").err().unwrap();
    assert_eq!(failure.problem, Problem::Unreachable, "{failure}");
    assert!(pairing.failed(&failure, Instant::now()).is_some());

    cable.plugged.store(true, Ordering::Release);
    wait_idle(&host);
    let conn = connect(cable.addr, pairing.code(), "p", "t").unwrap();
    let remote = conn.remote.clone();
    let before = count.load(Ordering::Acquire);
    std::thread::scope(|s| {
        s.spawn(|| {
            while count.load(Ordering::Acquire) < before + 20 { std::thread::sleep(Duration::from_millis(2)); }
            remote.disconnect();
        });
        conn.run(&mut sink()).unwrap();
    });
}
