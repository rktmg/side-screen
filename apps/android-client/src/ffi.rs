//! Hand-written declarations for the parts of the Android NDK that are used.
//! Signatures follow the NDK headers for API level 26.
#![allow(non_snake_case)]

use std::ffi::{c_char, c_long, c_void};

macro_rules! opaque {
    ($($name:ident),*) => { $(#[repr(C)] pub struct $name { _private: [u8; 0] })* };
}
opaque!(
    ANativeWindow, AInputQueue, AInputEvent, ALooper, AMediaCodec, AMediaFormat, AImageReader,
    AImage, AHardwareBuffer, AAudioStreamBuilder, AAudioStream
);

// ── native_activity.h ─────────────────────────────────────────────────────

#[repr(C)]
pub struct ANativeActivity {
    pub callbacks: *mut ANativeActivityCallbacks,
    pub vm: *mut c_void,
    pub env: *mut c_void,
    pub clazz: *mut c_void,
    pub internal_data_path: *const c_char,
    pub external_data_path: *const c_char,
    pub sdk_version: i32,
    pub instance: *mut c_void,
    pub asset_manager: *mut c_void,
    pub obb_path: *const c_char,
}

type ActivityFn = Option<unsafe extern "C" fn(*mut ANativeActivity)>;
type WindowFn = Option<unsafe extern "C" fn(*mut ANativeActivity, *mut ANativeWindow)>;
type QueueFn = Option<unsafe extern "C" fn(*mut ANativeActivity, *mut AInputQueue)>;

#[repr(C)]
pub struct ANativeActivityCallbacks {
    pub on_start: ActivityFn,
    pub on_resume: ActivityFn,
    pub on_save_instance_state: Option<unsafe extern "C" fn(*mut ANativeActivity, *mut usize) -> *mut c_void>,
    pub on_pause: ActivityFn,
    pub on_stop: ActivityFn,
    pub on_destroy: ActivityFn,
    pub on_window_focus_changed: Option<unsafe extern "C" fn(*mut ANativeActivity, i32)>,
    pub on_native_window_created: WindowFn,
    pub on_native_window_resized: WindowFn,
    pub on_native_window_redraw_needed: WindowFn,
    pub on_native_window_destroyed: WindowFn,
    pub on_input_queue_created: QueueFn,
    pub on_input_queue_destroyed: QueueFn,
    pub on_content_rect_changed: Option<unsafe extern "C" fn(*mut ANativeActivity, *const c_void)>,
    pub on_configuration_changed: ActivityFn,
    pub on_low_memory: ActivityFn,
}

pub const ALOOPER_POLL_CALLBACK: i32 = -2;
pub const ALOOPER_EVENT_INPUT: i32 = 1;
pub const AWINDOW_FLAG_KEEP_SCREEN_ON: u32 = 0x80;

#[link(name = "android")]
extern "C" {
    pub fn ANativeActivity_finish(activity: *mut ANativeActivity);
    pub fn ANativeActivity_setWindowFlags(activity: *mut ANativeActivity, add: u32, remove: u32);

    pub fn ALooper_prepare(opts: i32) -> *mut ALooper;
    pub fn ALooper_forThread() -> *mut ALooper;
    pub fn ALooper_addFd(l: *mut ALooper, fd: i32, ident: i32, events: i32, cb: Option<unsafe extern "C" fn(i32, i32, *mut c_void) -> i32>, data: *mut c_void) -> i32;
    pub fn ALooper_removeFd(l: *mut ALooper, fd: i32) -> i32;
    pub fn ALooper_acquire(looper: *mut ALooper);
    pub fn ALooper_wake(looper: *mut ALooper);
    pub fn ALooper_pollOnce(timeout_ms: i32, fd: *mut i32, events: *mut i32, data: *mut *mut c_void) -> i32;

    pub fn AInputQueue_attachLooper(q: *mut AInputQueue, l: *mut ALooper, ident: i32, cb: *const c_void, data: *mut c_void);
    pub fn AInputQueue_detachLooper(q: *mut AInputQueue);
    pub fn AInputQueue_getEvent(q: *mut AInputQueue, event: *mut *mut AInputEvent) -> i32;
    pub fn AInputQueue_preDispatchEvent(q: *mut AInputQueue, event: *mut AInputEvent) -> i32;
    pub fn AInputQueue_finishEvent(q: *mut AInputQueue, event: *mut AInputEvent, handled: i32);

    pub fn AInputEvent_getType(e: *const AInputEvent) -> i32;
    pub fn AKeyEvent_getAction(e: *const AInputEvent) -> i32;
    pub fn AKeyEvent_getKeyCode(e: *const AInputEvent) -> i32;
    pub fn AMotionEvent_getAction(e: *const AInputEvent) -> i32;
    pub fn AMotionEvent_getPointerCount(e: *const AInputEvent) -> usize;
    pub fn AMotionEvent_getPointerId(e: *const AInputEvent, index: usize) -> i32;
    pub fn AMotionEvent_getX(e: *const AInputEvent, index: usize) -> f32;
    pub fn AMotionEvent_getY(e: *const AInputEvent, index: usize) -> f32;
    pub fn AMotionEvent_getButtonState(e: *const AInputEvent) -> i32;
    pub fn AMotionEvent_getAxisValue(e: *const AInputEvent, axis: i32, index: usize) -> f32;

    pub fn ANativeWindow_getWidth(w: *mut ANativeWindow) -> i32;
    pub fn ANativeWindow_getHeight(w: *mut ANativeWindow) -> i32;

    pub fn AHardwareBuffer_describe(b: *const AHardwareBuffer, out: *mut AHardwareBufferDesc);
}

#[repr(C)]
#[derive(Default)]
pub struct AHardwareBufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    pub stride: u32,
    pub rfu0: u32,
    pub rfu1: u64,
}

extern "C" {
    /// bionic libc
    pub fn __system_property_get(name: *const c_char, value: *mut c_char) -> i32;
    pub fn timerfd_create(clock: i32, flags: i32) -> i32;
    pub fn timerfd_settime(fd: i32, flags: i32, new: *const TimerSpec, old: *mut TimerSpec) -> i32;
    pub fn read(fd: i32, buffer: *mut c_void, size: usize) -> isize;
    pub fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
    /// Looks a symbol up in whatever is already loaded. Used instead of a
    /// hard `#[link]` import for the handful of `libmediandk` entry points
    /// that do not exist on every Android version this app supports:
    /// linking directly against one of those would keep the whole native
    /// library from loading at all on an older phone, not just that call
    /// from failing.
    pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Search every library already loaded into the process, not one in
/// particular: `libmediandk` is already linked in by this very binary.
pub const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

/// `struct tm` of 64-bit Android and Linux.
#[repr(C)]
#[derive(Default)]
pub struct Tm {
    pub second: i32,
    pub minute: i32,
    pub hour: i32,
    pub day: i32,
    /// 0 to 11
    pub month: i32,
    /// Since 1900
    pub year: i32,
    pub rest: [i64; 5],
}

pub const CLOCK_MONOTONIC: i32 = 1;
pub const TFD_NONBLOCK: i32 = 0o4000;
pub const TFD_CLOEXEC: i32 = 0o2000000;

/// `timespec`; both fields are `long` on every Android and 64-bit Linux.
#[repr(C)]
#[derive(Default)]
pub struct Timespec {
    pub seconds: c_long,
    pub nanoseconds: c_long,
}
/// `itimerspec`
#[repr(C)]
#[derive(Default)]
pub struct TimerSpec {
    pub interval: Timespec,
    pub value: Timespec,
}

// ── libmediandk ───────────────────────────────────────────────────────────

pub const AIMAGE_FORMAT_PRIVATE: i32 = 0x22;
pub const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
pub const AMEDIACODEC_BUFFER_FLAG_KEY_FRAME: u32 = 1;

#[repr(C)]
#[derive(Default)]
pub struct AMediaCodecBufferInfo {
    pub offset: i32,
    pub size: i32,
    pub presentation_time_us: i64,
    pub flags: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct AImageCropRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct AImageReader_ImageListener {
    pub context: *mut c_void,
    pub on_image_available: Option<unsafe extern "C" fn(*mut c_void, *mut AImageReader)>,
}

#[link(name = "mediandk")]
extern "C" {
    pub fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut AMediaCodec;
    pub fn AMediaCodec_configure(c: *mut AMediaCodec, f: *const AMediaFormat, surface: *mut ANativeWindow, crypto: *mut c_void, flags: u32) -> i32;
    pub fn AMediaCodec_start(c: *mut AMediaCodec) -> i32;
    pub fn AMediaCodec_stop(c: *mut AMediaCodec) -> i32;
    pub fn AMediaCodec_delete(c: *mut AMediaCodec) -> i32;
    pub fn AMediaCodec_dequeueInputBuffer(c: *mut AMediaCodec, timeout_us: i64) -> isize;
    pub fn AMediaCodec_getInputBuffer(c: *mut AMediaCodec, idx: usize, out_size: *mut usize) -> *mut u8;
    // `off_t` is pointer-sized on the 64-bit targets this app supports.
    pub fn AMediaCodec_queueInputBuffer(c: *mut AMediaCodec, idx: usize, offset: isize, size: usize, time_us: u64, flags: u32) -> i32;
    pub fn AMediaCodec_dequeueOutputBuffer(c: *mut AMediaCodec, info: *mut AMediaCodecBufferInfo, timeout_us: i64) -> isize;
    pub fn AMediaCodec_releaseOutputBuffer(c: *mut AMediaCodec, idx: usize, render: bool) -> i32;

    pub fn AMediaFormat_new() -> *mut AMediaFormat;
    pub fn AMediaFormat_delete(f: *mut AMediaFormat) -> i32;
    pub fn AMediaFormat_setString(f: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    pub fn AMediaFormat_setInt32(f: *mut AMediaFormat, name: *const c_char, value: i32);
    pub fn AMediaFormat_setBuffer(f: *mut AMediaFormat, name: *const c_char, data: *const c_void, size: usize);

    pub fn AImageReader_newWithUsage(w: i32, h: i32, format: i32, usage: u64, max_images: i32, out: *mut *mut AImageReader) -> i32;
    pub fn AImageReader_delete(r: *mut AImageReader);
    pub fn AImageReader_getWindow(r: *mut AImageReader, out: *mut *mut ANativeWindow) -> i32;
    pub fn AImageReader_setImageListener(r: *mut AImageReader, l: *mut AImageReader_ImageListener) -> i32;
    pub fn AImageReader_acquireLatestImage(r: *mut AImageReader, out: *mut *mut AImage) -> i32;
    pub fn AImage_delete(i: *mut AImage);
    pub fn AImage_getCropRect(i: *const AImage, out: *mut AImageCropRect) -> i32;
    pub fn AImage_getHardwareBuffer(i: *const AImage, out: *mut *mut AHardwareBuffer) -> i32;
}

/// `AMediaCodecOnFrameRendered`. Added to the NDK in API 33 (Android 13): not
/// declared in the `mediandk` block above, and only ever called through a
/// pointer found with [`dlsym`], so that linking this binary does not itself
/// require the symbol to exist.
pub type AMediaCodecOnFrameRendered =
    unsafe extern "C" fn(codec: *mut AMediaCodec, userdata: *mut c_void, media_time_us: i64, system_nano: i64);

/// Signature of `AMediaCodec_setOnFrameRenderedCallback`, looked up with
/// [`dlsym`] rather than linked, for the same reason.
pub type AMediaCodecSetOnFrameRenderedCallback =
    unsafe extern "C" fn(codec: *mut AMediaCodec, callback: Option<AMediaCodecOnFrameRendered>, userdata: *mut c_void) -> i32;

// ── libaaudio (API 26) ────────────────────────────────────────────────────

pub const AAUDIO_FORMAT_PCM_I16: i32 = 1;
pub const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;

#[link(name = "aaudio")]
extern "C" {
    pub fn AAudio_createStreamBuilder(out: *mut *mut AAudioStreamBuilder) -> i32;
    pub fn AAudioStreamBuilder_setFormat(b: *mut AAudioStreamBuilder, format: i32);
    pub fn AAudioStreamBuilder_setSampleRate(b: *mut AAudioStreamBuilder, rate: i32);
    pub fn AAudioStreamBuilder_setChannelCount(b: *mut AAudioStreamBuilder, channels: i32);
    pub fn AAudioStreamBuilder_setPerformanceMode(b: *mut AAudioStreamBuilder, mode: i32);
    pub fn AAudioStreamBuilder_openStream(b: *mut AAudioStreamBuilder, out: *mut *mut AAudioStream) -> i32;
    pub fn AAudioStreamBuilder_delete(b: *mut AAudioStreamBuilder) -> i32;
    pub fn AAudioStream_getSampleRate(s: *mut AAudioStream) -> i32;
    pub fn AAudioStream_getChannelCount(s: *mut AAudioStream) -> i32;
    pub fn AAudioStream_requestStart(s: *mut AAudioStream) -> i32;
    pub fn AAudioStream_requestStop(s: *mut AAudioStream) -> i32;
    pub fn AAudioStream_close(s: *mut AAudioStream) -> i32;
    pub fn AAudioStream_write(s: *mut AAudioStream, buffer: *const c_void, frames: i32, timeout_ns: i64) -> i32;
    pub fn AAudioStream_getFramesWritten(s: *mut AAudioStream) -> i64;
    pub fn AAudioStream_getFramesRead(s: *mut AAudioStream) -> i64;
}
