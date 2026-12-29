//! Phone side: greet the Mac, get to know it, feed the decoder and send input.

use crate::{
    clean_name, split, Receiver, Sender, Until, HANDSHAKE_TIMEOUT, MAX_MAC_MESSAGE, MAX_SMALL_MESSAGE,
    PEER_SILENCE_LIMIT, PING_INTERVAL, PING_LIMIT, TRUST_REPLY_TIMEOUT, TRUST_TIMEOUT,
};
use crate::limits::{Rate, BEFORE_STREAMING};
use sidescreen_audio::Packet;
use sidescreen_base::{info, warn, Context, Error, Result};
use sidescreen_protocol::{
    json_payload, parse_codec_config, parse_json, read_frame_limited, write_frame, DeviceInfo, Hello, HelloAck,
    AudioState, DisplayState, InputEvent, MessageKind, ProtocolErrorMessage, Wishes, StreamResetMessage, TrustAnswer, VideoChunkAssembler,
    StreamLimit, VideoChunkHeader, VideoConfig, VideoFrameHeader, VideoStreamReceiver, PROTOCOL_VERSION,
};
use sidescreen_security::trust::{commitment_matches, Comparison, Nonce, Side};
use sidescreen_security::{generate_nonce, handshake, Admission, Identity, PublicKey, Secured, TrustStore};
use sidescreen_video::Codec;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub use sidescreen_protocol::HostInfo;

/// Receives the video stream on the phone.
pub trait VideoSink {
    /// (Re)create the decoder. `annexb` holds the parameter sets.
    fn configure(&mut self, config: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()>;
    fn decode(&mut self, access_unit: &[u8], timestamp_micros: u64, keyframe: bool) -> Result<()>;
    /// A piece of the Mac's sound, if it was asked for.
    fn sound(&mut self, _packet: Packet) {}
    /// Called right before `configure`, with a number that no two decoders
    /// across the whole process ever share. Whatever evidence the decoder
    /// this `configure` call is about to make goes on to produce should be
    /// tagged with it, so that `rendered` can be trusted even once the phone
    /// has moved on to another resolution or reconnected. A sink with no way
    /// to tell when a picture is really shown can simply ignore this: then
    /// `rendered` reports nothing, which is read as "not yet", never as
    /// proof that nothing will ever come.
    fn generation(&mut self, _generation: u64) {}
    /// Non-blocking. Real evidence, gathered asynchronously since the last
    /// call, that a decoded picture reached the screen or was at least
    /// handed to it successfully. Must never block the caller: it is polled
    /// from the thread that also reads the USB connection.
    fn rendered(&mut self) -> Vec<Rendered> {
        Vec::new()
    }
}

/// Real evidence for one decoder generation that a picture it produced
/// reached, or was confirmed to reach, the screen. Never created from a
/// decoder merely accepting input: only from its output side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rendered {
    /// The generation `VideoSink::generation` most recently assigned.
    pub generation: u64,
    /// `true`: the platform itself reported the picture rendered onto the
    /// output surface, the strongest evidence available. `false`: the
    /// decoder produced a picture and releasing it to the surface succeeded.
    /// Neither proves the picture reached a physical display.
    pub confirmed: bool,
}

/// A number that no two decoder generations, in this process, across every
/// session and reconnection, ever share. `0` is never handed out, so a sink
/// that never calls back can safely use it as "nothing yet".
static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Why there is no connection (any more), for deciding what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// There is no way to a Mac: no cable, or no USB debugging.
    NoCable,
    /// The cable works, but SideScreen does not run on the Mac.
    NoAnswer,
    /// A connection that worked broke.
    Lost,
    Cancelled,
    /// What came through the cable is not the genuine Mac app, or was changed.
    Insecure,
    /// The picture is larger than this phone can play.
    Picture,
    /// Anything else, with a message that the user should see.
    Other,
}

/// A connection that failed or broke, with a message for the user.
#[derive(Debug, Clone)]
pub struct Failure {
    pub problem: Problem,
    message: String,
}

impl Failure {
    pub fn new(problem: Problem, message: impl Into<String>) -> Self {
        Self { problem, message: message.into() }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Failure {}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::new(Problem::Other, e.to_string())
    }
}
impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Self::new(Problem::Other, e.to_string())
    }
}

/// Stops a connection attempt from another thread.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    requested: AtomicBool,
    stream: Mutex<Option<TcpStream>>,
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.requested.store(true, Ordering::SeqCst);
        if let Some(s) = &*self.0.stream.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = s.shutdown(Shutdown::Both); // ends a blocking read
        }
    }

    fn is_requested(&self) -> bool {
        self.0.requested.load(Ordering::SeqCst)
    }

    fn watch(&self, stream: Option<TcpStream>) {
        *self.0.stream.lock().unwrap_or_else(|e| e.into_inner()) = stream;
    }
}

enum Outgoing {
    Control(MessageKind, Vec<u8>),
    Input(InputEvent),
    Pong(Vec<u8>),
    FrameAck(u64),
    Reset(String),
    Stop,
}

/// What happens on a connection, in the order it happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The Mac's name or state changed.
    Host(HostInfo),
    /// Show this number. If the user says that the Mac shows the same, call
    /// [`Remote::confirm`] with it, otherwise [`Remote::disconnect`].
    Number(Comparison),
    /// Both users confirmed the number. Remember the Mac now, with this.
    Trusted(Admission),
    /// There will be no trust this time, and the connection ends: a connection
    /// has room for one attempt only.
    TrustFailed {
        why: String,
        /// False if the Mac did not even begin, so nothing could be guessed.
        attempted: bool,
    },
    /// The Mac accepted the request to show its screen.
    Streaming,
    /// A picture of this size is about to go to the decoder.
    Picture { width: u32, height: u32 },
    /// What it shows now.
    Display(DisplayState),
    /// Whether its sound is coming.
    Sound(AudioState),
}

/// Controls a connection from another thread. Cheap to clone.
#[derive(Clone)]
pub struct Remote {
    tx: SyncSender<Outgoing>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    trust: Mutex<User>,
    /// Video is wanted. Before that, none is accepted.
    started: AtomicBool,
}

/// What the user on the phone did about trust on this connection.
#[derive(Default)]
struct User {
    /// When they asked for it. Never reset: one attempt per connection.
    asked: Option<Instant>,
    /// The number on the screen.
    shown: Option<Comparison>,
    confirmed: bool,
}

impl Shared {
    fn user(&self) -> MutexGuard<'_, User> {
        self.trust.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Remote {
    fn control(&self, kind: MessageKind, payload: Vec<u8>) {
        let _ = self.tx.try_send(Outgoing::Control(kind, payload));
    }

    /// Ask the Mac for mutual trust. A number follows, or a refusal. Only call
    /// this because the user wants it. Works once per connection.
    pub fn request_trust(&self) {
        let mut user = self.shared.user();
        if user.asked.is_some() {
            warn!("trust was requested on this connection already");
            return;
        }
        user.asked = Some(Instant::now());
        self.control(MessageKind::TrustRequest, Vec::new());
    }

    /// The user has seen this number on both screens. Ignored unless it is the
    /// one that this connection has shown.
    pub fn confirm(&self, seen: &Comparison) {
        let mut user = self.shared.user();
        if user.shown.as_ref() != Some(seen) || user.confirmed {
            warn!("ignoring the confirmation of a number that is not shown");
            return;
        }
        user.confirmed = true;
        let answer = TrustAnswer::yes(seen.confirmation(Side::Phone));
        self.control(MessageKind::TrustAnswer, json_payload(&answer).unwrap_or_default());
    }

    /// Ask for the Mac's screen. Only do this if the Mac is trusted.
    pub fn start(&self) {
        self.shared.started.store(true, Ordering::Release);
        self.control(MessageKind::StartStream, Vec::new());
    }

    /// How large the picture may be, now or once it is asked for. Only for a Mac
    /// whose `HostInfo` says that it knows this.
    pub fn limit(&self, limit: StreamLimit) {
        self.control(MessageKind::StreamLimit, limit.encode());
    }

    /// Sound, display mode and so on, now or once the screen is asked for.
    pub fn wishes(&self, wishes: Wishes) {
        self.control(MessageKind::Wishes, json_payload(&wishes).unwrap_or_default());
    }

    /// Never blocks. Moves may be dropped when the queue is full; presses and
    /// releases wait in the queue's reserve because moves stop first.
    pub fn send_input(&self, event: InputEvent) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(Outgoing::Input(event)) {
            warn!("input queue full, event dropped");
        }
    }

    pub fn disconnect(&self) {
        let _ = self.tx.try_send(Outgoing::Stop);
    }
}

/// This phone, as it introduces itself.
pub struct Me {
    pub identity: Identity,
    pub name: String,
    pub app_version: String,
    /// The Macs it trusts.
    pub trusted: Arc<TrustStore>,
}

/// A secure connection to a Mac. Nothing is trusted or streamed yet.
pub struct Connection {
    /// Proven by the handshake.
    pub key: PublicKey,
    pub host: HostInfo,
    pub remote: Remote,
    transcript: [u8; 32],
    sender: Sender,
    receiver: Receiver,
    outgoing: mpsc::Receiver<Outgoing>,
}

/// Find out which Mac is at the other end of the cable.
pub fn connect(addr: SocketAddr, me: &Me, cancel: &Cancel) -> Result<Connection, Failure> {
    let result = greet(addr, me, cancel);
    cancel.watch(None);
    // Also covers a cancellation in the very last moment.
    if cancel.is_requested() {
        return Err(Failure::new(Problem::Cancelled, "Cancelled."));
    }
    result
}

fn greet(addr: SocketAddr, me: &Me, cancel: &Cancel) -> Result<Connection, Failure> {
    let fail = |problem, message: &str| Err(Failure::new(problem, message));
    let other = |e: &dyn std::fmt::Display| Failure::new(Problem::Insecure, format!("The connection is not secure: {e}"));
    // Before connecting: the Mac does not wait long for the first message if many
    // others want to connect.
    let mut handshake = handshake(&me.identity, true);
    let first = handshake.write(&[]).map_err(|e| other(&e))?;
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        app_version: me.app_version.clone(),
        passes: me.trusted.passes(&first).concat(),
        handshake: first,
    };
    let hello = json_payload(&hello).map_err(Error::from)?;

    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else {
        return fail(Problem::NoCable, "No Mac is connected.");
    };
    cancel.watch(Some(stream.try_clone()?));
    if cancel.is_requested() {
        return fail(Problem::Cancelled, "Cancelled."); // requested before `watch`
    }
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;

    const NO_ANSWER: &str = "SideScreen is not open on the Mac.";
    if write_frame(&mut stream, MessageKind::Hello, &hello).is_err() {
        return fail(Problem::NoAnswer, NO_ANSWER);
    }

    // With an adb tunnel the connection opens even if nothing listens on the
    // Mac; it is then closed before any answer.
    let answer = read_frame_limited(&mut Until { stream: &stream, at: deadline }, MAX_SMALL_MESSAGE);
    let Ok((kind, payload)) = answer else {
        return fail(Problem::NoAnswer, NO_ANSWER);
    };
    if kind != MessageKind::HelloAck {
        return fail(Problem::Other, &format!("Unexpected answer from the Mac ({kind:?})"));
    }
    let ack: HelloAck = parse_json(&payload).map_err(Error::from)?;
    if !ack.accepted {
        return fail(Problem::Other, &clean_message(&ack.message));
    }
    handshake.read(&ack.handshake).map_err(|e| other(&e))?;
    let info = DeviceInfo { name: clean_name(&me.name), app_version: me.app_version.clone() };
    let last = handshake.write(&json_payload(&info).map_err(Error::from)?).map_err(|e| other(&e))?;
    if write_frame(&mut stream, MessageKind::Handshake, &last).is_err() {
        return fail(Problem::NoAnswer, NO_ANSWER);
    }
    let Secured { keys, peer, transcript } = Secured::new(handshake, true).map_err(|e| other(&e))?;
    let (sender, mut receiver) = split(stream, keys)?;

    let host = loop {
        match receiver.recv() {
            Ok(Some((MessageKind::HostInfo, p))) => break host_info(&p)?,
            Ok(Some((kind, _))) => return fail(Problem::Other, &format!("Unexpected message from the Mac: {kind:?}")),
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => return fail(Problem::NoAnswer, "The Mac does not answer."),
            Err(e) => return fail(Problem::NoAnswer, &format!("The Mac does not answer: {e}")),
        }
    };
    info!("Found {} ({peer}), trusted there: {}", host.name, host.trusted);

    let (tx, outgoing) = mpsc::sync_channel(512);
    let remote = Remote { tx, shared: Arc::default() };
    Ok(Connection { key: peer, host, remote, transcript, sender, receiver, outgoing })
}

fn host_info(payload: &[u8]) -> Result<HostInfo, Failure> {
    let mut host: HostInfo = parse_json(payload).map_err(Error::from)?;
    host.name = clean_name(&host.name);
    Ok(host)
}

/// Texts from the Mac are shown to the user: keep them short and printable.
fn clean_message(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

impl Connection {
    /// Stay connected until either side ends it. `Ok` is a normal ending.
    /// `events` and `sink` are called on this thread.
    pub fn run(self, sink: &mut dyn VideoSink, events: &mut dyn FnMut(Event)) -> Result<(), Failure> {
        let Connection { remote, transcript, mut sender, mut receiver, outgoing, .. } = self;

        let user_stopped = AtomicBool::new(false);
        let user_stopped = &user_stopped;

        std::thread::scope(|scope| {
            let socket = sender.stream.try_clone()?;
            let writer = std::thread::Builder::new()
                .name("sidescreen-send".into())
                .spawn_scoped(scope, move || {
                    if write_loop(&mut sender, &outgoing) {
                        user_stopped.store(true, Ordering::Release);
                    }
                    // Unblocks the reading side.
                    let _ = sender.stream.shutdown(Shutdown::Both);
                })?;

            let result = read_loop(&mut receiver, &transcript, sink, events, &remote, user_stopped);
            // A read error after the user pressed "disconnect" is expected.
            let user_stopped = user_stopped.load(Ordering::Acquire);
            remote.disconnect();
            let _ = socket.shutdown(Shutdown::Read);
            let _ = writer.join();
            if user_stopped { Ok(()) } else { result }
        })
    }
}

/// Returns true if it ended because of [`Remote::disconnect`].
fn write_loop(sender: &mut Sender, outgoing: &mpsc::Receiver<Outgoing>) -> bool {
    loop {
        let sent = match outgoing.recv_timeout(PING_INTERVAL) {
            Err(mpsc::RecvTimeoutError::Timeout) => sender.send(MessageKind::Ping, &[]),
            Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            Ok(Outgoing::Stop) => {
                let _ = sender.send(MessageKind::Goodbye, &[]);
                return true;
            }
            Ok(Outgoing::Control(kind, payload)) => sender.send(kind, &payload),
            Ok(Outgoing::FrameAck(n)) => sender.send(MessageKind::FrameAck, &n.to_be_bytes()),
            Ok(Outgoing::Pong(p)) => sender.send(MessageKind::Pong, &p),
            Ok(Outgoing::Input(ev)) => json_payload(&ev)
                .map_err(Into::into)
                .and_then(|p| sender.send(MessageKind::InputEvent, &p)),
            Ok(Outgoing::Reset(reason)) => json_payload(&StreamResetMessage { reason })
                .map_err(Into::into)
                .and_then(|p| sender.send(MessageKind::StreamReset, &p)),
        };
        if let Err(e) = sent {
            warn!("send: {e}");
            return false;
        }
    }
}

/// The phone's side of getting to know a Mac, see `sidescreen_security::trust`.
/// It only ever moves forward, so there is one attempt per connection.
enum Trust {
    /// Nothing from the Mac yet. Whether it may begin is up to the user.
    Idle,
    Committed { commitment: [u8; 32], my_nonce: Nonce, until: Instant },
    /// The number is on both screens.
    Shown { comparison: Comparison, mac_confirmed: bool, until: Instant },
    /// Both confirmed.
    Done,
}

/// Whether the connection goes on.
#[derive(PartialEq, Eq)]
enum Next {
    Continue,
    End,
}

/// The Mac did something that the genuine app never does.
fn breach(what: &str) -> Failure {
    warn!("breach of the protocol: {what}");
    Failure::new(Problem::Insecure, "The connection is not secure. Unplug the cable and try again.")
}

impl Trust {
    /// Handle one of the Mac's messages about trust. Every message has exactly
    /// one place; anywhere else it ends the connection.
    fn on_message(
        &mut self,
        kind: MessageKind,
        payload: &[u8],
        transcript: &[u8; 32],
        remote: &Remote,
        events: &mut dyn FnMut(Event),
    ) -> Result<Next, Failure> {
        let user_asked = remote.shared.user().asked.is_some();
        if kind == MessageKind::TrustAnswer && user_asked {
            let answer: TrustAnswer = parse_json(payload).map_err(Error::from)?;
            if !answer.accepted {
                // Never gives the Mac anything, so it is fine at any time.
                let attempted = !matches!(self, Self::Idle);
                events(Event::TrustFailed { why: clean_message(&answer.message), attempted });
                return Ok(Next::End);
            }
            let Self::Shown { comparison, mac_confirmed: mac_confirmed @ false, .. } = self else {
                return Err(breach("a confirmation out of turn"));
            };
            if !comparison.is_confirmation(Side::Mac, &answer.confirmation) {
                return Err(breach("the Mac confirmed something else"));
            }
            *mac_confirmed = true;
            return Ok(Next::Continue);
        }
        *self = match (kind, &*self) {
            (MessageKind::TrustCommit, Self::Idle) if user_asked => {
                let commitment = payload.try_into().map_err(|_| breach("a malformed commitment"))?;
                let my_nonce = generate_nonce();
                remote.control(MessageKind::TrustNonce, my_nonce.to_vec());
                Self::Committed { commitment, my_nonce, until: Instant::now() + TRUST_REPLY_TIMEOUT }
            }
            (MessageKind::TrustReveal, Self::Committed { commitment, my_nonce, .. }) => {
                let mac_nonce: Nonce = payload.try_into().map_err(|_| breach("a malformed nonce"))?;
                if !commitment_matches(commitment, transcript, &mac_nonce) {
                    return Err(breach("the nonce does not fit the commitment"));
                }
                let comparison = Comparison::new(transcript, &mac_nonce, my_nonce);
                remote.shared.user().shown = Some(comparison.clone());
                events(Event::Number(comparison.clone()));
                Self::Shown { comparison, mac_confirmed: false, until: Instant::now() + TRUST_TIMEOUT }
            }
            _ => return Err(breach(&format!("{kind:?} out of turn"))),
        };
        Ok(Next::Continue)
    }

    /// Finish once both users have confirmed, or give up after a while.
    fn check(&mut self, remote: &Remote, events: &mut dyn FnMut(Event)) -> Next {
        let (now, asked) = (Instant::now(), remote.shared.user().asked);
        let late = match self {
            Self::Idle => asked.is_some_and(|t| now > t + TRUST_REPLY_TIMEOUT).then_some("The Mac does not answer."),
            Self::Committed { until, .. } => (now > *until).then_some("The Mac does not answer."),
            Self::Shown { mac_confirmed: true, comparison, .. } if remote.shared.user().confirmed => {
                events(Event::Trusted(comparison.admission()));
                *self = Self::Done;
                None
            }
            Self::Shown { until, .. } => (now > *until).then_some("Nobody confirmed the number in time."),
            Self::Done => None,
        };
        let Some(why) = late else { return Next::Continue };
        events(Event::TrustFailed { why: why.into(), attempted: !matches!(self, Self::Idle) });
        Next::End
    }
}

struct VideoState {
    config: Option<VideoConfig>,
    receiver: VideoStreamReceiver,
    assembler: VideoChunkAssembler,
    decoder_ready: bool,
    /// When decoding failed, or the decoder took too long, recently.
    errors: Vec<Instant>,
    /// Set once the decoder is configured; cleared by real evidence of a
    /// picture (see `Rendered`), never by the decoder merely accepting
    /// input. Past this moment with nothing shown, the decoder is presumed
    /// stuck rather than waited on forever.
    awaiting_picture: Option<Instant>,
    /// The generation `configure`'s sink was last told about. `rendered()`
    /// evidence tagged with anything else is from a decoder that is no
    /// longer the one being waited on, and is ignored.
    generation: u64,
    /// Whether this generation's evidence, if any arrived, was the platform
    /// confirming the picture was shown, not only that it was handed over.
    confirmed: bool,
}

/// A decoder that fails this often in the same stretch has had a fair chance;
/// one bad moment does not condemn a resolution that may simply need a retry.
const TOO_MANY_ERRORS: usize = 3;
const ERRORS_WITHIN: Duration = Duration::from_secs(20);

/// How long a freshly configured decoder gets to show a first picture, before
/// it is treated the same as a decode error. Grows with repeated trouble
/// (bounded by `TOO_MANY_ERRORS`), so a slow but genuine start is not punished
/// as harshly as a decoder that is truly stuck.
const FIRST_PICTURE_TIMEOUT: Duration = Duration::from_secs(2);

fn picture_timeout(failures_so_far: usize) -> Duration {
    FIRST_PICTURE_TIMEOUT * (failures_so_far.min(TOO_MANY_ERRORS) as u32 + 1)
}

fn cannot_play(e: &Error) -> Failure {
    Failure::new(Problem::Picture, format!("This phone cannot play the picture: {e}"))
}

fn read_loop(
    receiver: &mut Receiver,
    transcript: &[u8; 32],
    sink: &mut dyn VideoSink,
    events: &mut dyn FnMut(Event),
    remote: &Remote,
    stopped: &AtomicBool,
) -> Result<(), Failure> {
    let mut video = VideoState {
        config: None,
        receiver: VideoStreamReceiver::new(),
        assembler: VideoChunkAssembler::default(),
        decoder_ready: false,
        errors: Vec::new(),
        awaiting_picture: None,
        generation: 0,
        confirmed: false,
    };
    let mut trust = Trust::Idle;
    let mut rate = BEFORE_STREAMING;
    // A genuine Mac sends some hundred pieces of sound per second.
    let mut sound_rate = Rate::new(200, 200);
    let mut streaming = false;
    let mut last = Instant::now();
    loop {
        // Data that was already received can still be read after a shutdown.
        if stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        if trust.check(remote, events) == Next::End {
            return Ok(());
        }
        // Non-blocking: the only real proof that anything has actually come
        // out of the decoder, as opposed to merely having been fed into it.
        for seen in sink.rendered() {
            video.absorb(seen);
        }
        // A socket read returns at least this often even with nothing to
        // read, so a decoder that never shows anything is still caught.
        if video.awaiting_picture.is_some_and(|t| Instant::now() >= t) {
            if let Some(failure) = video.fail(remote, "the decoder produced no picture in time".into()) {
                return Err(failure);
            }
        }
        let started = remote.shared.started.load(Ordering::Acquire);
        if started {
            receiver.allow(MAX_MAC_MESSAGE);
        }
        let message = receiver.recv().map_err(|e| Failure::new(Problem::Lost, format!("Connection lost: {e}")))?;
        let Some((kind, payload)) = message else {
            if last.elapsed() > PEER_SILENCE_LIMIT {
                return Err(Failure::new(Problem::Lost, "The Mac stopped responding."));
            }
            continue;
        };
        last = Instant::now();
        let is_video = matches!(kind, MessageKind::VideoConfig | MessageKind::CodecConfig | MessageKind::VideoFrame);
        if started && kind == MessageKind::AudioData {
            // After a stall many arrive at once; what is too much is left out.
            if sound_rate.allow(last) {
                sink.sound(Packet::decode(&payload).ok_or_else(|| breach("a malformed piece of sound"))?);
            }
            continue;
        }
        if !(is_video && started) && !rate.allow(last) {
            return Err(breach("too many messages"));
        }
        if kind == MessageKind::Ping && payload.len() > PING_LIMIT {
            return Err(breach("a large ping"));
        }
        match kind {
            MessageKind::HostInfo => events(Event::Host(host_info(&payload)?)),
            MessageKind::TrustCommit | MessageKind::TrustReveal | MessageKind::TrustAnswer => {
                if trust.on_message(kind, &payload, transcript, remote, events)? == Next::End {
                    return Ok(());
                }
            }
            MessageKind::VideoConfig | MessageKind::CodecConfig | MessageKind::VideoFrame | MessageKind::StreamStarted
                if !remote.shared.started.load(Ordering::Acquire) =>
            {
                warn!("the Mac sent video that was not asked for");
            }
            MessageKind::DisplayState if started => {
                let mut state: DisplayState = parse_json(&payload).map_err(Error::from)?;
                state.note = clean_message(&state.note);
                events(Event::Display(state));
            }
            MessageKind::AudioState if started => {
                let mut state: AudioState = parse_json(&payload).map_err(Error::from)?;
                state.reason = clean_message(&state.reason);
                events(Event::Sound(state));
            }
            MessageKind::VideoConfig => {
                let config: VideoConfig = parse_json(&payload).map_err(Error::from)?;
                info!("Video {}x{} {}", config.width, config.height, config.codec);
                if !std::mem::replace(&mut streaming, true) {
                    events(Event::Streaming);
                }
                events(Event::Picture { width: config.width, height: config.height });
                video.receiver.on_config(config.clone());
                video.config = Some(config);
                video.decoder_ready = false;
            }
            MessageKind::CodecConfig => {
                let config = video.config.as_ref().context("CodecConfig before VideoConfig")?;
                let (id, annexb) = parse_codec_config(&payload).map_err(Error::from)?;
                let codec = Codec::from_wire_id(id).context("unknown codec")?;
                // The decoder flatly refusing this configuration is strong
                // evidence against the resolution itself, so it is not given
                // the bounded retries that a decode error or a timeout are:
                // trying again would most likely fail the same way.
                video.generation = next_generation();
                video.confirmed = false;
                sink.generation(video.generation);
                sink.configure(config, codec, annexb).map_err(|e| cannot_play(&e))?;
                video.receiver.on_reset();
                video.assembler.reset();
                video.decoder_ready = true;
                video.awaiting_picture = Some(Instant::now() + picture_timeout(video.errors.len()));
            }
            MessageKind::VideoFrame => {
                let result = video.on_chunk(&payload, sink);
                // Confirm every frame, decoded or not: the Mac waits for it.
                // Blocking is fine here, it only slows the Mac down.
                if let Some(n) = last_chunk_of(&payload) {
                    let _ = remote.tx.send(Outgoing::FrameAck(n));
                }
                match result {
                    // Reaching the decoder is not the same as a picture
                    // coming out of it: only `sink.rendered()`, polled above,
                    // is ever allowed to clear `awaiting_picture` or `errors`.
                    Ok(true) | Ok(false) => {}
                    Err(e) => {
                        warn!("video: {e}; requesting a fresh stream");
                        if let Some(failure) = video.fail(remote, e.to_string()) {
                            return Err(failure);
                        }
                    }
                }
            }
            MessageKind::Ping => {
                let _ = remote.tx.try_send(Outgoing::Pong(payload));
            }
            MessageKind::StreamStarted => video.receiver.on_stream_started(),
            MessageKind::Pong => {}
            MessageKind::StreamStopped | MessageKind::Goodbye => return Ok(()),
            MessageKind::Error => {
                let e: ProtocolErrorMessage = parse_json(&payload).map_err(Error::from)?;
                return Err(Failure::new(Problem::Other, clean_message(&e.message)));
            }
            other => warn!("unexpected {other:?} from the Mac"),
        }
    }
}

/// Sequence number if this chunk completes a frame.
fn last_chunk_of(payload: &[u8]) -> Option<u64> {
    let header = VideoFrameHeader::decode(payload).ok()?;
    let chunk = VideoChunkHeader::decode(&payload[VideoFrameHeader::WIRE_LEN..]).ok()?;
    (chunk.index + 1 == chunk.count).then_some(header.sequence)
}

impl VideoState {
    /// `true` if an access unit actually reached the decoder: that is the
    /// best proof from here that it is alive, not merely that this chunk
    /// happened to be the last piece of a frame.
    fn on_chunk(&mut self, payload: &[u8], sink: &mut dyn VideoSink) -> Result<bool> {
        // After a reset, ignore frames until new parameter sets arrive.
        if !self.decoder_ready {
            return Ok(false);
        }
        const DATA: usize = VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN;
        let header = VideoFrameHeader::decode(payload)?;
        let chunk = VideoChunkHeader::decode(&payload[VideoFrameHeader::WIRE_LEN..])?;
        let Some((header, access_unit)) = self.assembler.push(&header, &chunk, &payload[DATA..])? else {
            return Ok(false);
        };
        if self.receiver.on_frame(&header)? {
            sink.decode(&access_unit, header.timestamp_micros, header.keyframe)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Real evidence, if it is for the decoder currently being waited on:
    /// whatever trouble came before it is behind that decoder now, not
    /// evidence against it. Evidence for any other generation — a decoder
    /// already replaced by a resolution change or a reconnect — changes
    /// nothing here.
    fn absorb(&mut self, seen: Rendered) {
        if seen.generation == self.generation {
            self.awaiting_picture = None;
            self.errors.clear();
            self.confirmed |= seen.confirmed;
        }
    }

    /// A decode error, or a decoder that took too long: ask the Mac for a
    /// fresh stream unless this has happened often enough lately to call the
    /// resolution itself the problem rather than a bad moment.
    fn fail(&mut self, remote: &Remote, why: String) -> Option<Failure> {
        let now = Instant::now();
        self.errors.retain(|t| now - *t < ERRORS_WITHIN);
        self.errors.push(now);
        self.awaiting_picture = None;
        if self.errors.len() >= TOO_MANY_ERRORS {
            return Some(Failure::new(Problem::Picture, format!("This phone cannot play the picture: {why}")));
        }
        self.receiver.on_reset();
        self.assembler.reset();
        self.decoder_ready = false;
        let _ = remote.tx.try_send(Outgoing::Reset(why));
        None
    }
}

#[cfg(test)]
mod decoder_tests {
    use super::*;
    use sidescreen_protocol::split_video_payload;

    fn remote() -> (Remote, mpsc::Receiver<Outgoing>) {
        let (tx, rx) = mpsc::sync_channel(8);
        (Remote { tx, shared: Arc::default() }, rx)
    }

    fn ready() -> VideoState {
        let mut receiver = VideoStreamReceiver::new();
        receiver.on_config(VideoConfig { width: 1280, height: 720, fps: 60, codec: "h264".into(), bitrate_bps: 0 });
        VideoState {
            config: None,
            receiver,
            assembler: VideoChunkAssembler::default(),
            decoder_ready: true,
            errors: Vec::new(),
            awaiting_picture: None,
            generation: 0,
            confirmed: false,
        }
    }

    /// Does nothing but remember that it was asked to decode.
    #[derive(Default)]
    struct Mute(usize);
    impl VideoSink for Mute {
        fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
            Ok(())
        }
        fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
            self.0 += 1;
            Ok(())
        }
    }

    fn chunks(keyframe: bool, sequence: u64) -> Vec<Vec<u8>> {
        let header = VideoFrameHeader { timestamp_micros: 1, sequence, keyframe, width: 1280, height: 720, codec: 0 };
        split_video_payload(&header, &[7; 10]).unwrap()
    }

    /// One chunk of a frame that never completes: it truthfully says there is
    /// a second chunk still coming, which in this test never does — as real
    /// as a chunk the cable drops.
    fn one_of_two_chunks(keyframe: bool, sequence: u64) -> Vec<u8> {
        let header = VideoFrameHeader { timestamp_micros: 1, sequence, keyframe, width: 1280, height: 720, codec: 0 };
        let meta = VideoChunkHeader { index: 0, count: 2, total_len: 20 };
        let mut payload = Vec::new();
        payload.extend_from_slice(&header.encode());
        payload.extend_from_slice(&meta.encode());
        payload.extend_from_slice(&[7; 10]);
        payload
    }

    #[test]
    fn a_complete_keyframe_reaches_the_decoder() {
        let mut v = ready();
        let mut sink = Mute::default();
        let mut decoded = false;
        for chunk in chunks(true, 1) {
            decoded |= v.on_chunk(&chunk, &mut sink).unwrap();
        }
        assert!(decoded && sink.0 == 1);
    }

    /// A frame whose chunks never all arrive: as real as a packet that the
    /// cable drops. Nothing errors, and nothing ever reaches the decoder
    /// either, which is exactly the silent stall the timeout is for.
    #[test]
    fn an_incomplete_frame_never_reaches_the_decoder() {
        let mut v = ready();
        let mut sink = Mute::default();
        assert_eq!(v.on_chunk(&one_of_two_chunks(true, 1), &mut sink).unwrap(), false);
        assert_eq!(sink.0, 0, "never decoded: exactly the silent stall the timeout is for");
    }

    #[test]
    fn a_bad_moment_is_retried_before_the_resolution_is_blamed() {
        let (remote, rx) = remote();
        let mut v = ready();
        for n in 1..TOO_MANY_ERRORS {
            v.decoder_ready = true;
            assert!(v.fail(&remote, format!("try {n}")).is_none(), "retried, not given up");
            assert!(!v.decoder_ready, "reset for a fresh attempt");
            assert!(matches!(rx.try_recv(), Ok(Outgoing::Reset(_))), "asked the Mac for a fresh stream");
        }
        let failure = v.fail(&remote, "the last straw".into()).expect("evidence enough by now");
        assert_eq!(failure.problem, Problem::Picture);
        assert!(rx.try_recv().is_err(), "no further retry once given up");
    }

    /// The decoder merely accepting input is never, on its own, proof that a
    /// picture came out of it: that is exactly the bug a decoder that stalls
    /// after accepting a first access unit would otherwise hide behind.
    #[test]
    fn reaching_the_decoder_alone_proves_nothing_against_the_resolution() {
        let (remote, _rx) = remote();
        let mut v = ready();
        v.generation = 9;
        v.fail(&remote, "one bad moment".into());
        assert!(!v.errors.is_empty());
        // As a fresh CodecConfig would leave things: ready again, and a
        // deadline running for a first real picture.
        v.decoder_ready = true;
        v.awaiting_picture = Some(Instant::now() + Duration::from_secs(60));
        let mut sink = Mute::default();
        for chunk in chunks(true, 1) {
            v.on_chunk(&chunk, &mut sink).unwrap();
        }
        assert_eq!(sink.0, 1, "the access unit did reach the decoder");
        assert!(!v.errors.is_empty(), "but that alone clears no trouble");
        assert!(v.awaiting_picture.is_some(), "nor does it satisfy the wait for a first picture");
    }

    /// Real evidence for the decoder currently being waited on clears the
    /// trouble that came before it.
    #[test]
    fn real_evidence_for_the_current_generation_clears_the_trouble() {
        let (remote, _rx) = remote();
        let mut v = ready();
        v.generation = 9;
        v.fail(&remote, "one bad moment".into());
        assert!(!v.errors.is_empty());
        v.absorb(Rendered { generation: 9, confirmed: false });
        assert!(v.errors.is_empty(), "real evidence clears the trouble that came before it");
    }

    /// Evidence tagged with a generation that is not the one being waited on
    /// — a decoder already replaced by a resolution change or a reconnect —
    /// must never be mistaken for proof that the current one is working.
    #[test]
    fn stale_evidence_from_a_replaced_decoder_is_ignored() {
        let (remote, _rx) = remote();
        let mut v = ready();
        v.generation = 9;
        v.fail(&remote, "one bad moment".into());
        assert!(!v.errors.is_empty());
        v.absorb(Rendered { generation: 8, confirmed: true });
        assert!(!v.errors.is_empty(), "evidence for a decoder that is gone proves nothing about this one");
        assert!(!v.confirmed);
    }

    #[test]
    fn confirmed_evidence_is_remembered_once_seen() {
        let mut v = ready();
        v.generation = 1;
        assert!(!v.confirmed);
        v.absorb(Rendered { generation: 1, confirmed: true });
        assert!(v.confirmed);
        // A later, weaker signal for the same generation does not retract it.
        v.absorb(Rendered { generation: 1, confirmed: false });
        assert!(v.confirmed, "once confirmed, a plain released-to-the-screen signal does not downgrade it");
    }

    #[test]
    fn every_configured_decoder_gets_its_own_generation() {
        let a = next_generation();
        let b = next_generation();
        assert_ne!(a, b, "no two decoders, anywhere in the process, ever share one");
        assert_ne!(a, 0, "0 is reserved for a sink that never calls back");
        assert_ne!(b, 0);
    }

    #[test]
    fn the_wait_for_a_first_picture_is_bounded_and_grows_with_trouble() {
        assert!(picture_timeout(0) < picture_timeout(1));
        assert!(picture_timeout(1) < picture_timeout(2));
        assert_eq!(picture_timeout(TOO_MANY_ERRORS), picture_timeout(TOO_MANY_ERRORS + 50), "capped, not unbounded");
    }
}
