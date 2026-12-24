//! The phone app's user interface, drawn entirely in software.
//!
//! Everything here is platform-neutral: the Android app only uploads the
//! finished picture and forwards touches, so screens can be rendered and
//! tested on any machine.

#![forbid(unsafe_code)]

mod canvas;
mod font;

pub use canvas::{rgb, Align, Canvas, Color, Rect};
pub use font::Font;

use canvas::wrap;

pub const CODE_LEN: usize = 6;

const BACKGROUND: Color = rgb(0x0f172a);
const PANEL: Color = rgb(0x1e293b);
const PRESSED: Color = rgb(0x334155);
const BORDER: Color = rgb(0x475569);
const TEXT: Color = rgb(0xf1f5f9);
const MUTED: Color = rgb(0x94a3b8);
const ACCENT: Color = rgb(0x2563eb);
const ACCENT_PRESSED: Color = rgb(0x1d4ed8);
const ACCENT_TEXT: Color = rgb(0x93c5fd);
const DANGER: Color = rgb(0xdc2626);
const ERROR_TEXT: Color = rgb(0xfca5a5);

/// Layout is designed on this landscape grid and scaled to the real screen.
const GRID: (f32, f32) = (960.0, 440.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Digit(u8),
    Backspace,
    Connect,
    Resume,
    Disconnect,
}

/// What the app must do in response to a tap or key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Connect { code: String },
    Disconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Connect,
    Connecting,
    /// Video covers the screen; `menu` shows the disconnect dialog.
    Streaming { menu: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down,
    Move,
    Up,
    Cancel,
}

pub struct Ui {
    pub screen: Screen,
    code: String,
    message: String,
    is_error: bool,
    pressed: Option<Button>,
    hint: bool,
    size: (f32, f32),
    dirty: bool,
}

struct Layout {
    scale: f32,
    dx: f32,
    dy: f32,
}

impl Layout {
    fn new((w, h): (f32, f32)) -> Self {
        let scale = (w / GRID.0).min(h / GRID.1);
        Self { scale, dx: (w - GRID.0 * scale) / 2.0, dy: (h - GRID.1 * scale) / 2.0 }
    }
    fn rect(&self, r: Rect) -> Rect {
        Rect::new(
            self.dx + r.x * self.scale,
            self.dy + r.y * self.scale,
            r.w * self.scale,
            r.h * self.scale,
        )
    }
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dx + x * self.scale, self.dy + y * self.scale)
    }
}

const CONNECT: Rect = Rect::new(56.0, 270.0, 408.0, 60.0);
const MENU: Rect = Rect::new(260.0, 120.0, 440.0, 200.0);
const DISCONNECT: Rect = Rect::new(284.0, 236.0, 188.0, 60.0);
const RESUME: Rect = Rect::new(488.0, 236.0, 188.0, 60.0);

fn code_box(i: usize) -> Rect {
    Rect::new(56.0 + i as f32 * 69.6, 176.0, 60.0, 72.0)
}

fn keypad() -> impl Iterator<Item = (Button, Rect)> {
    use Button::{Backspace, Digit};
    [
        (Digit(1), 0, 0), (Digit(2), 1, 0), (Digit(3), 2, 0),
        (Digit(4), 0, 1), (Digit(5), 1, 1), (Digit(6), 2, 1),
        (Digit(7), 0, 2), (Digit(8), 1, 2), (Digit(9), 2, 2),
        (Digit(0), 1, 3), (Backspace, 2, 3),
    ]
    .into_iter()
    .map(|(b, col, row)| {
        (b, Rect::new(552.0 + col as f32 * 120.0, 36.0 + row as f32 * 94.0, 108.0, 82.0))
    })
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        Self {
            screen: Screen::Connect,
            code: String::new(),
            message: "Plug in the USB cable and open SideScreen on the Mac.".into(),
            is_error: false,
            pressed: None,
            hint: false,
            size: (1.0, 1.0),
            dirty: true,
        }
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.size = (width as f32, height as f32);
        self.dirty = true;
    }

    /// True once after anything visible changed.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Does anything need to be drawn on top of the video?
    pub fn has_overlay(&self) -> bool {
        self.hint || self.screen == Screen::Streaming { menu: true }
    }

    /// Back to the connect screen, showing why.
    pub fn show_connect(&mut self, message: &str, is_error: bool) {
        self.screen = Screen::Connect;
        self.message = message.into();
        self.is_error = is_error;
        self.hint = false;
        self.pressed = None;
        self.dirty = true;
    }

    pub fn show_streaming(&mut self) {
        self.screen = Screen::Streaming { menu: false };
        self.hint = true;
        self.pressed = None;
        self.dirty = true;
    }

    pub fn hide_hint(&mut self) {
        self.dirty |= self.hint;
        self.hint = false;
    }

    /// The Back key. Returns false if the app should close instead.
    pub fn back(&mut self) -> bool {
        match self.screen {
            Screen::Streaming { menu } => {
                self.screen = Screen::Streaming { menu: !menu };
                self.hint = false;
                self.dirty = true;
                true
            }
            Screen::Connecting => true,
            Screen::Connect => false,
        }
    }

    fn button_at(&self, x: f32, y: f32) -> Option<Button> {
        let l = Layout::new(self.size);
        let hit = |r: Rect| l.rect(r).contains(x, y);
        match self.screen {
            Screen::Connect => keypad()
                .find(|(_, r)| hit(*r))
                .map(|(b, _)| b)
                .or_else(|| (hit(CONNECT) && self.code.len() == CODE_LEN).then_some(Button::Connect)),
            Screen::Streaming { menu: true } => [(Button::Disconnect, DISCONNECT), (Button::Resume, RESUME)]
                .into_iter()
                .find(|(_, r)| hit(*r))
                .map(|(b, _)| b),
            _ => None,
        }
    }

    /// Handle a touch on the app's own controls. Buttons act on release, and
    /// only if the finger is still on them.
    pub fn touch(&mut self, phase: Touch, x: f32, y: f32) -> Option<Action> {
        let over = self.button_at(x, y);
        match phase {
            Touch::Down => {
                self.pressed = over;
                self.dirty = true;
                None
            }
            Touch::Move => {
                if self.pressed.is_some() && over != self.pressed {
                    self.pressed = None;
                    self.dirty = true;
                }
                None
            }
            Touch::Cancel => {
                self.pressed = None;
                self.dirty = true;
                None
            }
            Touch::Up => {
                self.dirty = true;
                let button = self.pressed.take()?;
                (over == Some(button)).then(|| self.press(button)).flatten()
            }
        }
    }

    /// Activate a control (also used for hardware keyboards).
    pub fn press(&mut self, button: Button) -> Option<Action> {
        self.dirty = true;
        match (button, &self.screen) {
            (Button::Digit(d), Screen::Connect) if self.code.len() < CODE_LEN => {
                self.code.push(char::from(b'0' + d));
                self.is_error = false;
                None
            }
            (Button::Backspace, Screen::Connect) => {
                self.code.pop();
                None
            }
            (Button::Connect, Screen::Connect) if self.code.len() == CODE_LEN => {
                self.screen = Screen::Connecting;
                Some(Action::Connect { code: std::mem::take(&mut self.code) })
            }
            (Button::Resume, Screen::Streaming { .. }) => {
                self.screen = Screen::Streaming { menu: false };
                None
            }
            (Button::Disconnect, Screen::Streaming { .. }) => Some(Action::Disconnect),
            _ => None,
        }
    }

    pub fn draw(&self, c: &mut Canvas, font: &mut Font) {
        let l = Layout::new(self.size);
        match self.screen {
            Screen::Connect | Screen::Connecting => {
                c.clear(BACKGROUND);
                self.draw_connect(c, font, &l);
            }
            Screen::Streaming { menu } => {
                c.clear(BACKGROUND.alpha(0));
                if menu {
                    self.draw_menu(c, font, &l);
                } else if self.hint {
                    draw_hint(c, font, &l);
                }
            }
        }
    }

    fn draw_connect(&self, c: &mut Canvas, font: &mut Font, l: &Layout) {
        let connecting = self.screen == Screen::Connecting;
        label(c, font, l, "SideScreen", 56.0, 76.0, 38.0, Align::Left, TEXT);
        label(c, font, l, "Your Mac's screen, over USB", 56.0, 106.0, 19.0, Align::Left, MUTED);
        label(c, font, l, "Enter the code shown on the Mac", 56.0, 158.0, 19.0, Align::Left, TEXT);

        let digits: Vec<char> = self.code.chars().collect();
        for i in 0..CODE_LEN {
            let r = l.rect(code_box(i));
            c.round_rect(r, 10.0 * l.scale, PANEL);
            let next = i == digits.len() && !connecting;
            let (width, color) = if next { (2.5, ACCENT_TEXT) } else { (1.5, BORDER) };
            c.round_rect_outline(r, 10.0 * l.scale, width * l.scale, color);
            if let Some(d) = digits.get(i) {
                centered(c, font, l, &d.to_string(), code_box(i), 36.0, TEXT);
            }
        }

        let ready = digits.len() == CODE_LEN && !connecting;
        let fill = match (ready, self.pressed == Some(Button::Connect)) {
            (true, true) => ACCENT_PRESSED,
            (true, false) => ACCENT,
            _ => PANEL,
        };
        c.round_rect(l.rect(CONNECT), 12.0 * l.scale, fill);
        let caption = if connecting { "Connecting..." } else { "Connect" };
        centered(c, font, l, caption, CONNECT, 22.0, if ready { TEXT } else { MUTED });

        if !connecting {
            let color = if self.is_error { ERROR_TEXT } else { MUTED };
            let size = 18.0 * l.scale;
            for (i, line) in wrap(font, &self.message, size, CONNECT.w * l.scale).iter().take(3).enumerate() {
                label(c, font, l, line, 56.0, 362.0 + i as f32 * 25.0, 18.0, Align::Left, color);
            }
        }

        for (button, r) in keypad() {
            let fill = if self.pressed == Some(button) { PRESSED } else { PANEL };
            c.round_rect(l.rect(r), 14.0 * l.scale, fill);
            match button {
                Button::Digit(d) => centered(c, font, l, &d.to_string(), r, 32.0, if connecting { MUTED } else { TEXT }),
                _ => draw_backspace(c, l, r, if connecting { MUTED } else { TEXT }),
            }
        }
    }

    fn draw_menu(&self, c: &mut Canvas, font: &mut Font, l: &Layout) {
        c.clear(rgb(0x000000).alpha(140));
        c.round_rect(l.rect(MENU), 18.0 * l.scale, BACKGROUND);
        c.round_rect_outline(l.rect(MENU), 18.0 * l.scale, 1.5 * l.scale, BORDER);
        label(c, font, l, "Disconnect from the Mac?", GRID.0 / 2.0, 186.0, 26.0, Align::Center, TEXT);
        for (button, r, caption, color) in [
            (Button::Disconnect, DISCONNECT, "Disconnect", DANGER),
            (Button::Resume, RESUME, "Keep using", PANEL),
        ] {
            let fill = if self.pressed == Some(button) { PRESSED } else { color };
            c.round_rect(l.rect(r), 12.0 * l.scale, fill);
            centered(c, font, l, caption, r, 21.0, TEXT);
        }
    }
}

fn draw_hint(c: &mut Canvas, font: &mut Font, l: &Layout) {
    let r = Rect::new(300.0, 372.0, 360.0, 44.0);
    c.round_rect(l.rect(r), 22.0 * l.scale, BACKGROUND.alpha(225));
    centered(c, font, l, "Go back to disconnect", r, 18.0, TEXT);
}

fn draw_backspace(c: &mut Canvas, l: &Layout, r: Rect, color: Color) {
    let (cx, cy) = r.center();
    let t = 2.6 * l.scale;
    let outline = [(-19.0, 0.0), (-8.0, -12.0), (17.0, -12.0), (17.0, 12.0), (-8.0, 12.0), (-19.0, 0.0)];
    for w in outline.windows(2) {
        c.line(l.point(cx + w[0].0, cy + w[0].1), l.point(cx + w[1].0, cy + w[1].1), t, color);
    }
    c.line(l.point(cx - 1.0, cy - 5.0), l.point(cx + 9.0, cy + 5.0), t, color);
    c.line(l.point(cx - 1.0, cy + 5.0), l.point(cx + 9.0, cy - 5.0), t, color);
}

#[allow(clippy::too_many_arguments)]
fn label(c: &mut Canvas, font: &mut Font, l: &Layout, text: &str, x: f32, y: f32, size: f32, align: Align, color: Color) {
    let (px, py) = l.point(x, y);
    c.text(font, text, px, py, size * l.scale, align, color);
}

/// Text centred in a grid rectangle, by cap height.
fn centered(c: &mut Canvas, font: &mut Font, l: &Layout, text: &str, r: Rect, size: f32, color: Color) {
    let (x, y) = r.center();
    label(c, font, l, text, x, y + size * 0.355, size, Align::Center, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> Ui {
        let mut u = Ui::new();
        u.resize(2400, 1080);
        u
    }

    fn tap(u: &mut Ui, r: Rect) -> Option<Action> {
        let (x, y) = Layout::new(u.size).rect(r).center();
        assert_eq!(u.touch(Touch::Down, x, y), None);
        u.touch(Touch::Up, x, y)
    }

    fn key(d: u8) -> Rect {
        keypad().find(|(b, _)| *b == Button::Digit(d)).unwrap().1
    }

    #[test]
    fn typing_a_code_and_connecting() {
        let mut u = ui();
        for d in [4, 8, 2, 9, 1] {
            tap(&mut u, key(d));
        }
        assert_eq!(tap(&mut u, CONNECT), None, "five digits are not enough");
        tap(&mut u, key(0));
        tap(&mut u, key(7)); // a seventh digit is ignored
        assert_eq!(tap(&mut u, CONNECT), Some(Action::Connect { code: "482910".into() }));
        assert_eq!(u.screen, Screen::Connecting);
        assert_eq!(tap(&mut u, key(1)), None);
    }

    #[test]
    fn backspace_removes_a_digit() {
        let mut u = ui();
        tap(&mut u, key(1));
        tap(&mut u, key(2));
        let bs = keypad().find(|(b, _)| *b == Button::Backspace).unwrap().1;
        tap(&mut u, bs);
        assert_eq!(u.code, "1");
    }

    #[test]
    fn sliding_off_a_button_cancels_it() {
        let mut u = ui();
        let (x, y) = Layout::new(u.size).rect(key(5)).center();
        u.touch(Touch::Down, x, y);
        u.touch(Touch::Move, 0.0, 0.0);
        u.touch(Touch::Up, x, y);
        assert_eq!(u.code, "");
    }

    #[test]
    fn back_opens_and_closes_the_menu() {
        let mut u = ui();
        assert!(!u.back(), "back on the first screen closes the app");
        u.show_streaming();
        assert!(u.has_overlay());
        assert!(u.back());
        assert_eq!(u.screen, Screen::Streaming { menu: true });
        assert_eq!(tap(&mut u, RESUME), None);
        assert!(!u.has_overlay());
        u.back();
        assert_eq!(tap(&mut u, DISCONNECT), Some(Action::Disconnect));
    }

    #[test]
    fn controls_stay_on_screen_and_do_not_overlap() {
        let mut all: Vec<Rect> = keypad().map(|(_, r)| r).collect();
        all.push(CONNECT);
        all.extend((0..CODE_LEN).map(code_box));
        for (i, a) in all.iter().enumerate() {
            assert!(a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= GRID.0 && a.y + a.h <= GRID.1);
            for b in &all[i + 1..] {
                let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }
}
