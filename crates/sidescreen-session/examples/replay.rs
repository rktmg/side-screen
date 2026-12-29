//! Test Mac: streams an H.264 file in a loop and prints received input.
//!
//! `replay <data directory> <file.h264> <width> <height> <fps> [--ask] [--deaf]`
//!
//! Its sound is one loudness; with `--deaf` it cannot capture any. It prints
//! what the phone wishes, and says that it shows what was wished.
//!
//! Prints the number it would show for a new phone and confirms it by itself,
//! The file has one size, so the limit that the phone asks for is only printed.
//!
//! or with `--ask` when `yes` or `no` arrives on standard input.

use sidescreen_base::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_audio::{Packet, PACKET_FRAMES, RATE};
use sidescreen_protocol::{DisplayMode, DisplayState, InputEvent, StreamLimit, Wishes, DEFAULT_PORT};
use sidescreen_security::{Identity, TrustStore};
use sidescreen_session::host::{bind, serve, ActiveDevice, AudioOutput, AudioStream, InputSink, Platform, Restart, Security, VideoOutput, VideoStream};
use sidescreen_video::{split_annexb, Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

struct Unit {
    bytes: Vec<u8>,
    keyframe: bool,
}

struct FileMac {
    params: Vec<u8>,
    units: Arc<Vec<Unit>>,
    format: VideoFormat,
    /// The one clock of pictures and sound.
    since: Instant,
    wishes: Mutex<Wishes>,
    fit: bool,
    deaf: bool,
}

/// Ends the thread of its capture when dropped.
struct Sounding(Arc<AtomicBool>);
impl AudioStream for Sounding {}
impl Drop for Sounding {
    fn drop(&mut self) {
        println!("SOUND stopped");
        self.0.store(true, Ordering::Release);
    }
}

struct Playing(VideoFormat, Arc<AtomicBool>, DisplayState);
impl VideoStream for Playing {
    fn format(&self) -> VideoFormat { self.0 }
    fn request_keyframe(&self) {}
    fn display(&self) -> Option<DisplayState> {
        Some(self.2.clone())
    }
}
impl Drop for Playing {
    fn drop(&mut self) { self.1.store(true, Ordering::Release); }
}

struct Print;
impl InputSink for Print {
    fn inject(&mut self, e: &InputEvent) { println!("INPUT {e:?}"); }
}

impl Platform for FileMac {
    fn host_name(&self) -> String { "Test Mac".into() }
    fn input(&self) -> Box<dyn InputSink> { Box::new(Print) }
    fn wishes(&self, wishes: &Wishes) {
        println!("WISHES audio={} mode={} desktop={}x{} fps={}", wishes.audio, wishes.mode.name(), wishes.desktop.0, wishes.desktop.1, wishes.fps);
        *self.wishes.lock().unwrap_or_else(PoisonError::into_inner) = *wishes;
    }
    fn audio(&self, out: AudioOutput) -> Result<Box<dyn AudioStream>> {
        if self.deaf {
            sidescreen_base::bail!("This test Mac has no sound.");
        }
        println!("SOUND started");
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, since) = (Arc::clone(&stop), self.since);
        std::thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                out.packet(Packet { timestamp_micros: since.elapsed().as_micros() as u64, samples: vec![10_000; PACKET_FRAMES * 2] });
                std::thread::sleep(Duration::from_micros(PACKET_FRAMES as u64 * 1_000_000 / u64::from(RATE)));
            }
        });
        Ok(Box::new(Sounding(stop)))
    }
    fn start(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        println!("STREAMING");
        println!("LIMIT {}x{}", limit.width, limit.height);
        let stop = Arc::new(AtomicBool::new(false));
        let mut format = self.format;
        if self.fit && (format.width > limit.width.max(limit.height) || format.height > limit.width.min(limit.height)) {
            let by = (f64::from(limit.width) / f64::from(format.width)).min(f64::from(limit.height) / f64::from(format.height));
            (format.width, format.height) = ((f64::from(format.width) * by) as u32 & !1, (f64::from(format.height) * by) as u32 & !1);
        }
        println!("PICTURE {}x{}", format.width, format.height);
        let (units, stopped, since) = (Arc::clone(&self.units), Arc::clone(&stop), self.since);
        out.codec_config(CodecConfig { codec: Codec::H264, data: self.params.clone() });
        std::thread::spawn(move || {
            for (n, u) in (0u64..).zip(units.iter().cycle()) {
                if stopped.load(Ordering::Acquire) { return; }
                while out.congested() { std::thread::sleep(Duration::from_millis(1)); }
                out.frame(EncodedFrame {
                    timestamp_micros: since.elapsed().as_micros() as u64,
                    sequence: n, keyframe: u.keyframe, format, bytes: u.bytes.clone(),
                });
                std::thread::sleep(Duration::from_micros(1_000_000 / u64::from(format.fps)));
            }
        });
        let wishes = *self.wishes.lock().unwrap_or_else(PoisonError::into_inner);
        let extended = wishes.mode == DisplayMode::Extend;
        let (width, height) = if extended && wishes.desktop != (0, 0) { wishes.desktop } else { (format.width, format.height) };
        let fps = if wishes.fps == 0 { format.fps } else { wishes.fps };
        Ok(Box::new(Playing(format, stop, DisplayState { extended, width, height, fps, note: String::new() })))
    }
}

/// Group NAL units into pictures; parameter sets are returned separately.
fn parse(data: &[u8]) -> (Vec<u8>, Vec<Unit>) {
    let (mut params, mut units) = (Vec::new(), Vec::<Unit>::new());
    for nal in split_annexb(data) {
        let framed = [&[0, 0, 0, 1], nal].concat();
        match nal[0] & 0x1f {
            7 | 8 if units.is_empty() => params.extend(framed),
            kind @ (1 | 5) => match units.last_mut() {
                // first_mb_in_slice != 0: another slice of the same picture
                Some(u) if nal[1] & 0x80 == 0 => u.bytes.extend(framed),
                _ => units.push(Unit { bytes: framed, keyframe: kind == 5 }),
            },
            _ => {}
        }
    }
    (params, units)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, path, width, height, fps, options @ ..] = &args[..] else {
        sidescreen_base::bail!("usage: replay <data directory> <file.h264> <width> <height> <fps> [--ask]");
    };
    let ask = options.iter().any(|o| o == "--ask");
    let (params, units) = parse(&std::fs::read(path)?);
    println!("{} pictures", units.len());
    let format = VideoFormat {
        width: width.parse()?, height: height.parse()?, fps: fps.parse()?, bitrate_bps: 0, codec: Codec::H264,
    };
    let deaf = options.iter().any(|o| o == "--deaf");
    // Keep the picture within what the phone asks for, as the Mac does.
    let fit = options.iter().any(|o| o == "--fit");
    let mac = FileMac { params, units: Arc::new(units), format, since: Instant::now(), wishes: Mutex::default(), deaf, fit };
    let dir = std::path::Path::new(dir);
    let identity = Identity::load_or_create(&dir.join("identity.json"))?;
    let trusted = TrustStore::open(&dir.join("trusted.json"), &identity);
    let security = Arc::new(Security::new(identity, trusted));
    let approvals = Arc::clone(&security.approvals);
    std::thread::spawn(move || {
        let mut shown = 0;
        loop {
            if let Some(q) = approvals.question().filter(|q| q.id != shown) {
                shown = q.id;
                println!("NUMBER {} {}", q.number, q.device);
                let mut answer = String::from("yes");
                if ask {
                    answer.clear();
                    let _ = std::io::stdin().read_line(&mut answer);
                }
                approvals.answer(&q, answer.trim() == "yes");
                println!("ANSWERED {}", answer.trim());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    serve(bind(DEFAULT_PORT)?, mac, security, Arc::new(Diagnostics::default()), Arc::new(ActiveDevice::default()), Restart::default())
}
