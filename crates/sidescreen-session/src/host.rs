//! Mac side: greet phones, get to know them, stream video and receive input.

use crate::approval::{Approvals, Attempt};
use crate::door::{Door, Pass};
use crate::limits::{is_size_right, queue, Incoming, Queue, BEFORE_STREAMING};
pub use crate::door::{MAX_NEW, MAX_PER_PHONE, MAX_STRANGERS};
use crate::{
    clean_name, split, Receiver, Sender, Until, HANDSHAKE_TIMEOUT, MAX_LOBBY_MESSAGE, MAX_PHONE_MESSAGE, MAX_SMALL_MESSAGE,
    PEER_SILENCE_LIMIT, PING_INTERVAL, PING_LIMIT, TRUST_REPLY_TIMEOUT, TRUST_TIMEOUT,
};
use sidescreen_audio::{Packet, MAX_FRAMES};
use sidescreen_base::{bail, info, warn, Context, Error, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{
    codec_config_payload, json_payload, parse_json, read_frame_limited, split_video_payload, write_frame,
    AudioState, DeviceInfo, DisplayState, Hello, HelloAck, HostInfo, InputEvent, MessageKind, ProtocolErrorMessage,
    StreamLimit, StreamResetMessage, TrustAnswer, VideoConfig, VideoFrameHeader, Wishes, PROTOCOL_VERSION,
};
use sidescreen_security::trust::{commitment, Comparison, Nonce, Side, PASSES};
use sidescreen_security::{generate_nonce, handshake, Identity, PublicKey, Secured, TrustStore};
use sidescreen_video::{CodecConfig, EncodedFrame, VideoFormat};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A device that is not trusted is disconnected after this time. The phone app
/// connects again; a program that does nothing does not keep its place.
const STRANGER_TIMEOUT: Duration = Duration::from_secs(120);
/// How often to look whether a streaming phone is still trusted.
const TRUST_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// How often to look whether a waiting phone should hear something new.
const LOBBY_TICK: Duration = Duration::from_millis(300);

/// Encoded frames that may be on their way (not yet confirmed by the phone)
/// before capture skips frames. This bounds the delay on a slow phone: without
/// it, socket buffers would fill with seconds of old video.
const MAX_FRAMES_IN_FLIGHT: usize = 4;
/// Pieces of sound that may wait to be written; more are left out. A fifth of a
/// second of the usual pieces, so that a stuck cable does not collect sound.
const MAX_SOUND_WAITING: usize = 20;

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
    /// What is shown, if the platform can tell.
    fn display(&self) -> Option<DisplayState> {
        None
    }
    /// The phone's own reason for asking for a fresh stream, for a platform
    /// that wants to show it. Ignored by default.
    fn phone_reset(&self, _reason: &str) {}
}

/// A running capture of the computer's sound. Dropping it stops the capture.
pub trait AudioStream {}

pub trait Platform: Send + Sync + 'static {
    fn host_name(&self) -> String;
    /// Start streaming. Encoded output goes to `out`. Called again after
    /// [`Restart::request`], e.g. to switch to another display. The picture must
    /// not be larger than `limit`.
    fn start(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>>;
    /// Input for one session. It must follow display changes by itself.
    fn input(&self) -> Box<dyn InputSink>;
    /// What the phone that streams wants. Followed by `start` if the picture is
    /// affected, and by the default when that phone has left.
    fn wishes(&self, _wishes: &Wishes) {}
    /// Start capturing what the computer plays (never a microphone). The error
    /// is shown to the user.
    fn audio(&self, _out: AudioOutput) -> Result<Box<dyn AudioStream>> {
        Err(Error::new("This computer cannot send its sound."))
    }
}

/// Where the platform delivers the sound. Cheap to clone.
#[derive(Clone)]
pub struct AudioOutput {
    tx: Queue<Event>,
    waiting: Arc<AtomicUsize>,
    /// Tells apart the captures of one session.
    capture: usize,
}

impl AudioOutput {
    /// Never blocks. Sound that the cable cannot take in time is left out.
    pub fn packet(&self, packet: Packet) {
        if packet.samples.is_empty() || packet.frames() > MAX_FRAMES {
            return;
        }
        if self.waiting.fetch_add(1, Ordering::AcqRel) >= MAX_SOUND_WAITING || self.tx.send(Event::Sound(self.capture, packet)).is_err() {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// The capture ended by itself.
    pub fn failed(&self, reason: String) {
        let _ = self.tx.send(Event::SoundFailed(self.capture, reason));
    }
}

/// Where the platform's encoder delivers its output. Cheap to clone.
#[derive(Clone)]
pub struct VideoOutput {
    tx: Queue<Event>,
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
pub struct Restart(Arc<Mutex<Option<Queue<Event>>>>);

impl Restart {
    pub fn request(&self) {
        if let Ok(slot) = self.0.lock() {
            if let Some(tx) = slot.as_ref() {
                let _ = tx.send(Event::Restart);
            }
        }
    }

    fn set(&self, tx: Option<Queue<Event>>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = tx;
        }
    }
}

enum Event {
    // While the phone waits
    TrustRequest,
    TrustNonce(Vec<u8>),
    PhoneAnswer(TrustAnswer),
    MacAnswer(bool),
    /// The phone wants the screen. The reading side waits for the answer: the
    /// receiver of its input, or `None` to go on waiting.
    Start(mpsc::Sender<Option<Box<dyn InputSink>>>),
    /// Before or while streaming.
    Limit(StreamLimit),
    Wishes(Wishes),
    // While streaming
    Sound(usize, Packet),
    SoundFailed(usize, String),
    Restart,
    CodecConfig(CodecConfig),
    Frame(EncodedFrame),
    VideoFailed(String),
    /// The phone received everything up to this sequence number.
    Ack(u64),
    /// Why the phone asked for a fresh stream, for whoever shows status.
    ResetRequested(String),
    // Always
    Pong(Vec<u8>),
    /// The reading side ended: `Ok` after a Goodbye.
    PeerGone(Result<()>),
}

// ── Server ────────────────────────────────────────────────────────────────

/// This Mac's identity and whom it trusts.
pub struct Security {
    pub identity: Identity,
    pub trusted: TrustStore,
    pub approvals: Arc<Approvals>,
}

impl Security {
    pub fn new(identity: Identity, trusted: TrustStore) -> Self {
        Self { identity, trusted, approvals: Arc::default() }
    }

    /// Stop trusting a phone and end its connection, if it has one.
    pub fn revoke(&self, key: &PublicKey, active: &ActiveDevice) -> Result<()> {
        let result = self.trusted.revoke(key);
        active.disconnect(key);
        info!("{key} is no longer trusted");
        result.map(|_| ())
    }

    /// Reserve the screen for a trusted phone. `None`: it is not trusted, or
    /// another phone has the screen.
    ///
    /// The user may click "Remove" at this very moment. [`revoke`](Self::revoke)
    /// first takes the trust away and then ends the connection that has the
    /// screen. So here it is the other way round: whichever comes first, one of
    /// the two notices.
    fn admit(&self, active: &Arc<ActiveDevice>, phone: ActivePhone) -> Option<Slot> {
        let key = phone.key;
        if !self.trusted.is_trusted(&key) {
            return None;
        }
        #[cfg(test)]
        tests::at_the_worst_moment();
        let slot = active.try_acquire(phone)?;
        self.trusted.is_trusted(&key).then_some(slot)
    }
}

struct Shared<P> {
    platform: P,
    security: Arc<Security>,
    diagnostics: Arc<Diagnostics>,
    /// The phone currently streaming, for the window.
    active: Arc<ActiveDevice>,
    restart: Restart,
}

/// Which phone is streaming right now, if any.
#[derive(Default)]
pub struct ActiveDevice {
    busy: AtomicBool,
    phone: Mutex<Option<ActivePhone>>,
}

struct ActivePhone {
    name: String,
    key: PublicKey,
    stream: TcpStream,
    events: Queue<Event>,
}

impl ActiveDevice {
    fn lock(&self) -> MutexGuard<'_, Option<ActivePhone>> {
        self.phone.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn name(&self) -> Option<String> {
        self.lock().as_ref().map(|p| p.name.clone())
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// End the connection if it belongs to this phone.
    fn disconnect(&self, key: &PublicKey) {
        if let Some(p) = self.lock().as_ref().filter(|p| p.key == *key) {
            let _ = p.stream.shutdown(Shutdown::Both);
        }
    }

    /// End the current connection properly, so that the phone does not try to
    /// get it back.
    pub fn end(&self) {
        if let Some(p) = self.lock().as_ref() {
            let _ = p.events.send(Event::PeerGone(Ok(())));
        }
    }

    fn try_acquire(self: &Arc<Self>, phone: ActivePhone) -> Option<Slot> {
        self.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        *self.lock() = Some(phone);
        Some(Slot(Arc::clone(self)))
    }
}

/// Held while streaming: only one phone does at a time.
struct Slot(Arc<ActiveDevice>);

impl Drop for Slot {
    fn drop(&mut self) {
        *self.0.lock() = None;
        self.0.busy.store(false, Ordering::Release);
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
    security: Arc<Security>,
    diagnostics: Arc<Diagnostics>,
    active: Arc<ActiveDevice>,
    restart: Restart,
) -> Result<()> {
    let shared = Arc::new(Shared { platform, security, diagnostics, active, restart });
    let door = Arc::new(Door::default());
    loop {
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) => {
                warn!("accept: {e}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let pass = match door.enter(&stream).map(Arc::new) {
            Ok(p) => p,
            Err(e) => {
                warn!("accept: {e}");
                continue;
            }
        };
        let (shared, door) = (Arc::clone(&shared), Arc::clone(&door));
        let spawned = std::thread::Builder::new()
            .name("sidescreen-session".into())
            .spawn(move || match session(stream, &shared, &pass) {
                Ok(()) if pass.is_trusted() => info!("Connection ended"),
                Ok(()) => {}
                Err(e) if pass.is_trusted() => warn!("Connection ended: {e}"),
                Err(e) => door.warn(&format!("Connection of an unknown device ended: {e}")),
            });
        if let Err(e) = spawned {
            warn!("cannot start session thread: {e}");
        }
    }
}

// ── Handshake ─────────────────────────────────────────────────────────────

/// A phone that has proven its key.
struct Guest {
    sender: Sender,
    receiver: Receiver,
    key: PublicKey,
    transcript: [u8; 32],
    name: String,
}

fn greet<P: Platform>(mut stream: TcpStream, shared: &Shared<P>, pass: &Pass) -> Result<Guest> {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let read = |stream: &TcpStream| {
        read_frame_limited(&mut Until { stream, at: deadline }, MAX_SMALL_MESSAGE).context("handshake")
    };
    let ack = |accepted, message: &str, handshake| {
        json_payload(&HelloAck { protocol_version: PROTOCOL_VERSION, accepted, message: message.into(), handshake })
    };

    let (kind, payload) = read(&stream)?;
    if kind != MessageKind::Hello {
        bail!("expected Hello, got {kind:?}");
    }
    let hello: Hello = parse_json(&payload)?;
    if hello.protocol_version != PROTOCOL_VERSION {
        let message = "The Mac and phone apps have different versions. Update both.";
        write_frame(&mut stream, MessageKind::HelloAck, &ack(false, message, Vec::new())?)?;
        bail!("protocol version {} instead of {PROTOCOL_VERSION}", hello.protocol_version);
    }
    if hello.handshake.len() != 32 || hello.passes.len() != PASSES * 32 {
        bail!("malformed Hello");
    }
    let passes: Vec<[u8; 32]> = hello.passes.chunks_exact(32).filter_map(|p| p.try_into().ok()).collect();
    let announced = shared.security.trusted.announced(&hello.handshake, &passes);
    let mut handshake = handshake(&shared.security.identity, false);
    let answer = {
        // The expensive part. Phones that are probably trusted need not queue.
        let Some(_turn) = pass.greeted(announced) else { bail!("made room for another connection") };
        handshake.read(&hello.handshake)?;
        handshake.write(&[])?
    };
    write_frame(&mut stream, MessageKind::HelloAck, &ack(true, "", answer)?)?;
    let (kind, payload) = read(&stream)?;
    if kind != MessageKind::Handshake {
        bail!("expected Handshake, got {kind:?}");
    }
    let info: DeviceInfo = parse_json(&handshake.read(&payload)?)?;
    let Secured { keys, peer, transcript } = Secured::new(handshake, false)?;
    let (sender, mut receiver) = split(stream, keys)?;
    receiver.allow(MAX_LOBBY_MESSAGE);
    Ok(Guest { sender, receiver, key: peer, transcript, name: clean_name(&info.name) })
}

// ── Before streaming ──────────────────────────────────────────────────────

/// Read from a phone until the connection ends. Until the Mac says so, only
/// the few messages of the lobby have any effect; input has none.
fn read_messages(mut receiver: Receiver, tx: &Queue<Event>, pass: &Pass) -> Result<()> {
    let mut last = Instant::now();
    let mut rate = BEFORE_STREAMING;
    loop {
        let Some((kind, payload)) = receiver.recv()? else {
            if last.elapsed() > PEER_SILENCE_LIMIT {
                bail!("the phone stopped responding");
            }
            continue;
        };
        last = Instant::now();
        if !is_size_right(kind, payload.len()) {
            bail!("{kind:?} with {} bytes before streaming", payload.len());
        }
        if !rate.allow(last) {
            bail!("too many messages");
        }
        pass.on_message();
        let event = match kind {
            MessageKind::Ping => Event::Pong(payload),
            MessageKind::TrustRequest => Event::TrustRequest,
            MessageKind::TrustNonce => Event::TrustNonce(payload),
            MessageKind::TrustAnswer => Event::PhoneAnswer(parse_json(&payload)?),
            MessageKind::StreamLimit => limit(&payload)?,
            MessageKind::Wishes => Event::Wishes(parse_json(&payload)?),
            MessageKind::StartStream => {
                let (answer, wait) = mpsc::channel();
                if tx.send_from_peer(Event::Start(answer)).is_err() {
                    return Ok(());
                }
                match wait.recv() {
                    Ok(Some(input)) => {
                        receiver.allow(MAX_PHONE_MESSAGE);
                        return read_loop(receiver, input, tx);
                    }
                    Ok(None) => continue,
                    Err(_) => return Ok(()), // the connection is ending
                }
            }
            MessageKind::Goodbye => return Ok(()),
            MessageKind::Pong => continue,
            other => bail!("{other:?} before streaming"),
        };
        if tx.send_from_peer(event).is_err() {
            return Ok(());
        }
    }
}

fn limit(payload: &[u8]) -> Result<Event> {
    Ok(Event::Limit(StreamLimit::decode(payload).context("a picture size that no app asks for")?))
}

/// The Mac's side of getting to know a phone, see `sidescreen_security::trust`.
/// It only ever moves forward, so there is one attempt per connection. An
/// attempt that ends early, for whatever reason, makes the next one wait.
enum Trust {
    Idle,
    Committed { attempt: Attempt, nonce: Nonce, until: Instant },
    Shown { attempt: Attempt, comparison: Comparison, mac: bool, phone: bool, until: Instant },
    /// Both confirmed.
    Done,
}

/// Keep the phone informed and handle trust until it may stream. `None` if it
/// left instead.
fn lobby<P: Platform>(
    sender: &mut Sender,
    rx: &Incoming<Event>,
    tx: &Queue<Event>,
    phone: (&str, PublicKey, &[u8; 32]),
    pass: &Pass,
    shared: &Shared<P>,
    (limit, wishes): (&mut StreamLimit, &mut Wishes),
) -> Result<Option<Slot>> {
    let (name, key, transcript) = phone;
    let security = &shared.security;
    let refuse = |sender: &mut Sender, message: &str| -> Result<()> {
        sender.send(MessageKind::TrustAnswer, &json_payload(&TrustAnswer::no(message))?)?;
        Ok(())
    };
    let mut told: Option<HostInfo> = None;
    let mut trust = Trust::Idle;
    let mut known: Option<bool> = None;
    let stranger_until = Instant::now() + STRANGER_TIMEOUT;
    loop {
        let trusted = security.trusted.is_trusted(&key);
        if known != Some(trusted) {
            known = Some(trusted);
            if !pass.identified(&key, trusted) {
                bail!("too many unknown devices");
            }
        }
        if trusted {
            security.trusted.update_name(&key, name);
        }
        let host = HostInfo { name: shared.platform.host_name(), trusted, busy: shared.active.is_busy(), limits: true };
        if told.as_ref() != Some(&host) {
            sender.send(MessageKind::HostInfo, &json_payload(&host)?)?;
            told = Some(host);
        }
        match &trust {
            Trust::Shown { until, .. } if Instant::now() > *until => {
                refuse(sender, "Nobody confirmed the number in time.")?;
                return Ok(None);
            }
            Trust::Committed { until, .. } if Instant::now() > *until => bail!("the phone does not go on"),
            Trust::Shown { .. } => {}
            _ if !trusted && Instant::now() > stranger_until => return Ok(None),
            _ => {}
        }

        match rx.recv_timeout(LOBBY_TICK) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("internal channel closed"),
            Ok(Event::PeerGone(end)) => return end.map(|()| None),
            Ok(Event::Pong(payload)) => {
                sender.send(MessageKind::Pong, &payload)?;
            }
            // Each of these has exactly one place. A phone that sends one
            // anywhere else is not the genuine app.
            Ok(Event::TrustRequest) => {
                let Trust::Idle = trust else { bail!("a second request for trust") };
                match security.approvals.begin(Instant::now()) {
                    Ok(attempt) => {
                        pass.asking();
                        let nonce = generate_nonce();
                        sender.send(MessageKind::TrustCommit, &commitment(transcript, &nonce))?;
                        trust = Trust::Committed { attempt, nonce, until: Instant::now() + TRUST_REPLY_TIMEOUT };
                    }
                    Err(why) => {
                        refuse(sender, &why)?;
                        return Ok(None);
                    }
                }
            }
            Ok(Event::TrustNonce(theirs)) => {
                let Trust::Committed { attempt, nonce, .. } = trust else { bail!("a nonce out of turn") };
                let theirs: Nonce = theirs.as_slice().try_into().map_err(|_| Error::new("malformed nonce"))?;
                let comparison = Comparison::new(transcript, &nonce, &theirs);
                sender.send(MessageKind::TrustReveal, &nonce)?;
                let tx = tx.clone();
                attempt.ask(name, comparison.number(), Box::new(move |ok| {
                    let _ = tx.send(Event::MacAnswer(ok));
                }));
                info!("{name} ({key}) asks to be trusted");
                trust = Trust::Shown { attempt, comparison, mac: false, phone: false, until: Instant::now() + TRUST_TIMEOUT };
            }
            Ok(Event::MacAnswer(accepted)) => {
                if let Trust::Shown { mac, comparison, .. } = &mut trust {
                    if !accepted {
                        refuse(sender, "The Mac did not allow this phone.")?;
                        return Ok(None);
                    }
                    *mac = true;
                    let answer = TrustAnswer::yes(comparison.confirmation(Side::Mac));
                    sender.send(MessageKind::TrustAnswer, &json_payload(&answer)?)?;
                }
            }
            Ok(Event::PhoneAnswer(answer)) => match &mut trust {
                Trust::Committed { .. } | Trust::Shown { .. } if !answer.accepted => return Ok(None),
                Trust::Shown { phone: phone @ false, comparison, .. } => {
                    if !comparison.is_confirmation(Side::Phone, &answer.confirmation) {
                        bail!("the phone confirmed something else");
                    }
                    *phone = true;
                }
                _ => bail!("a confirmation out of turn"),
            },
            Ok(Event::Limit(new)) => *limit = new,
            Ok(Event::Wishes(new)) => *wishes = new,
            Ok(Event::Start(answer)) => {
                let phone = ActivePhone { name: name.into(), key, stream: sender.stream.try_clone()?, events: tx.clone() };
                let slot = security.admit(&shared.active, phone).filter(|_| pass.streaming(&key));
                if slot.is_some() {
                    let _ = answer.send(Some(shared.platform.input()));
                    return Ok(slot);
                }
                told = None; // tell the phone why not
                let _ = answer.send(None);
            }
            Ok(_) => {}
        }
        trust = match trust {
            Trust::Shown { attempt, comparison, mac: true, phone: true, .. } => {
                if let Err(e) = security.trusted.trust(key, name, comparison.admission()) {
                    warn!("{e}");
                    refuse(sender, "The Mac could not save this phone.")?;
                    return Ok(None);
                }
                attempt.succeeded();
                info!("{name} ({key}) is trusted from now on");
                Trust::Done
            }
            other => other,
        };
    }
}

// ── Session ───────────────────────────────────────────────────────────────

fn session<P: Platform>(stream: TcpStream, shared: &Shared<P>, pass: &Arc<Pass>) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let Guest { mut sender, receiver, key, transcript, name } = greet(stream, shared, pass)?;
    let (tx, rx) = queue();
    let reader = {
        let (tx, pass) = (tx.clone(), Arc::clone(pass));
        std::thread::Builder::new().name("sidescreen-input".into()).spawn(move || {
            let end = read_messages(receiver, &tx, &pass);
            let _ = tx.send(Event::PeerGone(end));
        })?
    };
    let (mut limit, mut wishes) = (StreamLimit::default(), Wishes::default());
    let asked = (&mut limit, &mut wishes);
    let result = match lobby(&mut sender, &rx, &tx, (&name, key, &transcript), pass, shared, asked) {
        Ok(Some(slot)) => {
            info!("{name} ({key}) gets the screen");
            let result = stream_to_phone(&mut sender, (&tx, &rx), &key, shared, (limit, wishes));
            // Only now may another phone begin.
            finish(&mut sender, rx, reader);
            drop(slot);
            return result;
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    finish(&mut sender, rx, reader);
    result
}

/// Say goodbye and wait until the reading thread has released the input.
fn finish(sender: &mut Sender, rx: Incoming<Event>, reader: std::thread::JoinHandle<()>) {
    let _ = sender.send(MessageKind::Goodbye, &[]);
    let _ = sender.stream.shutdown(Shutdown::Both);
    drop(rx); // also ends a reader that waits for permission to stream
    let _ = reader.join();
}

fn stream_to_phone<P: Platform>(
    sender: &mut Sender,
    (tx, rx): (&Queue<Event>, &Incoming<Event>),
    key: &PublicKey,
    shared: &Shared<P>,
    (mut limit, mut wishes): (StreamLimit, Wishes),
) -> Result<()> {
    shared.diagnostics.reconnected();

    let mut progress = Progress { sent: 0, acked: 0, in_flight: Arc::new(AtomicUsize::new(0)) };
    shared.restart.set(Some(tx.clone()));
    let start_sound = |out| shared.platform.audio(out);
    let mut sound = Sound { start: &start_sound, tx: tx.clone(), waiting: Arc::default(), stream: None, wanted: false, capture: 0, retry_at: None, retries: 0 };

    let result = loop {
        shared.platform.wishes(&wishes);
        let output = VideoOutput { tx: tx.clone(), in_flight: Arc::clone(&progress.in_flight) };
        let video = match shared.platform.start(output, limit) {
            Ok(v) => v,
            Err(e) => {
                let _ = send_error(sender, "VIDEO_FAILED", &e.to_string());
                break Err(e);
            }
        };
        let is_trusted = || shared.security.trusted.is_trusted(key);
        let asked = (&mut limit, &mut wishes, &mut sound);
        let outcome = stream_loop(sender, video.as_ref(), rx, &mut progress, &shared.diagnostics, &is_trusted, asked);
        drop(video);
        match outcome {
            Ok(Outcome::Ended) => break Ok(()),
            Ok(Outcome::Restart) => {
                if let Some(end) = discard_old_video(rx, &mut progress, (&mut limit, &mut wishes), &mut sound) {
                    break end;
                }
            }
            Err(e) => {
                let _ = send_error(sender, "SESSION_FAILED", &e.to_string());
                break Err(e);
            }
        }
    };

    drop(sound);
    shared.platform.wishes(&Wishes::default());
    shared.restart.set(None);
    result
}

/// The sound of one session. It goes on while the video is started anew.
/// How often a capture that broke is tried again, and the pause before that.
const SOUND_RETRIES: u8 = 3;
const SOUND_RETRY_AFTER: Duration = Duration::from_secs(2);

struct Sound<'a> {
    start: &'a dyn Fn(AudioOutput) -> Result<Box<dyn AudioStream>>,
    tx: Queue<Event>,
    waiting: Arc<AtomicUsize>,
    stream: Option<Box<dyn AudioStream>>,
    wanted: bool,
    capture: usize,
    /// When to try a capture again that broke, and how often that was done
    /// since sound last got through.
    retry_at: Option<Instant>,
    retries: u8,
}

impl Sound<'_> {
    /// Try a capture again that could not start or broke, if sound is wanted:
    /// after a sleeping Mac or a changed audio device it may work again.
    fn retry(&mut self, sender: &mut Sender) -> Result<()> {
        self.retry_at = None;
        if self.wanted && self.stream.is_none() {
            self.wanted = false;
            self.follow(true, sender)?;
        }
        Ok(())
    }

    /// Start or stop as the phone wishes, and tell it what happened. `false`
    /// if nothing was to be done, because the wish is the same as before.
    fn follow(&mut self, wanted: bool, sender: &mut Sender) -> Result<bool> {
        if std::mem::replace(&mut self.wanted, wanted) == wanted {
            return Ok(false);
        }
        self.stream = None;
        self.retry_at = None;
        let mut state = AudioState::default();
        if wanted {
            self.capture += 1;
            let out = AudioOutput { tx: self.tx.clone(), waiting: Arc::clone(&self.waiting), capture: self.capture };
            match (self.start)(out) {
                Ok(stream) => {
                    self.stream = Some(stream);
                    state.capturing = true;
                }
                Err(e) => {
                    warn!("sound: {e}");
                    state.reason = e.to_string();
                }
            }
        }
        sender.send(MessageKind::AudioState, &json_payload(&state)?)?;
        Ok(true)
    }

    fn send(&mut self, sender: &mut Sender, capture: usize, packet: &Packet) -> Result<()> {
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        if capture == self.capture && self.stream.is_some() {
            self.retries = 0;
            sender.send(MessageKind::AudioData, &packet.encode())?;
        }
        Ok(())
    }

    fn failed(&mut self, sender: &mut Sender, capture: usize, reason: String) -> Result<()> {
        if capture == self.capture && self.stream.take().is_some() {
            warn!("sound: {reason}");
            if self.retries < SOUND_RETRIES {
                self.retries += 1;
                self.retry_at = Some(Instant::now() + SOUND_RETRY_AFTER);
            }
            sender.send(MessageKind::AudioState, &json_payload(&AudioState { capturing: false, reason })?)?;
        }
        Ok(())
    }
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
fn discard_old_video(
    rx: &Incoming<Event>,
    progress: &mut Progress,
    (limit, wishes): (&mut StreamLimit, &mut Wishes),
    sound: &mut Sound,
) -> Option<Result<()>> {
    while let Some(event) = rx.try_recv() {
        match event {
            Event::Frame(_) => progress.dropped(),
            Event::Ack(n) => progress.on_ack(n),
            Event::Limit(new) => *limit = new,
            // The sound is followed when the new video begins.
            Event::Wishes(new) => *wishes = new,
            Event::Sound(..) => {
                sound.waiting.fetch_sub(1, Ordering::AcqRel);
            }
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

fn read_loop(mut receiver: Receiver, mut input: Box<dyn InputSink>, tx: &Queue<Event>) -> Result<()> {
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
            MessageKind::Ping if payload.len() <= PING_LIMIT => Event::Pong(payload),
            // A reason the phone did not send, or sent malformed, still ends
            // the stream reset in the same way; only the Mac's note is poorer.
            MessageKind::StreamReset => {
                Event::ResetRequested(parse_json::<StreamResetMessage>(&payload).map_or_else(|_| String::new(), |m| m.reason))
            }
            MessageKind::StreamLimit => limit(&payload)?,
            MessageKind::Wishes => Event::Wishes(parse_json(&payload)?),
            MessageKind::FrameAck => match payload.as_slice().try_into() {
                Ok(n) => Event::Ack(u64::from_be_bytes(n)),
                Err(_) => bail!("malformed FrameAck"),
            },
            MessageKind::Goodbye => return Ok(()),
            MessageKind::Pong => continue,
            // Settled before streaming began.
            MessageKind::TrustRequest | MessageKind::TrustNonce | MessageKind::TrustAnswer => bail!("{kind:?} while streaming"),
            other => {
                warn!("unexpected {other:?} from the phone");
                continue;
            }
        };
        if tx.send_from_peer(event).is_err() {
            return Ok(());
        }
    }
}

fn stream_loop(
    sender: &mut Sender,
    video: &dyn VideoStream,
    rx: &Incoming<Event>,
    progress: &mut Progress,
    diagnostics: &Diagnostics,
    is_trusted: &dyn Fn() -> bool,
    (limit, wishes, sound): (&mut StreamLimit, &mut Wishes, &mut Sound),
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
    if let Some(display) = video.display() {
        sender.send(MessageKind::DisplayState, &json_payload(&display)?)?;
    }
    // A new start of the picture, as after sleep, is a new chance for sound.
    if !sound.follow(wishes.audio, sender)? {
        sound.retry(sender)?;
    }
    video.request_keyframe();
    info!("Streaming {}x{} {}", format.width, format.height, format.codec.as_str());

    let mut codec_config: Option<CodecConfig> = None;
    let mut config_sent = false;
    let mut next_ping = Instant::now() + PING_INTERVAL;
    let mut next_look = Instant::now();

    loop {
        // Before the first picture, and again and again: "Remove" ends the
        // connection at once, but trust can also be taken away in the file.
        if Instant::now() >= next_look {
            if !is_trusted() {
                bail!("The Mac no longer trusts this phone.");
            }
            next_look = Instant::now() + TRUST_CHECK_INTERVAL;
        }
        if sound.retry_at.is_some_and(|t| Instant::now() >= t) {
            sound.retry(sender)?;
        }
        let until = sound.retry_at.map_or(next_ping, |t| t.min(next_ping));
        let wait = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= next_ping {
                    sender.send(MessageKind::Ping, &[])?;
                    next_ping = Instant::now() + PING_INTERVAL;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("internal channel closed"),
            Ok(Event::PeerGone(end)) => return end.map(|()| Outcome::Ended),
            Ok(Event::Restart) => return Ok(Outcome::Restart),
            Ok(Event::VideoFailed(reason)) => return Err(Error::new(reason)),
            Ok(Event::Pong(payload)) => {
                sender.send(MessageKind::Pong, &payload)?;
            }
            Ok(Event::Ack(n)) => progress.on_ack(n),
            Ok(Event::Limit(new)) => {
                if std::mem::replace(limit, new) != new {
                    info!("The phone wants at most {}x{}", new.width, new.height);
                    return Ok(Outcome::Restart);
                }
            }
            Ok(Event::Wishes(new)) => {
                let old = std::mem::replace(wishes, new);
                sound.follow(new.audio, sender)?;
                if (old.mode, old.desktop, old.fps) != (new.mode, new.desktop, new.fps) {
                    return Ok(Outcome::Restart);
                }
            }
            Ok(Event::Sound(capture, packet)) => sound.send(sender, capture, &packet)?,
            Ok(Event::SoundFailed(capture, reason)) => sound.failed(sender, capture, reason)?,
            Ok(Event::ResetRequested(reason)) => {
                info!("Phone asked for a fresh stream: {reason}");
                config_sent = false;
                video.request_keyframe();
                video.phone_reset(&reason);
            }
            Ok(Event::CodecConfig(c)) => {
                codec_config = Some(c);
                config_sent = false;
            }
            // Late messages about trust, which is settled by now.
            Ok(Event::TrustRequest | Event::TrustNonce(_) | Event::PhoneAnswer(_) | Event::MacAnswer(_) | Event::Start(_)) => {}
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }
    /// Lets a test act between two steps that normally follow each other at once.
    pub fn at_the_worst_moment() {
        if let Some(f) = HOOK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    fn phone(key: PublicKey) -> (ActivePhone, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (ActivePhone { name: "p".into(), key, stream, events: queue().0 }, l.accept().unwrap().0)
    }

    /// The user clicks "Remove" while the phone is being let in.
    #[test]
    fn a_phone_that_is_revoked_while_it_starts_does_not_get_the_screen() {
        let key = Identity::generate().public();
        let security = Arc::new(Security::new(Identity::generate(), TrustStore::in_memory()));
        let active = Arc::new(ActiveDevice::default());
        security.trusted.trust(key, "p", sidescreen_security::Admission::random()).unwrap();
        drop(security.admit(&active, phone(key).0).expect("trusted"));

        let (s, a) = (Arc::clone(&security), Arc::clone(&active));
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(move || s.revoke(&key, &a).unwrap())));
        assert!(security.admit(&active, phone(key).0).is_none());
        assert!(!active.is_busy(), "the place is free for the next phone");
    }
}
