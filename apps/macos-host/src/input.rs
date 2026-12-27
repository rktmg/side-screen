//! Injects touches and keys from the phone as mouse and keyboard events.
//! macOS silently ignores them until Accessibility access is granted.

use crate::cf::{CFTypeRef, Cf};
use sidescreen_input::{android_to_macos_vk, MouseAction, PointerTracker, TouchPhase};
use sidescreen_protocol::{InputEvent, PointerAction};
use sidescreen_session::host::InputSink;
use std::ptr::null;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg_attr(target_vendor = "apple", link(name = "CoreGraphics", kind = "framework"))]
extern "C" {
    fn CGEventCreateMouseEvent(source: CFTypeRef, kind: u32, at: CGPoint, button: u32) -> CFTypeRef;
    fn CGEventCreateScrollWheelEvent2(source: CFTypeRef, unit: u32, wheels: u32, w1: i32, w2: i32, w3: i32) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    fn CGEventSetIntegerValueField(event: CFTypeRef, field: u32, value: i64);
    fn CGEventGetFlags(event: CFTypeRef) -> u64;
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventPost(tap: u32, event: CFTypeRef);
    fn CGDisplayBounds(display: u32) -> CGRect;
}

const CLICK_STATE: u32 = 1; // kCGMouseEventClickState
const PIXELS_PER_NOTCH: f32 = 40.0;
const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
/// Fingers are less precise than a mouse, so allow some distance (points).
const DOUBLE_CLICK_DISTANCE: f64 = 24.0;

/// CGEventFlags bit for a modifier's virtual key code.
fn modifier_flag(vk: u16) -> Option<u64> {
    Some(match vk {
        0x38 | 0x3C => 1 << 17, // Shift
        0x3B | 0x3E => 1 << 18, // Control
        0x3A | 0x3D => 1 << 19, // Option
        0x37 | 0x36 => 1 << 20, // Command
        _ => return None,
    })
}

const MODIFIERS: u64 = 1 << 17 | 1 << 18 | 1 << 19 | 1 << 20;

/// Set exactly the modifiers held on the phone. Other bits stay: macOS marks
/// arrow and function keys there, and some apps rely on it.
unsafe fn set_modifiers(event: CFTypeRef, held: u64) {
    unsafe { CGEventSetFlags(event, CGEventGetFlags(event) & !MODIFIERS | held) };
}

pub struct Injector {
    /// Display being streamed; changes when the user switches modes.
    display: Arc<AtomicU32>,
    tracker: PointerTracker,
    keys_down: Vec<u16>,
    last_click: Option<(Instant, CGPoint)>,
    clicks: i64,
}

fn post(event: CFTypeRef, prepare: impl FnOnce(CFTypeRef)) {
    if let Some(e) = unsafe { Cf::own(event) } {
        prepare(e.get());
        unsafe { CGEventPost(0, e.get()) }; // kCGHIDEventTap
    }
}

impl Injector {
    pub fn new(display: Arc<AtomicU32>) -> Self {
        Self { display, tracker: PointerTracker::new(), keys_down: Vec::new(), last_click: None, clicks: 1 }
    }

    fn flags(&self) -> u64 {
        self.keys_down.iter().filter_map(|k| modifier_flag(*k)).fold(0, |a, b| a | b)
    }

    fn mouse(&mut self, action: MouseAction) {
        let (kind, x, y) = match action {
            MouseAction::Down { x, y } => (1, x, y),
            MouseAction::Up { x, y } => (2, x, y),
            MouseAction::Move { x, y } => (5, x, y),
            MouseAction::Drag { x, y } => (6, x, y),
        };
        let at = self.point(x, y);
        if kind == 1 {
            let repeated = self.last_click.is_some_and(|(t, p)| {
                t.elapsed() < DOUBLE_CLICK_TIME && (p.x - at.x).hypot(p.y - at.y) < DOUBLE_CLICK_DISTANCE
            });
            self.clicks = if repeated { self.clicks + 1 } else { 1 };
            self.last_click = Some((Instant::now(), at));
        }
        let (clicks, flags) = (self.clicks, self.flags());
        post(unsafe { CGEventCreateMouseEvent(null(), kind, at, 0) }, |e| unsafe {
            if kind != 5 {
                CGEventSetIntegerValueField(e, CLICK_STATE, clicks);
            }
            set_modifiers(e, flags);
        });
    }

    /// Press and release the right button, without touching the left one.
    fn right_click(&mut self, x: f32, y: f32) {
        let at = self.point(x, y);
        let flags = self.flags();
        // kCGEventRightMouseDown and Up, kCGMouseButtonRight
        for kind in [3, 4] {
            post(unsafe { CGEventCreateMouseEvent(null(), kind, at, 1) }, |e| unsafe {
                CGEventSetIntegerValueField(e, CLICK_STATE, 1);
                set_modifiers(e, flags);
            });
        }
    }

    /// Where on the Mac's desktop a place in the picture is.
    fn point(&self, x: f32, y: f32) -> CGPoint {
        let b = unsafe { CGDisplayBounds(self.display.load(Ordering::Acquire)) };
        // Stay strictly inside so the point never lands on a neighbour.
        CGPoint {
            x: b.x + f64::from(x) * (b.width - 1.0).max(0.0),
            y: b.y + f64::from(y) * (b.height - 1.0).max(0.0),
        }
    }

    fn key(&mut self, vk: u16, down: bool) {
        self.keys_down.retain(|k| *k != vk);
        if down {
            self.keys_down.push(vk);
        }
        let flags = self.flags();
        post(unsafe { CGEventCreateKeyboardEvent(null(), vk, down) }, |e| unsafe {
            set_modifiers(e, flags);
        });
    }
}

impl InputSink for Injector {
    fn inject(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Pointer { x, y, action, pointer_id } => {
                let phase = match action {
                    PointerAction::Down => TouchPhase::Down,
                    PointerAction::Move => TouchPhase::Move,
                    PointerAction::Up => TouchPhase::Up,
                    PointerAction::Cancel => TouchPhase::Cancel,
                };
                if let Some(a) = self.tracker.handle(pointer_id, phase, x, y) {
                    self.mouse(a);
                }
            }
            InputEvent::Scroll { delta_x, delta_y } => {
                let px = |d: f32| (d * PIXELS_PER_NOTCH).round() as i32;
                let (dx, dy) = (px(delta_x), px(delta_y));
                if (dx, dy) != (0, 0) {
                    post(unsafe { CGEventCreateScrollWheelEvent2(null(), 0, 2, dy, dx, 0) }, |_| {});
                }
            }
            InputEvent::SecondaryClick { x, y } => self.right_click(x, y),
            InputEvent::Key { key_code, pressed } => {
                if let Some(vk) = android_to_macos_vk(key_code) {
                    self.key(vk, pressed);
                }
            }
        }
    }
}

/// Never leave a button or key stuck when the phone disappears.
impl Drop for Injector {
    fn drop(&mut self) {
        if let Some(a) = self.tracker.release() {
            self.mouse(a);
        }
        for vk in std::mem::take(&mut self.keys_down) {
            self.key(vk, false);
        }
    }
}
