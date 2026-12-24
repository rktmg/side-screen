//! Complete host <-> client sessions over a real TCP loopback connection.

use sidescreen_base::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{InputEvent, PointerAction, VideoConfig};
use sidescreen_security::PairingCode;
use sidescreen_session::client::{connect, VideoSink};
use sidescreen_session::host::{serve, ActiveDevice, InputSink, Platform, Restart, VideoOutput, VideoStream};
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
    let (tx, input) = mpsc::channel();
    let released = Arc::new(AtomicBool::new(false));
    let active = Arc::new(ActiveDevice::default());
    let produced = Arc::new(AtomicUsize::new(0));
    let mac = FakeMac { input: tx, released: Arc::clone(&released), frame_size, produced: Arc::clone(&produced) };
    let a = Arc::clone(&active);
    let restart = Restart::default();
    let r = restart.clone();
    std::thread::spawn(move || serve(listener, mac, pairing, Arc::new(Diagnostics::default()), a, r));
    Host { addr, code, input, released, active, restart, produced }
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
