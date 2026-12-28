//! The Mac's sound, played with AAudio in step with the picture.
//!
//! The session thread puts pieces into the bounded [`Buffer`]; a thread of its
//! own writes them to the phone's sound output. The picture's decoder says what
//! time it is, see [`VideoClock`].

use crate::ffi::*;
use sidescreen_audio::{set_volume, Buffer, Packet, VideoClock, CHANNELS, PACKET_FRAMES, RATE};
use sidescreen_base::handover::Wake;
use sidescreen_base::{info, warn};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Without sound from the Mac for this long, the output is given back.
const IDLE: Duration = Duration::from_secs(2);
/// Heard within this long, it counts as playing.
const RECENT: Duration = Duration::from_millis(500);
/// The pause before an output that failed is tried again.
const AGAIN: Duration = Duration::from_secs(1);
/// So many writes of 100 ms in a row that take nothing: the output is stuck.
const STUCK: u32 = 10;

/// What the render thread sets and reads.
pub struct Controls {
    volume: AtomicU8,
    muted: AtomicBool,
    /// While the app is not on screen.
    paused: AtomicBool,
    playing: AtomicBool,
    /// Why nothing can be played, if so.
    failure: Mutex<Option<String>>,
}

impl Controls {
    pub fn new(volume: u8, muted: bool) -> Arc<Self> {
        Arc::new(Self {
            volume: AtomicU8::new(volume),
            muted: AtomicBool::new(muted),
            paused: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            failure: Mutex::new(None),
        })
    }

    pub fn set_volume(&self, volume: u8, muted: bool) {
        self.volume.store(volume, Ordering::Release);
        self.muted.store(muted, Ordering::Release);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    pub fn failure(&self) -> Option<String> {
        lock(&self.failure).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The phone's clock for sound and pictures, in microseconds.
pub fn now_micros() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

#[derive(Default)]
struct Waiting {
    buffer: Buffer,
    arrived: Option<Instant>,
    stop: bool,
}

struct Shared {
    waiting: Mutex<Waiting>,
    changed: Condvar,
    clock: Arc<Mutex<VideoClock>>,
    controls: Arc<Controls>,
    looper: crate::Looper,
}

// Safety: the looper is only woken, which is allowed from any thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// Tell the render thread if something is new.
    fn report(&self, playing: bool, failure: Option<String>) {
        let was_playing = self.controls.playing.swap(playing, Ordering::AcqRel);
        let mut said = lock(&self.controls.failure);
        if was_playing != playing || *said != failure {
            *said = failure;
            drop(said);
            self.looper.wake();
        }
    }

    fn is_stopped(&self) -> bool {
        lock(&self.waiting).stop
    }
}

/// Owned by the session thread. Its thread ends when this is dropped.
pub struct Speaker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Speaker {
    pub fn new(looper: crate::Looper, clock: Arc<Mutex<VideoClock>>, controls: Arc<Controls>) -> Self {
        let waiting = Mutex::new(Waiting::default());
        Self { shared: Arc::new(Shared { waiting, changed: Condvar::new(), clock, controls, looper }), thread: None }
    }

    pub fn play(&mut self, packet: &Packet) {
        {
            let mut w = lock(&self.shared.waiting);
            w.buffer.push(packet);
            w.arrived = Some(Instant::now());
        }
        self.shared.changed.notify_all();
        if self.thread.is_none() {
            let shared = Arc::clone(&self.shared);
            match std::thread::Builder::new().name("sidescreen-sound".into()).spawn(move || run(&shared)) {
                Ok(t) => self.thread = Some(t),
                Err(e) => self.shared.report(false, Some(format!("No thread for the sound: {e}."))),
            }
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        lock(&self.shared.waiting).stop = true;
        self.shared.changed.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.shared.report(false, None);
    }
}

/// Wait while there is nothing to play, then play until that is so again.
fn run(shared: &Shared) {
    loop {
        {
            let mut w = lock(&shared.waiting);
            while !w.stop && (shared.controls.paused.load(Ordering::Acquire) || w.arrived.is_none_or(|t| t.elapsed() >= IDLE)) {
                w.buffer.clear();
                w = shared.changed.wait(w).unwrap_or_else(PoisonError::into_inner);
            }
            if w.stop {
                return;
            }
        }
        match Output::open() {
            Ok(output) => play(shared, &output),
            Err(e) => {
                warn!("sound: {e}");
                shared.report(false, Some(e));
                let w = lock(&shared.waiting);
                let _ = shared.changed.wait_timeout_while(w, AGAIN, |w| !w.stop);
            }
        }
    }
}

fn play(shared: &Shared, output: &Output) {
    info!("Sound output open");
    let mut chunk = [0i16; PACKET_FRAMES * CHANNELS];
    let mut refused = 0;
    while !shared.controls.paused.load(Ordering::Acquire) {
        let heard_at = now_micros() + output.delay_micros();
        let recent = {
            let mut w = lock(&shared.waiting);
            if w.stop || w.arrived.is_none_or(|t| t.elapsed() >= IDLE) {
                break;
            }
            let clock = lock(&shared.clock);
            w.buffer.pull(&mut chunk, &clock, heard_at);
            w.arrived.is_some_and(|t| t.elapsed() < RECENT)
        };
        set_volume(&mut chunk, shared.controls.volume.load(Ordering::Acquire), shared.controls.muted.load(Ordering::Acquire));
        match output.write(&chunk) {
            Ok(0) => {
                refused += 1;
                if refused >= STUCK {
                    shared.report(false, Some("The phone's sound output takes nothing.".into()));
                    break;
                }
            }
            Ok(_) => {
                refused = 0;
                shared.report(recent, None);
            }
            Err(e) => {
                // Another output was plugged in, or the old one went away.
                info!("sound output: {e}; opening it again");
                shared.report(false, None);
                break;
            }
        }
        if shared.is_stopped() {
            break;
        }
    }
    shared.report(false, shared.controls.failure());
}

/// An open and started stream.
struct Output(*mut AAudioStream);

impl Output {
    fn open() -> Result<Self, String> {
        let fail = |what: &str, status: i32| format!("The phone's sound output could not be {what} (error {status}).");
        let mut builder = null_mut();
        let st = unsafe { AAudio_createStreamBuilder(&mut builder) };
        if st != 0 || builder.is_null() {
            return Err(fail("prepared", st));
        }
        let mut stream = null_mut();
        // Safety: the builder was just made and is deleted once.
        let st = unsafe {
            AAudioStreamBuilder_setFormat(builder, AAUDIO_FORMAT_PCM_I16);
            AAudioStreamBuilder_setSampleRate(builder, RATE as i32);
            AAudioStreamBuilder_setChannelCount(builder, CHANNELS as i32);
            AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
            let st = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);
            st
        };
        if st != 0 || stream.is_null() {
            return Err(fail("opened", st));
        }
        let output = Self(stream);
        let (rate, channels) = unsafe { (AAudioStream_getSampleRate(stream), AAudioStream_getChannelCount(stream)) };
        if (rate, channels) != (RATE as i32, CHANNELS as i32) {
            return Err(format!("The phone's sound output only takes {channels} channels at {rate} Hz."));
        }
        let st = unsafe { AAudioStream_requestStart(stream) };
        if st != 0 {
            return Err(fail("started", st));
        }
        Ok(output)
    }

    /// How long until what is written now is heard.
    fn delay_micros(&self) -> u64 {
        let queued = unsafe { AAudioStream_getFramesWritten(self.0) - AAudioStream_getFramesRead(self.0) };
        sidescreen_audio::micros(queued.clamp(0, i64::from(RATE)) as usize) as u64
    }

    /// Waits up to 100 ms for room. The number of frames taken.
    fn write(&self, samples: &[i16]) -> Result<i32, String> {
        let frames = (samples.len() / CHANNELS) as i32;
        let st = unsafe { AAudioStream_write(self.0, samples.as_ptr().cast(), frames, 100_000_000) };
        if st < 0 {
            Err(format!("error {st}"))
        } else {
            Ok(st)
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            AAudioStream_requestStop(self.0);
            AAudioStream_close(self.0);
        }
        info!("Sound output closed");
    }
}
