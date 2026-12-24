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
use sidescreen_base::{info, warn};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Objects that Android gives and takes away. The UI thread writes `wanted`;
/// the render thread copies it to `current` once it has let go of the old one.
#[derive(Clone, Copy, PartialEq)]
struct Resources {
    window: *mut ANativeWindow,
    queue: *mut AInputQueue,
}

struct State {
    wanted: Resources,
    current: Resources,
    quit: bool,
    /// Set by the render thread; null before it runs and after it ended.
    looper: *mut ALooper,
    finished: bool,
}

// Safety: the pointers are only used under the hand-over rules above.
unsafe impl Send for State {}

pub(crate) struct Glue {
    state: Mutex<State>,
    changed: Condvar,
}

impl Glue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// UI thread: change the wanted state and wait until it is in effect.
    /// Android frees the old window or queue as soon as the callback returns.
    fn update(&self, f: impl FnOnce(&mut State)) {
        let mut s = self.lock();
        f(&mut s);
        if !s.looper.is_null() {
            unsafe { ALooper_wake(s.looper) };
        }
        while !s.finished && s.current != s.wanted {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct Instance {
    glue: Arc<Glue>,
    thread: Option<JoinHandle<()>>,
}

unsafe fn glue<'a>(activity: *mut ANativeActivity) -> &'a Glue {
    unsafe { &(*(*activity).instance.cast::<Instance>()).glue }
}

unsafe extern "C" fn window_created(a: *mut ANativeActivity, w: *mut ANativeWindow) {
    unsafe { glue(a) }.update(|s| s.wanted.window = w);
}
unsafe extern "C" fn window_destroyed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { glue(a) }.update(|s| s.wanted.window = null_mut());
}
unsafe extern "C" fn window_changed(a: *mut ANativeActivity, _: *mut ANativeWindow) {
    unsafe { glue(a) }.update(|_| {}); // wake; the renderer re-reads the size
}
unsafe extern "C" fn queue_created(a: *mut ANativeActivity, q: *mut AInputQueue) {
    unsafe { glue(a) }.update(|s| s.wanted.queue = q);
}
unsafe extern "C" fn queue_destroyed(a: *mut ANativeActivity, _: *mut AInputQueue) {
    unsafe { glue(a) }.update(|s| s.wanted.queue = null_mut());
}
unsafe extern "C" fn focus_changed(a: *mut ANativeActivity, focused: i32) {
    if focused != 0 {
        unsafe { immersive::hide_system_bars(a) };
    }
}
unsafe extern "C" fn destroy(a: *mut ANativeActivity) {
    info!("Activity destroyed");
    let mut instance = unsafe { Box::from_raw((*a).instance.cast::<Instance>()) };
    instance.glue.update(|s| {
        s.quit = true;
        s.wanted = Resources { window: null_mut(), queue: null_mut() };
    });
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

    let none = Resources { window: null_mut(), queue: null_mut() };
    let glue = Arc::new(Glue {
        state: Mutex::new(State { wanted: none, current: none, quit: false, looper: null_mut(), finished: false }),
        changed: Condvar::new(),
    });
    let (for_thread, ptr) = (Arc::clone(&glue), ActivityPtr(activity));
    let thread = std::thread::Builder::new().name("sidescreen-ui".into()).spawn(move || {
        // Runs even if the app panics, so the UI thread can never hang.
        struct Finished(Arc<Glue>);
        impl Drop for Finished {
            fn drop(&mut self) {
                let mut s = self.0.lock();
                s.looper = null_mut();
                s.finished = true;
                self.0.changed.notify_all();
            }
        }
        let guard = Finished(for_thread);
        let ptr = ptr;
        app::run(&guard.0, ptr.0);
    });
    if let Err(e) = &thread {
        warn!("cannot start the UI thread: {e}");
        glue.lock().finished = true;
    }
    unsafe { (*activity).instance = Box::into_raw(Box::new(Instance { glue, thread: thread.ok() })).cast() };
}
