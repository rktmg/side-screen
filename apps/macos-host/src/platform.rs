//! Connects the session logic to this Mac: which display to stream, and how.

use crate::capture::Capture;
use crate::input::Injector;
use sidescreen_base::{bail, info, warn, Context, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::StreamLimit;
use sidescreen_display::{fit_stream_size, CaptureConfig, ChangeDetector, DisplayBackend, DisplayDescriptor, DisplayMode, NativeDisplayBackend, Source};
use sidescreen_session::host::{InputSink, Platform, VideoOutput, VideoStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXTRA_DISPLAY: (u32, u32) = (1920, 1080);
const FPS: u16 = 60;
/// For the usual limit of 1920x1080.
const BITRATE_BPS: u32 = 20_000_000;

/// Ask macOS to keep this program informed about display changes. Without a
/// registered callback, a program without a window sees outdated sizes.
pub fn follow_display_changes() {
    #[cfg_attr(target_vendor = "apple", link(name = "CoreGraphics", kind = "framework"))]
    extern "C" {
        fn CGDisplayRegisterReconfigurationCallback(
            callback: extern "C" fn(u32, u32, *mut std::ffi::c_void),
            context: *mut std::ffi::c_void,
        ) -> i32;
    }
    // The capture polls for changes, so the callback itself has nothing to do.
    extern "C" fn changed(_: u32, _: u32, _: *mut std::ffi::c_void) {}
    unsafe { CGDisplayRegisterReconfigurationCallback(changed, std::ptr::null_mut()) };
}

/// The user's display choice, shared by the window and running sessions.
#[derive(Clone, Default)]
pub struct Selection(Arc<Mutex<Source>>);

impl Selection {
    pub fn get(&self) -> Source {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set(&self, source: Source) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = source;
    }

    /// The display to stream right now.
    pub fn display(&self) -> Option<DisplayDescriptor> {
        let displays = NativeDisplayBackend.enumerate().ok()?;
        self.get().choose(&displays).cloned()
    }

    /// Switch to another display, creating or removing the extra one.
    pub fn switch(&self, source: Source) -> Result<()> {
        if source == Source::Extra {
            set_extended(true)?;
            self.set(source);
        } else {
            // Leave the extra display before it disappears.
            self.set(source);
            set_extended(false)?;
        }
        Ok(())
    }
}

pub struct Mac {
    pub diagnostics: Arc<Diagnostics>,
    pub selection: Selection,
    /// The display the current session shows, for input.
    pub display: Arc<AtomicU32>,
    pub host_name: ComputerName,
}

/// The computer's name from the system settings. It is asked for again now and
/// then, because the user can change it while the app is running.
#[derive(Clone, Default)]
pub struct ComputerName(Arc<Mutex<Option<(Instant, String)>>>);

impl ComputerName {
    pub fn get(&self) -> String {
        const KEEP: Duration = Duration::from_secs(20);
        let mut cached = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &*cached {
            Some((t, name)) if t.elapsed() < KEEP => name.clone(),
            _ => {
                let name = computer_name();
                *cached = Some((Instant::now(), name.clone()));
                name
            }
        }
    }
}

/// Create or remove the extra display.
fn set_extended(extended: bool) -> Result<()> {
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
        self.host_name.get()
    }

    fn start(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        // While macOS rearranges displays, listing or capturing them can fail
        // for a moment.
        const ATTEMPTS: u32 = 4;
        let mut attempt = 1;
        loop {
            match self.start_once(out.clone(), limit) {
                Err(e) if attempt < ATTEMPTS => {
                    warn!("starting the video, attempt {attempt}: {e}");
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(300));
                }
                result => return result,
            }
        }
    }

    fn input(&self) -> Box<dyn InputSink> {
        Box::new(Injector::new(Arc::clone(&self.display)))
    }
}

impl Mac {
    fn start_once(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        let d = self.selection.display().context("No display found")?;
        let display_id = d.numeric_id().context("display id")?;
        self.display.store(display_id, Ordering::Release);
        let (width, height) = fit_stream_size(d.width, d.height, limit.width, limit.height);
        let config = CaptureConfig { display_id, width, height, fps: FPS };
        let (selection, mut detector) = (self.selection.clone(), ChangeDetector::new(&d));
        let changed = move || detector.observe(selection.display().as_ref());
        Ok(Box::new(Capture::start(&config, bitrate(limit), out, Arc::clone(&self.diagnostics), changed)?))
    }
}

/// The same quality for every size, within what the cable and the phone take.
fn bitrate(limit: StreamLimit) -> u32 {
    let usual = StreamLimit::default();
    let pixels = |l: StreamLimit| u64::from(l.width) * u64::from(l.height);
    (u64::from(BITRATE_BPS) * pixels(limit) / pixels(usual)).clamp(8_000_000, 40_000_000) as u32
}

fn computer_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mac".into())
}
