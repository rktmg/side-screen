//! The question whether to trust a phone: a small window in front of all
//! others, with the number that must be the same on the phone.

use crate::objc::{class, msg, string, Id, Rect, Sel};
use crate::ui::{button, label, selector, set_text};
use sidescreen_session::approval::Question;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WIDTH: f64 = 400.0;
const HEIGHT: f64 = 236.0;
const MARGIN: f64 = 24.0;
/// "Allow" works only after this time, so that a click meant for the window
/// that was in this place before does not count.
const SETTLE: Duration = Duration::from_millis(1000);

pub struct ApprovalWindow {
    window: Id,
    title: Id,
    number: Id,
    allow: Id,
    shown: Mutex<Option<(Question, Instant)>>,
}

// Safety: the object pointers are only used on the main thread.
unsafe impl Send for ApprovalWindow {}
unsafe impl Sync for ApprovalWindow {}

impl ApprovalWindow {
    /// `target` receives `allowPhone:` and `refusePhone:`.
    ///
    /// # Safety
    /// On the main thread.
    pub unsafe fn new(target: Id) -> Self {
        unsafe {
            // Titled only: it can be answered, not closed. Buffered.
            let window = msg![msg![class(c"NSWindow"), "alloc"; Id], "initWithContentRect:styleMask:backing:defer:",
                Rect { x: 0.0, y: 0.0, w: WIDTH, h: HEIGHT } => Rect, 1 => usize, 2 => usize, 0 => i8; Id];
            msg![window, "setTitle:", string("SideScreen") => Id; ()];
            msg![window, "setReleasedWhenClosed:", 0 => i8; ()];
            msg![window, "setLevel:", 3 => isize; ()]; // NSFloatingWindowLevel
            // NSWindowCollectionBehaviorCanJoinAllSpaces, …FullScreenAuxiliary
            msg![window, "setCollectionBehavior:", 1 | 1 << 8 => usize; ()];
            let view = msg![window, "contentView"; Id];
            let full = WIDTH - 2.0 * MARGIN;
            let at = |top: f64, h: f64| (MARGIN, HEIGHT - top - h, full, h);
            let title = label(view, "", 13.0, false, at(20.0, 52.0));
            let number = label(view, "", 13.0, false, at(80.0, 50.0));
            // 0.23 is NSFontWeightMedium
            let font = msg![class(c"NSFont"), "monospacedDigitSystemFontOfSize:weight:", 40.0 => f64, 0.23 => f64; Id];
            msg![number, "setFont:", font => Id; ()];
            label(view, "Allow it only if the phone shows the same number.", 13.0, true, at(138.0, 34.0));
            // Neither button reacts to the Return key.
            button(view, "Don't Allow", target, selector(c"refusePhone:"), (WIDTH - MARGIN - 220.0, 18.0, 110.0, 28.0));
            let allow = button(view, "Allow", target, selector(c"allowPhone:"), (WIDTH - MARGIN - 100.0, 18.0, 104.0, 28.0));
            Self { window, title, number, allow, shown: Mutex::new(None) }
        }
    }

    /// Show the question that is open now, or nothing.
    ///
    /// # Safety
    /// On the main thread.
    pub unsafe fn update(&self, question: Option<&Question>) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            match (question, &*shown) {
                (None, None) => {}
                (None, Some(_)) => {
                    *shown = None;
                    msg![self.window, "orderOut:", null_mut() => Id; ()];
                }
                (Some(q), Some((old, since))) if q == old => {
                    msg![self.allow, "setEnabled:", i8::from(since.elapsed() >= SETTLE) => i8; ()];
                }
                (Some(q), _) => {
                    *shown = Some((q.clone(), Instant::now()));
                    set_text(self.title, &format!("“{}” is connected by USB and wants to show and control this Mac.", q.device));
                    let (left, right) = q.number.split_at(q.number.len() / 2);
                    set_text(self.number, &format!("{left} {right}"));
                    msg![self.allow, "setEnabled:", 0 => i8; ()];
                    msg![self.window, "center"; ()];
                    let app = msg![class(c"NSApplication"), "sharedApplication"; Id];
                    msg![app, "activateIgnoringOtherApps:", 1 => i8; ()];
                    msg![self.window, "makeKeyAndOrderFront:", null_mut() => Id; ()];
                    msg![self.window, "orderFrontRegardless"; ()];
                }
            }
        }
    }

    /// The question on screen, for the buttons. `None` if there is none or if
    /// "Allow" is not active yet.
    pub fn answerable(&self, allow: bool) -> Option<Question> {
        let shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        shown.as_ref().filter(|(_, since)| !allow || since.elapsed() >= SETTLE).map(|(q, _)| q.clone())
    }
}

/// Type of an Objective-C action method.
pub type Action = extern "C" fn(Id, Sel, Id);

pub fn action(f: Action) -> *const c_void {
    f as *const c_void
}
