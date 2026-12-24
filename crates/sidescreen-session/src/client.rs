//! Phone side: connect, pair, feed the decoder and send input.

use crate::{
    clean_name, split, Receiver, Sender, Until, HANDSHAKE_TIMEOUT, MAX_MAC_MESSAGE, MAX_UNPAIRED_MESSAGE,
    PEER_SILENCE_LIMIT, PING_INTERVAL,
};
use sidescreen_base::{bail, info, warn, Context, Result};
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
use std::time::{Duration, Instant};

/// Receives the video stream on the phone.
pub trait VideoSink {
    /// (Re)create the decoder. `annexb` holds the parameter sets.
    fn configure(&mut self, config: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()>;
    fn decode(&mut self, access_unit: &[u8], timestamp_micros: u64, keyframe: bool) -> Result<()>;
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
pub fn connect(addr: SocketAddr, code: &str, device_name: &str, app_version: &str) -> Result<Connection> {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else {
        bail!("Can't reach the Mac. Check the cable, USB debugging, and that SideScreen is open on the Mac.");
    };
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
    write_frame(&mut stream, MessageKind::Hello, &json_payload(&hello)?)?;

    // With an adb tunnel the connection opens even if nothing listens on the
    // Mac; it is then closed before any answer.
    let answer = read_frame_limited(&mut Until { stream: &stream, at: deadline }, MAX_UNPAIRED_MESSAGE);
    let Ok((kind, payload)) = answer else {
        bail!("The Mac did not answer. Open SideScreen on the Mac and try again.");
    };
    if kind != MessageKind::HelloAck {
        bail!("Unexpected answer from the Mac ({kind:?})");
    }
    let ack: HelloAck = parse_json(&payload)?;
    if !ack.accepted {
        bail!("{}", ack.message);
    }

    let secret = pake.finish(&ack.pake_message)?;
    let keys = SessionKeys::for_client(&secret, &client_nonce, &ack.host_nonce);
    let (mut sender, mut receiver) = split(stream, keys, deadline)?;
    sender.send(MessageKind::PairingConfirm, CLIENT_CONFIRM)?;

    loop {
        match receiver.recv() {
            Ok(Some((MessageKind::PairingConfirm, p))) if p == HOST_CONFIRM => break,
            Ok(Some((kind, _))) => bail!("Unexpected message while pairing: {kind:?}"),
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => bail!("Pairing timed out"),
            Err(ChannelError::Rejected | ChannelError::Cipher(_)) => {
                bail!("Wrong code. Enter the 6 digits shown on the Mac.")
            }
            Err(ChannelError::RateLimited) => {
                bail!("Too many wrong codes. Wait a few seconds and try again.")
            }
            Err(e) => bail!("Pairing failed: {e}"),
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
    pub fn run(self, sink: &mut dyn VideoSink) -> Result<()> {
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

fn read_loop(receiver: &mut Receiver, sink: &mut dyn VideoSink, remote: &Remote, stopped: &AtomicBool) -> Result<()> {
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
        let Some((kind, payload)) = receiver.recv().context("Connection lost")? else {
            if last.elapsed() > PEER_SILENCE_LIMIT {
                bail!("The Mac stopped responding");
            }
            continue;
        };
        last = Instant::now();
        match kind {
            MessageKind::VideoConfig => {
                let config: VideoConfig = parse_json(&payload)?;
                info!("Video {}x{} {}", config.width, config.height, config.codec);
                video.receiver.on_config(config.clone());
                video.config = Some(config);
                video.decoder_ready = false;
            }
            MessageKind::CodecConfig => {
                let config = video.config.as_ref().context("CodecConfig before VideoConfig")?;
                let (id, annexb) = parse_codec_config(&payload)?;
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
                let e: ProtocolErrorMessage = parse_json(&payload)?;
                bail!("{}", e.message);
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
