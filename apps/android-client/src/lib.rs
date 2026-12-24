//! SideScreen for Android: a NativeActivity written directly against the NDK.
//!
//! Threads:
//! * the activity's UI thread runs only the callbacks in this file and hands
//!   the window and input queue over to the render thread;
//! * the render thread ([`app`]) owns the UI, OpenGL and input;
//! * each connection has a session thread, a sender and a decoder thread.

mod app;
mod ffi;
mod gl;
mod immersive;
mod video;

use ffi::*;
use sidescreen_base::handover::{Handover, Wake};
use sidescreen_base::{info, warn};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread::JoinHandle;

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
struct Glue(Handover<Resources, Looper>);
unsafe impl Send for Glue {}
unsafe impl Sync for Glue {}

struct Instance {
    glue: Arc<Glue>,
    thread: Option<JoinHandle<()>>,
}

unsafe fn glue<'a>(activity: *mut ANativeActivity) -> &'a Glue {
    unsafe { &(*(*activity).instance.cast::<Instance>()).glue }
}

unsafe extern "C" fn window_created(a: *mut ANativeActivity, w: *mut ANativeWindow) {
    unsafe { glue(a) }.0.request(|r| r.window = w);
}
unsafe extern "C" fn window_destroyed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { glue(a) }.0.request(|r| r.window = null_mut());
}
unsafe extern "C" fn window_changed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { glue(a) }.0.request(|_| {}); // wake; the renderer re-reads the size
}
unsafe extern "C" fn queue_created(a: *mut ANativeActivity, q: *mut AInputQueue) {
    unsafe { glue(a) }.0.request(|r| r.queue = q);
}
unsafe extern "C" fn queue_destroyed(a: *mut ANativeActivity, _: *mut AInputQueue) {
    unsafe { glue(a) }.0.request(|r| r.queue = null_mut());
}
unsafe extern "C" fn focus_changed(a: *mut ANativeActivity, focused: i32) {
    if focused != 0 {
        unsafe { immersive::hide_system_bars(a) };
    }
}
unsafe extern "C" fn destroy(a: *mut ANativeActivity) {
    info!("Activity destroyed");
    let mut instance = unsafe { Box::from_raw((*a).instance.cast::<Instance>()) };
    instance.glue.0.quit(NOTHING);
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
        c.on_window_focus_changed = Some(focus_changed);
        c.on_destroy = Some(destroy);
    }

    let glue = Arc::new(Glue(Handover::new(NOTHING)));
    let (for_thread, ptr) = (Arc::clone(&glue), ActivityPtr(activity));
    let thread = std::thread::Builder::new().name("sidescreen-ui".into()).spawn(move || {
        // Runs even if the app panics, so the UI thread can never hang.
        struct Finished(Arc<Glue>);
        impl Drop for Finished {
            fn drop(&mut self) {
                self.0 .0.finish();
            }
        }
        let guard = Finished(for_thread);
        let ptr = ptr;
        app::run(&guard.0, ptr.0);
    });
    if let Err(e) = &thread {
        warn!("cannot start the UI thread: {e}");
        glue.0.finish();
    }
    unsafe { (*activity).instance = Box::into_raw(Box::new(Instance { glue, thread: thread.ok() })).cast() };
}
