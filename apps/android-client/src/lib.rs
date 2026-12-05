//! SideScreen Android client (protocol v3).
//!
//! * Pairing: SPAKE2 — the code typed on the phone is never transmitted.
//! * Video: MediaCodec → AImageReader → RGBA → Slint `Image` (see decoder.rs).
//! * Input: Slint `TouchArea` / `FocusScope` callbacks → InputEvent channel →
//!   session thread → encrypted to the Mac. No raw NDK input hooks needed.
//! * One session at a time; the ✕ button or a lost cable ends it cleanly.

mod decoder;

use anyhow::{bail, Context, Result};
use decoder::VideoDecoder;
use sidescreen_input::slint_key_to_android;
use sidescreen_protocol::{
    json_payload, parse_codec_config, parse_json, read_frame, write_frame, Hello, HelloAck,
    InputEvent, MessageKind, PointerAction, ProtocolErrorMessage, StreamResetMessage, VideoChunkAssembler,
    VideoChunkHeader, VideoConfig, VideoFrameHeader, VideoStreamReceiver, DEFAULT_PORT, PROTOCOL_VERSION,
};
use sidescreen_security::{
    generate_nonce, is_valid_code_format, pake_start, seal, ChannelError, SealedReader, SessionKeys,
    CLIENT_CONFIRM, HOST_CONFIRM,
};
use sidescreen_video::{mediacodec_csd, Codec};
use std::{
    io::Write,
    net::{SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tracing::{info, warn};

slint::include_modules!();

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const PING_INTERVAL:     Duration = Duration::from_secs(2);
const HOST_SILENCE:      Duration = Duration::from_secs(10);

// ── Sealed channel ────────────────────────────────────────────────────────

struct Channel {
    stream: TcpStream,
    keys:   SessionKeys,
    reader: SealedReader,
}

impl Channel {
    fn send(&mut self, kind: MessageKind, payload: &[u8]) -> Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 11);
        write_frame(&mut frame, kind, payload)?;
        let wire = seal(&mut self.keys.send, &frame).map_err(|e| anyhow::anyhow!("encrypt: {e}"))?;
        self.stream.write_all(&wire)?;
        Ok(())
    }

    fn poll(&mut self) -> Result<Option<(MessageKind, Vec<u8>)>, ChannelError> {
        match self.reader.poll(&mut self.stream, &mut self.keys.recv)? {
            Some(pt) => read_frame(&mut pt.as_slice()).map(Some).map_err(|e| {
                ChannelError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
            }),
            None => Ok(None),
        }
    }
}

// ── Handshake ─────────────────────────────────────────────────────────────

fn device_name() -> String {
    #[cfg(target_os = "android")]
    {
        unsafe extern "C" { fn __system_property_get(name: *const u8, value: *mut u8) -> i32; }
        let mut buf = [0u8; 92]; // PROP_VALUE_MAX
        let n = unsafe { __system_property_get(b"ro.product.model\0".as_ptr(), buf.as_mut_ptr()) };
        if n > 0 {
            if let Ok(s) = std::str::from_utf8(&buf[..n as usize]) { return s.to_string(); }
        }
    }
    "Android device".into()
}

/// Connect through the ADB reverse tunnel and run SPAKE2 + key confirmation.
fn connect_usb(port: u16, pairing_code: &str) -> Result<(Channel, HelloAck)> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .context("Cannot reach the Mac. Check the USB cable, USB debugging, and that SideScreen is running on the Mac")?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let client_nonce = generate_nonce();
    let (pake, pake_message) = pake_start(pairing_code);
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        app_version: env!("CARGO_PKG_VERSION").into(),
        device_name: device_name(),
        client_nonce,
        pake_message,
    };
    write_frame(&mut stream, MessageKind::Hello, &json_payload(&hello)?)?;

    let (kind, payload) = read_frame(&mut stream).context("No answer from the Mac")?;
    if kind != MessageKind::HelloAck { bail!("Unexpected reply from the Mac ({kind:?})"); }
    let ack: HelloAck = parse_json(&payload)?;
    if !ack.accepted { bail!("{}", ack.message); }

    let secret = pake.finish(&ack.pake_message).map_err(|e| anyhow::anyhow!("{e}"))?;
    let keys = SessionKeys::for_client(&secret, &client_nonce, &ack.host_nonce);
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut ch = Channel { stream, keys, reader: SealedReader::new() };

    ch.send(MessageKind::PairingConfirm, CLIENT_CONFIRM)?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        match ch.poll() {
            Ok(Some((MessageKind::PairingConfirm, p))) if p == HOST_CONFIRM => break,
            Ok(Some((k, _))) => bail!("Unexpected message during pairing: {k:?}"),
            Ok(None) if Instant::now() < deadline => continue,
            Ok(None) => bail!("Pairing timed out"),
            Err(ChannelError::Rejected | ChannelError::Cipher(_)) =>
                bail!("Wrong pairing code. Check the 6 digits shown on the Mac."),
            Err(e) => bail!("Pairing failed: {e}"),
        }
    }
    info!(host = %ack.host_name, "Paired — encrypted session established");
    Ok((ch, ack))
}

// ── UI bridge ─────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Ui {
    weak:           slint::Weak<MainWindow>,
    frame_in_flight: Arc<AtomicBool>,
}

impl Ui {
    fn run(&self, f: impl FnOnce(&MainWindow) + Send + 'static) {
        let weak = self.weak.clone();
        let _ = slint::invoke_from_event_loop(move || { if let Some(w) = weak.upgrade() { f(&w); } });
    }

    fn status(&self, title: &str, detail: &str) {
        let (t, d) = (title.to_string(), detail.to_string());
        self.run(move |w| {
            w.set_connection_status(t.into());
            w.set_detail_status(d.into());
        });
    }

    /// False while the previous frame is still waiting to be displayed.
    fn can_post_frame(&self) -> bool { !self.frame_in_flight.load(Ordering::Acquire) }

    /// Copies the pixels into a Slint buffer and returns the Vec for reuse.
    fn post_frame(&self, width: u32, height: u32, pixels: Vec<u8>) -> Vec<u8> {
        let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
        let dst = buf.make_mut_bytes();
        let n = dst.len().min(pixels.len());
        dst[..n].copy_from_slice(&pixels[..n]);
        self.frame_in_flight.store(true, Ordering::Release);
        let flag = Arc::clone(&self.frame_in_flight);
        self.run(move |w| {
            w.set_video_frame(slint::Image::from_rgba8(buf));
            flag.store(false, Ordering::Release);
        });
        pixels
    }
}

// ── Session loop ──────────────────────────────────────────────────────────

struct VideoState {
    config:    Option<VideoConfig>,
    decoder:   Option<VideoDecoder>,
    receiver:  VideoStreamReceiver,
    assembler: VideoChunkAssembler,
    /// Reused RGBA buffer between frames.
    spare:     Vec<u8>,
}

impl VideoState {
    fn new() -> Self {
        Self { config: None, decoder: None, receiver: VideoStreamReceiver::new(),
               assembler: VideoChunkAssembler::default(), spare: Vec::new() }
    }
}

fn request_reset(ch: &mut Channel, v: &mut VideoState, reason: &str) -> Result<()> {
    warn!(reason, "Requesting stream reset");
    v.decoder = None;
    v.receiver.on_reset();
    v.assembler.reset();
    let msg = StreamResetMessage { reason: reason.into() };
    ch.send(MessageKind::StreamReset, &json_payload(&msg)?)
}

fn handle_message(ch: &mut Channel, v: &mut VideoState, ui: &Ui, kind: MessageKind, payload: Vec<u8>) -> Result<bool> {
    match kind {
        MessageKind::VideoConfig => {
            let cfg: VideoConfig = parse_json(&payload)?;
            info!(codec = %cfg.codec, w = cfg.width, h = cfg.height, fps = cfg.fps, "VideoConfig");
            v.receiver.on_config(cfg.clone());
            v.decoder = None; // wait for CodecConfig
            let aspect = cfg.width as f32 / cfg.height.max(1) as f32;
            ui.run(move |w| w.set_video_aspect(aspect));
            v.config = Some(cfg);
        }
        MessageKind::CodecConfig => {
            let Some(cfg) = v.config.clone() else { bail!("CodecConfig before VideoConfig") };
            let (codec_id, annexb) = parse_codec_config(&payload)?;
            let codec = Codec::from_wire_id(codec_id).context("unknown codec id")?;
            let (csd0, csd1) = mediacodec_csd(codec, annexb);
            v.decoder = None; // release the old codec before creating a new one
            v.decoder = Some(VideoDecoder::new(codec, cfg.width, cfg.height, &csd0, csd1.as_deref())?);
            v.receiver.on_reset();
            v.assembler.reset();
        }
        MessageKind::VideoFrame => {
            if payload.len() < VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN { return Ok(true); }
            let hdr  = VideoFrameHeader::decode(&payload)?;
            let meta = VideoChunkHeader::decode(&payload[VideoFrameHeader::WIRE_LEN..])?;
            let data = &payload[VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN..];
            let (hdr, au) = match v.assembler.push(&hdr, &meta, data) {
                Ok(Some(frame)) => frame,
                Ok(None) => return Ok(true),
                Err(e) => { warn!(error = %e, "Frame reassembly failed"); return Ok(true); }
            };
            match v.receiver.on_frame(&hdr) {
                Ok(true) => {}
                Ok(false) => return Ok(true), // waiting for a keyframe
                Err(e) => { request_reset(ch, v, &e.to_string())?; return Ok(true); }
            }
            let Some(dec) = v.decoder.as_mut() else { return Ok(true) };
            if let Err(e) = dec.decode(&au, hdr.timestamp_micros, hdr.keyframe) {
                request_reset(ch, v, &format!("decoder: {e}"))?;
            }
        }
        MessageKind::Ping => ch.send(MessageKind::Pong, &payload)?,
        MessageKind::Pong => {}
        MessageKind::StreamStarted => { v.receiver.on_stream_started(); info!("Stream started"); }
        MessageKind::StreamStopped => { v.receiver.on_stream_stopped(); return Ok(false); }
        MessageKind::Goodbye => return Ok(false),
        MessageKind::Error => {
            let e: ProtocolErrorMessage = parse_json(&payload)?;
            bail!("Mac reported {}: {}", e.code, e.message);
        }
        other => warn!(?other, "Ignoring unexpected message"),
    }
    Ok(true)
}

fn run_session(mut ch: Channel, ui: &Ui, input_rx: &Receiver<InputEvent>, stop: &AtomicBool) -> Result<()> {
    ch.stream.set_read_timeout(Some(Duration::from_millis(3)))?;
    let mut v = VideoState::new();
    let mut last_rx = Instant::now();
    let mut last_tx = Instant::now();

    let result = loop {
        if stop.load(Ordering::Acquire) { break Ok(()); }

        // Input first: touches leave immediately, never behind a video frame.
        while let Ok(ev) = input_rx.try_recv() {
            ch.send(MessageKind::InputEvent, &json_payload(&ev)?)?;
            last_tx = Instant::now();
        }

        // Everything the host has sent so far.
        let mut keep_going = true;
        loop {
            match ch.poll() {
                Ok(Some((kind, payload))) => {
                    last_rx = Instant::now();
                    if !handle_message(&mut ch, &mut v, ui, kind, payload)? { keep_going = false; break; }
                }
                Ok(None) => break,
                Err(e) => return Err(anyhow::anyhow!("Connection lost: {e}")),
            }
        }
        if !keep_going { break Ok(()); }

        // Show the newest decoded picture.
        if let Some(dec) = v.decoder.as_mut() {
            let can_post = ui.can_post_frame();
            let spare = &mut v.spare;
            if let Some(f) = dec.latest_frame(|w, h| {
                if !can_post { return None; }
                let mut b = std::mem::take(spare);
                b.resize((w * h * 4) as usize, 0);
                Some(b)
            }) {
                v.spare = ui.post_frame(f.width, f.height, f.pixels);
            }
        }

        if last_tx.elapsed() >= PING_INTERVAL {
            ch.send(MessageKind::Ping, &[])?;
            last_tx = Instant::now();
        }
        if last_rx.elapsed() > HOST_SILENCE {
            break Err(anyhow::anyhow!("The Mac stopped responding"));
        }
    };

    let _ = ch.send(MessageKind::Goodbye, &[]);
    result
}

// ── Input forwarding (UI thread → session thread) ─────────────────────────

type InputSlot = Arc<Mutex<Option<SyncSender<InputEvent>>>>;

fn forward(slot: &InputSlot, ev: InputEvent) {
    let Ok(guard) = slot.lock() else { return };
    let Some(tx) = guard.as_ref() else { return };
    match tx.try_send(ev) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(_)) => warn!("Input queue full — event dropped"),
    }
}

// ── App wiring (shared by Android and desktop test builds) ────────────────

pub fn build_ui() -> Result<MainWindow> {
    let ui = MainWindow::new()?;
    let busy = Arc::new(AtomicBool::new(false));
    let stop: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
    let input: InputSlot = Arc::new(Mutex::new(None));

    // ── Connect ───────────────────────────────────────────────────────
    {
        let weak = ui.as_weak();
        let (busy, stop, input) = (Arc::clone(&busy), Arc::clone(&stop), Arc::clone(&input));
        ui.on_connect_requested(move || {
            let Some(w) = weak.upgrade() else { return };
            let code = w.get_pairing_code().trim().to_string();
            if !is_valid_code_format(&code) {
                w.set_detail_status("Enter the 6-digit code shown on the Mac.".into());
                return;
            }
            if busy.swap(true, Ordering::AcqRel) { return; } // already connecting/streaming
            w.set_is_busy(true);
            w.set_connection_status("Connecting…".into());
            w.set_detail_status("Pairing with the Mac over USB…".into());

            let session_stop = Arc::new(AtomicBool::new(false));
            if let Ok(mut s) = stop.lock() { *s = Some(Arc::clone(&session_stop)); }
            let (tx, rx) = mpsc::sync_channel::<InputEvent>(512);
            if let Ok(mut s) = input.lock() { *s = Some(tx); }

            let ui = Ui { weak: weak.clone(), frame_in_flight: Arc::new(AtomicBool::new(false)) };
            let (busy, input) = (Arc::clone(&busy), Arc::clone(&input));
            std::thread::Builder::new().name("sidescreen-session".into()).spawn(move || {
                let outcome = connect_usb(DEFAULT_PORT, &code).and_then(|(ch, ack)| {
                    let host = ack.host_name.clone();
                    ui.run(move |w| {
                        w.set_connection_status(format!("Connected to {host}").into());
                        w.set_is_streaming(true);
                        w.set_is_busy(false);
                    });
                    set_keep_screen_on(true);
                    run_session(ch, &ui, &rx, &session_stop)
                });
                set_keep_screen_on(false);
                if let Ok(mut s) = input.lock() { *s = None; }
                let detail = match &outcome {
                    Ok(()) => "Disconnected.".to_string(),
                    Err(e) => format!("{e:#}"),
                };
                if let Err(e) = &outcome { warn!(error = %e, "Session ended"); }
                ui.run(move |w| {
                    w.set_is_streaming(false);
                    w.set_is_busy(false);
                    w.set_connection_status("Not connected".into());
                    w.set_detail_status(detail.into());
                });
                busy.store(false, Ordering::Release);
            }).ok();
        });
    }

    // ── Disconnect ────────────────────────────────────────────────────
    {
        let stop = Arc::clone(&stop);
        ui.on_disconnect_requested(move || {
            if let Ok(s) = stop.lock() {
                if let Some(flag) = s.as_ref() { flag.store(true, Ordering::Release); }
            }
        });
    }

    // ── Touch ─────────────────────────────────────────────────────────
    {
        let input = Arc::clone(&input);
        ui.on_pointer(move |phase, x, y| {
            let action = match phase {
                0 => PointerAction::Down,
                1 => PointerAction::Move,
                2 => PointerAction::Up,
                _ => PointerAction::Cancel,
            };
            forward(&input, InputEvent::Pointer {
                x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0), action, pointer_id: 0,
            });
        });
    }
    {
        let input = Arc::clone(&input);
        ui.on_scroll(move |dx, dy| {
            // Slint reports pixels; the protocol carries "notches" (~40 px).
            forward(&input, InputEvent::Scroll { delta_x: dx / 40.0, delta_y: dy / 40.0 });
        });
    }
    {
        let input = Arc::clone(&input);
        ui.on_key(move |text, pressed| {
            let Some((code, shift)) = slint_key_to_android(text.as_str()) else { return };
            const SHIFT_LEFT: u32 = 59;
            if shift && pressed { forward(&input, InputEvent::Key { key_code: SHIFT_LEFT, pressed: true }); }
            forward(&input, InputEvent::Key { key_code: code, pressed });
            if shift && !pressed { forward(&input, InputEvent::Key { key_code: SHIFT_LEFT, pressed: false }); }
        });
    }

    Ok(ui)
}

// ── Keep the screen on while streaming ────────────────────────────────────

#[cfg(target_os = "android")]
static ANDROID_APP: std::sync::OnceLock<slint::android::AndroidApp> = std::sync::OnceLock::new();

fn set_keep_screen_on(on: bool) {
    #[cfg(target_os = "android")]
    if let Some(app) = ANDROID_APP.get() {
        use android_activity::WindowManagerFlags as F;
        let (add, remove) = if on { (F::KEEP_SCREEN_ON, F::empty()) } else { (F::empty(), F::KEEP_SCREEN_ON) };
        app.set_window_flags(add, remove);
    }
    #[cfg(not(target_os = "android"))]
    let _ = on;
}

// ── Android entry point ───────────────────────────────────────────────────

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("SideScreen"),
    );
    let _ = ANDROID_APP.set(app.clone());

    if let Err(e) = slint::android::init(app) {
        log::error!("Slint init failed: {e}");
        return;
    }
    match build_ui() {
        Ok(ui) => { if let Err(e) = ui.run() { log::error!("UI: {e}"); } }
        Err(e) => log::error!("UI creation failed: {e}"),
    }
}
