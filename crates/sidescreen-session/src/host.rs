//! Mac side: accept a phone, pair, stream video and receive input.

use crate::{
    clean_name, split, Receiver, Sender, Until, HANDSHAKE_TIMEOUT, MAX_PHONE_MESSAGE, MAX_UNPAIRED_MESSAGE,
    PEER_SILENCE_LIMIT, PING_INTERVAL,
};
use sidescreen_base::{bail, info, warn, Context, Error, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{
    codec_config_payload, json_payload, parse_json, read_frame_limited, split_video_payload, write_frame,
    Hello, HelloAck, InputEvent, MessageKind, ProtocolErrorMessage, VideoConfig, VideoFrameHeader,
    PROTOCOL_VERSION,
};
use sidescreen_security::{
    generate_nonce, validate_nonce, ChannelError, PairingCode, SessionKeys, CLIENT_CONFIRM,
    HOST_CONFIRM, RATE_LIMIT_SENTINEL, REJECT_SENTINEL,
};
use sidescreen_video::{CodecConfig, EncodedFrame, VideoFormat};
use std::io::Write;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Connections that may be pairing at the same time. More are closed at once,
/// so unpaired programs cannot use up threads or memory.
pub const MAX_PAIRING_CONNECTIONS: usize = 8;

/// Encoded frames that may be on their way (not yet confirmed by the phone)
/// before capture skips frames. This bounds the delay on a slow phone: without
/// it, socket buffers would fill with seconds of old video.
const MAX_FRAMES_IN_FLIGHT: usize = 4;

// ── What the platform provides ────────────────────────────────────────────

/// Injects input events into the operating system. Dropping it must release
/// any button that is still held.
pub trait InputSink: Send {
    fn inject(&mut self, event: &InputEvent);
}

/// A running capture + encode pipeline. Dropping it stops the pipeline.
pub trait VideoStream {
    fn format(&self) -> VideoFormat;
    /// Produce a keyframe soon, even if the screen is not changing.
    fn request_keyframe(&self);
}

pub trait Platform: Send + Sync + 'static {
    fn host_name(&self) -> String;
    /// Start streaming. Encoded output goes to `out`. Called again after
    /// [`Restart::request`], e.g. to switch to another display.
    fn start(&self, out: VideoOutput) -> Result<Box<dyn VideoStream>>;
    /// Input for one session. It must follow display changes by itself.
    fn input(&self) -> Box<dyn InputSink>;
}

/// Where the platform's encoder delivers its output. Cheap to clone.
#[derive(Clone)]
pub struct VideoOutput {
    tx: mpsc::Sender<Event>,
    in_flight: Arc<AtomicUsize>,
}

impl VideoOutput {
    /// True while the cable or the phone cannot keep up. Skip capturing (not encoding!)
    /// while this holds: dropping an encoded frame would corrupt later ones.
    pub fn congested(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) >= MAX_FRAMES_IN_FLIGHT
    }

    /// Parameter sets; must precede the first keyframe that uses them.
    pub fn codec_config(&self, config: CodecConfig) {
        let _ = self.tx.send(Event::CodecConfig(config));
    }

    pub fn frame(&self, frame: EncodedFrame) {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(Event::Frame(frame)).is_err() {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// What is being captured has changed: ask for a new `start`. The phone
    /// stays connected.
    pub fn restart(&self) {
        let _ = self.tx.send(Event::Restart);
    }

    /// The pipeline stopped working; ends the session.
    pub fn failed(&self, reason: String) {
        let _ = self.tx.send(Event::VideoFailed(reason));
    }
}

/// Restarts the video of the running session, if there is one.
#[derive(Clone, Default)]
pub struct Restart(Arc<std::sync::Mutex<Option<mpsc::Sender<Event>>>>);

impl Restart {
    pub fn request(&self) {
        if let Ok(slot) = self.0.lock() {
            if let Some(tx) = slot.as_ref() {
                let _ = tx.send(Event::Restart);
            }
        }
    }

    fn set(&self, tx: Option<mpsc::Sender<Event>>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = tx;
        }
    }
}

enum Event {
    Restart,
    CodecConfig(CodecConfig),
    Frame(EncodedFrame),
    VideoFailed(String),
    Pong(Vec<u8>),
    /// The phone received everything up to this sequence number.
    Ack(u64),
    ResetRequested,
    /// The reading side ended: `Ok` after a Goodbye.
    PeerGone(Result<()>),
}

// ── Server ────────────────────────────────────────────────────────────────

struct Shared<P> {
    platform: P,
    pairing: PairingCode,
    diagnostics: Arc<Diagnostics>,
    /// Name of the phone currently streaming, for the window.
    active: Arc<ActiveDevice>,
    restart: Restart,
}

/// Which phone is streaming right now, if any.
#[derive(Default)]
pub struct ActiveDevice {
    busy: AtomicBool,
    name: std::sync::Mutex<Option<String>>,
}

impl ActiveDevice {
    pub fn name(&self) -> Option<String> {
        self.name.lock().ok()?.clone()
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn try_acquire(self: &Arc<Self>) -> Option<Slot> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Slot(Arc::clone(self)))
    }
}

/// Held for the lifetime of a session: only one phone streams at a time.
struct Slot(Arc<ActiveDevice>);

impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut n) = self.0.name.lock() {
            *n = None;
        }
        self.0.busy.store(false, Ordering::Release);
    }
}

/// Counts a connection until it is paired or closed.
struct PairingTicket(Arc<AtomicUsize>);

impl PairingTicket {
    fn try_new(count: &Arc<AtomicUsize>) -> Option<Self> {
        // Counted first, so that dropping the ticket is always the undo.
        let earlier = count.fetch_add(1, Ordering::AcqRel);
        let ticket = Self(Arc::clone(count));
        (earlier < MAX_PAIRING_CONNECTIONS).then_some(ticket)
    }
}

impl Drop for PairingTicket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Listen on the loopback interface only.
pub fn bind(port: u16) -> Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port))
        .context(&format!("Port {port} is in use. Is SideScreen already running?"))
}

/// Accept phones forever.
pub fn serve<P: Platform>(
    listener: TcpListener,
    platform: P,
    pairing: PairingCode,
    diagnostics: Arc<Diagnostics>,
    active: Arc<ActiveDevice>,
    restart: Restart,
) -> Result<()> {
    let shared = Arc::new(Shared { platform, pairing, diagnostics, active, restart });
    let pairing_connections = Arc::new(AtomicUsize::new(0));
    loop {
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) => {
                warn!("accept: {e}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Some(ticket) = PairingTicket::try_new(&pairing_connections) else {
            warn!("Too many unpaired connections; closing the newest");
            continue;
        };
        let shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("sidescreen-session".into())
            .spawn(move || match session(stream, &shared, ticket) {
                Ok(()) => info!("Session ended"),
                Err(e) => warn!("Session ended: {e}"),
            });
        if let Err(e) = spawned {
            warn!("cannot start session thread: {e}");
        }
    }
}

// ── Handshake ─────────────────────────────────────────────────────────────

const BUSY: &str = "Another device is already connected to this Mac.";

fn reject(stream: &mut TcpStream, host_name: String, message: &str) -> Result<()> {
    let ack = HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name,
        accepted: false,
        message: message.into(),
        host_nonce: [0; 32],
        pake_message: Vec::new(),
    };
    write_frame(stream, MessageKind::HelloAck, &json_payload(&ack)?)?;
    Ok(())
}

struct Paired {
    sender: Sender,
    receiver: Receiver,
    slot: Slot,
    device: String,
}

fn handshake<P: Platform>(mut stream: TcpStream, shared: &Shared<P>) -> Result<Paired> {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let pairing = &shared.pairing;
    let name = || shared.platform.host_name();

    let (kind, payload) = read_frame_limited(&mut Until { stream: &stream, at: deadline }, MAX_UNPAIRED_MESSAGE)
        .context("handshake")?;
    if kind != MessageKind::Hello {
        bail!("expected Hello, got {kind:?}");
    }
    let hello: Hello = parse_json(&payload)?;
    let device = clean_name(&hello.device_name);

    if hello.protocol_version != PROTOCOL_VERSION {
        reject(&mut stream, name(), "The Mac and phone apps have different versions. Update both.")?;
        bail!("protocol version mismatch");
    }
    if !validate_nonce(&hello.client_nonce) {
        reject(&mut stream, name(), "Malformed handshake")?;
        bail!("malformed Hello");
    }
    if let Err(e) = pairing.check_allowed() {
        reject(&mut stream, name(), &e.to_string())?;
        bail!("{e}");
    }
    // Only a paired phone takes the place, so an unpaired one cannot hold it.
    if shared.active.is_busy() {
        reject(&mut stream, name(), BUSY)?;
        bail!("busy");
    }

    let (pake, pake_message) = pairing.pake_start();
    let host_nonce = generate_nonce();
    let ack = HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name: name(),
        accepted: true,
        message: String::new(),
        host_nonce,
        pake_message,
    };
    write_frame(&mut stream, MessageKind::HelloAck, &json_payload(&ack)?)?;

    // A malformed message is not a guess: it cannot reveal anything.
    let secret = pake.finish(&hello.pake_message)?;
    let keys = SessionKeys::for_host(&secret, &hello.client_nonce, &host_nonce);
    let (mut sender, mut receiver) = split(stream, keys, deadline)?;

    // Key confirmation: proves the phone used the same code.
    let correct = loop {
        match receiver.recv() {
            Ok(Some((kind, payload))) => {
                break kind == MessageKind::PairingConfirm && payload == CLIENT_CONFIRM
            }
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => bail!("pairing timed out"),
            Err(ChannelError::Cipher(_)) => break false,
            Err(e) => bail!("pairing: {e}"),
        }
    };
    match pairing.try_guess(correct) {
        Ok(true) => {}
        Ok(false) => {
            let _ = sender.stream.write_all(&REJECT_SENTINEL);
            bail!("wrong pairing code from '{device}'");
        }
        Err(e) => {
            let _ = sender.stream.write_all(&RATE_LIMIT_SENTINEL);
            bail!("'{device}': {e}");
        }
    }
    receiver.paired(MAX_PHONE_MESSAGE)?;
    // Take the place first: once the phone hears that it is paired, no other
    // phone may be accepted.
    let slot = shared.active.try_acquire();
    sender.send(MessageKind::PairingConfirm, HOST_CONFIRM)?;
    let Some(slot) = slot else {
        // Another phone finished pairing in the meantime.
        send_error(&mut sender, "BUSY", BUSY)?;
        bail!("busy");
    };
    info!("Paired with {device}");
    Ok(Paired { sender, receiver, slot, device })
}

// ── Session ───────────────────────────────────────────────────────────────

fn session<P: Platform>(stream: TcpStream, shared: &Shared<P>, ticket: PairingTicket) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let Paired { mut sender, receiver, slot, device } = handshake(stream, shared)?;
    drop(ticket); // paired: no longer counts as unpaired
    if let Ok(mut n) = slot.0.name.lock() {
        *n = Some(device);
    }
    shared.diagnostics.reconnected();

    let (tx, rx) = mpsc::channel();
    let mut progress = Progress { sent: 0, acked: 0, in_flight: Arc::new(AtomicUsize::new(0)) };
    let input = shared.platform.input();
    let reader = {
        let tx = tx.clone();
        std::thread::Builder::new().name("sidescreen-input".into()).spawn(move || {
            let end = read_loop(receiver, input, &tx);
            let _ = tx.send(Event::PeerGone(end));
        })?
    };
    shared.restart.set(Some(tx.clone()));

    let result = loop {
        let output = VideoOutput { tx: tx.clone(), in_flight: Arc::clone(&progress.in_flight) };
        let video = match shared.platform.start(output) {
            Ok(v) => v,
            Err(e) => {
                let _ = send_error(&mut sender, "VIDEO_FAILED", &e.to_string());
                break Err(e);
            }
        };
        let outcome = stream_loop(&mut sender, video.as_ref(), &rx, &mut progress, &shared.diagnostics);
        drop(video);
        match outcome {
            Ok(Outcome::Ended) => break Ok(()),
            Ok(Outcome::Restart) => {
                if let Some(end) = discard_old_video(&rx, &mut progress) {
                    break end;
                }
            }
            Err(e) => {
                let _ = send_error(&mut sender, "SESSION_FAILED", &e.to_string());
                break Err(e);
            }
        }
    };

    shared.restart.set(None);
    let _ = sender.send(MessageKind::Goodbye, &[]);
    // Unblocks the reading thread, which then drops the input sink.
    let _ = sender.stream.shutdown(Shutdown::Both);
    let _ = reader.join();
    drop(slot);
    result
}

fn send_error(sender: &mut Sender, code: &str, message: &str) -> Result<()> {
    let error = ProtocolErrorMessage { code: code.into(), message: message.into(), recoverable: false };
    sender.send(MessageKind::Error, &json_payload(&error)?)?;
    Ok(())
}

/// Frame accounting for one session; survives video restarts.
struct Progress {
    sent: u64,
    acked: u64,
    in_flight: Arc<AtomicUsize>,
}

impl Progress {
    /// A frame that will never be confirmed.
    fn dropped(&self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    fn on_ack(&mut self, sequence: u64) {
        // Ignore nonsense from a faulty phone instead of underflowing.
        if sequence > self.acked && sequence <= self.sent {
            self.in_flight.fetch_sub((sequence - self.acked) as usize, Ordering::AcqRel);
            self.acked = sequence;
        }
    }
}

/// Forget frames of a pipeline that has been stopped. Returns the ending if
/// the phone left meanwhile.
fn discard_old_video(rx: &mpsc::Receiver<Event>, progress: &mut Progress) -> Option<Result<()>> {
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::Frame(_) => progress.dropped(),
            Event::Ack(n) => progress.on_ack(n),
            Event::PeerGone(end) => return Some(end),
            _ => {}
        }
    }
    None
}

enum Outcome {
    Ended,
    Restart,
}

fn read_loop(mut receiver: Receiver, mut input: Box<dyn InputSink>, tx: &mpsc::Sender<Event>) -> Result<()> {
    let mut last = Instant::now();
    loop {
        let Some((kind, payload)) = receiver.recv()? else {
            if last.elapsed() > PEER_SILENCE_LIMIT {
                bail!("the phone stopped responding");
            }
            continue;
        };
        last = Instant::now();
        let event = match kind {
            MessageKind::InputEvent => {
                match parse_json::<InputEvent>(&payload) {
                    Ok(ev) => input.inject(&ev),
                    Err(e) => warn!("bad input event: {e}"),
                }
                continue;
            }
            MessageKind::Ping => Event::Pong(payload),
            MessageKind::StreamReset => Event::ResetRequested,
            MessageKind::FrameAck => match payload.as_slice().try_into() {
                Ok(n) => Event::Ack(u64::from_be_bytes(n)),
                Err(_) => bail!("malformed FrameAck"),
            },
            MessageKind::Goodbye => return Ok(()),
            MessageKind::Pong => continue,
            other => {
                warn!("unexpected {other:?} from the phone");
                continue;
            }
        };
        if tx.send(event).is_err() {
            return Ok(());
        }
    }
}

fn stream_loop(
    sender: &mut Sender,
    video: &dyn VideoStream,
    rx: &mpsc::Receiver<Event>,
    progress: &mut Progress,
    diagnostics: &Diagnostics,
) -> Result<Outcome> {
    let format = video.format();
    let config = VideoConfig {
        width: format.width,
        height: format.height,
        fps: format.fps,
        codec: format.codec.as_str().into(),
        bitrate_bps: format.bitrate_bps,
    };
    sender.send(MessageKind::VideoConfig, &json_payload(&config)?)?;
    sender.send(MessageKind::StreamStarted, &[])?;
    video.request_keyframe();
    info!("Streaming {}x{} {}", format.width, format.height, format.codec.as_str());

    let mut codec_config: Option<CodecConfig> = None;
    let mut config_sent = false;
    let mut next_ping = Instant::now() + PING_INTERVAL;

    loop {
        let wait = next_ping.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                sender.send(MessageKind::Ping, &[])?;
                next_ping = Instant::now() + PING_INTERVAL;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("internal channel closed"),
            Ok(Event::PeerGone(end)) => return end.map(|()| Outcome::Ended),
            Ok(Event::Restart) => return Ok(Outcome::Restart),
            Ok(Event::VideoFailed(reason)) => return Err(Error::new(reason)),
            Ok(Event::Pong(payload)) => {
                sender.send(MessageKind::Pong, &payload)?;
            }
            Ok(Event::Ack(n)) => progress.on_ack(n),
            Ok(Event::ResetRequested) => {
                info!("Phone asked for a fresh stream");
                config_sent = false;
                video.request_keyframe();
            }
            Ok(Event::CodecConfig(c)) => {
                codec_config = Some(c);
                config_sent = false;
            }
            Ok(Event::Frame(frame)) => {
                match send_frame(sender, &frame, codec_config.as_ref(), &mut config_sent, &mut progress.sent)? {
                    Some(bytes) => {
                        diagnostics.bytes_sent(bytes as u64);
                        diagnostics.frame_encoded();
                    }
                    None => {
                        progress.dropped();
                        diagnostics.frame_dropped();
                    }
                }
            }
        }
    }
}

/// `Ok(None)`: the decoder cannot use this frame yet, so it was not sent.
fn send_frame(
    sender: &mut Sender,
    frame: &EncodedFrame,
    codec_config: Option<&CodecConfig>,
    config_sent: &mut bool,
    sequence: &mut u64,
) -> Result<Option<usize>> {
    let mut bytes = 0;
    if !*config_sent {
        // Parameter sets go first, and a keyframe must follow them.
        let Some(c) = codec_config.filter(|_| frame.keyframe) else {
            return Ok(None);
        };
        bytes += sender.send(MessageKind::CodecConfig, &codec_config_payload(c.codec.wire_id(), &c.data)?)?;
        *config_sent = true;
    }
    *sequence += 1;
    let header = VideoFrameHeader {
        timestamp_micros: frame.timestamp_micros,
        sequence: *sequence,
        keyframe: frame.keyframe,
        width: frame.format.width,
        height: frame.format.height,
        codec: frame.format.codec.wire_id(),
    };
    for chunk in split_video_payload(&header, &frame.bytes)? {
        bytes += sender.send(MessageKind::VideoFrame, &chunk)?;
    }
    Ok(Some(bytes))
}
