//! Test phone: connect to a running host that trusts it (see the example
//! `trust`) and save its video stream.
//!
//! `record <output.h26x> <seconds> [--touch]`

use sidescreen_base::Result;
use sidescreen_protocol::{InputEvent, PointerAction, VideoConfig, DEFAULT_PORT};
use sidescreen_security::Identity;
use sidescreen_session::client::{connect, Cancel, Me, Rendered, VideoSink};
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
    /// The decoder generation most recently configured, and the evidence that
    /// its pictures came out, for the connection to read.
    generation: u64,
    rendered: Vec<Rendered>,
}

impl VideoSink for Recorder {
    fn configure(&mut self, c: &VideoConfig, codec: Codec, annexb: &[u8]) -> Result<()> {
        println!("video {}x{} {} after {:?}", c.width, c.height, codec.as_str(), self.start.elapsed());
        self.configs += 1;
        self.file.write_all(annexb)?;
        Ok(())
    }
    fn generation(&mut self, generation: u64) {
        self.generation = generation;
    }
    fn decode(&mut self, unit: &[u8], _: u64, keyframe: bool) -> Result<()> {
        self.frames += 1;
        self.keyframes += usize::from(keyframe);
        self.bytes += unit.len();
        self.file.write_all(unit)?;
        // This stands in for a phone whose output works: writing a picture
        // out is its rendering. Without this, the connection would take the
        // picture as missing and ask for a fresh stream every few seconds.
        self.rendered.push(Rendered { generation: self.generation, confirmed: false });
        Ok(())
    }
    fn rendered(&mut self) -> Vec<Rendered> {
        std::mem::take(&mut self.rendered)
    }
}

/// The test phone's key and name are kept in `$SIDESCREEN_PHONE_DIR`, so that
/// the Mac recognizes it the next time.
fn me() -> Result<Me> {
    let dir = std::env::var("SIDESCREEN_PHONE_DIR").unwrap_or_else(|_| "/tmp/sidescreen-test-phone".into());
    let identity = Identity::load_or_create(&std::path::Path::new(&dir).join("identity.json"))?;
    Ok(Me { identity, name: "Test phone".into(), app_version: "test".into(), trusted: Default::default() })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, seconds, ..] = &args[..] else {
        sidescreen_base::bail!("usage: record <output> <seconds> [--touch]");
    };
    let duration = Duration::from_secs(seconds.parse()?);
    let touch = args.iter().any(|a| a == "--touch");

    let connection = connect(([127, 0, 0, 1], DEFAULT_PORT).into(), &me()?, &Cancel::default())?;
    println!("found {}, trusted {}", connection.host.name, connection.host.trusted);
    let remote = connection.remote.clone();
    remote.start();
    let mut sink = Recorder { file: File::create(path)?, start: Instant::now(), frames: 0, keyframes: 0, bytes: 0, configs: 0, generation: 0, rendered: Vec::new() };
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
    let result = connection.run(&mut sink, &mut |_| {});
    let secs = sink.start.elapsed().as_secs_f64();
    println!(
        "{} frames ({} keyframes, {} configs), {} bytes, {:.1} fps",
        sink.frames, sink.keyframes, sink.configs, sink.bytes, sink.frames as f64 / secs
    );
    Ok(result?)
}
