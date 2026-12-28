//! SideScreen for Android: a NativeActivity written directly against the NDK.
//!
//! Threads:
//! * the activity's UI thread runs only the callbacks in this file and hands
//!   the window and input queue over to the render thread;
//! * the render thread ([`app`]) owns the UI, OpenGL and input;
//! * each connection has a session thread, a sender and a decoder thread.

mod accessibility;
mod app;
mod ffi;
mod gl;
mod immersive;
mod jni;
mod keystore;
mod sound;
mod system;
mod video;

use ffi::*;
use sidescreen_base::handover::{Handover, Wake};
use sidescreen_base::{info, warn};
use sidescreen_core::phone::Rotation;
use sidescreen_session::discovery::Usb;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use system::Environment;

/// Objects that Android gives and takes away.
#[derive(Clone, Copy, PartialEq)]
struct Resources {
    window: *mut ANativeWindow,
    queue: *mut AInputQueue,
}

const NOTHING: Resources = Resources { window: null_mut(), queue: null_mut() };

/// The render thread's event loop.
#[derive(Clone, Copy)]
pub(crate) struct Looper(pub *mut ALooper);

impl Wake for Looper {
    fn wake(&self) {
        // Safety: allowed from any thread; `app::run` keeps a permanent
        // reference to the looper.
        unsafe { ALooper_wake(self.0) };
    }
}

// Safety: the pointers in here are only used as `Handover` prescribes: by the
// render thread, between two hand-overs.
struct Glue {
    handover: Handover<Resources, Looper>,
    environment: Mutex<Environment>,
    usb: Mutex<Usb>,
    /// The render thread wants to know `usb` as it is now.
    ask_usb: AtomicBool,
    /// How the user wants the screen to turn.
    rotation: Mutex<Rotation>,
    screen_reader: accessibility::Bridge,
}
unsafe impl Send for Glue {}
unsafe impl Sync for Glue {}

impl Glue {
    /// What was known last. A newer answer wakes the render thread.
    pub(crate) fn usb(&self) -> Usb {
        *self.usb.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn ask_usb(&self) {
        self.ask_usb.store(true, Ordering::Release);
        self.screen_reader.wake();
    }

    pub(crate) fn set_rotation(&self, new: Rotation) {
        let old = std::mem::replace(&mut *self.rotation.lock().unwrap_or_else(PoisonError::into_inner), new);
        if old != new {
            self.screen_reader.wake();
        }
    }

    pub(crate) fn environment(&self) -> Environment {
        *self.environment.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Instance {
    glue: Arc<Glue>,
    /// Used on the UI thread only.
    views: RefCell<accessibility::Views>,
    /// Used on the UI thread only.
    bars: RefCell<immersive::Bars>,
    /// What Android was asked for last. Used on the UI thread only.
    rotation: Cell<Rotation>,
    thread: Option<JoinHandle<()>>,
}

unsafe fn instance<'a>(activity: *mut ANativeActivity) -> &'a Instance {
    unsafe { &*(*activity).instance.cast::<Instance>() }
}

/// Re-read the user's settings, then hand over changed resources, if any.
unsafe fn request(activity: *mut ANativeActivity, change: impl FnOnce(&mut Resources)) {
    let glue = unsafe { &instance(activity).glue };
    let environment = unsafe { system::environment(activity) };
    *glue.environment.lock().unwrap_or_else(PoisonError::into_inner) = environment;
    glue.handover.request(change);
}

unsafe fn look_at_usb(activity: *mut ANativeActivity) {
    let usb = unsafe { system::usb(activity) };
    *unsafe { instance(activity) }.glue.usb.lock().unwrap_or_else(PoisonError::into_inner) = usb;
}

unsafe extern "C" fn window_created(a: *mut ANativeActivity, w: *mut ANativeWindow) {
    unsafe { request(a, |r| r.window = w) };
}
unsafe extern "C" fn window_destroyed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { instance(a) }.glue.handover.request(|r| r.window = null_mut());
}
unsafe extern "C" fn window_changed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { request(a, |_| {}) }; // wakes the renderer, which re-reads the size
}
unsafe extern "C" fn configuration_changed(a: *mut ANativeActivity) {
    unsafe { request(a, |_| {}) }; // text size, display size or orientation
}
/// The render thread wants something that only this thread can do.
unsafe extern "C" fn on_wake(_: i32, _: i32, activity: *mut c_void) -> i32 {
    let a = activity.cast();
    let instance = unsafe { instance(a) };
    // Safety: the looper calls this on the UI thread, until `destroy`.
    unsafe { instance.views.borrow_mut().sync(a, &instance.glue.screen_reader) };
    let rotation = *instance.glue.rotation.lock().unwrap_or_else(PoisonError::into_inner);
    if instance.rotation.replace(rotation) != rotation {
        info!("Screen rotation: {rotation:?}");
        if unsafe { system::set_rotation(a, rotation) }.is_none() {
            warn!("Android refused to turn the screen");
        }
    }
    if instance.glue.ask_usb.swap(false, Ordering::Acquire) {
        unsafe { look_at_usb(a) };
        instance.glue.handover.request(|_| {}); // wakes the render thread
    }
    1
}
unsafe extern "C" fn queue_created(a: *mut ANativeActivity, q: *mut AInputQueue) {
    unsafe { instance(a) }.glue.handover.request(|r| r.queue = q);
}
unsafe extern "C" fn queue_destroyed(a: *mut ANativeActivity, _: *mut AInputQueue) {
    unsafe { instance(a) }.glue.handover.request(|r| r.queue = null_mut());
}
unsafe extern "C" fn focus_changed(a: *mut ANativeActivity, focused: i32) {
    unsafe {
        instance(a).bars.borrow_mut().set_focused(a, focused != 0);
        if focused != 0 {
            request(a, |_| {}); // a screen reader may have been switched on
        }
    }
}
unsafe extern "C" fn resumed(a: *mut ANativeActivity) {
    unsafe { instance(a).bars.borrow_mut().set_resumed(a, true) };
}
unsafe extern "C" fn paused(a: *mut ANativeActivity) {
    unsafe { instance(a).bars.borrow_mut().set_resumed(a, false) };
}
unsafe extern "C" fn bars_tick(_: i32, _: i32, activity: *mut c_void) -> i32 {
    let a = activity.cast();
    // Safety: the looper calls this on the UI thread, until `destroy`.
    unsafe { instance(a).bars.borrow_mut().tick(a) };
    1
}
unsafe extern "C" fn destroy(a: *mut ANativeActivity) {
    info!("Activity destroyed");
    let mut instance = unsafe { Box::from_raw((*a).instance.cast::<Instance>()) };
    unsafe {
        instance.views.get_mut().stop(a);
        instance.bars.get_mut().stop();
    }
    instance.glue.handover.quit(NOTHING);
    if let Some(t) = instance.thread.take() {
        let _ = t.join();
    }
}

pub(crate) struct ActivityPtr(pub *mut ANativeActivity);
// Safety: used from the render thread only for NDK calls that are documented
// as callable from any thread, and joined before the activity goes away.
unsafe impl Send for ActivityPtr {}

/// Entry point called by the system when the activity starts.
///
/// # Safety
/// Called by Android with a valid activity.
#[no_mangle]
pub unsafe extern "C" fn ANativeActivity_onCreate(activity: *mut ANativeActivity, _: *mut c_void, _: usize) {
    info!("SideScreen {} starting", env!("CARGO_PKG_VERSION"));
    std::panic::set_hook(Box::new(|p| warn!("{p}")));

    unsafe {
        let c = &mut *(*activity).callbacks;
        c.on_native_window_created = Some(window_created);
        c.on_native_window_destroyed = Some(window_destroyed);
        c.on_native_window_resized = Some(window_changed);
        c.on_native_window_redraw_needed = Some(window_changed);
        c.on_input_queue_created = Some(queue_created);
        c.on_input_queue_destroyed = Some(queue_destroyed);
        c.on_resume = Some(resumed);
        c.on_pause = Some(paused);
        c.on_window_focus_changed = Some(focus_changed);
        c.on_configuration_changed = Some(configuration_changed);
        c.on_destroy = Some(destroy);
    }

    let (screen_reader, mut views) = accessibility::channel();
    let mut bars = immersive::Bars::new();
    unsafe {
        views.start(activity, on_wake);
        bars.start(activity, bars_tick);
    }
    let glue = Arc::new(Glue {
        handover: Handover::new(NOTHING),
        environment: Mutex::new(unsafe { system::environment(activity) }),
        usb: Mutex::new(unsafe { system::usb(activity) }),
        ask_usb: AtomicBool::new(false),
        rotation: Mutex::default(),
        screen_reader,
    });
    let (for_thread, ptr) = (Arc::clone(&glue), ActivityPtr(activity));
    let thread = std::thread::Builder::new().name("sidescreen-ui".into()).spawn(move || {
        // Runs even if the app panics, so the UI thread can never hang.
        struct Finished(Arc<Glue>);
        impl Drop for Finished {
            fn drop(&mut self) {
                self.0.handover.finish();
            }
        }
        let guard = Finished(for_thread);
        let ptr = ptr;
        app::run(&guard.0, ptr.0);
    });
    if let Err(e) = &thread {
        warn!("cannot start the UI thread: {e}");
        glue.handover.finish();
    }
    unsafe { (*activity).instance = Box::into_raw(Box::new(Instance { glue, views: RefCell::new(views), bars: RefCell::new(bars), rotation: Cell::default(), thread: thread.ok() })).cast() };
}
