//! Test phone: pair with a running host and save its video stream.
//!
//! `record <code> <output.h26x> <seconds> [--touch]`

use sidescreen_base::Result;
use sidescreen_protocol::{InputEvent, PointerAction, VideoConfig, DEFAULT_PORT};
use sidescreen_session::client::{connect, VideoSink};
use sidescreen_video::Codec;
use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

struct Recorder {
    file: File,
    start: Instant,
    frames: usize,
    keyframes: usize,
    bytes: usize,
    configs: usize,
}

impl VideoSink for Recorder {
    fn configure(&mut self, c: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()> {
        println!("video {}x{} {} after {:?}", c.width, c.height, codec.as_str(), self.start.elapsed());
        self.configs += 1;
        self.file.write_all(annexb)?;
        Ok(())
    }
    fn decode(&mut self, unit: &[u8], _: u64, keyframe: bool) -> Result<()> {
        self.frames += 1;
        self.keyframes += usize::from(keyframe);
        self.bytes += unit.len();
        self.file.write_all(unit)?;
        Ok(())
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [code, path, seconds, ..] = &args[..] else {
        sidescreen_base::bail!("usage: record <code> <output> <seconds> [--touch]");
    };
    let duration = Duration::from_secs(seconds.parse()?);
    let touch = args.iter().any(|a| a == "--touch");

    let connection = connect(([127, 0, 0, 1], DEFAULT_PORT).into(), code, "Test phone", "test")?;
    println!("paired with {}", connection.host_name);
    let remote = connection.remote.clone();
    let mut sink = Recorder { file: File::create(path)?, start: Instant::now(), frames: 0, keyframes: 0, bytes: 0, configs: 0 };
    std::thread::spawn(move || {
        let end = Instant::now() + duration;
        let mut t = 0f32;
        while Instant::now() < end {
            if touch {
                // Hover in a circle: visible as cursor movement.
                let (x, y) = (0.5 + 0.3 * t.cos(), 0.5 + 0.3 * t.sin());
                remote.send_input(InputEvent::Pointer { x, y, action: PointerAction::Move, pointer_id: 0 });
                t += 0.05;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        remote.disconnect();
    });
    let result = connection.run(&mut sink);
    let secs = sink.start.elapsed().as_secs_f64();
    println!(
        "{} frames ({} keyframes, {} configs), {} bytes, {:.1} fps",
        sink.frames, sink.keyframes, sink.configs, sink.bytes, sink.frames as f64 / secs
    );
    Ok(result?)
}
