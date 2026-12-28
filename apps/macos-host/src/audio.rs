//! What the Mac plays, captured with ScreenCaptureKit (macOS 13 or later).
//! Never a microphone. It needs the Screen Recording permission that the
//! picture needs anyway.
//!
//! macOS 11 and 12 have no way for an app to capture the system's sound without
//! installing an audio driver, so there this says so and captures nothing.
//!
//! ScreenCaptureKit is opened at run time, so that the app starts on every
//! macOS. Its answers come in blocks and delegate methods on other threads;
//! what they need is in statics, as there is one capture at a time.

use crate::capture::now_micros;
use crate::cf::{CFRelease, CFTypeRef};
use crate::objc::{class, msg, object_with_methods, Id, Sel};
use sidescreen_audio::{channels_of, Converter, Packet, Stamper, CHANNELS, PACKET_FRAMES, RATE};
use sidescreen_base::{bail, info, Context as _, Result};
use sidescreen_session::host::{AudioOutput, AudioStream};
use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const UNSUPPORTED: &str = "The Mac's sound needs macOS 13 or later. This macOS cannot capture it without an audio driver.";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// SCStreamOutputType
const SCREEN: isize = 0;
const AUDIO: isize = 1;
/// kAudioFormatLinearPCM, and its flag for floating point samples.
const LINEAR_PCM: u32 = 0x6c70_636d;
const IS_FLOAT: u32 = 1;
/// kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment
const ALIGNED: u32 = 1;
const MOST_BUFFERS: usize = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct Description {
    sample_rate: f64,
    format: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioBuffer {
    channels: u32,
    bytes: u32,
    data: *const c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; MOST_BUFFERS],
}

#[cfg_attr(target_vendor = "apple", link(name = "CoreMedia", kind = "framework"))]
extern "C" {
    fn CMSampleBufferGetFormatDescription(sample: CFTypeRef) -> CFTypeRef;
    fn CMAudioFormatDescriptionGetStreamBasicDescription(format: CFTypeRef) -> *const Description;
    fn CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sample: CFTypeRef, size_needed: *mut usize, list: *mut AudioBufferList, list_size: usize,
        list_allocator: CFTypeRef, memory_allocator: CFTypeRef, flags: u32, block: *mut CFTypeRef,
    ) -> i32;
}

extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn objc_lookUpClass(name: *const c_char) -> Id;
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn dispatch_queue_create(label: *const c_char, attr: *mut c_void) -> *mut c_void;
    static _NSConcreteGlobalBlock: c_void;
}

// ── Blocks ────────────────────────────────────────────────────────────────

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
}
static DESCRIPTOR: BlockDescriptor = BlockDescriptor { reserved: 0, size: size_of::<Block>() };

/// A global block: the runtime never copies or frees it.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const BlockDescriptor,
}

/// Made once and kept for as long as the app runs.
fn block(cell: &OnceLock<usize>, invoke: *const c_void) -> *const Block {
    *cell.get_or_init(|| {
        let block = Block {
            isa: &raw const _NSConcreteGlobalBlock,
            flags: 1 << 28, // BLOCK_IS_GLOBAL
            reserved: 0,
            invoke,
            descriptor: &DESCRIPTOR,
        };
        Box::into_raw(Box::new(block)) as usize
    }) as *const Block
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Who waits for the list of screens, and for the capture to start.
static CONTENT: Mutex<Option<Sender<usize>>> = Mutex::new(None);
static STARTED: Mutex<Option<Sender<bool>>> = Mutex::new(None);

unsafe extern "C" fn on_content(_: *const Block, content: Id, _error: Id) {
    let Some(waiting) = lock(&CONTENT).take() else { return };
    let kept = if content.is_null() { null_mut() } else { unsafe { objc_retain(content) } };
    if waiting.send(kept as usize).is_err() && !kept.is_null() {
        unsafe { objc_release(kept) };
    }
}

unsafe extern "C" fn on_started(_: *const Block, error: Id) {
    if let Some(waiting) = lock(&STARTED).take() {
        let _ = waiting.send(error.is_null());
    }
}

// ── Sound ─────────────────────────────────────────────────────────────────

struct Running {
    capture: u64,
    stream: usize,
    out: AudioOutput,
    converter: Converter,
    stamper: Stamper,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

impl Running {
    fn hear(&mut self, rate: u32, channels: &[Vec<f32>], now: u64) {
        let slices: Vec<&[f32]> = channels.iter().map(Vec::as_slice).collect();
        let samples = self.converter.convert(rate, &slices);
        let mut at = self.stamper.stamp(now, samples.len() / CHANNELS);
        for piece in samples.chunks(PACKET_FRAMES * CHANNELS) {
            self.out.packet(Packet { timestamp_micros: at, samples: piece.to_vec() });
            at += sidescreen_audio::micros(piece.len() / CHANNELS) as u64;
        }
    }
}

/// The samples of one buffer of macOS, if they are what was asked for.
unsafe fn samples_of(sample: CFTypeRef) -> Option<(u32, Vec<Vec<f32>>)> {
    let format = unsafe { CMSampleBufferGetFormatDescription(sample) };
    if format.is_null() {
        return None;
    }
    let d = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(format).as_ref()? };
    if d.format != LINEAR_PCM || d.flags & IS_FLOAT == 0 || d.bits != 32 {
        return None;
    }
    let empty = AudioBuffer { channels: 0, bytes: 0, data: null() };
    let mut list = AudioBufferList { count: 0, buffers: [empty; MOST_BUFFERS] };
    let mut memory: CFTypeRef = null();
    let status = unsafe {
        CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sample, null_mut(), &mut list, size_of::<AudioBufferList>(), null(), null(), ALIGNED, &mut memory,
        )
    };
    if status != 0 {
        return None;
    }
    let buffers: Vec<(usize, &[f32])> = list.buffers[..(list.count as usize).min(MOST_BUFFERS)]
        .iter()
        .filter(|b| !b.data.is_null())
        // Safety: the block buffer, released below, holds these.
        .map(|b| (b.channels as usize, unsafe { std::slice::from_raw_parts(b.data.cast::<f32>(), b.bytes as usize / 4) }))
        .collect();
    let channels = channels_of(&buffers);
    if !memory.is_null() {
        unsafe { CFRelease(memory) };
    }
    Some((d.sample_rate as u32, channels))
}

extern "C" fn on_sample(_: Id, _: Sel, stream: Id, sample: CFTypeRef, kind: isize) {
    if kind != AUDIO || sample.is_null() {
        return;
    }
    let now = now_micros();
    let mut running = lock(&RUNNING);
    let Some(r) = running.as_mut().filter(|r| r.stream == stream as usize) else { return };
    if let Some((rate, channels)) = unsafe { samples_of(sample) } {
        r.hear(rate, &channels, now);
    }
}

extern "C" fn on_stopped(_: Id, _: Sel, stream: Id, _error: Id) {
    let running = lock(&RUNNING);
    if let Some(r) = running.as_ref().filter(|r| r.stream == stream as usize) {
        r.out.failed("macOS stopped the capture of the sound.".into());
    }
}

/// One object receives for every capture.
fn delegate() -> Id {
    static DELEGATE: OnceLock<usize> = OnceLock::new();
    *DELEGATE.get_or_init(|| {
        object_with_methods(
            c"SideScreenSound",
            &[
                (c"stream:didOutputSampleBuffer:ofType:", on_sample as *const c_void, c"v@:@^vq"),
                (c"stream:didStopWithError:", on_stopped as *const c_void, c"v@:@@"),
            ],
        ) as usize
    }) as Id
}

/// An Objective-C object that is released with this.
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { objc_release(self.0) };
        }
    }
}

/// A class of ScreenCaptureKit, `None` where macOS does not have it.
fn kit_class(name: &std::ffi::CStr) -> Option<Id> {
    const RTLD_LAZY: i32 = 1;
    unsafe {
        dlopen(c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit".as_ptr(), RTLD_LAZY);
        Some(objc_lookUpClass(name.as_ptr())).filter(|c| !c.is_null())
    }
}

pub struct Capture {
    capture: u64,
    stream: Owned,
}

impl AudioStream for Capture {}

impl Capture {
    pub fn start(out: AudioOutput) -> Result<Self> {
        let pool = unsafe { objc_autoreleasePoolPush() };
        let result = start(out);
        unsafe { objc_autoreleasePoolPop(pool) };
        result
    }
}

fn start(out: AudioOutput) -> Result<Capture> {
    static CONTENT_BLOCK: OnceLock<usize> = OnceLock::new();
    static STARTED_BLOCK: OnceLock<usize> = OnceLock::new();
    let shareable = kit_class(c"SCShareableContent").context(UNSUPPORTED)?;
    let filter_class = kit_class(c"SCContentFilter").context(UNSUPPORTED)?;
    let config_class = kit_class(c"SCStreamConfiguration").context(UNSUPPORTED)?;
    let stream_class = kit_class(c"SCStream").context(UNSUPPORTED)?;

    unsafe {
        let config = Owned(msg![msg![config_class, "alloc"; Id], "init"; Id]);
        // ScreenCaptureKit of macOS 12 captures no sound.
        let selector = crate::objc::sel_registerName(c"setCapturesAudio:".as_ptr());
        if msg![config.0, "respondsToSelector:", selector => Sel; i8] == 0 {
            bail!("{UNSUPPORTED}");
        }
        msg![config.0, "setCapturesAudio:", 1 => i8; ()];
        msg![config.0, "setSampleRate:", RATE as isize => isize; ()];
        msg![config.0, "setChannelCount:", CHANNELS as isize => isize; ()];
        msg![config.0, "setExcludesCurrentProcessAudio:", 1 => i8; ()];
        // The picture of this stream is not used: as little work as possible.
        msg![config.0, "setWidth:", 2 => usize; ()];
        msg![config.0, "setHeight:", 2 => usize; ()];
        msg![config.0, "setMinimumFrameInterval:", Time { value: 1, timescale: 1, flags: 1, epoch: 0 } => Time; ()];

        let (send, content) = mpsc::channel();
        *lock(&CONTENT) = Some(send);
        msg![shareable, "getShareableContentWithCompletionHandler:", block(&CONTENT_BLOCK, on_content as *const c_void) => *const Block; ()];
        let content = Owned(content.recv_timeout(ANSWER_TIMEOUT).context("macOS did not list the screens in time")? as Id);
        if content.0.is_null() {
            bail!("The Mac's sound could not be captured. Allow Screen Recording for SideScreen, then reopen it.");
        }
        let display = msg![msg![content.0, "displays"; Id], "firstObject"; Id];
        if display.is_null() {
            bail!("No screen to capture the sound of");
        }
        let none = msg![class(c"NSArray"), "array"; Id];
        let filter = Owned(msg![msg![filter_class, "alloc"; Id], "initWithDisplay:excludingWindows:", display => Id, none => Id; Id]);
        let delegate = delegate();
        let stream = Owned(msg![msg![stream_class, "alloc"; Id], "initWithFilter:configuration:delegate:", filter.0 => Id, config.0 => Id, delegate => Id; Id]);
        if stream.0.is_null() {
            bail!("The Mac's sound could not be captured");
        }
        // A queue lasts as long as the app: there is no need for more than one.
        static QUEUE: OnceLock<usize> = OnceLock::new();
        let queue = *QUEUE.get_or_init(|| dispatch_queue_create(c"com.sidescreen.sound".as_ptr(), null_mut()) as usize) as Id;
        // Without somewhere for the pictures macOS complains for each of them.
        for kind in [SCREEN, AUDIO] {
            let mut error: Id = null_mut();
            let added = msg![stream.0, "addStreamOutput:type:sampleHandlerQueue:error:",
                delegate => Id, kind => isize, queue => Id, &raw mut error => *mut Id; i8];
            if added == 0 && kind == AUDIO {
                bail!("macOS does not deliver the sound");
            }
        }

        static COUNT: Mutex<u64> = Mutex::new(0);
        let capture = {
            let mut n = lock(&COUNT);
            *n += 1;
            *n
        };
        *lock(&RUNNING) = Some(Running {
            capture,
            stream: stream.0 as usize,
            out,
            converter: Converter::default(),
            stamper: Stamper::default(),
        });
        let running = Capture { capture, stream };

        let (send, started) = mpsc::channel();
        *lock(&STARTED) = Some(send);
        msg![running.stream.0, "startCaptureWithCompletionHandler:", block(&STARTED_BLOCK, on_started as *const c_void) => *const Block; ()];
        if !started.recv_timeout(ANSWER_TIMEOUT).context("macOS did not start the sound in time")? {
            bail!("The Mac's sound could not be captured. Allow Screen Recording for SideScreen, then reopen it.");
        }
        info!("Capturing the Mac's sound");
        Ok(running)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        {
            let mut running = lock(&RUNNING);
            if running.as_ref().is_some_and(|r| r.capture == self.capture) {
                *running = None;
            }
        }
        // What still arrives finds nobody and is ignored.
        unsafe { msg![self.stream.0, "stopCaptureWithCompletionHandler:", null() => *const Block; ()] };
    }
}
