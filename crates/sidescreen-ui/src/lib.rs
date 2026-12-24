//! The phone app's user interface, drawn entirely in software.
//!
//! Everything here is platform-neutral: the Android app only uploads the
//! finished picture and forwards touches, so screens can be rendered and
//! tested on any machine.
//!
//! This file holds the state and what touches and keys do; `layout` decides
//! where things go and `draw` paints them.

#![forbid(unsafe_code)]

mod canvas;
mod draw;
mod font;
mod layout;

pub use canvas::{rgb, Align, Canvas, Color, Rect};
pub use font::Font;
pub use layout::Metrics;

use layout::{Area, CardLayout, ConnectLayout, StreamLayout};
use std::time::{Duration, Instant};

pub const CODE_LEN: usize = 6;

const START_MESSAGE: &str = "Plug in the USB cable and open SideScreen on the Mac.";

/// How long the name of the Mac stays on top of the video.
const HINT_TIME: Duration = Duration::from_secs(4);
/// Without a picture for this long, say what may be wrong.
const PICTURE_LATE: Duration = Duration::from_secs(8);
/// One step of the progress dots. Slow on purpose: every step is a redraw.
const DOTS_STEP: Duration = Duration::from_millis(400);
/// A quick tap stays visible this long.
const FLASH_TIME: Duration = Duration::from_millis(100);
/// Holding backspace down deletes on.
const REPEAT_AFTER: Duration = Duration::from_millis(500);
const REPEAT_EVERY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Digit(u8),
    Backspace,
    Connect,
    /// Stop connecting or reconnecting.
    Cancel,
    /// Open the menu while streaming.
    Menu,
    Resume,
    Disconnect,
}

/// What the app must do in response to a tap or key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Connect { code: String },
    /// Stop the current attempt to connect or reconnect.
    Cancel,
    Disconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Connect,
    Connecting,
    /// A connection that worked broke; the app is trying to get it back.
    Reconnecting,
    /// Video covers the screen; `menu` shows the disconnect dialog.
    Streaming { menu: bool },
}

/// Why the connect screen is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    /// Something to fix first. The code typed so far is kept.
    Error,
    /// The code itself is wrong and must be typed again.
    WrongCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down,
    Move,
    Up,
    Cancel,
}

/// Moving the highlight with a keyboard, remote control or game pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
    Next,
}

/// Something a screen reader can read out.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub label: String,
    pub rect: Rect,
}

pub struct Ui {
    pub screen: Screen,
    code: String,
    message: String,
    tone: Tone,
    pressed: Option<Button>,
    /// When `pressed` began, and how often it has repeated.
    pressed_at: Option<Instant>,
    repeats: u32,
    /// A tap that ended just now, and until when to show it.
    flash: Option<(Button, Option<Instant>)>,
    focus: Option<Button>,
    host: String,
    /// Where the video is on screen, and its own size.
    video: Option<(Rect, (u32, u32))>,
    picture: bool,
    hint: bool,
    /// When the current screen appeared; set by the first `tick`.
    since: Option<Instant>,
    late: bool,
    dots: u32,
    size: (f32, f32),
    metrics: Metrics,
    dirty: bool,
    announcement: Option<String>,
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
            message: START_MESSAGE.into(),
            tone: Tone::Info,
            pressed: None,
            pressed_at: None,
            repeats: 0,
            flash: None,
            focus: None,
            host: String::new(),
            video: None,
            picture: false,
            hint: false,
            since: None,
            late: false,
            dots: 0,
            size: (1.0, 1.0),
            metrics: Metrics::default(),
            dirty: true,
            announcement: None,
        }
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.size = (width as f32, height as f32);
        self.pressed = None; // the finger is over something else now
        self.dirty = true;
    }

    pub fn set_metrics(&mut self, metrics: Metrics) {
        if metrics != self.metrics {
            self.metrics = metrics;
            self.dirty = true;
        }
    }

    /// True once after anything visible changed.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// What a screen reader should say now, once.
    pub fn take_announcement(&mut self) -> Option<String> {
        self.announcement.take()
    }

    // ── What the connection does ──────────────────────────────────────────

    fn go_to(&mut self, screen: Screen) {
        self.screen = screen;
        self.pressed = None;
        self.focus = None;
        self.hint = false;
        self.since = None;
        self.late = false;
        self.dots = 0;
        self.dirty = true;
    }

    /// Back to the connect screen, showing why.
    pub fn show_connect(&mut self, message: &str, tone: Tone) {
        self.go_to(Screen::Connect);
        self.message = message.into();
        self.tone = tone;
        self.video = None;
        self.picture = false;
        if tone == Tone::WrongCode {
            self.code.clear();
        }
        self.announcement = Some(message.into());
    }

    /// Paired. The picture follows, see [`show_picture`](Self::show_picture).
    pub fn show_connected(&mut self, host: &str) {
        self.go_to(Screen::Streaming { menu: false });
        self.host = host.into();
        self.code.clear();
        self.video = None;
        self.picture = false;
        self.announcement = Some(format!("Connected to {host}"));
    }

    pub fn show_reconnecting(&mut self) {
        if self.screen != Screen::Reconnecting {
            self.go_to(Screen::Reconnecting);
            self.video = None;
            self.picture = false;
            self.announcement = Some("Connection lost. Reconnecting.".into());
        }
    }

    /// Where the video is drawn, and the size of the picture itself.
    pub fn set_video(&mut self, video: Option<(Rect, (u32, u32))>) {
        if self.video != video {
            self.video = video;
            self.dirty = true;
        }
    }

    /// The first picture arrived.
    pub fn show_picture(&mut self) {
        if !self.picture && matches!(self.screen, Screen::Streaming { .. }) {
            self.picture = true;
            self.hint = true;
            self.since = None;
            self.late = false;
            self.pressed = None;
            self.dirty = true;
        }
    }

    /// Do touches and keys belong to the Mac now, not to a dialog?
    pub fn controls_mac(&self) -> bool {
        self.picture && self.screen == Screen::Streaming { menu: false }
    }

    // ── Time ──────────────────────────────────────────────────────────────

    /// Progress everything that depends on time. Returns when to call again.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut wait_until = |t: Instant| next = Some(next.map_or(t, |n| n.min(t)));
        let since = *self.since.get_or_insert(now);

        let waiting = matches!(self.screen, Screen::Streaming { .. }) && !self.picture;
        if waiting || matches!(self.screen, Screen::Connecting | Screen::Reconnecting) {
            let step = (now.duration_since(since).as_millis() / DOTS_STEP.as_millis()) as u32;
            if step != self.dots {
                self.dots = step;
                self.dirty = true;
            }
            wait_until(since + DOTS_STEP * (step + 1));
        }
        if waiting && !self.late && now >= since + PICTURE_LATE {
            self.late = true;
            self.dirty = true;
            self.announcement = Some(self.waiting_text().into());
        }
        if self.hint {
            if now >= since + HINT_TIME {
                self.hint = false;
                self.dirty = true;
            } else {
                wait_until(since + HINT_TIME);
            }
        }

        match &mut self.flash {
            Some((_, Some(end))) if now >= *end => {
                self.flash = None;
                self.dirty = true;
            }
            Some((_, end)) => wait_until(*end.get_or_insert(now + FLASH_TIME)),
            None => {}
        }

        if self.pressed == Some(Button::Backspace) {
            let start = *self.pressed_at.get_or_insert(now);
            while !self.code.is_empty() && now >= start + REPEAT_AFTER + REPEAT_EVERY * self.repeats {
                self.repeats += 1;
                self.press(Button::Backspace);
            }
            if !self.code.is_empty() {
                wait_until(start + REPEAT_AFTER + REPEAT_EVERY * self.repeats);
            }
        }
        next
    }

    // ── Controls ──────────────────────────────────────────────────────────

    fn area(&self) -> Area {
        Area::new(self.size, &self.metrics)
    }

    /// The dialog on screen, if any: its layout and buttons.
    fn card(&self) -> Option<(CardLayout, &'static [Button])> {
        let (dots, lines, buttons): (_, _, &[Button]) = match self.screen {
            Screen::Reconnecting => (true, 3, &[Button::Cancel]),
            Screen::Streaming { menu: true } => (false, if self.metrics.font_scale > 1.1 { 3 } else { 2 }, &[Button::Disconnect, Button::Resume]),
            Screen::Streaming { menu: false } if !self.picture => (true, 3, &[Button::Disconnect]),
            _ => return None,
        };
        Some((CardLayout::new(&self.area(), dots, lines, buttons.len()), buttons))
    }

    /// What is beside the video. Nothing while a dialog covers it.
    fn stream_layout(&self) -> StreamLayout {
        match (&self.screen, self.video) {
            (Screen::Streaming { menu: false }, Some((video, _))) if self.picture => {
                StreamLayout::new(&self.area(), video)
            }
            _ => StreamLayout::Nothing,
        }
    }

    /// Everything that can be pressed now, in reading order.
    fn controls(&self) -> Vec<(Button, Rect)> {
        match self.screen {
            Screen::Connect => {
                let l = ConnectLayout::new(&self.area());
                let connect = (self.code.len() == CODE_LEN).then_some((Button::Connect, l.connect));
                l.keys.into_iter().chain(connect).collect()
            }
            Screen::Connecting => vec![(Button::Cancel, ConnectLayout::new(&self.area()).connect)],
            _ => match (self.card(), self.stream_layout()) {
                (Some((l, buttons)), _) => buttons.iter().copied().zip(l.buttons).collect(),
                (None, StreamLayout::Button(r) | StreamLayout::Panel { button: r, .. }) => vec![(Button::Menu, r)],
                (None, StreamLayout::Nothing) => Vec::new(),
            },
        }
    }

    /// The middle of a control, for tests that tap on a real screen.
    pub fn position_of(&self, button: Button) -> Option<(f32, f32)> {
        self.controls().into_iter().find(|(b, _)| *b == button).map(|(_, r)| r.center())
    }

    fn button_at(&self, x: f32, y: f32) -> Option<Button> {
        self.controls().into_iter().find(|(_, r)| r.contains(x, y)).map(|(b, _)| b)
    }

    /// Handle a touch on the app's own controls. Buttons act on release, and
    /// only if the finger is still on them.
    pub fn touch(&mut self, phase: Touch, x: f32, y: f32) -> Option<Action> {
        let over = self.button_at(x, y);
        match phase {
            Touch::Down => {
                self.pressed = over;
                self.pressed_at = None;
                self.repeats = 0;
                self.focus = None;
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
                if over != Some(button) || self.repeats > 0 {
                    return None;
                }
                self.flash = Some((button, None));
                self.press(button)
            }
        }
    }

    /// Activate a control (also used for hardware keyboards).
    pub fn press(&mut self, button: Button) -> Option<Action> {
        self.dirty = true;
        match (button, &self.screen) {
            (Button::Digit(d), Screen::Connect) if self.code.len() < CODE_LEN => {
                self.code.push(char::from(b'0' + d));
                // The earlier problem no longer matters once a new try begins.
                if self.tone != Tone::Info {
                    self.tone = Tone::Info;
                    self.message = START_MESSAGE.into();
                }
                self.announce_digits();
                None
            }
            (Button::Backspace, Screen::Connect) => {
                if self.code.pop().is_some() {
                    self.announce_digits();
                }
                None
            }
            (Button::Connect, Screen::Connect) if self.code.len() == CODE_LEN => {
                self.go_to(Screen::Connecting);
                self.announcement = Some("Connecting to the Mac".into());
                Some(Action::Connect { code: self.code.clone() })
            }
            (Button::Cancel, Screen::Connecting) => {
                self.show_connect("Cancelled.", Tone::Info);
                Some(Action::Cancel)
            }
            (Button::Cancel, Screen::Reconnecting) => {
                self.show_connect("Disconnected.", Tone::Info);
                Some(Action::Cancel)
            }
            (Button::Menu, Screen::Streaming { .. }) => {
                self.set_menu(true);
                None
            }
            (Button::Resume, Screen::Streaming { .. }) => {
                self.set_menu(false);
                None
            }
            (Button::Disconnect, Screen::Streaming { .. }) => Some(Action::Disconnect),
            _ => None,
        }
    }

    fn announce_digits(&mut self) {
        self.announcement = Some(format!("{} of {CODE_LEN} digits", self.code.len()));
    }

    fn set_menu(&mut self, menu: bool) {
        self.screen = Screen::Streaming { menu };
        self.pressed = None;
        self.focus = None;
        self.hint = false;
        self.dirty = true;
        self.announcement = Some(if menu { "Disconnect from the Mac?" } else { "Back to the picture" }.into());
    }

    /// The Back key.
    pub fn back(&mut self) -> Back {
        match self.screen {
            Screen::Streaming { menu } => {
                self.set_menu(!menu);
                Back::Handled(None)
            }
            Screen::Connecting | Screen::Reconnecting => Back::Handled(self.press(Button::Cancel)),
            Screen::Connect => Back::LeaveApp,
        }
    }

    /// Move the highlight, for phones and boxes used without touch.
    pub fn move_focus(&mut self, direction: Direction) {
        let controls = self.controls();
        let current = controls.iter().position(|(b, _)| Some(*b) == self.focus);
        let next = match (current, direction) {
            (None, _) => controls.first(),
            (Some(i), Direction::Next) => controls.get((i + 1) % controls.len()),
            (Some(i), _) => {
                let (x, y) = controls[i].1.center();
                let distance = |r: &Rect| {
                    let (dx, dy) = (r.center().0 - x, r.center().1 - y);
                    let (ahead, aside) = match direction {
                        Direction::Left => (-dx, dy),
                        Direction::Right => (dx, dy),
                        Direction::Up => (-dy, dx),
                        _ => (dy, dx),
                    };
                    (ahead > 1.0).then_some(ahead + 2.0 * aside.abs())
                };
                controls
                    .iter()
                    .filter_map(|c| Some((c, distance(&c.1)?)))
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(c, _)| c)
                    .or(controls.get(i))
            }
        };
        self.focus = next.map(|(b, _)| *b);
        self.dirty = true;
    }

    /// The Enter key: the highlighted control, or Connect.
    pub fn enter(&mut self) -> Option<Action> {
        let highlighted = self.focus.filter(|f| self.controls().iter().any(|(b, _)| b == f));
        self.press(highlighted.unwrap_or(Button::Connect))
    }

    // ── Screen readers ────────────────────────────────────────────────────

    /// What is on screen, in reading order.
    pub fn nodes(&self) -> Vec<Node> {
        let mut out = Vec::new();
        let mut add = |label: String, rect| out.push(Node { label, rect });
        match self.screen {
            Screen::Connect | Screen::Connecting => {
                let l = ConnectLayout::new(&self.area());
                add("SideScreen".into(), l.title);
                let (first, last) = (l.boxes[0], l.boxes[CODE_LEN - 1]);
                let boxes = Rect::new(first.x, first.y, last.x + last.w - first.x, first.h);
                add(format!("Code shown on the Mac, {} of {CODE_LEN} digits entered", self.code.len()), boxes);
                if self.screen == Screen::Connecting {
                    add("Cancel, button".into(), l.connect);
                    add("Connecting to the Mac".into(), l.message);
                    return out;
                }
                let ready = self.code.len() == CODE_LEN;
                add(if ready { "Connect, button" } else { "Connect, button, needs 6 digits" }.into(), l.connect);
                add(self.message.clone(), l.message);
                for (button, r) in l.keys {
                    add(button.spoken(), r);
                }
            }
            Screen::Reconnecting | Screen::Streaming { .. } => {
                if let Some((l, buttons)) = self.card() {
                    let (headline, body) = self.card_text(&self.host);
                    add(headline, l.headline);
                    add(body, l.body);
                    for (b, r) in buttons.iter().zip(l.buttons) {
                        add(b.spoken(), r);
                    }
                    return out;
                }
                match self.stream_layout() {
                    StreamLayout::Nothing => {}
                    StreamLayout::Button(r) => {
                        add(format!("Connected to {}. {}", self.host, Button::Menu.spoken()), r);
                    }
                    StreamLayout::Panel { state, button, .. } => {
                        add(format!("Connected to {}", self.host), state);
                        add(Button::Disconnect.spoken(), button);
                    }
                }
            }
        }
        out
    }

    fn waiting_text(&self) -> &'static str {
        if self.late {
            "No picture yet. Check that Screen Recording is allowed for SideScreen on the Mac."
        } else {
            "Waiting for the picture."
        }
    }

    /// Headline and text of the dialog on screen. `mac` names the computer.
    fn card_text(&self, mac: &str) -> (String, String) {
        match (&self.screen, self.video) {
            (Screen::Reconnecting, _) => (
                "Reconnecting".into(),
                format!("The connection to {mac} broke. Check the cable. SideScreen keeps trying for a minute."),
            ),
            (Screen::Streaming { menu: true }, Some((_, (w, h)))) => (
                "Disconnect from the Mac?".into(),
                format!("Connected to {mac} over USB, {w}×{h}."),
            ),
            (Screen::Streaming { menu: true }, None) => {
                ("Disconnect from the Mac?".into(), format!("Connected to {mac} over USB."))
            }
            _ => (format!("Connected to {mac}"), self.waiting_text().into()),
        }
    }
}

/// Result of the Back key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Back {
    /// Nothing to go back to: the system should close the app.
    LeaveApp,
    Handled(Option<Action>),
}

impl Button {
    fn spoken(self) -> String {
        match self {
            Button::Digit(d) => format!("{d}, button"),
            Button::Backspace => "Delete last digit, button".into(),
            Button::Connect => "Connect, button".into(),
            Button::Cancel => "Cancel, button".into(),
            Button::Menu => "Connection menu, button".into(),
            Button::Resume => "Keep using, button".into(),
            Button::Disconnect => "Disconnect, button".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use layout::TOUCH_TARGET;

    /// Everything `show_connect` is called with.
    pub(crate) const MESSAGES: [&str; 11] = [
        START_MESSAGE,
        "Can't reach the Mac. Check the cable, allow USB debugging on this phone, and open SideScreen on the Mac.",
        "The Mac did not answer. Open SideScreen on the Mac and try again.",
        "The Mac took too long to answer. Try again.",
        "Wrong code. Enter the 6 digits shown on the Mac.",
        "Too many wrong codes. Wait a few seconds and try again.",
        "Another device is already connected to this Mac.",
        "The Mac and phone apps have different versions. Update both.",
        "The connection to the Mac is gone. Check the cable, then enter the code again.",
        "The Mac shows a new code now. Enter it to connect again.",
        "Screen capture could not start (error -1000). Check the Screen Recording permission.",
    ];

    /// Windows from small phones to tablets, both ways up, also shared with
    /// another app, at several densities and text sizes, with a cut-out.
    pub(crate) fn screens() -> Vec<((f32, f32), Metrics)> {
        let mut out = Vec::new();
        for (a, b) in [(320.0, 480.0), (320.0, 568.0), (360.0, 640.0), (360.0, 780.0), (411.0, 731.0), (411.0, 914.0), (480.0, 1040.0), (600.0, 960.0), (800.0, 1280.0), (411.0, 420.0)] {
            for density in [1.0, 1.5, 2.0, 2.625, 3.5] {
                for font_scale in [0.85, 1.0, 1.3, 2.0] {
                    for cutout in [0.0, 32.0] {
                        let c = cutout * density;
                        out.push(((a * density, b * density), Metrics { density, font_scale, insets: [0.0, c, 0.0, 0.0] }));
                        out.push(((b * density, a * density), Metrics { density, font_scale, insets: [c, 0.0, 0.0, 0.0] }));
                    }
                }
            }
        }
        out
    }

    fn sized((w, h): (f32, f32), metrics: Metrics) -> Ui {
        let mut u = Ui::new();
        u.resize(w as usize, h as usize);
        u.set_metrics(metrics);
        u
    }

    fn ui() -> Ui {
        sized((2400.0, 1080.0), Metrics { density: 2.625, ..Metrics::default() })
    }

    fn tap(u: &mut Ui, b: Button) -> Option<Action> {
        let (x, y) = u.position_of(b).unwrap_or_else(|| panic!("{b:?} is not on screen"));
        assert_eq!(u.touch(Touch::Down, x, y), None);
        u.touch(Touch::Up, x, y)
    }

    fn type_code(u: &mut Ui, code: &str) {
        for d in code.bytes() {
            tap(u, Button::Digit(d - b'0'));
        }
    }

    /// Paired, with a 16:9 picture.
    pub(crate) fn streaming(size: (f32, f32), metrics: Metrics) -> Ui {
        let mut u = sized(size, metrics);
        u.show_connected("Test Mac");
        let k = (size.0 / 1920.0).min(size.1 / 1080.0);
        let (w, h) = (1920.0 * k, 1080.0 * k);
        u.set_video(Some((Rect::new((size.0 - w) / 2.0, (size.1 - h) / 2.0, w, h), (1920, 1080))));
        u.show_picture();
        u
    }

    #[test]
    fn typing_a_code_and_connecting() {
        let mut u = ui();
        type_code(&mut u, "48291");
        assert_eq!(u.position_of(Button::Connect), None, "five digits are not enough");
        assert_eq!(u.press(Button::Connect), None);
        type_code(&mut u, "07"); // a seventh digit is ignored
        assert_eq!(tap(&mut u, Button::Connect), Some(Action::Connect { code: "482910".into() }));
        assert_eq!(u.screen, Screen::Connecting);
        assert_eq!(u.press(Button::Digit(1)), None);
        assert_eq!(u.code, "482910", "nothing can be typed while connecting");
    }

    #[test]
    fn backspace_removes_a_digit_and_holding_it_removes_all() {
        let mut u = ui();
        type_code(&mut u, "123");
        tap(&mut u, Button::Backspace);
        assert_eq!(u.code, "12");

        type_code(&mut u, "3456");
        let (x, y) = u.position_of(Button::Backspace).unwrap();
        u.touch(Touch::Down, x, y);
        let start = Instant::now();
        u.tick(start);
        assert_eq!(u.tick(start + Duration::from_millis(400)), Some(start + REPEAT_AFTER));
        assert_eq!(u.code, "123456");
        u.tick(start + Duration::from_millis(710));
        assert_eq!(u.code, "123");
        assert_eq!(u.touch(Touch::Up, x, y), None);
        assert_eq!(u.code, "123", "letting go does not delete another one");
    }

    #[test]
    fn sliding_off_a_button_cancels_it() {
        let mut u = ui();
        let (x, y) = u.position_of(Button::Digit(5)).unwrap();
        u.touch(Touch::Down, x, y);
        u.touch(Touch::Move, 0.0, 0.0);
        u.touch(Touch::Up, x, y);
        assert_eq!(u.code, "");
    }

    #[test]
    fn only_a_wrong_code_must_be_typed_again() {
        for (tone, kept) in [(Tone::Error, "123456"), (Tone::WrongCode, "")] {
            let mut u = ui();
            type_code(&mut u, "123456");
            tap(&mut u, Button::Connect);
            u.show_connect("Some problem", tone);
            assert_eq!(u.code, kept, "{tone:?}");
        }
    }

    #[test]
    fn typing_replaces_an_old_error() {
        let mut u = ui();
        u.show_connect("Wrong code.", Tone::WrongCode);
        assert_eq!((u.message.as_str(), u.tone), ("Wrong code.", Tone::WrongCode));
        tap(&mut u, Button::Digit(1));
        assert_eq!((u.message.as_str(), u.tone), (START_MESSAGE, Tone::Info));
    }

    #[test]
    fn connecting_and_reconnecting_can_be_cancelled() {
        for by_back_key in [false, true] {
            let mut u = ui();
            type_code(&mut u, "123456");
            tap(&mut u, Button::Connect);
            let cancel = |u: &mut Ui| {
                let action = if by_back_key {
                    match u.back() {
                        Back::Handled(a) => a,
                        Back::LeaveApp => panic!("back must not close the app"),
                    }
                } else {
                    tap(u, Button::Cancel)
                };
                assert_eq!(action, Some(Action::Cancel));
                assert_eq!(u.screen, Screen::Connect);
            };
            cancel(&mut u);
            assert_eq!(u.code, "123456", "the code need not be typed again");
            u.show_connected("Mac");
            u.show_reconnecting();
            assert_eq!(u.screen, Screen::Reconnecting);
            cancel(&mut u);
            assert_eq!(u.code, "", "a used code is not kept");
        }
        assert_eq!(ui().back(), Back::LeaveApp);
    }

    #[test]
    fn back_opens_and_closes_the_menu() {
        let mut u = streaming((2400.0, 1080.0), Metrics { density: 2.625, ..Metrics::default() });
        assert_eq!(u.back(), Back::Handled(None));
        assert_eq!(u.screen, Screen::Streaming { menu: true });
        assert_eq!(u.overlay().map(|r| (r.w, r.h)), Some((2400.0, 1080.0)));
        assert_eq!(tap(&mut u, Button::Resume), None);
        assert_eq!(u.screen, Screen::Streaming { menu: false });
        u.back();
        assert_eq!(tap(&mut u, Button::Disconnect), Some(Action::Disconnect));
    }

    #[test]
    fn the_menu_button_is_beside_the_video_never_on_it() {
        for (size, metrics) in screens() {
            let u = streaming(size, metrics);
            let video = u.video.unwrap().0;
            for (b, r) in u.controls() {
                assert_eq!(b, Button::Menu);
                let apart = r.x >= video.x + video.w - 0.5 || r.y >= video.y + video.h - 0.5;
                assert!(apart, "{r:?} covers {video:?}");
            }
        }
        // A wide phone, and any phone held upright, has the button.
        for size in [(2400.0, 1080.0), (1080.0, 2400.0), (1080.0, 1920.0)] {
            let mut u = streaming(size, Metrics { density: 2.625, ..Metrics::default() });
            tap(&mut u, Button::Menu);
            assert_eq!(u.screen, Screen::Streaming { menu: true });
        }
        // A 16:9 phone held sideways is all video; the hint names the Back key.
        let mut u = streaming((1920.0, 1080.0), Metrics { density: 2.625, ..Metrics::default() });
        assert!(u.controls().is_empty() && u.overlay().is_some());
        let now = Instant::now();
        assert_eq!(u.tick(now), Some(now + HINT_TIME));
        u.tick(now + HINT_TIME);
        assert_eq!(u.overlay(), None, "nothing is left on top of the video");
    }

    #[test]
    fn before_the_first_picture_the_screen_says_so() {
        let mut u = ui();
        u.show_connected("Test Mac");
        let now = Instant::now();
        u.tick(now);
        assert!(u.nodes().iter().any(|n| n.label.contains("Waiting for the picture")));
        u.tick(now + PICTURE_LATE);
        assert!(u.nodes().iter().any(|n| n.label.contains("Screen Recording")));
        assert_eq!(tap(&mut u, Button::Disconnect), Some(Action::Disconnect));
        u.show_picture();
        assert!(!u.nodes().iter().any(|n| n.label.contains("picture")));
    }

    #[test]
    fn waiting_animates_slowly_and_a_still_screen_not_at_all() {
        let mut u = ui();
        let now = Instant::now();
        assert_eq!(u.tick(now), None);
        u.take_dirty();
        type_code(&mut u, "123456");
        tap(&mut u, Button::Connect);
        let mut redraws = 0;
        for ms in 0..4000 {
            u.tick(now + Duration::from_millis(ms));
            redraws += u32::from(u.take_dirty());
        }
        assert!((9..=12).contains(&redraws), "{redraws} redraws in 4 s");
    }

    #[test]
    fn a_quick_tap_stays_visible_for_a_moment() {
        let mut u = ui();
        tap(&mut u, Button::Digit(4));
        let now = Instant::now();
        assert!(u.flash.is_some());
        assert_eq!(u.tick(now), Some(now + FLASH_TIME));
        assert_eq!(u.tick(now + FLASH_TIME), None);
        assert!(u.flash.is_none());
    }

    #[test]
    fn everything_can_be_reached_with_arrow_keys() {
        for (size, metrics) in screens() {
            let mut u = sized(size, metrics);
            type_code(&mut u, "123456");
            let all = u.controls().len();
            let mut seen = std::collections::HashSet::new();
            let mut queue = vec![None];
            while let Some(from) = queue.pop() {
                for d in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
                    u.focus = from;
                    u.move_focus(d);
                    if seen.insert(u.focus.unwrap()) {
                        queue.push(u.focus);
                    }
                }
            }
            assert_eq!(seen.len(), all, "{size:?}: {seen:?}");
        }
        let mut u = ui();
        u.move_focus(Direction::Next);
        u.enter();
        assert_eq!(u.code, "1");
        u.move_focus(Direction::Right);
        u.enter();
        assert_eq!(u.code, "12");
    }

    #[test]
    fn enter_connects_when_nothing_is_highlighted() {
        let mut u = ui();
        type_code(&mut u, "123456");
        assert_eq!(u.enter(), Some(Action::Connect { code: "123456".into() }));
        assert_eq!(u.enter(), None);
    }

    #[test]
    fn controls_fit_on_every_screen_without_overlapping() {
        for (size, metrics) in screens() {
            let what = format!("{size:?} {metrics:?}");
            let area = Area::new(size, &metrics);
            let mut u = sized(size, metrics);
            type_code(&mut u, "123456");
            let l = ConnectLayout::new(&area);
            let mut all: Vec<Rect> = u.controls().iter().map(|c| c.1).collect();
            all.extend(l.boxes);
            all.extend([l.title, l.label, l.message]);
            all.extend(l.subtitle);
            check(&all, &area, &what);

            // Smaller than 48 dp only where a window cannot hold them.
            let (w, h) = (size.0 / metrics.density, size.1 / metrics.density);
            if w.max(h) >= 640.0 && w.min(h) >= 360.0 && metrics.font_scale <= 1.0 && metrics.insets == [0.0; 4] {
                for (b, r) in u.controls() {
                    let side = r.w.min(r.h) / metrics.density;
                    assert!(side >= TOUCH_TARGET - 0.1, "{b:?} is {side} dp on {what}");
                }
            }

            u.show_connected("Test Mac");
            check_card(&u, &area, &what);
            u.back();
            check_card(&u, &area, &what);
            u.show_reconnecting();
            check_card(&u, &area, &what);
            let u = streaming(size, metrics);
            check(&u.controls().iter().map(|c| c.1).collect::<Vec<_>>(), &area, &what);
        }
    }

    fn check_card(u: &Ui, area: &Area, what: &str) {
        let (l, _) = u.card().unwrap();
        check(&[l.panel], area, what);
        let mut parts = l.buttons.clone();
        parts.extend(l.dots);
        parts.extend([l.headline, l.body]);
        check(&parts, &Area { rect: l.panel, ..*area }, what);
    }

    fn check(all: &[Rect], area: &Area, what: &str) {
        let s = area.rect;
        for (i, a) in all.iter().enumerate() {
            let inside = a.x >= s.x - 0.5 && a.y >= s.y - 0.5 && a.x + a.w <= s.x + s.w + 0.5 && a.y + a.h <= s.y + s.h + 0.5;
            assert!(inside && a.w > 0.0 && a.h > 0.0, "{a:?} leaves {s:?} on {what}");
            for b in &all[i + 1..] {
                let apart = a.x + a.w <= b.x + 0.5 || b.x + b.w <= a.x + 0.5 || a.y + a.h <= b.y + 0.5 || b.y + b.h <= a.y + 0.5;
                assert!(apart, "{a:?} overlaps {b:?} on {what}");
            }
        }
    }

    #[test]
    fn a_screen_reader_hears_every_control_and_change() {
        let mut u = ui();
        for b in 0..10 {
            assert!(u.nodes().iter().any(|n| n.label == format!("{b}, button")));
        }
        type_code(&mut u, "12");
        assert_eq!(u.take_announcement().as_deref(), Some("2 of 6 digits"));
        assert_eq!(u.take_announcement(), None);
        let labels = u.nodes().iter().map(|n| n.label.clone()).collect::<Vec<_>>().join("; ");
        assert!(labels.contains("2 of 6 digits entered") && labels.contains("needs 6 digits"), "{labels}");
        u.show_connect("Wrong code.", Tone::WrongCode);
        assert_eq!(u.take_announcement().as_deref(), Some("Wrong code."));
        u.show_connected("Test Mac");
        assert_eq!(u.take_announcement().as_deref(), Some("Connected to Test Mac"));
        u.show_reconnecting();
        assert!(u.take_announcement().unwrap().contains("Reconnecting"));
        // Every control has a node in the same place.
        for (_, r) in u.controls() {
            assert!(u.nodes().iter().any(|n| n.rect == r));
        }
    }
}
