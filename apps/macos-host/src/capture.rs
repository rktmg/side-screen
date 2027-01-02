//! Screen capture (CGDisplayStream) feeding the encoder without copying.
//!
//! CoreGraphics calls a block on a serial dispatch queue for every change on
//! screen. A pacer thread repeats the last picture when the screen is still:
//! encoders and decoders hold back the newest frame until more arrive, and a
//! phone that asks for a keyframe must get one even if nothing moves.
//!
//! # Shutdown
//! `CGDisplayStreamStop` is asynchronous: CoreGraphics delivers a final
//! callback with status "stopped". Only after that callback has returned are
//! the block and its context freed. If it never comes they are leaked, which
//! is safe; freeing them would not be.

use crate::cf::{self, optional_symbol, CFTypeRef, Cf};
use crate::encoder::Encoder;
use crate::platform::Selection;
use crate::surface::Surface;
use sidescreen_base::{bail, info, warn, Context as _, Result};
use sidescreen_display::{CaptureConfig, InUse};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::DisplayState;
use sidescreen_session::host::{VideoOutput, VideoStream};
use sidescreen_video::{Codec, VideoFormat};
use std::ffi::{c_char, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Queue = *mut c_void;
type Stop = unsafe extern "C" fn(CFTypeRef) -> i32;

const FRAME_COMPLETE: i32 = 0;
const STREAM_STOPPED: i32 = 3;
const PIXEL_FORMAT_420V: i32 = 0x3432_3076; // '420v', the encoder's native format

/// While the screen is still: this many quick repeats, then a slow heartbeat.
const QUICK_REPEATS: u32 = 4;
const QUICK_INTERVAL: Duration = Duration::from_millis(60);
const SLOW_INTERVAL: Duration = Duration::from_secs(1);
/// How often to check whether the streamed display was changed.
const WATCH_INTERVAL: Duration = Duration::from_millis(400);

#[cfg_attr(target_vendor = "apple", link(name = "CoreGraphics", kind = "framework"))]
extern "C" {}

extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *mut c_void) -> Queue;
    fn dispatch_release(obj: *mut c_void);
    fn dispatch_sync_f(q: Queue, context: *mut c_void, work: extern "C" fn(*mut c_void));
    static _NSConcreteGlobalBlock: c_void;
}
extern "C" fn nothing(_: *mut c_void) {}

// ── Objective-C block ─────────────────────────────────────────────────────

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
}
static DESCRIPTOR: BlockDescriptor = BlockDescriptor { reserved: 0, size: size_of::<Block>() };

/// A global block: the runtime never copies or frees it, so Rust owns it.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*mut Block, i32, u64, CFTypeRef, CFTypeRef),
    descriptor: *const BlockDescriptor,
    context: Arc<Inner>,
}

unsafe extern "C" fn on_frame(block: *mut Block, status: i32, _time: u64, surface: CFTypeRef, _update: CFTypeRef) {
    // Safety: the block outlives every callback, see the module docs.
    let inner = unsafe { &(*block).context };
    match status {
        STREAM_STOPPED => {
            *lock(&inner.stopped) = true;
            inner.stopped_signal.notify_all();
        }
        FRAME_COMPLETE if !surface.is_null() && !inner.quit.load(Ordering::Acquire) => {
            if let Some(s) = unsafe { Surface::new(surface, now_micros()) } {
                inner.diagnostics.frame_received();
                inner.new_picture(Arc::new(s));
            }
        }
        _ => {}
    }
}

/// The one clock of picture and sound, in microseconds. It goes on when the
/// capture is started anew, so that the phone can keep the two together.
pub fn now_micros() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ── Pipeline ──────────────────────────────────────────────────────────────

/// When a picture that has not changed is sent again.
struct Repeats {
    encoded_at: Instant,
    count: u32,
}

impl Repeats {
    fn new(now: Instant) -> Self {
        Self { encoded_at: now, count: 0 }
    }

    /// The screen has changed.
    fn changed(&mut self) {
        self.count = 0;
    }

    fn is_due(&self, now: Instant) -> bool {
        let still = now.saturating_duration_since(self.encoded_at);
        still >= SLOW_INTERVAL || (self.count < QUICK_REPEATS && still >= QUICK_INTERVAL)
    }

    fn repeated(&mut self) {
        self.count = self.count.saturating_add(1);
    }

    /// A keyframe begins a fresh stream, often for a new decoder on the phone.
    /// It needs the quick repeats as much as the first one did.
    fn encoded(&mut self, now: Instant, keyframe: bool) {
        self.encoded_at = now;
        if keyframe {
            self.count = 0;
        }
    }
}

struct Pacing {
    last: Option<Arc<Surface>>,
    /// `last` has not been encoded yet because the cable was busy.
    pending: bool,
    repeats: Repeats,
    last_pts: u64,
}

struct Inner {
    encoder: Encoder,
    out: VideoOutput,
    diagnostics: Arc<Diagnostics>,
    pacing: Mutex<Pacing>,
    keyframe: AtomicBool,
    quit: AtomicBool,
    stopped: Mutex<bool>,
    stopped_signal: Condvar,
}

impl Inner {
    fn new_picture(&self, s: Arc<Surface>) {
        let mut p = lock(&self.pacing);
        p.last = Some(s);
        p.repeats.changed();
        p.pending = true;
        if !self.out.congested() {
            self.encode(&mut p);
        }
    }

    fn encode(&self, p: &mut Pacing) {
        let Some(s) = p.last.clone() else { return };
        let keyframe = self.keyframe.swap(false, Ordering::AcqRel);
        p.last_pts = now_micros().max(p.last_pts + 1);
        p.pending = false;
        p.repeats.encoded(Instant::now(), keyframe);
        if let Err(e) = self.encoder.encode(&s, p.last_pts, keyframe) {
            self.out.failed(e.to_string());
        }
    }

    /// Called every few milliseconds by the pacer thread.
    fn tick(&self) {
        if self.out.congested() {
            return;
        }
        let mut p = lock(&self.pacing);
        if p.pending || self.keyframe.load(Ordering::Acquire) || p.repeats.is_due(Instant::now()) {
            p.repeats.repeated();
            self.encode(&mut p);
        }
    }
}

pub struct Capture {
    inner: Arc<Inner>,
    stream: Option<Cf>,
    stop: Stop,
    queue: Queue,
    block: *mut Block,
    pacer: Option<JoinHandle<()>>,
    /// What the phone is told that it sees.
    pub shown: DisplayState,
    /// Keeps the extended display while this reads it. Given up after `drop`
    /// has stopped the capture.
    pub uses: Option<InUse>,
    /// Where the phone's own reason for asking for a fresh stream is kept,
    /// for the window to show.
    selection: Selection,
}

impl VideoStream for Capture {
    fn format(&self) -> VideoFormat {
        self.inner.encoder.format()
    }
    fn request_keyframe(&self) {
        self.inner.keyframe.store(true, Ordering::Release);
    }
    fn display(&self) -> Option<DisplayState> {
        Some(self.shown.clone())
    }
    fn phone_reset(&self, reason: &str) {
        self.selection.phone_reset(reason);
    }
}

impl Capture {
    /// `display_changed` is polled; when it returns true, a restart is
    /// requested once so that the platform can choose and measure again.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        config: &CaptureConfig, bitrate_bps: u32, out: VideoOutput, diagnostics: Arc<Diagnostics>,
        mut display_changed: impl FnMut() -> bool + Send + 'static, selection: Selection,
    ) -> Result<Self> {
        type Create = unsafe extern "C" fn(u32, usize, usize, i32, CFTypeRef, Queue, *const Block) -> CFTypeRef;
        // Looked up at run time: Apple has announced the removal of this API,
        // and the app should then explain that instead of failing to launch.
        const GONE: &str = "This macOS version no longer supports the screen capture method SideScreen uses";
        let (create, start, stop, frame_time_key, cursor_key, matrix_key) = unsafe {
            (
                optional_symbol::<Create>(c"CGDisplayStreamCreateWithDispatchQueue").context(GONE)?,
                optional_symbol::<Stop>(c"CGDisplayStreamStart").context(GONE)?,
                optional_symbol::<Stop>(c"CGDisplayStreamStop").context(GONE)?,
                *optional_symbol::<*const CFTypeRef>(c"kCGDisplayStreamMinimumFrameTime").context(GONE)?,
                *optional_symbol::<*const CFTypeRef>(c"kCGDisplayStreamShowCursor").context(GONE)?,
                *optional_symbol::<*const CFTypeRef>(c"kCGDisplayStreamYCbCrMatrix").context(GONE)?,
            )
        };
        let matrix_709 = unsafe { *optional_symbol::<*const CFTypeRef>(c"kCGDisplayStreamYCbCrMatrix_ITU_R_709_2").context(GONE)? };

        let format = VideoFormat {
            width: config.width,
            height: config.height,
            fps: config.fps,
            bitrate_bps,
            codec: Codec::H265,
        };
        let inner = Arc::new(Inner {
            encoder: Encoder::new(format, &out)?,
            out,
            diagnostics,
            pacing: Mutex::new(Pacing {
                last: None,
                pending: false,
                repeats: Repeats::new(Instant::now()),
                last_pts: 0,
            }),
            keyframe: AtomicBool::new(true),
            quit: AtomicBool::new(false),
            stopped: Mutex::new(false),
            stopped_signal: Condvar::new(),
        });

        let queue = unsafe { dispatch_queue_create(c"com.sidescreen.capture".as_ptr(), null_mut()) };
        let block = Box::into_raw(Box::new(Block {
            isa: &raw const _NSConcreteGlobalBlock,
            flags: 1 << 28, // BLOCK_IS_GLOBAL
            reserved: 0,
            invoke: on_frame,
            descriptor: &DESCRIPTOR,
            context: Arc::clone(&inner),
        }));
        let mut capture = Self { inner, stream: None, stop, queue, block, pacer: None, shown: DisplayState::default(), uses: None, selection };

        let frame_time = cf::double(1.0 / f64::from(config.fps.max(1)));
        let properties = cf::dictionary(&[
            (frame_time_key, frame_time.get()),
            (cursor_key, cf::boolean(true)),
            (matrix_key, matrix_709),
        ]);
        let stream = unsafe {
            Cf::own(create(
                config.display_id, config.width as usize, config.height as usize,
                PIXEL_FORMAT_420V, properties.get(), queue, block,
            ))
        };
        let Some(stream) = stream else {
            bail!("The Mac's screen could not be captured. Allow Screen Recording for SideScreen in System Preferences, then reopen it.");
        };
        let st = unsafe { start(stream.get()) };
        if st != 0 {
            // Never started, so no callback can be pending.
            bail!("Screen capture could not start (error {st}). Check the Screen Recording permission.");
        }
        capture.stream = Some(stream);

        let inner = Arc::clone(&capture.inner);
        capture.pacer = Some(std::thread::Builder::new().name("sidescreen-pacer".into()).spawn(move || {
            let mut next_watch = Some(Instant::now() + WATCH_INTERVAL);
            while !inner.quit.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(8));
                inner.tick();
                if next_watch.is_some_and(|t| Instant::now() >= t) {
                    next_watch = Some(Instant::now() + WATCH_INTERVAL);
                    if display_changed() {
                        info!("The streamed display changed");
                        inner.out.restart();
                        next_watch = None;
                    }
                }
            }
        })?);
        info!("Capturing display {} at {}x{}", config.display_id, config.width, config.height);
        Ok(capture)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.inner.quit.store(true, Ordering::Release);
        if let Some(t) = self.pacer.take() {
            let _ = t.join();
        }
        if let Some(stream) = &self.stream {
            unsafe { (self.stop)(stream.get()) };
            let guard = lock(&self.inner.stopped);
            let (guard, _) = self
                .inner
                .stopped_signal
                .wait_timeout_while(guard, Duration::from_secs(2), |stopped| !*stopped)
                .unwrap_or_else(|e| e.into_inner());
            if !*guard {
                warn!("screen capture did not confirm that it stopped");
                std::mem::forget(self.stream.take());
                // Whether this capture may still be reading the extended
                // display is now unknown. Keeping the lease, instead of
                // letting it drop normally, tells `Screen` not to remove or
                // remake that display: losing it under a capture that may
                // still be running could strand windows on it, or hand the
                // same display to a second capture at once.
                std::mem::forget(self.uses.take());
                return;
            }
        }
        unsafe {
            // Wait until the callback that signalled has returned.
            dispatch_sync_f(self.queue, null_mut(), nothing);
            self.stream = None;
            dispatch_release(self.queue);
            drop(Box::from_raw(self.block));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many pictures a still screen gives in `time`, and when the pacer
    /// asks every 8 ms. `keyframe`: the phone asks for one at the beginning.
    fn pictures(r: &mut Repeats, now: &mut Instant, time: Duration, keyframe: bool) -> u32 {
        let (end, mut wanted, mut n) = (*now + time, keyframe, 0);
        while *now < end {
            if wanted || r.is_due(*now) {
                r.repeated();
                r.encoded(*now, std::mem::take(&mut wanted));
                n += 1;
            }
            *now += Duration::from_millis(8);
        }
        n
    }

    /// Decoders hold back the newest pictures until more arrive. A new decoder
    /// on the phone therefore needs several soon, also if nothing moves.
    #[test]
    fn a_fresh_stream_of_a_still_screen_begins_quickly_every_time() {
        let mut now = Instant::now();
        let mut r = Repeats::new(now);
        let soon = Duration::from_millis(500);
        // The first picture of the capture, and then nothing moves.
        r.changed();
        r.encoded(now, true);
        assert_eq!(pictures(&mut r, &mut now, soon, false), QUICK_REPEATS, "after the first picture");
        // Nothing moves for a while: only a slow heartbeat.
        assert!(pictures(&mut r, &mut now, Duration::from_secs(10), false) <= 10);
        // The phone had trouble and asks for a fresh stream.
        assert_eq!(pictures(&mut r, &mut now, soon, true), 1 + QUICK_REPEATS, "after the phone asked");
        assert!(pictures(&mut r, &mut now, Duration::from_secs(10), false) <= 10);
    }
}
