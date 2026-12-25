//! A Mac with a fake screen, and phones, connected by real sockets.
#![allow(dead_code)] // each test file uses a part of it

use sidescreen_base::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{InputEvent, StreamLimit, VideoConfig};
use sidescreen_security::{Admission, Identity, TrustStore};
use sidescreen_session::client::{connect, Cancel, Connection, Event, Failure, Me, VideoSink};
use sidescreen_session::host::{serve, ActiveDevice, InputSink, Platform, Restart, Security, VideoOutput, VideoStream};
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub const FORMAT: VideoFormat =
    VideoFormat { width: 1280, height: 720, fps: 60, bitrate_bps: 1_000_000, codec: Codec::H264 };
pub const PARAMS: &[u8] = &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];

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
pub struct FakeInput(pub mpsc::Sender<InputEvent>, pub Arc<AtomicBool>);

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
    fn start(&self, out: VideoOutput, _: StreamLimit) -> Result<Box<dyn VideoStream>> {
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

pub struct Host {
    pub addr: SocketAddr,
    pub security: Arc<Security>,
    pub input: mpsc::Receiver<InputEvent>,
    pub released: Arc<AtomicBool>,
    pub active: Arc<ActiveDevice>,
    pub restart: Restart,
    pub produced: Arc<AtomicUsize>,
}

pub fn serve_on(listener: TcpListener, mac: impl Platform, security: Arc<Security>, active: Arc<ActiveDevice>, restart: Restart) {
    std::thread::spawn(move || serve(listener, mac, security, Arc::new(Diagnostics::default()), active, restart));
}

pub fn start_host(frame_size: usize) -> Host {
    start_host_secured(frame_size, Arc::new(Security::new(Identity::generate(), TrustStore::in_memory())))
}

pub fn start_host_secured(frame_size: usize, security: Arc<Security>) -> Host {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, input) = mpsc::channel();
    let released = Arc::new(AtomicBool::new(false));
    let active = Arc::new(ActiveDevice::default());
    let produced = Arc::new(AtomicUsize::new(0));
    let mac = FakeMac { input: tx, released: Arc::clone(&released), frame_size, produced: Arc::clone(&produced) };
    let restart = Restart::default();
    serve_on(listener, mac, Arc::clone(&security), Arc::clone(&active), restart.clone());
    Host { addr, security, input, released, active, restart, produced }
}

pub fn stranger(name: &str) -> Me {
    Me { identity: Identity::generate(), name: name.into(), app_version: "t".into(), trusted: Arc::new(TrustStore::in_memory()) }
}

/// A phone that this Mac trusts already.
pub fn trusted(security: &Security, name: &str) -> Me {
    let me = stranger(name);
    let admission = Admission::random();
    security.trusted.trust(me.identity.public(), name, admission).unwrap();
    me.trusted.trust(security.identity.public(), "Mac", admission).unwrap();
    me
}

pub fn dial(addr: SocketAddr, me: &Me) -> Result<Connection, Failure> {
    connect(addr, me, &Cancel::default())
}

/// Connect and ask for the screen.
pub fn dial_and_start(addr: SocketAddr, me: &Me) -> Connection {
    let c = dial(addr, me).unwrap();
    assert!(c.host.trusted, "the Mac does not trust this phone");
    c.remote.start();
    c
}

pub fn ignore(_: Event) {}

/// Checks ordering; optionally fails once to exercise recovery.
pub struct Sink<'a> {
    pub configured: usize,
    pub frames: usize,
    pub last: Option<u64>,
    pub fail_at: Option<usize>,
    pub size: usize,
    pub count: &'a AtomicUsize,
    pub delay: Duration,
    /// Largest number of frames the host was ahead of this decoder.
    pub produced: Option<Arc<AtomicUsize>>,
    pub max_lag: usize,
}

impl<'a> Sink<'a> {
    pub fn new(size: usize, count: &'a AtomicUsize) -> Self {
        Self { configured: 0, frames: 0, last: None, fail_at: None, size, count, delay: Duration::ZERO, produced: None, max_lag: 0 }
    }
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

pub fn wait_idle(host: &Host) {
    let t = Instant::now();
    while !(host.released.load(Ordering::Acquire) && host.active.name().is_none()) {
        assert!(t.elapsed() < Duration::from_secs(5), "host did not clean up");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Wait for something that another thread does.
pub fn eventually(what: &str, condition: impl Fn() -> bool) {
    let t = Instant::now();
    while !condition() {
        assert!(t.elapsed() < Duration::from_secs(5), "never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Stands in for the USB cable: forwards connections until it is unplugged.
pub struct Cable {
    pub addr: SocketAddr,
    pub plugged: Arc<AtomicBool>,
    open: Arc<std::sync::Mutex<Vec<std::net::TcpStream>>>,
}

impl Cable {
    pub fn new(mac: SocketAddr) -> Self {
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

    pub fn unplug(&self) {
        self.plugged.store(false, Ordering::Release);
        for s in self.open.lock().unwrap().drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}


/// One end of a secure connection, operated by hand: it can send any message
/// at any time, as a faulty or hostile device would.
pub struct ByHand {
    pub stream: std::net::TcpStream,
    pub secured: sidescreen_security::Secured,
    reader: sidescreen_security::SealedReader,
}

impl ByHand {
    fn new(stream: std::net::TcpStream, secured: sidescreen_security::Secured) -> Self {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        Self { stream, secured, reader: Default::default() }
    }

    pub fn phone(addr: SocketAddr, me: &Me) -> Self {
        use sidescreen_protocol::*;
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        let mut hs = sidescreen_security::handshake(&me.identity, true);
        let hello = Hello { protocol_version: PROTOCOL_VERSION, app_version: "t".into(), handshake: hs.write(&[]).unwrap(), passes: vec![0; 256] };
        write_frame(&mut s, MessageKind::Hello, &json_payload(&hello).unwrap()).unwrap();
        let ack: HelloAck = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
        hs.read(&ack.handshake).unwrap();
        let info = DeviceInfo { name: me.name.clone(), app_version: "t".into() };
        let last = hs.write(&json_payload(&info).unwrap()).unwrap();
        write_frame(&mut s, MessageKind::Handshake, &last).unwrap();
        Self::new(s, sidescreen_security::Secured::new(hs, true).unwrap())
    }

    /// Accepts one phone and introduces itself as a Mac without trust in it.
    pub fn mac(listener: &TcpListener) -> Self {
        use sidescreen_protocol::*;
        let mut s = listener.accept().unwrap().0;
        let mut hs = sidescreen_security::handshake(&Identity::generate(), false);
        let hello: Hello = parse_json(&read_frame(&mut s).unwrap().1).unwrap();
        hs.read(&hello.handshake).unwrap();
        let ack = HelloAck { protocol_version: PROTOCOL_VERSION, accepted: true, message: String::new(), handshake: hs.write(&[]).unwrap() };
        write_frame(&mut s, MessageKind::HelloAck, &json_payload(&ack).unwrap()).unwrap();
        hs.read(&read_frame(&mut s).unwrap().1).unwrap();
        let mut this = Self::new(s, sidescreen_security::Secured::new(hs, false).unwrap());
        let host = HostInfo { name: "Mac".into(), trusted: false, busy: false, limits: false };
        this.send(MessageKind::HostInfo, &json_payload(&host).unwrap());
        this
    }

    pub fn sealed(&mut self, kind: sidescreen_protocol::MessageKind, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        sidescreen_protocol::write_frame(&mut frame, kind, payload).unwrap();
        sidescreen_security::seal(&mut self.secured.keys.send, &frame).unwrap()
    }

    /// The other side may have hung up already; that is for the test to see.
    pub fn send(&mut self, kind: sidescreen_protocol::MessageKind, payload: &[u8]) {
        let wire = self.sealed(kind, payload);
        let _ = std::io::Write::write_all(&mut self.stream, &wire);
    }

    /// The next message, or `None` once the other side has hung up.
    pub fn next(&mut self) -> Option<(sidescreen_protocol::MessageKind, Vec<u8>)> {
        match self.reader.poll(&mut self.stream, &mut self.secured.keys.recv) {
            Ok(Some(plain)) => Some(sidescreen_protocol::read_frame(&mut plain.as_slice()).unwrap()),
            Ok(None) => panic!("neither a message nor the end of the connection"),
            Err(_) => None,
        }
    }

    pub fn wait_for(&mut self, wanted: sidescreen_protocol::MessageKind) -> Vec<u8> {
        loop {
            let (kind, payload) = self.next().unwrap_or_else(|| panic!("hung up before {wanted:?}"));
            if kind == wanted { return payload; }
        }
    }

    /// Read until the other side hangs up; returns what it still said.
    pub fn until_end(&mut self) -> Vec<sidescreen_protocol::MessageKind> {
        let limit = Instant::now() + Duration::from_secs(4);
        let mut kinds = Vec::new();
        while let Some((kind, _)) = self.next() {
            assert!(Instant::now() < limit, "the connection goes on: {kinds:?}");
            kinds.push(kind);
        }
        kinds
    }
}
