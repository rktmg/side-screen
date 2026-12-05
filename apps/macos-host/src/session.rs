//! USB session lifecycle (protocol v3).
//!
//! ```text
//! client → Hello{pake_message}          (plaintext)
//! host   → HelloAck{pake_message}       (plaintext)
//!          — both derive keys from SPAKE2 —
//! client → sealed PairingConfirm        host verifies → wrong code = REJECT_SENTINEL
//! host   → sealed PairingConfirm
//! host   → sealed VideoConfig, CodecConfig, StreamStarted, VideoFrame…
//! client → sealed InputEvent / Ping / StreamReset / Goodbye
//! ```
//!
//! Only one client may stream at a time; a second connection gets a
//! HelloAck with `accepted = false`.

use anyhow::{bail, Context, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_display::{fit_stream_size, CaptureConfig, DisplayBackend, DisplayDescriptor, NativeDisplayBackend};
use sidescreen_protocol::{
    codec_config_payload, json_payload, parse_json, read_frame, split_video_payload, write_frame,
    Hello, HelloAck, InputEvent, MessageKind, ProtocolErrorMessage, VideoConfig, VideoFrameHeader,
    PROTOCOL_VERSION,
};
use sidescreen_security::{
    generate_nonce, seal, validate_nonce, ChannelError, PairingCode, SealedReader, SessionKeys,
    CLIENT_CONFIRM, HOST_CONFIRM, REJECT_SENTINEL,
};
use sidescreen_usb::{bind_loopback, AdbMonitor};
use sidescreen_video::{Codec, CodecConfig, VideoFormat};
use std::{
    io::Write,
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use tokio::task;
use tracing::{info, warn};

use crate::capture::{start_capture, RawFrame};
use crate::encoder::VtEncoder;
use crate::input::InputInjector;

// ── Configuration ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub port:            u16,
    pub preferred_codec: Codec,
    /// Upper bound for the stream size; the actual size keeps the display's
    /// aspect ratio (see `fit_stream_size`).
    pub max_width:       u32,
    pub max_height:      u32,
    pub fps:             u16,
    pub bitrate_bps:     u32,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            port:            sidescreen_protocol::DEFAULT_PORT,
            preferred_codec: Codec::H265,
            max_width:       1920,
            max_height:      1080,
            fps:             60,
            bitrate_bps:     20_000_000,
        }
    }
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT:         Duration = Duration::from_secs(3);
const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(12);

// ── Sealed channel ────────────────────────────────────────────────────────

struct Channel {
    stream: TcpStream,
    keys:   SessionKeys,
    reader: SealedReader,
}

impl Channel {
    fn send(&mut self, kind: MessageKind, payload: &[u8]) -> Result<usize> {
        let mut frame = Vec::with_capacity(payload.len() + 11);
        write_frame(&mut frame, kind, payload)?;
        let wire = seal(&mut self.keys.send, &frame).map_err(|e| anyhow::anyhow!("encrypt: {e}"))?;
        self.stream.write_all(&wire)?;
        Ok(wire.len())
    }

    /// Non-blocking (socket-timeout based) receive.
    fn poll(&mut self) -> Result<Option<(MessageKind, Vec<u8>)>, ChannelError> {
        match self.reader.poll(&mut self.stream, &mut self.keys.recv)? {
            Some(pt) => read_frame(&mut pt.as_slice())
                .map(Some)
                .map_err(|e| ChannelError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))),
            None => Ok(None),
        }
    }

    fn send_error(&mut self, code: &str, message: String) {
        let err = ProtocolErrorMessage { code: code.into(), message, recoverable: false };
        if let Ok(p) = json_payload(&err) { let _ = self.send(MessageKind::Error, &p); }
    }
}

// ── Single-session guard ──────────────────────────────────────────────────

struct SessionSlot(Arc<AtomicBool>);
impl SessionSlot {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(flag)))
    }
}
impl Drop for SessionSlot {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

// ── Server ────────────────────────────────────────────────────────────────

pub async fn run_usb_host(
    config:      HostConfig,
    pairing:     PairingCode,
    diagnostics: Arc<Diagnostics>,
) -> Result<()> {
    AdbMonitor::new(config.port, Duration::from_secs(3)).spawn();
    let listener = bind_loopback(config.port).await
        .with_context(|| format!("Cannot bind USB loopback port {}", config.port))?;
    info!(port = config.port, "SideScreen USB host ready — 127.0.0.1 only");

    let busy = Arc::new(AtomicBool::new(false));
    loop {
        let (stream, peer) = listener.accept().await?;
        info!(%peer, "USB client connected");

        let std_stream = stream.into_std().context("into_std")?;
        let (p, c, d, b) = (pairing.clone(), config.clone(), Arc::clone(&diagnostics), Arc::clone(&busy));
        task::spawn_blocking(move || {
            match handle_client(std_stream, &p, &c, &d, &b) {
                Ok(())  => info!("Session ended cleanly"),
                Err(e)  => warn!(error = %e, "Session ended with error"),
            }
        });
    }
}

// ── Handshake ─────────────────────────────────────────────────────────────

fn reject(stream: &mut TcpStream, message: &str) -> Result<()> {
    let ack = HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name: hostname(),
        accepted: false,
        message: message.into(),
        host_nonce: [0u8; 32],
        pake_message: Vec::new(),
    };
    write_frame(stream, MessageKind::HelloAck, &json_payload(&ack)?)?;
    Ok(())
}

fn handshake(mut stream: TcpStream, pairing: &PairingCode, busy: &Arc<AtomicBool>)
    -> Result<(Channel, SessionSlot, String)>
{
    let (kind, payload) = read_frame(&mut stream)?;
    if kind != MessageKind::Hello { bail!("Expected HELLO, got {kind:?}"); }
    let hello: Hello = parse_json(&payload)?;

    if hello.protocol_version != PROTOCOL_VERSION {
        reject(&mut stream, &format!(
            "Version mismatch: phone app v{}, Mac v{}. Update both apps.",
            hello.protocol_version, PROTOCOL_VERSION))?;
        bail!("protocol version mismatch");
    }
    if !validate_nonce(&hello.client_nonce) || hello.pake_message.is_empty() || hello.pake_message.len() > 256 {
        reject(&mut stream, "Malformed handshake")?;
        bail!("malformed HELLO");
    }
    if let Err(e) = pairing.check_allowed() {
        reject(&mut stream, &e.to_string())?;
        bail!("pairing rate-limited: {e}");
    }
    let Some(slot) = SessionSlot::try_acquire(busy) else {
        reject(&mut stream, "Another device is already streaming from this Mac")?;
        bail!("busy");
    };

    let (pake, host_msg) = pairing.pake_start();
    let host_nonce = generate_nonce();
    let ack = HelloAck {
        protocol_version: PROTOCOL_VERSION,
        host_name: hostname(),
        accepted: true,
        message: "Confirm pairing".into(),
        host_nonce,
        pake_message: host_msg,
    };
    write_frame(&mut stream, MessageKind::HelloAck, &json_payload(&ack)?)?;

    let secret = match pake.finish(&hello.pake_message) {
        Ok(s) => s,
        Err(e) => { pairing.record_failure(); bail!("SPAKE2: {e}"); }
    };
    let keys = SessionKeys::for_host(&secret, &hello.client_nonce, &host_nonce);
    // From here on reads are polled with a short timeout.
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut ch = Channel { stream, keys, reader: SealedReader::new() };

    // ── Key confirmation ──────────────────────────────────────────────
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let confirm = loop {
        match ch.poll() {
            Ok(Some(f)) => break f,
            Ok(None) if Instant::now() < deadline => continue,
            Ok(None) => bail!("pairing confirmation timed out"),
            Err(ChannelError::Cipher(_)) => {
                // Different SPAKE2 key ⇒ the phone used a different code.
                pairing.record_failure();
                let _ = ch.stream.write_all(&REJECT_SENTINEL);
                bail!("wrong pairing code from '{}'", hello.device_name);
            }
            Err(e) => bail!("pairing confirmation: {e}"),
        }
    };
    if confirm.0 != MessageKind::PairingConfirm || confirm.1 != CLIENT_CONFIRM {
        pairing.record_failure();
        let _ = ch.stream.write_all(&REJECT_SENTINEL);
        bail!("unexpected confirmation message");
    }
    pairing.record_success();
    ch.send(MessageKind::PairingConfirm, HOST_CONFIRM)?;
    info!(device = %hello.device_name, "Paired (SPAKE2) — encrypted session established");
    Ok((ch, slot, hello.device_name))
}

// ── Display selection ─────────────────────────────────────────────────────

fn pick_display() -> Option<DisplayDescriptor> {
    let displays = NativeDisplayBackend.enumerate().ok()?;
    displays.iter().find(|d| d.is_virtual)
        .or_else(|| displays.iter().find(|d| d.is_main))
        .or_else(|| displays.first())
        .cloned()
}

// ── Per-client session ────────────────────────────────────────────────────

fn handle_client(
    stream:      TcpStream,
    pairing:     &PairingCode,
    config:      &HostConfig,
    diagnostics: &Diagnostics,
    busy:        &Arc<AtomicBool>,
) -> Result<()> {
    // tokio's into_std() keeps non-blocking mode; we use socket timeouts.
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let (mut ch, _slot, device) = handshake(stream, pairing, busy)?;
    diagnostics.reconnected();

    // ── Display + sizes ───────────────────────────────────────────────
    let Some(display) = pick_display() else {
        ch.send_error("NO_DISPLAY", "No capturable display found.".into());
        bail!("No display");
    };
    let display_id: u32 = display.id.parse().unwrap_or(0);
    let (width, height) = fit_stream_size(display.width, display.height, config.max_width, config.max_height);
    info!(display_id, width, height, device = %device, "Selected display");

    // ── Encoder ───────────────────────────────────────────────────────
    let vformat = VideoFormat {
        width, height, fps: config.fps, bitrate_bps: config.bitrate_bps, codec: config.preferred_codec,
    };
    let mut encoder = match VtEncoder::new(vformat) {
        Ok(e) => e,
        Err(e) => {
            ch.send_error("ENCODER_FAILED", e.to_string());
            bail!("Encoder init: {e}");
        }
    };
    encoder.request_keyframe();
    let codec = encoder.actual_codec();

    let vc = VideoConfig { width, height, fps: config.fps, codec: codec.as_str().into(), bitrate_bps: config.bitrate_bps };
    ch.send(MessageKind::VideoConfig, &json_payload(&vc)?)?;

    // ── Capture ───────────────────────────────────────────────────────
    let (frame_tx, frame_rx) = mpsc::sync_channel::<RawFrame>(2);
    let cap_cfg = CaptureConfig { display_id, width, height, fps: config.fps };
    let _capture = match start_capture(&cap_cfg, frame_tx) {
        Ok(s) => s,
        Err(e) => {
            ch.send_error("CAPTURE_FAILED", e.to_string());
            bail!("Capture: {e}");
        }
    };

    ch.send(MessageKind::StreamStarted, &[])?;
    info!(display_id, codec = codec.as_str(), "Streaming started");

    // ── Main loop ─────────────────────────────────────────────────────
    ch.stream.set_read_timeout(Some(Duration::from_millis(1)))?;

    let mut injector       = InputInjector::new(display_id);
    let mut sequence       = 0u64;
    let mut last_hb        = Instant::now();
    let mut last_rx        = Instant::now();
    let mut config_sent    = false;
    let mut codec_cfg: Option<CodecConfig> = None;

    let result: Result<()> = 'session: loop {
        // ── Inbound: drain everything that is already there ───────────
        loop {
            match ch.poll() {
                Ok(Some((kind, payload))) => {
                    last_rx = Instant::now();
                    match kind {
                        MessageKind::Ping => { ch.send(MessageKind::Pong, &payload)?; }
                        MessageKind::Pong => {}
                        MessageKind::Goodbye => { info!("Client GOODBYE"); break 'session Ok(()); }
                        MessageKind::InputEvent => {
                            match parse_json::<InputEvent>(&payload) {
                                Ok(ev) => injector.inject(&ev),
                                Err(e) => warn!(error = %e, "Bad input event"),
                            }
                        }
                        MessageKind::StreamReset => {
                            info!("Client requested stream reset");
                            config_sent = false;
                            encoder.request_keyframe();
                        }
                        other => warn!(?other, "Unexpected message from client"),
                    }
                }
                Ok(None) => break,
                Err(e) => break 'session Err(anyhow::anyhow!("client channel: {e}")),
            }
        }
        if last_rx.elapsed() > PEER_SILENCE_LIMIT {
            break 'session Err(anyhow::anyhow!("client silent for {:?}", PEER_SILENCE_LIMIT));
        }

        // ── Heartbeat ─────────────────────────────────────────────────
        if last_hb.elapsed() >= HEARTBEAT {
            ch.send(MessageKind::Ping, &sequence.to_be_bytes())?;
            last_hb = Instant::now();
        }

        // ── Capture → encode ──────────────────────────────────────────
        match frame_rx.recv_timeout(Duration::from_millis(4)) {
            Ok(raw) => {
                diagnostics.frame_received();
                if let Err(e) = encoder.encode_bgra(&raw.bytes, raw.width, raw.height, raw.timestamp_micros) {
                    warn!(error = %e, "Encode error");
                    diagnostics.frame_dropped();
                    encoder.request_keyframe();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break 'session Err(anyhow::anyhow!("capture stopped")),
        }

        // ── Encoder output → client ───────────────────────────────────
        if let Some(cc) = encoder.take_codec_config() {
            codec_cfg = Some(cc);
            config_sent = false;
        }
        for ef in encoder.drain() {
            if !config_sent {
                // Parameter sets must reach the decoder before any frame, and
                // the first frame after them must be a keyframe.
                match (&codec_cfg, ef.keyframe) {
                    (Some(cc), true) => {
                        ch.send(MessageKind::CodecConfig, &codec_config_payload(cc.codec.wire_id(), &cc.data)?)?;
                        config_sent = true;
                    }
                    _ => {
                        diagnostics.frame_dropped();
                        encoder.request_keyframe();
                        continue;
                    }
                }
            }
            sequence = sequence.wrapping_add(1).max(1);
            let hdr = VideoFrameHeader {
                timestamp_micros: ef.timestamp_micros,
                sequence,
                keyframe: ef.keyframe,
                width:    ef.format.width,
                height:   ef.format.height,
                codec:    ef.format.codec.wire_id(),
            };
            let chunks = match split_video_payload(&hdr, &ef.bytes) {
                Ok(c) => c,
                Err(e) => { warn!(error = %e, "Frame split failed"); diagnostics.frame_dropped(); continue; }
            };
            for chunk in chunks {
                let n = ch.send(MessageKind::VideoFrame, &chunk)?;
                diagnostics.bytes_sent(n as u64);
            }
            diagnostics.frame_encoded();
        }
    };

    let _ = ch.send(MessageKind::StreamStopped, &[]);
    let _ = ch.send(MessageKind::Goodbye, &[]);
    drop(injector); // releases a held mouse button, if any
    info!("Session cleanup complete");
    result
}

fn hostname() -> String {
    std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mac".into())
}
