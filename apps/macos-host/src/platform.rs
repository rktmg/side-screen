//! Connects the session logic to this Mac: which display to stream, and how.

use crate::audio;
use crate::capture::Capture;
use crate::input::Injector;
use sidescreen_base::{bail, info, warn, Context, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::{DisplayMode as Wished, DisplayState, StreamLimit, Wishes};
use sidescreen_display::{
    fit_stream_size, Asked, CaptureConfig, ChangeDetector, DisplayBackend, DisplayDescriptor, NativeDisplayBackend, Preferences,
    Removal, Screen, Source, Spec, Want,
};
use sidescreen_session::host::{AudioOutput, AudioStream, InputSink, Platform, VideoOutput, VideoStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
///
/// Whoever makes or removes the extended display holds `screen`, and takes
/// `choice` after it, never the other way round. The rules themselves are in
/// `sidescreen_display::Screen`.
#[derive(Clone, Default)]
pub struct Selection {
    choice: Arc<Mutex<Choice>>,
    screen: Arc<Mutex<Screen<NativeDisplayBackend>>>,
}

#[derive(Default)]
struct Choice {
    want: Want,
    preferences: Preferences,
    /// Where the preferences are kept. `None`: they are not.
    file: Option<PathBuf>,
    /// What the phone that streams asks for.
    wishes: Wishes,
    /// What is wrong with the extended display, for the window.
    problem: Option<String>,
    /// The phone's own last reason for asking for a fresh stream, for the
    /// window to show when there is no more pressing display problem.
    phone_note: Option<String>,
}

const NOT_REMOVED: &str = "The Mac has not removed the second screen yet. Look in System Preferences → Displays.";

impl Choice {
    /// The extended display as it should be now.
    fn extended_spec(&self) -> Spec {
        let (w, h) = match self.wishes.desktop {
            (0, 0) => self.preferences.size.pixels(),
            wished => wished,
        };
        (w, h, self.fps())
    }

    /// What to make, and where to put it back: taken in one go under the lock.
    fn extended_request(&self) -> (Spec, Option<(i32, i32)>) {
        (self.extended_spec(), self.preferences.origin)
    }

    fn fps(&self) -> u16 {
        if self.wishes.fps == 0 { self.preferences.fps } else { self.wishes.fps }
    }

    fn save(&self) {
        if let Some(file) = &self.file {
            if let Err(e) = sidescreen_storage::save_json_private(file, &self.preferences) {
                warn!("saving the display settings: {e}");
            }
        }
    }
}

impl Selection {
    /// With what the user chose last time.
    pub fn remembered(file: PathBuf) -> Self {
        let preferences: Preferences = sidescreen_storage::load_json(&file).unwrap_or_default();
        let source = if preferences.extended { Source::Extra } else { Source::Main };
        let choice = Choice { want: Want::new(source), preferences, file: Some(file), ..Choice::default() };
        Self { choice: Arc::new(Mutex::new(choice)), ..Self::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Choice> {
        self.choice.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn screen(&self) -> std::sync::MutexGuard<'_, Screen<NativeDisplayBackend>> {
        self.screen.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self) -> Source {
        self.lock().want.source()
    }

    pub fn preferences(&self) -> Preferences {
        self.lock().preferences
    }

    pub fn problem(&self) -> Option<String> {
        self.lock().problem.clone()
    }

    /// The phone's own last reason for asking for a fresh stream, if any.
    pub fn phone_note(&self) -> Option<String> {
        self.lock().phone_note.clone()
    }

    /// The phone asked for a fresh stream and said why. An empty reason — the
    /// phone sent none, or it could not be read — clears any previous note
    /// rather than showing nothing new.
    pub fn phone_reset(&self, reason: &str) {
        self.lock().phone_note = (!reason.is_empty()).then(|| reason.to_owned());
    }

    fn report(&self, problem: Option<String>) {
        let mut choice = self.lock();
        if choice.problem != problem {
            if let Some(problem) = &problem {
                warn!("{problem}");
            }
            choice.problem = problem;
        }
    }

    fn set(&self, source: Source) {
        let mut choice = self.lock();
        choice.want.choose(source);
        choice.preferences.extended = source == Source::Extra;
        choice.save();
    }

    /// What the streaming phone asks for; the default once it has left.
    pub fn wish(&self, wishes: Wishes) {
        let mut choice = self.lock();
        choice.want.ask(match wishes.mode {
            Wished::Mac => Asked::Mac,
            Wished::Extend => Asked::Extend,
            Wished::Mirror => Asked::Mirror,
        });
        choice.wishes = wishes;
    }

    /// The display to stream right now.
    pub fn display(&self) -> Option<DisplayDescriptor> {
        let displays = NativeDisplayBackend.enumerate().ok()?;
        let source = self.lock().want.effective();
        source.choose(&displays).cloned()
    }

    /// Switch to another display, creating or removing the extended one.
    pub fn switch(&self, source: Source) -> Result<()> {
        let mut screen = self.screen();
        if source == Source::Extra {
            // Copied out under one lock, and released before `make`, which
            // must never run while the choice is locked: taking it twice on
            // one thread blocks forever.
            let (spec, origin) = self.lock().extended_request();
            make(&mut screen, spec, origin)?;
            self.set(source);
        } else {
            // Leave the extended display before it disappears. The capture
            // that is still reading it, if any, is almost always still alive
            // at this point: the restart that actually drops it only follows
            // once this call returns. So `InUse` here is the ordinary case,
            // not a problem: `start_once` removes the display once that
            // capture is really gone. Only a longer-standing block is worth
            // failing this switch over.
            self.set(source);
            match screen.remove_and_wait()? {
                Removal::Gone | Removal::InUse => {}
                other => bail!("{NOT_REMOVED} ({other:?})"),
            }
        }
        self.report(None);
        Ok(())
    }

    /// Another size or speed. An extended display that exists is made anew,
    /// at once or, while it is being captured, when the video starts again.
    pub fn change(&self, change: impl FnOnce(&mut Preferences)) -> Result<()> {
        let mut screen = self.screen();
        let size = self.preferences().size;
        {
            let mut choice = self.lock();
            change(&mut choice.preferences);
            choice.save();
        }
        if self.preferences().size != size && screen.id().is_some() && !screen.is_in_use() {
            let (spec, origin) = self.lock().extended_request();
            make(&mut screen, spec, origin)?;
        }
        Ok(())
    }

    /// Call now and then. Notes where the user put the extended display, and
    /// removes it when no phone has watched it for a while. `watched`: a phone
    /// is connected.
    pub fn tend(&self, watched: bool) {
        // Not while it is being made or removed.
        let Ok(mut screen) = self.screen.try_lock() else { return };
        match screen.tend(watched, Instant::now()) {
            Ok(Removal::Kept) => {
                let Some(id) = screen.id().and_then(|id| id.parse().ok()) else { return };
                let Some(origin) = NativeDisplayBackend.origin(id) else { return };
                let listed = NativeDisplayBackend.enumerate().is_ok_and(|all| all.iter().any(|d| d.numeric_id() == Some(id)));
                let mut choice = self.lock();
                if listed && choice.want.source() == Source::Extra && choice.preferences.origin != Some(origin) {
                    choice.preferences.origin = Some(origin);
                    choice.save();
                }
            }
            Ok(Removal::Gone) => self.report(None),
            Ok(Removal::InUse | Removal::Waiting) => {}
            Ok(Removal::Stuck | Removal::Blocked) => self.report(Some(NOT_REMOVED.into())),
            Err(e) => self.report(Some(format!("{NOT_REMOVED} ({e})"))),
        }
    }
}

fn make(screen: &mut Screen<NativeDisplayBackend>, spec: Spec, origin: Option<(i32, i32)>) -> Result<()> {
    let before = screen.id().map(str::to_owned);
    info!("Making the extended display: {} x {} at {} Hz", spec.0, spec.1, spec.2);
    let result = screen.make(spec, origin);
    for step in screen.take_steps() {
        info!("Extended display: {step}");
    }
    let warnings = match result {
        Ok(warnings) => warnings,
        Err(e) => {
            warn!("The extended display was not made: {e}");
            return Err(e.into());
        }
    };
    for warning in warnings {
        warn!("{warning}");
    }
    if let Some(id) = screen.id().filter(|id| before.as_deref() != Some(*id)) {
        info!("Extended display created: {id}");
    }
    Ok(())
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

    fn wishes(&self, wishes: &Wishes) {
        self.selection.wish(*wishes);
    }

    fn audio(&self, out: AudioOutput) -> Result<Box<dyn AudioStream>> {
        Ok(Box::new(audio::Capture::start(out)?))
    }
}

impl Mac {
    fn start_once(&self, out: VideoOutput, limit: StreamLimit) -> Result<Box<dyn VideoStream>> {
        // Held until the capture has its lease on the display it reads.
        let mut screen = self.selection.screen();
        let (source, spec, wishes, overruled, fps) = {
            let c = self.selection.lock();
            (c.want.effective(), c.extended_spec(), c.wishes, c.want.is_overruled(), c.fps())
        };
        let mut note = String::new();
        if overruled {
            note = "Another screen was chosen on the Mac.".into();
        }
        if source == Source::Extra {
            let origin = self.selection.preferences().origin;
            if let Err(e) = make(&mut screen, spec, origin) {
                let usual = self.selection.preferences();
                let (w, h) = usual.size.pixels();
                if (spec.0, spec.1) == (w, h) {
                    return Err(e);
                }
                // macOS refused the wished size: the usual one instead.
                warn!("an extended display of {}x{}: {e}", spec.0, spec.1);
                make(&mut screen, (w, h, usual.fps), origin)?;
                note = format!("The Mac cannot make a {} x {} desktop. This is {w} x {h}.", spec.0, spec.1);
            }
            self.selection.report(None);
        } else {
            // Not wanted any more. The previous capture has stopped by now,
            // and the windows on it move to the remaining screens with it.
            match screen.remove_and_wait() {
                Ok(Removal::Gone) => self.selection.report(None),
                other => {
                    let why = match &other {
                        Ok(removal) => format!(" ({removal:?})"),
                        Err(e) => format!(" ({e})"),
                    };
                    self.selection.report(Some(format!("{NOT_REMOVED}{why}")));
                    note = NOT_REMOVED.into();
                }
            }
        }
        let d = self.selection.display().context("No display found")?;
        let display_id = d.numeric_id().context("display id")?;
        self.display.store(display_id, Ordering::Release);
        // A desktop made to the phone's wish is sent as it is.
        let (width, height) = if d.is_virtual && wishes.desktop == (d.width, d.height) {
            wishes.desktop
        } else {
            fit_stream_size(d.width, d.height, limit.width, limit.height)
        };
        let config = CaptureConfig { display_id, width, height, fps };
        let uses = screen.lease(&d.id);
        drop(screen);
        let (selection, mut detector) = (self.selection.clone(), ChangeDetector::new(&d));
        let changed = move || detector.observe(selection.display().as_ref());
        let mut capture = Capture::start(&config, bitrate(limit), out, Arc::clone(&self.diagnostics), changed, self.selection.clone())?;
        capture.uses = uses;
        capture.shown = DisplayState { extended: d.is_virtual, width: d.width, height: d.height, fps, note };
        Ok(Box::new(capture))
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

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    /// Regression test. `switch(Extra)` once took the choice lock twice on
    /// the same thread (once for the size, once for the origin, both alive
    /// during the call), which blocks forever: the Mac then never streams.
    /// Off macOS the display backend reports itself unavailable, so the call
    /// must return an error promptly, never hang.
    #[test]
    fn switching_to_the_extended_display_returns() {
        let selection = Selection::default();
        let (done, result) = std::sync::mpsc::channel();
        let worker = selection.clone();
        std::thread::spawn(move || {
            let _ = done.send(worker.switch(Source::Extra).is_err());
        });
        let failed = result
            .recv_timeout(Duration::from_secs(5))
            .expect("switch(Extra) did not return: the choice lock is taken twice");
        assert!(failed, "without a macOS display backend, creating a display must fail");
    }
}
