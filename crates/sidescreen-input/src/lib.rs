//! Coordinate transforms for touch and mouse input.
//!
//! The Android screen may have a different aspect ratio to the Mac display stream.
//! fit_viewport() computes the letterbox/pillarbox rectangle so touch coordinates
//! can be mapped correctly to the virtual display coordinate space.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InputError {
    #[error("viewport dimensions must be non-zero")]
    InvalidViewport,
    #[error("display dimensions must be non-zero")]
    InvalidDisplay,
}

/// A point in pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelPoint { pub x: u32, pub y: u32 }

/// Convert normalised coordinates (0.0–1.0) to pixel coordinates within a viewport.
/// Clamps out-of-range values.
pub fn normalized_to_pixels(nx: f32, ny: f32, vp_w: u32, vp_h: u32) -> Result<PixelPoint, InputError> {
    if vp_w == 0 || vp_h == 0 { return Err(InputError::InvalidViewport); }
    let x = ((nx.clamp(0.0, 1.0) * vp_w as f32) as u32).min(vp_w - 1);
    let y = ((ny.clamp(0.0, 1.0) * vp_h as f32) as u32).min(vp_h - 1);
    Ok(PixelPoint { x, y })
}

/// Compute the letterbox/pillarbox viewport rectangle when fitting a stream of
/// `stream_w × stream_h` into a display of `disp_w × disp_h`.
///
/// Returns `(offset_x, offset_y, render_w, render_h)`.
pub fn fit_viewport(stream_w: u32, stream_h: u32, disp_w: u32, disp_h: u32) -> Result<(u32, u32, u32, u32), InputError> {
    if stream_w == 0 || stream_h == 0 { return Err(InputError::InvalidDisplay); }
    if disp_w   == 0 || disp_h   == 0 { return Err(InputError::InvalidViewport); }

    let scale_x = disp_w  as f64 / stream_w as f64;
    let scale_y = disp_h  as f64 / stream_h as f64;
    let scale   = scale_x.min(scale_y);

    let render_w = (stream_w as f64 * scale).round() as u32;
    let render_h = (stream_h as f64 * scale).round() as u32;
    let offset_x = (disp_w.saturating_sub(render_w)) / 2;
    let offset_y = (disp_h.saturating_sub(render_h)) / 2;

    Ok((offset_x, offset_y, render_w, render_h))
}

/// Map a normalised touch coordinate from Android display space into
/// Mac virtual display space, accounting for letterboxing.
///
/// Returns `(norm_mac_x, norm_mac_y)` in 0.0–1.0 range.
pub fn touch_to_mac_normalized(
    touch_nx: f32, touch_ny: f32,
    stream_w: u32, stream_h: u32,
    disp_w: u32, disp_h: u32,
) -> Result<(f32, f32), InputError> {
    let (ox, oy, rw, rh) = fit_viewport(stream_w, stream_h, disp_w, disp_h)?;

    // Convert normalised Android coords → pixel coords within display
    let px = touch_nx * disp_w as f32;
    let py = touch_ny * disp_h as f32;

    // Check if inside the letterbox rectangle
    let in_x = px >= ox as f32 && px < (ox + rw) as f32;
    let in_y = py >= oy as f32 && py < (oy + rh) as f32;

    if !in_x || !in_y {
        // Outside video area — clamp to border
        let cx = px.clamp(ox as f32, (ox + rw - 1) as f32);
        let cy = py.clamp(oy as f32, (oy + rh - 1) as f32);
        let mx = (cx - ox as f32) / rw as f32;
        let my = (cy - oy as f32) / rh as f32;
        return Ok((mx.clamp(0.0, 1.0), my.clamp(0.0, 1.0)));
    }

    let mx = (px - ox as f32) / rw as f32;
    let my = (py - oy as f32) / rh as f32;
    Ok((mx.clamp(0.0, 1.0), my.clamp(0.0, 1.0)))
}

// ── Pointer → mouse translation ───────────────────────────────────────────

/// Touch phase as received from the client (mirrors protocol PointerAction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase { Down, Move, Up, Cancel }

/// A single mouse action to inject on the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseAction {
    /// Pointer moved with no button held.
    Move { x: f32, y: f32 },
    /// Left button pressed.
    Down { x: f32, y: f32 },
    /// Pointer moved while the left button is held (drag).
    Drag { x: f32, y: f32 },
    /// Left button released.
    Up { x: f32, y: f32 },
}

/// Turns a stream of multi-touch events into single-cursor mouse actions.
///
/// Only the first finger that touches down (the *primary* pointer) drives the
/// cursor. Extra fingers are ignored, so a second finger can never produce a
/// second, unbalanced mouse-down. Moves while the button is held become drags.
#[derive(Debug, Default)]
pub struct PointerTracker {
    primary: Option<u32>,
    last:    (f32, f32),
}

impl PointerTracker {
    pub fn new() -> Self { Self::default() }

    pub fn is_down(&self) -> bool { self.primary.is_some() }

    pub fn handle(&mut self, pointer_id: u32, phase: TouchPhase, x: f32, y: f32) -> Option<MouseAction> {
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        match (self.primary, phase) {
            (None, TouchPhase::Down) => {
                self.primary = Some(pointer_id);
                self.last = (x, y);
                Some(MouseAction::Down { x, y })
            }
            (None, TouchPhase::Move) => {
                // Hover (mouse / stylus without contact).
                self.last = (x, y);
                Some(MouseAction::Move { x, y })
            }
            (None, TouchPhase::Up | TouchPhase::Cancel) => None,
            (Some(p), TouchPhase::Move) if p == pointer_id => {
                self.last = (x, y);
                Some(MouseAction::Drag { x, y })
            }
            (Some(p), TouchPhase::Up) if p == pointer_id => {
                self.primary = None;
                self.last = (x, y);
                Some(MouseAction::Up { x, y })
            }
            (Some(_), TouchPhase::Cancel) => {
                // Cancel releases the button wherever it currently is.
                self.primary = None;
                let (lx, ly) = self.last;
                Some(MouseAction::Up { x: lx, y: ly })
            }
            _ => None, // secondary fingers
        }
    }

    /// Release any held button (e.g. on disconnect).
    pub fn release(&mut self) -> Option<MouseAction> {
        self.primary.take().map(|_| MouseAction::Up { x: self.last.0, y: self.last.1 })
    }
}

// ── Android KeyEvent → macOS virtual key code ─────────────────────────────

/// Map an Android `KeyEvent.KEYCODE_*` to a macOS `kVK_*` code (ANSI layout).
/// Returns `None` for keys with no mapping; callers must not post those.
pub fn android_to_macos_vk(android: u32) -> Option<u16> {
    Some(match android {
        // Digits 0–9
        7 => 0x1D, 8 => 0x12, 9 => 0x13, 10 => 0x14, 11 => 0x15,
        12 => 0x17, 13 => 0x16, 14 => 0x1A, 15 => 0x1C, 16 => 0x19,
        // Letters A–Z
        29 => 0x00, 30 => 0x0B, 31 => 0x08, 32 => 0x02, 33 => 0x0E,
        34 => 0x03, 35 => 0x05, 36 => 0x04, 37 => 0x22, 38 => 0x26,
        39 => 0x28, 40 => 0x25, 41 => 0x2E, 42 => 0x2D, 43 => 0x1F,
        44 => 0x23, 45 => 0x0C, 46 => 0x0F, 47 => 0x01, 48 => 0x11,
        49 => 0x20, 50 => 0x09, 51 => 0x0D, 52 => 0x07, 53 => 0x10,
        54 => 0x06,
        // Punctuation
        55 => 0x2B, // COMMA
        56 => 0x2F, // PERIOD
        68 => 0x32, // GRAVE
        69 => 0x1B, // MINUS
        70 => 0x18, // EQUALS
        71 => 0x21, // LEFT_BRACKET
        72 => 0x1E, // RIGHT_BRACKET
        73 => 0x2A, // BACKSLASH
        74 => 0x29, // SEMICOLON
        75 => 0x27, // APOSTROPHE
        76 => 0x2C, // SLASH
        // Editing / navigation
        61 => 0x30,  // TAB
        62 => 0x31,  // SPACE
        66 => 0x24,  // ENTER → Return
        67 => 0x33,  // DEL (backspace) → Delete
        112 => 0x75, // FORWARD_DEL → ForwardDelete
        111 => 0x35, // ESCAPE
        19 => 0x7E,  // DPAD_UP
        20 => 0x7D,  // DPAD_DOWN
        21 => 0x7B,  // DPAD_LEFT
        22 => 0x7C,  // DPAD_RIGHT
        122 => 0x73, // MOVE_HOME
        123 => 0x77, // MOVE_END
        92 => 0x74,  // PAGE_UP
        93 => 0x79,  // PAGE_DOWN
        // Modifiers
        59 => 0x38,  // SHIFT_LEFT
        60 => 0x3C,  // SHIFT_RIGHT
        57 => 0x3A,  // ALT_LEFT  → Option
        58 => 0x3D,  // ALT_RIGHT → RightOption
        113 => 0x3B, // CTRL_LEFT
        114 => 0x3E, // CTRL_RIGHT
        117 => 0x37, // META_LEFT  → Command
        118 => 0x36, // META_RIGHT → RightCommand
        115 => 0x39, // CAPS_LOCK
        // Function keys F1–F12
        131 => 0x7A, 132 => 0x78, 133 => 0x63, 134 => 0x76,
        135 => 0x60, 136 => 0x61, 137 => 0x62, 138 => 0x64,
        139 => 0x65, 140 => 0x6D, 141 => 0x67, 142 => 0x6F,
        _ => return None,
    })
}

// ── Slint key text → Android KeyEvent code ────────────────────────────────

/// Translate the `text` of a Slint `KeyEvent` into an Android key code plus
/// whether Shift must be held. Slint encodes special keys as private-use
/// characters (`Key.UpArrow` = U+F700 …) and control characters.
pub fn slint_key_to_android(text: &str) -> Option<(u32, bool)> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() { return None; }
    Some(match c {
        'a'..='z' => (29 + (c as u32 - 'a' as u32), false),
        'A'..='Z' => (29 + (c as u32 - 'A' as u32), true),
        '0'..='9' => (7 + (c as u32 - '0' as u32), false),
        ' '  => (62, false),
        '\n' | '\r' => (66, false),
        '\t' => (61, false),
        '\u{8}'  => (67, false),  // Backspace
        '\u{7f}' => (112, false), // Delete (forward)
        '\u{1b}' => (111, false), // Escape
        '\u{10}' => (59, false),  // Shift
        '\u{11}' => (113, false), // Control
        '\u{12}' => (57, false),  // Alt
        '\u{17}' => (117, false), // Meta
        '\u{F700}' => (19, false), // Up
        '\u{F701}' => (20, false), // Down
        '\u{F702}' => (21, false), // Left
        '\u{F703}' => (22, false), // Right
        '\u{F729}' => (122, false), // Home
        '\u{F72B}' => (123, false), // End
        '\u{F72C}' => (92, false),  // PageUp
        '\u{F72D}' => (93, false),  // PageDown
        ',' => (55, false), '<' => (55, true),
        '.' => (56, false), '>' => (56, true),
        '`' => (68, false), '~' => (68, true),
        '-' => (69, false), '_' => (69, true),
        '=' => (70, false), '+' => (70, true),
        '[' => (71, false), '{' => (71, true),
        ']' => (72, false), '}' => (72, true),
        '\\' => (73, false), '|' => (73, true),
        ';' => (74, false), ':' => (74, true),
        '\'' => (75, false), '"' => (75, true),
        '/' => (76, false), '?' => (76, true),
        '!' => (8, true), '@' => (9, true), '#' => (10, true), '$' => (11, true),
        '%' => (12, true), '^' => (13, true), '&' => (14, true), '*' => (15, true),
        '(' => (16, true), ')' => (7, true),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn center_maps() {
        assert_eq!(normalized_to_pixels(0.5, 0.5, 100, 200).unwrap(), PixelPoint { x: 50, y: 100 });
    }
    #[test]
    fn clamps_over_range() {
        let p = normalized_to_pixels(2.0, -1.0, 10, 20).unwrap();
        assert_eq!(p, PixelPoint { x: 9, y: 0 });
    }
    #[test]
    fn zero_viewport_errors() {
        assert_eq!(normalized_to_pixels(0.5, 0.5, 0, 100), Err(InputError::InvalidViewport));
    }
    #[test]
    fn fit_viewport_landscape_into_square() {
        // 1920×1080 stream into 1000×1000 display → pillarboxed
        let (ox, oy, rw, rh) = fit_viewport(1920, 1080, 1000, 1000).unwrap();
        assert_eq!(rw, 1000);
        assert_eq!(rh, 563);
        assert_eq!(ox, 0);
        assert_eq!(oy, 218); // (1000 - 563) / 2 = 218 (integer division)
    }
    #[test]
    fn fit_viewport_same_ratio() {
        let (ox, oy, rw, rh) = fit_viewport(1920, 1080, 1920, 1080).unwrap();
        assert_eq!((ox, oy, rw, rh), (0, 0, 1920, 1080));
    }
    #[test]
    fn touch_in_video_area() {
        // 16:9 stream into square screen — touch center of video
        let (mx, my) = touch_to_mac_normalized(0.5, 0.5, 1920, 1080, 1000, 1000).unwrap();
        assert!((mx - 0.5).abs() < 0.01);
        assert!((my - 0.5).abs() < 0.02);
    }

    #[test]
    fn tracker_tap_produces_down_up() {
        let mut t = PointerTracker::new();
        assert_eq!(t.handle(0, TouchPhase::Down, 0.1, 0.2), Some(MouseAction::Down { x: 0.1, y: 0.2 }));
        assert_eq!(t.handle(0, TouchPhase::Up, 0.1, 0.2), Some(MouseAction::Up { x: 0.1, y: 0.2 }));
        assert!(!t.is_down());
    }
    #[test]
    fn tracker_move_while_down_is_drag() {
        let mut t = PointerTracker::new();
        t.handle(3, TouchPhase::Down, 0.0, 0.0);
        assert_eq!(t.handle(3, TouchPhase::Move, 0.5, 0.5), Some(MouseAction::Drag { x: 0.5, y: 0.5 }));
    }
    #[test]
    fn tracker_ignores_second_finger() {
        let mut t = PointerTracker::new();
        t.handle(0, TouchPhase::Down, 0.0, 0.0);
        assert_eq!(t.handle(1, TouchPhase::Down, 0.9, 0.9), None);
        assert_eq!(t.handle(1, TouchPhase::Move, 0.8, 0.8), None);
        assert_eq!(t.handle(1, TouchPhase::Up, 0.8, 0.8), None);
        assert!(t.is_down());
    }
    #[test]
    fn tracker_cancel_releases_button() {
        let mut t = PointerTracker::new();
        t.handle(0, TouchPhase::Down, 0.2, 0.3);
        assert_eq!(t.handle(0, TouchPhase::Cancel, 0.0, 0.0), Some(MouseAction::Up { x: 0.2, y: 0.3 }));
        assert_eq!(t.release(), None);
    }
    #[test]
    fn tracker_hover_is_move() {
        let mut t = PointerTracker::new();
        assert_eq!(t.handle(0, TouchPhase::Move, 0.4, 0.4), Some(MouseAction::Move { x: 0.4, y: 0.4 }));
    }
    #[test]
    fn keymap_alt_is_option_and_meta_is_command() {
        assert_eq!(android_to_macos_vk(57), Some(0x3A));
        assert_eq!(android_to_macos_vk(117), Some(0x37));
        assert_eq!(android_to_macos_vk(66), Some(0x24));
        assert_eq!(android_to_macos_vk(9999), None);
    }
    #[test]
    fn slint_keys_map() {
        assert_eq!(slint_key_to_android("a"), Some((29, false)));
        assert_eq!(slint_key_to_android("Z"), Some((54, true)));
        assert_eq!(slint_key_to_android("0"), Some((7, false)));
        assert_eq!(slint_key_to_android("\n"), Some((66, false)));
        assert_eq!(slint_key_to_android("\u{F702}"), Some((21, false)));
        assert_eq!(slint_key_to_android("?"), Some((76, true)));
        assert_eq!(slint_key_to_android("ab"), None);
        assert_eq!(slint_key_to_android("é"), None);
        // Every produced key code must exist in the Mac key map.
        for c in (32u8..127).map(char::from) {
            if let Some((k, _)) = slint_key_to_android(&c.to_string()) {
                assert!(android_to_macos_vk(k).is_some(), "unmapped {c:?} -> {k}");
            }
        }
    }
}
