//! Lets screen readers read and operate the self-drawn screen.
//!
//! Android's screen readers only know Java views. While one is in use, an
//! empty view with a description is placed over every control and text. The
//! views show nothing: a NativeActivity owns its surface. Nothing in here
//! runs unless a screen reader is on.
//!
//! The render thread describes the screen in [`Bridge`]; the views may only
//! be touched on the UI thread, whose looper calls [`on_wake`] for that. A
//! double tap arrives as an ordinary touch in the middle of the view.

use crate::ffi::*;
use crate::jni::{int, object, Jni, Object};
use sidescreen_base::warn;
use sidescreen_ui::Node;
use std::ffi::{c_void, CStr};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::ptr::null_mut;
use std::sync::{Mutex, MutexGuard};

const HOVER_ENTER: i32 = 0x80;
const HOVER_EXIT: i32 = 0x100;
const MATCH_PARENT: i32 = -1;
const TOP_LEFT: i32 = 0x33;

#[derive(Default)]
struct Wanted {
    nodes: Vec<Node>,
    /// The node under the exploring finger.
    hover: Option<usize>,
    say: Option<String>,
}

/// From the render thread to the UI thread.
pub struct Bridge {
    wanted: Mutex<Wanted>,
    wake: Option<UnixStream>,
}

/// The UI thread's side.
pub struct Views {
    receiver: Option<UnixStream>,
    looper: *mut ALooper,
    /// Global reference to the layout that holds the views.
    container: Object,
    shown: Vec<Node>,
    hover: Option<usize>,
}

pub fn channel() -> (Bridge, Views) {
    let pair = UnixStream::pair().and_then(|(a, b)| {
        a.set_nonblocking(true)?;
        b.set_nonblocking(true)?;
        Ok((a, b))
    });
    let (wake, receiver) = match pair {
        Ok((a, b)) => (Some(a), Some(b)),
        Err(e) => {
            warn!("no screen reader support: {e}");
            (None, None)
        }
    };
    (
        Bridge { wanted: Mutex::default(), wake },
        Views { receiver, looper: null_mut(), container: null_mut(), shown: Vec::new(), hover: None },
    )
}

impl Bridge {
    fn lock(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Describe the screen. `say` is read out at once.
    pub fn update(&self, nodes: Vec<Node>, hover: Option<usize>, say: Option<String>) {
        let mut w = self.lock();
        if w.nodes == nodes && w.hover == hover && say.is_none() {
            return;
        }
        w.nodes = nodes;
        w.hover = hover;
        if say.is_some() {
            w.say = say;
        }
        drop(w);
        self.wake();
    }

    /// Have the UI thread look for something to do.
    pub fn wake(&self) {
        if let Some(mut s) = self.wake.as_ref() {
            let _ = s.write(&[1]); // a full buffer already wakes the thread
        }
    }
}

impl Views {
    /// # Safety
    /// On the UI thread. `on_wake` must be ready to be called with `activity`
    /// until [`Views::stop`].
    pub unsafe fn start(&mut self, activity: *mut ANativeActivity, on_wake: LooperCallback) {
        let Some(r) = &self.receiver else { return };
        unsafe {
            self.looper = ALooper_forThread();
            if !self.looper.is_null() {
                ALooper_addFd(self.looper, r.as_raw_fd(), ALOOPER_POLL_CALLBACK, ALOOPER_EVENT_INPUT, Some(on_wake), activity.cast());
            }
        }
    }

    /// # Safety
    /// On the UI thread with a valid activity.
    pub unsafe fn stop(&mut self, activity: *mut ANativeActivity) {
        if let Some(r) = self.receiver.take() {
            if !self.looper.is_null() {
                unsafe { ALooper_removeFd(self.looper, r.as_raw_fd()) };
            }
        }
        if !self.container.is_null() {
            let container = std::mem::replace(&mut self.container, null_mut());
            unsafe {
                Jni::with(activity, |jni, _| {
                    jni.release(container);
                    Some(())
                })
            };
        }
    }

    /// Bring the views up to date.
    ///
    /// # Safety
    /// On the UI thread with a valid activity.
    pub unsafe fn sync(&mut self, activity: *mut ANativeActivity, bridge: &Bridge) {
        let mut buffer = [0; 64];
        while self.receiver.as_mut().is_some_and(|r| r.read(&mut buffer).is_ok_and(|n| n == buffer.len())) {}
        let (nodes, hover, say) = {
            let mut w = bridge.lock();
            (w.nodes.clone(), w.hover, w.say.take())
        };
        let done = unsafe {
            Jni::with(activity, |jni, a| {
                self.show(jni, a, nodes)?;
                self.hover(jni, hover);
                if let Some(text) = say {
                    let text = jni.string(&text)?;
                    jni.run(self.container, c"announceForAccessibility", CHAR_SEQUENCE, &[object(text)])?;
                }
                Some(())
            })
        };
        if done.is_none() {
            warn!("the screen reader views could not be updated");
        }
    }

    fn show(&mut self, jni: &Jni, activity: Object, nodes: Vec<Node>) -> Option<()> {
        if self.container.is_null() {
            let layout = jni.new_object(c"android/widget/FrameLayout", CONTEXT, &[object(activity)])?;
            let fill = [int(MATCH_PARENT), int(MATCH_PARENT)];
            let size = jni.new_object(c"android/view/ViewGroup$LayoutParams", c"(II)V", &fill)?;
            let signature = c"(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V";
            jni.run(activity, c"addContentView", signature, &[object(layout), object(size)])?;
            self.container = jni.keep(layout)?;
        }
        while self.shown.len() > nodes.len() {
            self.shown.pop();
            jni.run(self.container, c"removeViewAt", c"(I)V", &[int(self.shown.len() as i32)])?;
        }
        for (i, node) in nodes.into_iter().enumerate() {
            let old = self.shown.get(i);
            if old == Some(&node) {
                continue;
            }
            let view = match old {
                Some(_) => self.child(jni, i)?,
                None => jni.new_object(c"android/view/View", CONTEXT, &[object(activity)])?,
            };
            if old.is_none_or(|o| o.label != node.label) {
                let text = jni.string(&node.label)?;
                jni.run(view, c"setContentDescription", CHAR_SEQUENCE, &[object(text)])?;
            }
            if old.is_none_or(|o| o.rect != node.rect) {
                let r = node.rect;
                let size = [int(r.w as i32), int(r.h as i32), int(TOP_LEFT)];
                let place = jni.new_object(c"android/widget/FrameLayout$LayoutParams", c"(III)V", &size)?;
                jni.run(place, c"setMargins", c"(IIII)V", &[int(r.x as i32), int(r.y as i32), 0, 0])?;
                jni.run(view, c"setLayoutParams", c"(Landroid/view/ViewGroup$LayoutParams;)V", &[object(place)])?;
            }
            if old.is_none() {
                jni.run(self.container, c"addView", c"(Landroid/view/View;)V", &[object(view)])?;
                self.shown.push(node);
            } else {
                self.shown[i] = node;
            }
        }
        Some(())
    }

    fn child(&self, jni: &Jni, i: usize) -> Option<Object> {
        jni.get(self.container, c"getChildAt", c"(I)Landroid/view/View;", &[int(i as i32)])
    }

    /// Tell the screen reader what the exploring finger is on.
    fn hover(&mut self, jni: &Jni, now: Option<usize>) {
        if now == self.hover {
            return;
        }
        for (index, event) in [(self.hover, HOVER_EXIT), (now, HOVER_ENTER)] {
            if let Some(view) = index.filter(|i| *i < self.shown.len()).and_then(|i| self.child(jni, i)) {
                jni.run(view, c"sendAccessibilityEvent", c"(I)V", &[int(event)]);
            }
        }
        self.hover = now;
    }
}

const CONTEXT: &CStr = c"(Landroid/content/Context;)V";
const CHAR_SEQUENCE: &CStr = c"(Ljava/lang/CharSequence;)V";

/// Type of the function the looper calls; returning 1 keeps it registered.
pub type LooperCallback = unsafe extern "C" fn(i32, i32, *mut c_void) -> i32;
