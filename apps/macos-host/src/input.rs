//! macOS input injection via CoreGraphics CGEvent.
//!
//! Requires Accessibility permission:
//!   System Settings → Privacy & Security → Accessibility → SideScreen ✓
//!
//! Touch → mouse translation lives in `sidescreen_input::PointerTracker`
//! (platform-neutral and unit-tested): only the primary finger drives the
//! cursor, moves while pressed become `LeftMouseDragged`, and Cancel always
//! releases the button.

use sidescreen_input::{android_to_macos_vk, MouseAction, PointerTracker, TouchPhase};
use sidescreen_protocol::{InputEvent, PointerAction};
use tracing::warn;

/// Per-session input state. Releases a held button when dropped so a
/// disconnect in the middle of a drag never leaves the mouse "stuck".
pub struct InputInjector {
    display_id: u32,
    tracker:    PointerTracker,
}

impl InputInjector {
    pub fn new(display_id: u32) -> Self {
        Self { display_id, tracker: PointerTracker::new() }
    }

    pub fn inject(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Pointer { x, y, action, pointer_id } => {
                let phase = match action {
                    PointerAction::Down   => TouchPhase::Down,
                    PointerAction::Move   => TouchPhase::Move,
                    PointerAction::Up     => TouchPhase::Up,
                    PointerAction::Cancel => TouchPhase::Cancel,
                };
                if let Some(a) = self.tracker.handle(*pointer_id, phase, *x, *y) {
                    self.post_mouse(a);
                }
            }
            InputEvent::Scroll { delta_x, delta_y } => {
                if let Err(e) = platform::scroll(*delta_x, *delta_y) {
                    warn!(error = %e, "Scroll injection failed — grant Accessibility permission");
                }
            }
            InputEvent::Key { key_code, pressed } => {
                // Unmapped keys are skipped instead of posting a bogus key code.
                if let Some(vk) = android_to_macos_vk(*key_code) {
                    if let Err(e) = platform::key(vk, *pressed) {
                        warn!(error = %e, "Key injection failed — grant Accessibility permission");
                    }
                }
            }
        }
    }

    fn post_mouse(&self, a: MouseAction) {
        if let Err(e) = platform::mouse(self.display_id, a) {
            warn!(error = %e, "Mouse injection failed — grant Accessibility permission");
        }
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        if let Some(a) = self.tracker.release() { self.post_mouse(a); }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::MouseAction;
    use anyhow::{bail, Result};
    use std::ffi::c_void;

    #[repr(C)] #[derive(Clone, Copy)] struct CGPoint { x: f64, y: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGSize  { width: f64, height: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGRect  { origin: CGPoint, size: CGSize }

    // CGEventType
    const CG_LEFT_MOUSE_DOWN:    u32 = 1;
    const CG_LEFT_MOUSE_UP:      u32 = 2;
    const CG_MOUSE_MOVED:        u32 = 5;
    const CG_LEFT_MOUSE_DRAGGED: u32 = 6;
    // CGMouseButton
    const CG_MOUSE_BUTTON_LEFT: u32 = 0;
    // CGEventTapLocation: kCGHIDEventTap
    const CG_HID_EVENT_TAP: u32 = 0;
    // CGScrollEventUnit: kCGScrollEventUnitPixel
    const CG_SCROLL_UNIT_PIXEL: u32 = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateMouseEvent(src: *const c_void, ev_type: u32, pos: CGPoint, btn: u32) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent2(
            src: *const c_void, unit: u32, wheel_count: u32, wheel1: i32, wheel2: i32, wheel3: i32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(src: *const c_void, vk: u16, down: bool) -> *mut c_void;
        fn CGEventPost(tap: u32, event: *mut c_void);
        fn CGDisplayBounds(display_id: u32) -> CGRect;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" { fn CFRelease(cf: *const c_void); }

    fn post(ev: *mut c_void, what: &str) -> Result<()> {
        if ev.is_null() { bail!("{what} returned null"); }
        unsafe { CGEventPost(CG_HID_EVENT_TAP, ev); CFRelease(ev); }
        Ok(())
    }

    pub fn mouse(display_id: u32, a: MouseAction) -> Result<()> {
        let b = unsafe { CGDisplayBounds(display_id) };
        let (ev_type, x, y) = match a {
            MouseAction::Move { x, y } => (CG_MOUSE_MOVED, x, y),
            MouseAction::Down { x, y } => (CG_LEFT_MOUSE_DOWN, x, y),
            MouseAction::Drag { x, y } => (CG_LEFT_MOUSE_DRAGGED, x, y),
            MouseAction::Up   { x, y } => (CG_LEFT_MOUSE_UP, x, y),
        };
        // Keep the point strictly inside the display so it is never routed
        // to a neighbouring screen.
        let pt = CGPoint {
            x: b.origin.x + f64::from(x) * (b.size.width  - 1.0).max(0.0),
            y: b.origin.y + f64::from(y) * (b.size.height - 1.0).max(0.0),
        };
        let ev = unsafe { CGEventCreateMouseEvent(std::ptr::null(), ev_type, pt, CG_MOUSE_BUTTON_LEFT) };
        post(ev, "CGEventCreateMouseEvent")
    }

    /// `delta_*` are in Android scroll-axis units (≈ one notch = 1.0).
    /// Positive Android VSCROLL = scroll up = positive macOS wheel1.
    pub fn scroll(delta_x: f32, delta_y: f32) -> Result<()> {
        const PIXELS_PER_NOTCH: f32 = 40.0;
        let dy = (delta_y * PIXELS_PER_NOTCH).round() as i32;
        let dx = (delta_x * PIXELS_PER_NOTCH).round() as i32;
        if dx == 0 && dy == 0 { return Ok(()); }
        let ev = unsafe {
            CGEventCreateScrollWheelEvent2(std::ptr::null(), CG_SCROLL_UNIT_PIXEL, 2, dy, dx, 0)
        };
        post(ev, "CGEventCreateScrollWheelEvent2")
    }

    pub fn key(vk: u16, pressed: bool) -> Result<()> {
        let ev = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), vk, pressed) };
        post(ev, "CGEventCreateKeyboardEvent")
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::MouseAction;
    use anyhow::Result;
    pub fn mouse(_: u32, _: MouseAction) -> Result<()> { Ok(()) }
    pub fn scroll(_: f32, _: f32) -> Result<()> { Ok(()) }
    pub fn key(_: u16, _: bool) -> Result<()> { Ok(()) }
}
