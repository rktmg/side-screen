//! Test phone: pair with a running host and perform a fixed set of gestures.
//! `scripts/ci/event-logger.swift` records what arrives in a real window.
//!
//! `input <code>`

use sidescreen_base::Result;
use sidescreen_protocol::{InputEvent, PointerAction, VideoConfig, DEFAULT_PORT};
use sidescreen_session::client::{connect, Remote, VideoSink};
use sidescreen_video::Codec;
use std::time::Duration;

struct Ignore;
impl VideoSink for Ignore {
    fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
        Ok(())
    }
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn touch(r: &Remote, action: PointerAction, x: f32, y: f32) {
    r.send_input(InputEvent::Pointer {
        x,
        y,
        action,
        pointer_id: 0,
    });
    pause(40);
}

fn key(r: &Remote, key_code: u32, pressed: bool) {
    r.send_input(InputEvent::Key { key_code, pressed });
    pause(40);
}

fn gestures(r: &Remote) {
    use PointerAction::{Down, Move, Up};
    pause(1500);
    // Click, then wait longer than a double click.
    touch(r, Down, 0.25, 0.25);
    touch(r, Up, 0.25, 0.25);
    pause(900);
    // Double click.
    for _ in 0..2 {
        touch(r, Down, 0.5, 0.5);
        touch(r, Up, 0.5, 0.5);
    }
    pause(900);
    // Drag.
    touch(r, Down, 0.3, 0.6);
    for i in 1..=8 {
        touch(r, Move, 0.3 + 0.05 * i as f32, 0.6);
    }
    touch(r, Up, 0.7, 0.6);
    pause(300);
    r.send_input(InputEvent::Scroll {
        delta_x: 0.0,
        delta_y: 3.0,
    });
    pause(300);
    // Android key codes: A; Shift+B; Enter; left arrow; Command+C.
    for (modifier, k) in [
        (None, 29),
        (Some(59), 30),
        (None, 66),
        (None, 21),
        (Some(117), 31),
    ] {
        if let Some(m) = modifier {
            key(r, m, true);
        }
        key(r, k, true);
        key(r, k, false);
        if let Some(m) = modifier {
            key(r, m, false);
        }
    }
    // Leave with the finger down: the Mac must release the button itself.
    pause(900);
    touch(r, Down, 0.8, 0.8);
    pause(300);
    r.disconnect();
}

fn main() -> Result<()> {
    let Some(code) = std::env::args().nth(1) else {
        sidescreen_base::bail!("usage: input <code>")
    };
    let connection = connect(
        ([127, 0, 0, 1], DEFAULT_PORT).into(),
        &code,
        "Test phone",
        "test",
    )?;
    let remote = connection.remote.clone();
    std::thread::spawn(move || gestures(&remote));
    Ok(connection.run(&mut Ignore)?)
}
