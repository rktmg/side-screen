//! Phone side: connect, pair, feed the decoder and send input.

use crate::{
    clean_name, split, Receiver, Sender, Until, HANDSHAKE_TIMEOUT, MAX_MAC_MESSAGE, MAX_UNPAIRED_MESSAGE,
    PEER_SILENCE_LIMIT, PING_INTERVAL,
};
use sidescreen_base::{info, warn, Context, Error, Result};
use sidescreen_protocol::{
    json_payload, parse_codec_config, parse_json, read_frame_limited, write_frame, Hello, HelloAck,
    InputEvent, MessageKind, ProtocolErrorMessage, StreamResetMessage, VideoChunkAssembler,
    VideoChunkHeader, VideoConfig, VideoFrameHeader, VideoStreamReceiver, PROTOCOL_VERSION,
};
use sidescreen_security::{
    generate_nonce, pake_start, ChannelError, SessionKeys, CLIENT_CONFIRM, HOST_CONFIRM,
};
use sidescreen_video::Codec;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Receives the video stream on the phone.
pub trait VideoSink {
    /// (Re)create the decoder. `annexb` holds the parameter sets.
    fn configure(&mut self, config: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()>;
    fn decode(&mut self, access_unit: &[u8], timestamp_micros: u64, keyframe: bool) -> Result<()>;
}

/// Why there is no connection (any more), for deciding what to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Nothing answers: no cable, no USB debugging, or the Mac app is closed.
    Unreachable,
    WrongCode,
    /// The Mac pauses after wrong codes.
    TooManyTries,
    /// The Mac streams to another phone, or has not noticed yet that an
    /// earlier connection broke.
    Busy,
    /// A paired connection broke.
    Lost,
    Cancelled,
    /// Anything else; trying again would give the same result.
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
    Input(InputEvent),
    Pong(Vec<u8>),
    FrameAck(u64),
    Reset(String),
    Stop,
}

/// Sends input to the Mac and ends the session. Cheap to clone.
#[derive(Clone)]
pub struct Remote {
    tx: SyncSender<Outgoing>,
}

impl Remote {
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

/// A paired connection that is not streaming yet.
pub struct Connection {
    pub host_name: String,
    pub remote: Remote,
    sender: Sender,
    receiver: Receiver,
    outgoing: mpsc::Receiver<Outgoing>,
}

/// Connect to the Mac and pair with the six-digit code.
pub fn connect(addr: SocketAddr, code: &str, device_name: &str, app_version: &str) -> Result<Connection, Failure> {
    connect_cancellable(addr, code, device_name, app_version, &Cancel::default())
}

/// Like [`connect`], but `cancel` can end it at any time.
pub fn connect_cancellable(
    addr: SocketAddr,
    code: &str,
    device_name: &str,
    app_version: &str,
    cancel: &Cancel,
) -> Result<Connection, Failure> {
    let result = pair(addr, code, device_name, app_version, cancel);
    cancel.watch(None);
    // Also covers a cancellation in the very last moment.
    if cancel.is_requested() {
        return Err(Failure::new(Problem::Cancelled, "Cancelled."));
    }
    result
}

fn pair(
    addr: SocketAddr,
    code: &str,
    device_name: &str,
    app_version: &str,
    cancel: &Cancel,
) -> Result<Connection, Failure> {
    let fail = |problem, message: &str| Err(Failure::new(problem, message));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else {
        return fail(
            Problem::Unreachable,
            "Can't reach the Mac. Check the cable, allow USB debugging on this phone, and open SideScreen on the Mac.",
        );
    };
    cancel.watch(Some(stream.try_clone()?));
    if cancel.is_requested() {
        return fail(Problem::Cancelled, "Cancelled."); // requested before `watch`
    }
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;

    let client_nonce = generate_nonce();
    let (pake, pake_message) = pake_start(code);
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        app_version: app_version.into(),
        device_name: clean_name(device_name),
        client_nonce,
        pake_message,
    };
    const NO_ANSWER: &str = "The Mac did not answer. Open SideScreen on the Mac and try again.";
    let hello = json_payload(&hello).map_err(Error::from)?;
    if write_frame(&mut stream, MessageKind::Hello, &hello).is_err() {
        return fail(Problem::Unreachable, NO_ANSWER);
    }

    // With an adb tunnel the connection opens even if nothing listens on the
    // Mac; it is then closed before any answer.
    let answer = read_frame_limited(&mut Until { stream: &stream, at: deadline }, MAX_UNPAIRED_MESSAGE);
    let Ok((kind, payload)) = answer else {
        return fail(Problem::Unreachable, NO_ANSWER);
    };
    if kind != MessageKind::HelloAck {
        return fail(Problem::Other, &format!("Unexpected answer from the Mac ({kind:?})"));
    }
    let ack: HelloAck = parse_json(&payload).map_err(Error::from)?;
    if !ack.accepted {
        // The protocol carries only the text, which this crate itself writes.
        let problem = match ack.message.as_str() {
            crate::BUSY => Problem::Busy,
            m if m.starts_with("Too many wrong codes") => Problem::TooManyTries,
            _ => Problem::Other,
        };
        return fail(problem, &ack.message);
    }

    let secret = pake.finish(&ack.pake_message).map_err(Error::from)?;
    let keys = SessionKeys::for_client(&secret, &client_nonce, &ack.host_nonce);
    let (mut sender, mut receiver) = split(stream, keys, deadline)?;
    sender.send(MessageKind::PairingConfirm, CLIENT_CONFIRM)?;

    loop {
        match receiver.recv() {
            Ok(Some((MessageKind::PairingConfirm, p))) if p == HOST_CONFIRM => break,
            Ok(Some((kind, _))) => return fail(Problem::Other, &format!("Unexpected message while pairing: {kind:?}")),
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => return fail(Problem::Unreachable, "The Mac took too long to answer. Try again."),
            Err(ChannelError::Rejected | ChannelError::Cipher(_)) => {
                return fail(Problem::WrongCode, "Wrong code. Enter the 6 digits shown on the Mac.")
            }
            Err(ChannelError::RateLimited) => {
                return fail(Problem::TooManyTries, "Too many wrong codes. Wait a few seconds and try again.")
            }
            // The connection broke, for example because the cable was pulled.
            Err(e) => return fail(Problem::Unreachable, &format!("Pairing failed: {e}")),
        }
    }
    receiver.paired(MAX_MAC_MESSAGE)?;
    let host_name = clean_name(&ack.host_name);
    info!("Paired with {host_name}");

    let (tx, outgoing) = mpsc::sync_channel(512);
    Ok(Connection { host_name, remote: Remote { tx }, sender, receiver, outgoing })
}

impl Connection {
    /// Stream until either side ends the session. `Ok` is a normal ending.
    pub fn run(self, sink: &mut dyn VideoSink) -> Result<(), Failure> {
        let Connection { remote, mut sender, mut receiver, outgoing, .. } = self;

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

            let result = read_loop(&mut receiver, sink, &remote, user_stopped);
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

struct VideoState {
    config: Option<VideoConfig>,
    receiver: VideoStreamReceiver,
    assembler: VideoChunkAssembler,
    decoder_ready: bool,
}

fn read_loop(receiver: &mut Receiver, sink: &mut dyn VideoSink, remote: &Remote, stopped: &AtomicBool) -> Result<(), Failure> {
    let mut video = VideoState {
        config: None,
        receiver: VideoStreamReceiver::new(),
        assembler: VideoChunkAssembler::default(),
        decoder_ready: false,
    };
    let mut last = Instant::now();
    loop {
        // Data that was already received can still be read after a shutdown.
        if stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let message = receiver.recv().map_err(|e| Failure::new(Problem::Lost, format!("Connection lost: {e}")))?;
        let Some((kind, payload)) = message else {
            if last.elapsed() > PEER_SILENCE_LIMIT {
                return Err(Failure::new(Problem::Lost, "The Mac stopped responding."));
            }
            continue;
        };
        last = Instant::now();
        match kind {
            MessageKind::VideoConfig => {
                let config: VideoConfig = parse_json(&payload).map_err(Error::from)?;
                info!("Video {}x{} {}", config.width, config.height, config.codec);
                video.receiver.on_config(config.clone());
                video.config = Some(config);
                video.decoder_ready = false;
            }
            MessageKind::CodecConfig => {
                let config = video.config.as_ref().context("CodecConfig before VideoConfig")?;
                let (id, annexb) = parse_codec_config(&payload).map_err(Error::from)?;
                let codec = Codec::from_wire_id(id).context("unknown codec")?;
                sink.configure(config, codec, annexb)?;
                video.receiver.on_reset();
                video.assembler.reset();
                video.decoder_ready = true;
            }
            MessageKind::VideoFrame => {
                let result = video.on_chunk(&payload, sink);
                // Confirm every frame, decoded or not: the Mac waits for it.
                // Blocking is fine here, it only slows the Mac down.
                if let Some(n) = last_chunk_of(&payload) {
                    let _ = remote.tx.send(Outgoing::FrameAck(n));
                }
                if let Err(e) = result {
                    warn!("video: {e}; requesting a fresh stream");
                    video.receiver.on_reset();
                    video.assembler.reset();
                    video.decoder_ready = false;
                    let _ = remote.tx.try_send(Outgoing::Reset(e.to_string()));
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
                let problem = if e.message == crate::BUSY { Problem::Busy } else { Problem::Other };
                return Err(Failure::new(problem, e.message));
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
    fn on_chunk(&mut self, payload: &[u8], sink: &mut dyn VideoSink) -> Result<()> {
        // After a reset, ignore frames until new parameter sets arrive.
        if !self.decoder_ready {
            return Ok(());
        }
        const DATA: usize = VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN;
        let header = VideoFrameHeader::decode(payload)?;
        let chunk = VideoChunkHeader::decode(&payload[VideoFrameHeader::WIRE_LEN..])?;
        let Some((header, access_unit)) = self.assembler.push(&header, &chunk, &payload[DATA..])? else {
            return Ok(());
        };
        if self.receiver.on_frame(&header)? {
            sink.decode(&access_unit, header.timestamp_micros, header.keyframe)?;
        }
        Ok(())
    }
}
