//! CGDisplayStream-based screen capture — macOS 10.8+.
//!
//! # API
//! Uses `CGDisplayStreamCreateWithDispatchQueue`, which takes an Objective-C
//! block that CoreGraphics calls on a GCD serial queue.
//!
//! # Block ABI — global block, lifetime owned by Rust
//! We build the block literal by hand and mark it `BLOCK_IS_GLOBAL`, with
//! `isa = &_NSConcreteGlobalBlock`. For a global block, `_Block_copy` returns
//! the same pointer and `_Block_release` is a no-op, so CoreGraphics never
//! copies or frees our memory: the Rust side owns it completely.
//!
//! # Shutdown (fixes a use-after-free in the previous revision)
//! `CGDisplayStreamStop()` is **asynchronous**. CoreGraphics delivers one final
//! callback with `kCGDisplayStreamFrameStatusStopped` afterwards. Shutdown is:
//! 1. set `stopped` so frame callbacks become no-ops;
//! 2. call `CGDisplayStreamStop()`;
//! 3. wait (bounded) for the `Stopped` callback to signal a condvar;
//! 4. `dispatch_sync_f` an empty function on the serial capture queue, so the
//!    callback that signalled has fully returned;
//! 5. only then free the block and the context.
//!
//! If the Stopped callback never arrives within the timeout, the block and
//! context are deliberately leaked (a few hundred bytes) instead of freed —
//! leaking is memory-safe, freeing would not be.

use anyhow::{bail, Result};
use sidescreen_display::CaptureConfig;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use std::sync::mpsc;
use tracing::{info, warn};

// ── Public frame type ─────────────────────────────────────────────────────

#[derive(Debug)]
pub struct RawFrame {
    pub bytes:            Vec<u8>,
    pub width:            u32,
    pub height:           u32,
    pub timestamp_micros: u64,
    pub display_id:       u32,
}

// ── CoreGraphics / IOSurface / GCD types ─────────────────────────────────

#[allow(non_camel_case_types)] type CGDirectDisplayID          = u32;
#[allow(non_camel_case_types)] type IOSurfaceRef               = *mut c_void;
#[allow(non_camel_case_types)] type CGDisplayStreamRef         = *mut c_void;
#[allow(non_camel_case_types)] type CGDisplayStreamUpdateRef   = *mut c_void;
#[allow(non_camel_case_types)] type dispatch_queue_t           = *mut c_void;
#[allow(non_camel_case_types)] type CGDisplayStreamFrameStatus = i32;
#[allow(non_camel_case_types)] type CFTypeRef                  = *const c_void;

// CGDisplayStreamFrameStatus
const K_FRAME_COMPLETE: CGDisplayStreamFrameStatus = 0;
const K_FRAME_STOPPED:  CGDisplayStreamFrameStatus = 3;

const K_PIXEL_FORMAT_BGRA: i32 = 0x4247_5241_u32 as i32; // 'BGRA'
const IOSURFACE_LOCK_RO:   u32 = 1;
const K_CF_NUMBER_FLOAT64: i32 = 6;

#[repr(C)]
struct CFDictCallbacks([u8; 0]);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayStreamCreateWithDispatchQueue(
        display: CGDirectDisplayID,
        output_width: usize, output_height: usize,
        pixel_format: i32,
        properties: CFTypeRef,
        queue: dispatch_queue_t,
        handler: *const c_void,
    ) -> CGDisplayStreamRef;
    fn CGDisplayStreamStart(stream: CGDisplayStreamRef) -> i32;
    fn CGDisplayStreamStop(stream: CGDisplayStreamRef) -> i32;
    static kCGDisplayStreamMinimumFrameTime: CFTypeRef;
    static kCGDisplayStreamShowCursor: CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFDictionaryCreateMutable(
        alloc: *const c_void, capacity: isize,
        key_cb: *const CFDictCallbacks, val_cb: *const CFDictCallbacks,
    ) -> *mut c_void;
    fn CFDictionarySetValue(dict: *mut c_void, key: CFTypeRef, value: CFTypeRef);
    fn CFNumberCreate(alloc: *const c_void, the_type: i32, value_ptr: *const c_void) -> CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: CFDictCallbacks;
    static kCFTypeDictionaryValueCallBacks: CFDictCallbacks;
    static kCFBooleanTrue: CFTypeRef;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(s: IOSurfaceRef, opts: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(s: IOSurfaceRef, opts: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(s: IOSurfaceRef) -> *mut u8;
    fn IOSurfaceGetBytesPerRow(s: IOSurfaceRef) -> usize;
    fn IOSurfaceGetWidth(s: IOSurfaceRef) -> usize;
    fn IOSurfaceGetHeight(s: IOSurfaceRef) -> usize;
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    fn dispatch_queue_create(label: *const u8, attr: *mut c_void) -> dispatch_queue_t;
    fn dispatch_release(obj: *mut c_void);
    fn dispatch_sync_f(queue: dispatch_queue_t, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
    static _NSConcreteGlobalBlock: c_void;
}

extern "C" fn noop(_: *mut c_void) {}

// ── ObjC block layout ─────────────────────────────────────────────────────

#[repr(C)]
struct BlockDescriptor1 {
    reserved: usize,
    size:     usize,
}

static BLOCK_DESC: BlockDescriptor1 = BlockDescriptor1 {
    reserved: 0,
    size:     std::mem::size_of::<CaptureBlock>(),
};

// Block_private.h
const BLOCK_IS_GLOBAL:      i32 = 1 << 28;
const BLOCK_HAS_DESCRIPTOR: i32 = 1 << 29;

#[repr(C)]
struct CaptureBlock {
    isa:        *const c_void,
    flags:      i32,
    reserved:   i32,
    invoke:     unsafe extern "C" fn(
        *mut CaptureBlock,
        CGDisplayStreamFrameStatus,
        u64,
        IOSurfaceRef,
        CGDisplayStreamUpdateRef,
    ),
    descriptor: *const BlockDescriptor1,
    // Captured variable: pointer obtained from Arc::into_raw.
    ctx:        *const CaptureContext,
}

// ── Capture context ───────────────────────────────────────────────────────

struct CaptureContext {
    tx:           mpsc::SyncSender<RawFrame>,
    display_id:   u32,
    stopped:      AtomicBool,
    stream_ended: (Mutex<bool>, Condvar),
}

/// Called by CoreGraphics on the serial capture queue.
unsafe extern "C" fn block_invoke(
    blk:     *mut CaptureBlock,
    status:  CGDisplayStreamFrameStatus,
    _time:   u64,
    surface: IOSurfaceRef,
    _update: CGDisplayStreamUpdateRef,
) {
    // Safety: the context outlives every callback (see module docs).
    let ctx = unsafe { &*(*blk).ctx };

    if status == K_FRAME_STOPPED {
        let (lock, cv) = &ctx.stream_ended;
        if let Ok(mut ended) = lock.lock() {
            *ended = true;
            cv.notify_all();
        }
        return;
    }
    if status != K_FRAME_COMPLETE || surface.is_null() { return; }
    if ctx.stopped.load(Ordering::Acquire) { return; }

    let mut seed = 0u32;
    if unsafe { IOSurfaceLock(surface, IOSURFACE_LOCK_RO, &mut seed) } != 0 {
        warn!("IOSurface lock failed");
        return;
    }

    let frame = unsafe {
        let base       = IOSurfaceGetBaseAddress(surface);
        let bpr        = IOSurfaceGetBytesPerRow(surface);
        let w          = IOSurfaceGetWidth(surface) as u32;
        let h          = IOSurfaceGetHeight(surface) as u32;
        let row_bytes  = (w as usize) * 4;
        let ts         = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);

        // Copy row by row to strip IOSurface stride padding.
        let mut bytes = Vec::with_capacity(row_bytes * h as usize);
        if bpr >= row_bytes && !base.is_null() {
            for row in 0..h as usize {
                bytes.extend_from_slice(std::slice::from_raw_parts(base.add(row * bpr), row_bytes));
            }
        }
        RawFrame { bytes, width: w, height: h, timestamp_micros: ts, display_id: ctx.display_id }
    };

    unsafe { IOSurfaceUnlock(surface, IOSURFACE_LOCK_RO, &mut seed) };

    if frame.bytes.is_empty() { return; }
    // Bounded channel: if the encoder is behind, drop this frame (latest wins
    // on the next screen update anyway).
    let _ = ctx.tx.try_send(frame);
}

// ── CaptureSession ────────────────────────────────────────────────────────

pub struct CaptureSession {
    stream: CGDisplayStreamRef,
    queue:  dispatch_queue_t,
    block:  *mut CaptureBlock,
    ctx:    *const CaptureContext,
}

unsafe impl Send for CaptureSession {}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // Safety: ctx is valid until we decide to free it below.
        let ctx = unsafe { &*self.ctx };
        ctx.stopped.store(true, Ordering::Release);

        unsafe { CGDisplayStreamStop(self.stream); }

        // Wait for the final Stopped callback.
        let ended = {
            let (lock, cv) = &ctx.stream_ended;
            match lock.lock() {
                Ok(guard) => cv
                    .wait_timeout_while(guard, Duration::from_secs(2), |e| !*e)
                    .map(|(g, _)| *g)
                    .unwrap_or(false),
                Err(_) => false,
            }
        };

        unsafe {
            if ended {
                // Make sure the callback that signalled has returned.
                dispatch_sync_f(self.queue, std::ptr::null_mut(), noop);
                CFRelease(self.stream as CFTypeRef);
                dispatch_release(self.queue);
                drop(Box::from_raw(self.block));
                drop(Arc::from_raw(self.ctx));
            } else {
                // Leak instead of risking a use-after-free.
                warn!("CGDisplayStream did not confirm stop within 2 s — leaking capture context");
            }
        }
    }
}

// ── Public API ────────────────────────────────────────────────────────────

unsafe fn make_properties(fps: u16) -> *mut c_void {
    unsafe {
        let dict = CFDictionaryCreateMutable(
            std::ptr::null(), 0,
            &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        );
        if dict.is_null() { return dict; }
        let min_frame_time: f64 = 1.0 / f64::from(fps.max(1));
        let num = CFNumberCreate(std::ptr::null(), K_CF_NUMBER_FLOAT64,
            &min_frame_time as *const f64 as *const c_void);
        if !num.is_null() {
            CFDictionarySetValue(dict, kCGDisplayStreamMinimumFrameTime, num);
            CFRelease(num);
        }
        CFDictionarySetValue(dict, kCGDisplayStreamShowCursor, kCFBooleanTrue);
        dict
    }
}

pub fn start_capture(config: &CaptureConfig, tx: mpsc::SyncSender<RawFrame>) -> Result<CaptureSession> {
    info!(
        display_id = config.display_id,
        w = config.width, h = config.height, fps = config.fps,
        "Starting CGDisplayStream"
    );

    let ctx = Arc::into_raw(Arc::new(CaptureContext {
        tx,
        display_id:   config.display_id,
        stopped:      AtomicBool::new(false),
        stream_ended: (Mutex::new(false), Condvar::new()),
    }));

    let blk = Box::into_raw(Box::new(CaptureBlock {
        isa:        unsafe { &raw const _NSConcreteGlobalBlock },
        flags:      BLOCK_IS_GLOBAL | BLOCK_HAS_DESCRIPTOR,
        reserved:   0,
        invoke:     block_invoke,
        descriptor: &BLOCK_DESC,
        ctx,
    }));

    let free_all = |q: dispatch_queue_t| unsafe {
        if !q.is_null() { dispatch_release(q); }
        drop(Box::from_raw(blk));
        drop(Arc::from_raw(ctx));
    };

    let queue = unsafe {
        dispatch_queue_create(b"com.sidescreen.capture\0".as_ptr(), std::ptr::null_mut())
    };
    if queue.is_null() {
        free_all(queue);
        bail!("dispatch_queue_create failed");
    }

    let props = unsafe { make_properties(config.fps) };
    let stream = unsafe {
        CGDisplayStreamCreateWithDispatchQueue(
            config.display_id,
            config.width as usize, config.height as usize,
            K_PIXEL_FORMAT_BGRA,
            props as CFTypeRef,
            queue,
            blk as *const c_void,
        )
    };
    if !props.is_null() { unsafe { CFRelease(props as CFTypeRef); } }

    if stream.is_null() {
        free_all(queue);
        bail!(
            "CGDisplayStreamCreateWithDispatchQueue returned NULL for display {}.\n\
             Grant Screen Recording permission:\n\
             System Settings → Privacy & Security → Screen Recording → SideScreen",
            config.display_id
        );
    }

    let status = unsafe { CGDisplayStreamStart(stream) };
    if status != 0 {
        // The stream never started, so no callbacks can be queued.
        unsafe { CFRelease(stream as CFTypeRef); }
        free_all(queue);
        bail!("CGDisplayStreamStart failed: {status}");
    }

    info!("Capture started for display {}", config.display_id);
    Ok(CaptureSession { stream, queue, block: blk, ctx })
}
