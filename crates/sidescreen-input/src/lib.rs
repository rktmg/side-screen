//! Coordinate transforms for touch and mouse input.
//!
//! The Android screen may have a different aspect ratio to the Mac display stream.
//! fit_viewport() computes the letterbox/pillarbox rectangle so touch coordinates
//! can be mapped correctly to the virtual display coordinate space.

use std::fmt;

mod gesture;
pub use gesture::{Gesture, Gestures};

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    InvalidViewport,
    InvalidDisplay,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidViewport => "viewport dimensions must be non-zero",
            Self::InvalidDisplay => "display dimensions must be non-zero",
        })
    }
}

impl std::error::Error for InputError {}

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

/// Where a picture goes on a screen, and which part of it is seen there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// On the screen, in pixels.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// The visible part of the picture: left, top, right, bottom in 0.0–1.0.
    pub part: [f32; 4],
}

impl Placement {
    /// `fill`: cover the whole screen and cut off what does not fit. Otherwise
    /// all of the picture is seen, with bars beside it.
    pub fn new(fill: bool, stream_w: u32, stream_h: u32, disp_w: u32, disp_h: u32) -> Result<Self, InputError> {
        let (x, y, w, h) = fit_viewport(stream_w, stream_h, disp_w, disp_h)?;
        if !fill {
            return Ok(Self { x: x as f32, y: y as f32, w: w as f32, h: h as f32, part: [0.0, 0.0, 1.0, 1.0] });
        }
        let (scale_x, scale_y) = (f64::from(disp_w) / f64::from(stream_w), f64::from(disp_h) / f64::from(stream_h));
        let scale = scale_x.max(scale_y);
        // How much of the picture is lost on either side.
        let (dx, dy) = (((1.0 - scale_x / scale) / 2.0) as f32, ((1.0 - scale_y / scale) / 2.0) as f32);
        Ok(Self { x: 0.0, y: 0.0, w: disp_w as f32, h: disp_h as f32, part: [dx, dy, 1.0 - dx, 1.0 - dy] })
    }

    /// The picture at this place and size on a screen; what lies outside the
    /// screen is cut off.
    fn clipped(x: f64, y: f64, w: f64, h: f64, disp_w: u32, disp_h: u32) -> Self {
        let (left, top) = (x.max(0.0), y.max(0.0));
        let (right, bottom) = ((x + w).min(f64::from(disp_w)), (y + h).min(f64::from(disp_h)));
        let part = [(left - x) / w, (top - y) / h, (right - x) / w, (bottom - y) / h].map(|v| v as f32);
        Self { x: left as f32, y: top as f32, w: (right - left) as f32, h: (bottom - top) as f32, part }
    }

    /// Where `position` percent from the middle puts something of `size` in
    /// `room`: -100 at the start, 100 at the end.
    fn offset(room: u32, size: f64, position: i16) -> f64 {
        ((f64::from(room) - size) / 2.0 * (1.0 + f64::from(position.clamp(-100, 100)) / 100.0)).floor()
    }

    /// One pixel of the picture on one pixel of the screen, in the middle.
    pub fn one_to_one(stream_w: u32, stream_h: u32, disp_w: u32, disp_h: u32) -> Result<Self, InputError> {
        fit_viewport(stream_w, stream_h, disp_w, disp_h)?; // no empty sizes
        let (w, h) = (f64::from(stream_w), f64::from(stream_h));
        Ok(Self::clipped(Self::offset(disp_w, w, 0), Self::offset(disp_h, h, 0), w, h, disp_w, disp_h))
    }

    /// `zoom` percent of the size that fits, or of the whole screen if the
    /// picture may be `stretch`ed; moved by `across` and `down`, see
    /// [`offset`](Self::offset).
    pub fn custom(
        (zoom, across, down, stretch): (u16, i16, i16, bool),
        stream_w: u32, stream_h: u32, disp_w: u32, disp_h: u32,
    ) -> Result<Self, InputError> {
        let (_, _, fit_w, fit_h) = fit_viewport(stream_w, stream_h, disp_w, disp_h)?;
        let (base_w, base_h) = if stretch { (disp_w, disp_h) } else { (fit_w, fit_h) };
        let zoom = f64::from(zoom.clamp(25, 400)) / 100.0;
        let (w, h) = ((f64::from(base_w) * zoom).max(1.0), (f64::from(base_h) * zoom).max(1.0));
        Ok(Self::clipped(Self::offset(disp_w, w, across), Self::offset(disp_h, h, down), w, h, disp_w, disp_h))
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// The place in the whole picture (0.0–1.0) that is seen at this pixel. A
    /// pixel beside the picture counts as its nearest visible edge.
    pub fn to_picture(&self, x: f32, y: f32) -> (f32, f32) {
        let [left, top, right, bottom] = self.part;
        let along = |v: f32, start: f32, size: f32, a: f32, b: f32| a + ((v - start) / size).clamp(0.0, 1.0) * (b - a);
        (along(x, self.x, self.w, left, right), along(y, self.y, self.h, top, bottom))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn near((ax, ay): (f32, f32), (bx, by): (f32, f32)) -> bool {
        (ax - bx).abs() < 0.001 && (ay - by).abs() < 0.001
    }

    #[test]
    fn fit_shows_everything_and_maps_as_before() {
        for (w, h) in [(2400, 1080), (1080, 2400), (1920, 1080), (1000, 1000)] {
            let p = Placement::new(false, 1920, 1080, w, h).unwrap();
            assert_eq!(p.part, [0.0, 0.0, 1.0, 1.0]);
            for (nx, ny) in [(0.0, 0.0), (0.3, 0.45), (0.5, 0.5), (0.9, 0.52)] {
                let old = touch_to_mac_normalized(nx, ny, 1920, 1080, w, h).unwrap();
                let new = p.to_picture(nx * w as f32, ny * h as f32);
                assert!(near(old, new), "{old:?} {new:?} on {w}x{h}");
            }
            assert_eq!(p.to_picture(-50.0, 99_999.0), (0.0, 1.0));
        }
    }

    #[test]
    fn fill_covers_the_screen_and_cuts_off_equal_edges() {
        // 20:9 cuts off above and below, upright at the sides, 16:9 nothing.
        for ((w, h), sides, ends) in [((2400, 1080), 0.0, 0.1), ((1080, 2400), 0.373_437, 0.0), ((1920, 1080), 0.0, 0.0)] {
            let p = Placement::new(true, 1920, 1080, w, h).unwrap();
            assert_eq!((p.x, p.y, p.w, p.h), (0.0, 0.0, w as f32, h as f32));
            assert!(near((p.part[0], p.part[1]), (sides, ends)) && near((p.part[2], p.part[3]), (1.0 - sides, 1.0 - ends)), "{p:?}");
            // Not stretched: a pixel of the picture is a square on the screen.
            let (across, down) = (p.w / ((p.part[2] - p.part[0]) * 1920.0), p.h / ((p.part[3] - p.part[1]) * 1080.0));
            assert!((across / down - 1.0).abs() < 0.001, "{across} {down}");
        }
    }

    #[test]
    fn a_touch_hits_what_is_seen_under_the_finger() {
        let p = Placement::new(true, 1920, 1080, 2400, 1080).unwrap();
        assert!(near(p.to_picture(1200.0, 540.0), (0.5, 0.5)));
        assert!(near(p.to_picture(0.0, 0.0), (0.0, 0.1)), "the cut-off edge cannot be touched");
        assert!(near(p.to_picture(2400.0, 1080.0), (1.0, 0.9)));
        assert!(near(p.to_picture(600.0, 270.0), (0.25, 0.3)));
        let p = Placement::new(true, 1080, 1920, 2400, 1080).unwrap();
        assert!(near(p.to_picture(1200.0, 0.0), (0.5, 0.5 - 1080.0 / (1920.0 * 2400.0 / 1080.0) / 2.0)));
        assert!(p.contains(0.0, 0.0) && p.contains(2399.9, 1079.9) && !p.contains(2400.0, 0.0));
        for fill in [false, true] {
            assert_eq!(Placement::new(fill, 0, 1, 1, 1), Err(InputError::InvalidDisplay));
            assert_eq!(Placement::new(fill, 1, 1, 1, 0), Err(InputError::InvalidViewport));
        }
    }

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
}

#[cfg(test)]
mod arrange_tests {
    use super::*;

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 0.002 && (a.1 - b.1).abs() < 0.002
    }

    #[test]
    fn one_to_one_shows_the_middle_of_a_large_picture_and_all_of_a_small_one() {
        let large = Placement::one_to_one(2560, 1440, 1280, 720).unwrap();
        assert_eq!((large.x, large.y, large.w, large.h, large.part), (0.0, 0.0, 1280.0, 720.0, [0.25, 0.25, 0.75, 0.75]));
        assert!(close(large.to_picture(0.0, 0.0), (0.25, 0.25)));
        let small = Placement::one_to_one(640, 360, 1280, 720).unwrap();
        assert_eq!((small.x, small.y, small.w, small.h, small.part), (320.0, 180.0, 640.0, 360.0, [0.0, 0.0, 1.0, 1.0]));
        assert!(close(small.to_picture(640.0, 360.0), (0.5, 0.5)));
        assert!(!small.contains(10.0, 10.0));
        assert!(Placement::one_to_one(0, 1, 1, 1).is_err());
    }

    #[test]
    fn a_custom_picture_is_touched_where_it_is_seen() {
        let at = |zoom, across, down, stretch| Placement::custom((zoom, across, down, stretch), 1600, 900, 1000, 1000).unwrap();
        // As Fit.
        assert_eq!(at(100, 0, 0, false), Placement::new(false, 1600, 900, 1000, 1000).unwrap());
        // Moved to the bottom: the finger in the middle of it is the middle.
        let low = at(100, 0, 100, false);
        assert_eq!((low.y + low.h).round(), 1000.0);
        assert!(close(low.to_picture(500.0, low.y + low.h / 2.0), (0.5, 0.5)));
        // Twice as large and all to the right: its right half is seen.
        let right = at(200, 100, 0, false);
        assert!(close((right.part[0], right.part[2]), (0.5, 1.0)));
        assert!(close(right.to_picture(1000.0, 500.0), (1.0, 0.5)));
        // Stretched: every corner of the screen is a corner of the picture.
        let all = at(100, 0, 0, true);
        assert!(close(all.to_picture(0.0, 0.0), (0.0, 0.0)) && close(all.to_picture(1000.0, 1000.0), (1.0, 1.0)));
    }

    #[test]
    fn no_choice_moves_the_picture_off_the_screen() {
        for zoom in [0, 25, 100, 400, u16::MAX] {
            for across in [i16::MIN, -100, 0, 100, i16::MAX] {
                for stretch in [false, true] {
                    for screen in [(1080, 2340), (2340, 1080), (320, 240)] {
                        let p = Placement::custom((zoom, across, across, stretch), 1920, 1080, screen.0, screen.1).unwrap();
                        assert!(p.w >= 1.0 && p.h >= 1.0, "{p:?}");
                        assert!(p.x >= 0.0 && p.y >= 0.0 && p.x + p.w <= screen.0 as f32 + 0.5 && p.y + p.h <= screen.1 as f32 + 0.5);
                        assert!(p.part[0] < p.part[2] && p.part[1] < p.part[3] && p.part.iter().all(|v| (-0.001..=1.001).contains(v)));
                    }
                }
            }
        }
    }
}
