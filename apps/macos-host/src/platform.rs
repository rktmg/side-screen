//! Connects the session logic to this Mac: which display to stream, and how.

use crate::capture::Capture;
use crate::input::Injector;
use sidescreen_base::{bail, info, warn, Context, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_display::{fit_stream_size, CaptureConfig, DisplayBackend, DisplayDescriptor, DisplayMode, NativeDisplayBackend};
use sidescreen_session::host::{InputSink, Platform, VideoOutput, VideoStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_STREAM: (u32, u32) = (1920, 1080);
const EXTRA_DISPLAY: (u32, u32) = (1920, 1080);
const FPS: u16 = 60;
const BITRATE_BPS: u32 = 20_000_000;

pub struct Mac {
    pub diagnostics: Arc<Diagnostics>,
    /// The display the current session shows.
    pub display: Arc<AtomicU32>,
    pub host_name: String,
}

/// The extra display if there is one, otherwise the main one.
pub fn streamed_display() -> Option<DisplayDescriptor> {
    let displays = NativeDisplayBackend.enumerate().ok()?;
    let pick = |f: fn(&DisplayDescriptor) -> bool| displays.iter().find(|d| f(d)).cloned();
    pick(|d| d.is_virtual).or_else(|| pick(|d| d.is_main)).or_else(|| displays.first().cloned())
}

/// Create or remove the extra display.
pub fn set_extended(extended: bool) -> Result<()> {
    let existing = NativeDisplayBackend.enumerate()?.into_iter().find(|d| d.is_virtual);
    match (extended, existing) {
        (true, None) => {
            let (w, h) = EXTRA_DISPLAY;
            let d = NativeDisplayBackend.create_virtual(w, h, FPS, false)?;
            info!("Extra display created: {}", d.id);
            // The new display takes a moment to come up.
            let is_up = || NativeDisplayBackend.enumerate().is_ok_and(|all| all.iter().any(|x| x.id == d.id));
            let deadline = Instant::now() + Duration::from_secs(3);
            while !is_up() {
                if Instant::now() > deadline {
                    NativeDisplayBackend.remove_virtual(&d.id)?;
                    bail!("macOS did not activate the extra display");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // macOS may remember an old "mirror" arrangement for it.
            if let Ok(id) = d.id.parse() {
                if let Err(e) = NativeDisplayBackend.set_mode(id, DisplayMode::Extended) {
                    warn!("arranging the extra display: {e}");
                }
            }
        }
        (false, Some(d)) => NativeDisplayBackend.remove_virtual(&d.id)?,
        _ => {}
    }
    Ok(())
}

impl Platform for Mac {
    fn host_name(&self) -> String {
        self.host_name.clone()
    }

    fn start(&self, out: VideoOutput) -> Result<Box<dyn VideoStream>> {
        let d = streamed_display().context("No display found")?;
        let display_id = d.id.parse().context("display id")?;
        self.display.store(display_id, Ordering::Release);
        let (width, height) = fit_stream_size(d.width, d.height, MAX_STREAM.0, MAX_STREAM.1);
        let config = CaptureConfig { display_id, width, height, fps: FPS };
        Ok(Box::new(Capture::start(&config, BITRATE_BPS, out, Arc::clone(&self.diagnostics))?))
    }

    fn input(&self) -> Box<dyn InputSink> {
        Box::new(Injector::new(Arc::clone(&self.display)))
    }
}

pub fn computer_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mac".into())
}
