//! Test Mac: streams an H.264 file in a loop and prints received input.
//!
//! `replay <data directory> <file.h264> <width> <height> <fps> [--ask]`
//!
//! Prints the number it would show for a new phone and confirms it by itself,
//! The file has one size, so the limit that the phone asks for is only printed.
//!
//! or with `--ask` when `yes` or `no` arrives on standard input.

use sidescreen_base::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{InputEvent, StreamLimit, DEFAULT_PORT};
use sidescreen_security::{Identity, TrustStore};
use sidescreen_session::host::{bind, serve, ActiveDevice, InputSink, Platform, Restart, Security, VideoOutput, VideoStream};
use sidescreen_video::{split_annexb, Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Unit {
    bytes: Vec<u8>,
    keyframe: bool,
}

struct FileMac {
    params: Vec<u8>,
    units: Arc<Vec<Unit>>,
    format: VideoFormat,
}

struct Playing(VideoFormat, Arc<AtomicBool>);
impl VideoStream for Playing {
    fn format(&self) -> VideoFormat { self.0 }
    fn request_keyframe(&self) {}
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
    fn start(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        println!("STREAMING");
        println!("LIMIT {}x{}", limit.width, limit.height);
        let stop = Arc::new(AtomicBool::new(false));
        let (units, format, stopped) = (Arc::clone(&self.units), self.format, Arc::clone(&stop));
        out.codec_config(CodecConfig { codec: Codec::H264, data: self.params.clone() });
        std::thread::spawn(move || {
            for (n, u) in (0u64..).zip(units.iter().cycle()) {
                if stopped.load(Ordering::Acquire) { return; }
                while out.congested() { std::thread::sleep(Duration::from_millis(1)); }
                out.frame(EncodedFrame {
                    timestamp_micros: n * 1_000_000 / u64::from(format.fps),
                    sequence: n, keyframe: u.keyframe, format, bytes: u.bytes.clone(),
                });
                std::thread::sleep(Duration::from_micros(1_000_000 / u64::from(format.fps)));
            }
        });
        Ok(Box::new(Playing(format, stop)))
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
    let mac = FileMac { params, units: Arc::new(units), format };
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
