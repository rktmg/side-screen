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
mod pages;

pub use canvas::{rgb, Align, Canvas, Color, Rect};
pub use font::Font;
pub use layout::Metrics;
pub use pages::{arrange, About, Diagnostics, Page, Shown, Sound, TrustedMac};

use layout::{Area, CardLayout, DevicesLayout, StreamLayout, TOUCH_TARGET};
use pages::{Item, PageLayout, Widths};
use sidescreen_core::phone::{Change, PhoneSettings, Resolution, Rotation, Scaling};
use std::time::{Duration, Instant};

/// How long the name of the Mac stays on top of the video.
const HINT_TIME: Duration = Duration::from_secs(4);
/// Without a picture for this long, say what may be wrong.
const PICTURE_LATE: Duration = Duration::from_secs(8);
/// One step of the progress dots. Slow on purpose: every step is a redraw.
const DOTS_STEP: Duration = Duration::from_millis(400);
/// A quick tap stays visible this long.
const FLASH_TIME: Duration = Duration::from_millis(100);

/// Identifies a Mac: its public key.
pub type MacId = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Available,
    Connecting,
    Connected,
    Disconnected,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mac {
    pub id: MacId,
    pub name: String,
    pub status: Status,
    pub trusted: bool,
}

/// What is missing while no Mac is available, as far as the phone can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// USB debugging is switched off on the phone.
    Debugging,
    /// The phone notices no cable.
    Cable,
    /// It could be any of the steps. The phone cannot tell which.
    Unknown,
    /// The cable works, but the app does not run on the Mac.
    MacApp,
}

/// Everything the first connection needs, in this order.
const STEPS: &str = "1. Open SideScreen on the Mac.\n\
    2. Connect this phone to the Mac with a USB data cable.\n\
    3. Turn on USB debugging in this phone's developer options, if it is off.\n\
    4. Tap Allow when this phone asks about USB debugging.\n\
    5. Wait until your Mac appears here.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Mac(MacId),
    /// Opens the question whether to forget a Mac.
    Options(MacId),
    /// The next Macs in the list.
    More,
    /// The message has been read.
    Dismiss,
    /// The menu, or a page behind it.
    Open(Page),
    /// From the menu to the first screen, or to the picture if there is one.
    Home,
    /// From a page to the menu, and from there to where it was opened.
    Up,
    /// The settings.
    Rotation(Rotation),
    TouchInput(bool),
    Scaling(Scaling),
    Resolution(Resolution),
    /// Any other change on the page of settings.
    Change(Change),
    /// Turn to another leaf of a page.
    NextLeaf,
    PreviousLeaf,
    /// The numbers are the same.
    Matches,
    /// Stop comparing, connecting or reconnecting.
    Cancel,
    Forget,
    Keep,
    /// Open the menu while streaming.
    Menu,
    Resume,
    Disconnect,
}

/// What the app must do in response to a tap or key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The user chose this Mac.
    Connect(MacId),
    /// The user has read the message.
    Dismiss,
    /// The user confirmed this number.
    Confirm(String),
    /// Stop comparing, connecting or reconnecting.
    Cancel,
    Forget(MacId),
    Disconnect,
    /// The user chose these settings; the screen shows them already.
    Set(PhoneSettings),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Devices,
    /// The menu, or a page behind it. A connection goes on meanwhile.
    Page(Page),
    /// "Do both screens show this number?" After that, wait for the Mac.
    Comparing { number: String, confirmed: bool },
    Connecting,
    /// A connection that worked broke; the app is trying to get it back.
    Reconnecting,
    /// "Forget this Mac?"
    Forgetting(MacId),
    /// Video covers the screen; `menu` shows the disconnect dialog.
    Streaming { menu: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Error,
    /// About security: cannot be dismissed.
    Warning,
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
    macs: Vec<Mac>,
    missing: Missing,
    /// First Mac on screen, if not all fit.
    first: usize,
    message: Option<(String, Tone)>,
    trusted: Vec<TrustedMac>,
    about: About,
    settings: PhoneSettings,
    shown: Option<Shown>,
    sound: Sound,
    /// A finger drags the volume.
    dragging: bool,
    diagnostics: Diagnostics,
    /// Which leaf of the page is shown.
    leaf: usize,
    /// Where a finger touched a page.
    swipe: Option<(f32, f32)>,
    /// Whether the question about forgetting a Mac came from the page of them.
    from_trusted: bool,
    /// The Mac shows its screen, whatever is on this one now.
    connected: bool,
    /// That Mac lets the phone choose the resolution.
    host_limits: bool,
    widths: Widths,
    pressed: Option<Button>,
    /// A tap that ended just now, and until when to show it.
    flash: Option<(Button, Option<Instant>)>,
    focus: Option<Button>,
    /// The Mac that a dialog is about.
    host: String,
    /// The Mac in the question whether to forget it.
    about_to_forget: String,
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
            screen: Screen::Devices,
            macs: Vec::new(),
            missing: Missing::Unknown,
            first: 0,
            message: None,
            trusted: Vec::new(),
            about: About::default(),
            settings: PhoneSettings::default(),
            shown: None,
            sound: Sound::default(),
            dragging: false,
            diagnostics: Diagnostics::default(),
            leaf: 0,
            swipe: None,
            from_trusted: false,
            connected: false,
            host_limits: true,
            widths: Widths::unknown(),
            pressed: None,
            flash: None,
            focus: None,
            host: String::new(),
            about_to_forget: String::new(),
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

    /// The font to draw with, so that pages are laid out to fit it.
    pub fn set_font(&mut self, font: &mut Font) {
        self.widths = Widths::of(font);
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
        self.swipe = None;
        self.leaf = 0;
        self.hint = false;
        self.since = None;
        self.late = false;
        self.dots = 0;
        self.dirty = true;
    }

    /// The list of Macs, in the order to show them.
    pub fn set_macs(&mut self, macs: Vec<Mac>, missing: Missing) {
        if self.macs == macs && self.missing == missing {
            return;
        }
        let available = |macs: &[Mac]| macs.iter().find(|m| m.status == Status::Available).map(|m| m.name.clone());
        let (before, now) = (available(&self.macs), available(&macs));
        if self.screen == Screen::Devices {
            if let Some(name) = now.filter(|n| before.as_ref() != Some(n)) {
                self.announcement = Some(format!("{name} is available"));
            }
        }
        // The finger may be over another Mac now.
        if self.macs.iter().map(|m| m.id).ne(macs.iter().map(|m| m.id)) {
            self.pressed = None;
            self.first = 0;
        }
        self.macs = macs;
        self.missing = missing;
        self.dirty = true;
    }

    /// Nothing is going on: back to the list, unless the user is elsewhere.
    pub fn show_devices(&mut self) {
        if !matches!(self.screen, Screen::Devices | Screen::Page(_) | Screen::Forgetting(_)) {
            self.go_to(Screen::Devices);
        }
        self.connected = false;
        self.video = None;
        self.picture = false;
        self.dirty = true;
    }

    /// The Macs that this phone trusts.
    pub fn set_trusted(&mut self, trusted: Vec<TrustedMac>) {
        if self.trusted != trusted {
            self.trusted = trusted;
            self.pressed = None; // the finger may be over another Mac now
            self.dirty = true;
        }
    }

    /// The settings in use. They change nothing by themselves but what is shown.
    pub fn set_settings(&mut self, settings: PhoneSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.dirty = true;
        }
    }

    /// Whether the Mac in use lets the phone choose the resolution.
    pub fn set_host_limits(&mut self, limits: bool) {
        if self.host_limits != limits {
            self.host_limits = limits;
            self.dirty = true;
        }
    }

    /// What the Mac says that it shows, and how its sound is.
    pub fn set_live(&mut self, shown: Option<Shown>, sound: Sound) {
        if (&self.shown, &self.sound) != (&shown, &sound) {
            if let Sound::Failed(_) = &sound {
                if self.sound != sound {
                    self.announcement = Some("Audio unavailable".into());
                }
            }
            (self.shown, self.sound) = (shown, sound);
            self.dirty |= matches!(self.screen, Screen::Page(Page::Settings));
        }
    }

    pub fn set_diagnostics(&mut self, diagnostics: Diagnostics) {
        if self.diagnostics != diagnostics {
            self.diagnostics = diagnostics;
            self.dirty |= self.screen == Screen::Page(Page::Diagnostics);
        }
    }

    pub fn set_about(&mut self, about: About) {
        self.about = about;
        self.dirty = true;
    }

    /// What the user should know now. The app decides how long.
    pub fn set_message(&mut self, message: Option<(&str, Tone)>) {
        let is_same = match (&self.message, message) {
            (Some((a, x)), Some((b, y))) => (a.as_str(), *x) == (b, y),
            (a, b) => a.is_none() && b.is_none(),
        };
        if is_same {
            return;
        }
        if let Some((text, _)) = message {
            self.announcement = Some(text.into());
        }
        self.message = message.map(|(text, tone)| (text.into(), tone));
        self.dirty = true;
    }

    /// The number to compare with the Mac's screen.
    pub fn show_number(&mut self, host: &str, number: &str) {
        self.go_to(Screen::Comparing { number: number.into(), confirmed: false });
        self.connected = false;
        self.host = host.into();
        self.announcement = Some(format!("Does the Mac show the number {}?", spaced(number)));
    }

    pub fn show_connecting(&mut self, host: &str) {
        if self.screen != Screen::Connecting {
            self.go_to(Screen::Connecting);
            self.connected = false;
            self.host = host.into();
            self.announcement = Some(format!("Connecting to {host}"));
        }
    }

    /// The Mac shows its screen. The picture follows, see [`show_picture`](Self::show_picture).
    pub fn show_connected(&mut self, host: &str) {
        self.go_to(Screen::Streaming { menu: false });
        self.connected = true;
        self.host = host.into();
        self.video = None;
        self.picture = false;
        self.announcement = Some(format!("Connected to {host}"));
    }

    pub fn show_reconnecting(&mut self) {
        if self.screen != Screen::Reconnecting {
            self.go_to(Screen::Reconnecting);
            self.connected = false;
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
        if !self.picture && self.connected {
            self.picture = true;
            self.hint = self.screen == Screen::Streaming { menu: false };
            self.since = None;
            self.late = false;
            self.pressed = None;
            self.dirty = true;
        }
    }

    /// Is a connection shown, or a page in front of it?
    pub fn is_connected(&self) -> bool {
        self.connected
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
        if waiting || self.is_busy() {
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
        next
    }

    /// Something is going on that has no end the app knows.
    fn is_busy(&self) -> bool {
        match self.screen {
            Screen::Connecting | Screen::Reconnecting | Screen::Comparing { confirmed: true, .. } => true,
            Screen::Devices => self.macs.is_empty(),
            _ => false,
        }
    }

    // ── Controls ──────────────────────────────────────────────────────────

    fn area(&self) -> Area {
        Area::new(self.size, &self.metrics)
    }

    /// The dialog on screen, if any: its layout and buttons.
    fn card(&self) -> Option<(CardLayout, &'static [Button])> {
        let large = usize::from(self.metrics.font_scale > 1.1);
        let (dots, number, lines, buttons): (_, _, _, &[Button]) = match self.screen {
            Screen::Comparing { confirmed: false, .. } => (false, true, 2 + large, &[Button::Matches, Button::Cancel]),
            Screen::Comparing { confirmed: true, .. } => (true, true, 1 + large, &[Button::Cancel]),
            Screen::Connecting => (true, false, 1 + large, &[Button::Cancel]),
            Screen::Reconnecting => (true, false, 3, &[Button::Cancel]),
            Screen::Forgetting(_) => (false, false, 4, &[Button::Forget, Button::Keep]),
            Screen::Streaming { menu: true } => (false, false, 2 + large, &[Button::Disconnect, Button::Open(Page::Menu), Button::Resume]),
            Screen::Streaming { menu: false } if !self.picture => (true, false, 3, &[Button::Disconnect]),
            _ => return None,
        };
        Some((CardLayout::new(&self.area(), dots, number, lines, buttons.len()), buttons))
    }

    fn devices_layout(&self) -> DevicesLayout {
        let dismiss = self.message.as_ref().is_some_and(|m| m.1 != Tone::Warning);
        DevicesLayout::new(&self.area(), self.macs.len(), dismiss)
    }

    fn page_layout(&self, page: Page) -> (Vec<Item>, PageLayout) {
        let items = self.items(page);
        let l = PageLayout::new(&self.area(), &items, self.leaf, &self.widths);
        (items, l)
    }

    /// The Macs on screen, each with its place.
    fn visible_macs<'a>(&'a self, l: &'a DevicesLayout) -> impl Iterator<Item = (&'a Mac, &'a layout::RowLayout)> {
        self.macs.iter().skip(self.first).zip(&l.rows)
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
            Screen::Devices => {
                let l = self.devices_layout();
                let mut out = vec![(Button::Open(Page::Menu), l.menu)];
                for (mac, row) in self.visible_macs(&l) {
                    out.push((Button::Mac(mac.id), if mac.trusted { row.tap } else { row.panel }));
                    if mac.trusted {
                        out.push((Button::Options(mac.id), row.options));
                    }
                }
                out.extend(l.more.map(|r| (Button::More, r)));
                out.extend(l.dismiss.map(|r| (Button::Dismiss, r)));
                out
            }
            Screen::Page(page) => {
                let (items, l) = self.page_layout(page);
                let mut out = vec![(Button::Up, l.back)];
                for p in &l.places {
                    out.extend(items[p.item].buttons().into_iter().map(|b| b.0).zip(p.buttons.iter().copied()));
                }
                if let Some([previous, _, next]) = l.footer {
                    out.extend((l.leaf > 0).then_some((Button::PreviousLeaf, previous)));
                    out.extend((l.leaf + 1 < l.leaves).then_some((Button::NextLeaf, next)));
                }
                out
            }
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
        if let Some(action) = self.drag_volume(phase, x, y) {
            return action;
        }
        let over = self.button_at(x, y);
        match phase {
            Touch::Down => {
                self.pressed = over;
                self.swipe = Some((x, y));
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
                self.swipe = None;
                self.dirty = true;
                None
            }
            Touch::Up => {
                self.dirty = true;
                if let (Some((x0, y0)), Screen::Page(_)) = (self.swipe.take(), &self.screen) {
                    let (dx, dy) = (x - x0, y - y0);
                    if dy.abs() > 56.0 * self.metrics.density && dy.abs() > 1.5 * dx.abs() {
                        self.pressed = None;
                        self.turn(if dy < 0.0 { 1 } else { -1 });
                        return None;
                    }
                }
                let button = self.pressed.take()?;
                if over != Some(button) {
                    return None;
                }
                self.flash = Some((button, None));
                self.press(button)
            }
        }
    }

    /// The volume follows a finger that starts on its bar. `Some` if the
    /// touch belongs to it.
    fn drag_volume(&mut self, phase: Touch, x: f32, y: f32) -> Option<Option<Action>> {
        if phase == Touch::Down {
            self.dragging = self.slider().is_some_and(|r| r.contains(x, y));
        }
        if !self.dragging {
            return None;
        }
        if matches!(phase, Touch::Up | Touch::Cancel) {
            self.dragging = false;
        }
        let Some(bar) = self.slider().filter(|_| phase != Touch::Cancel) else { return Some(None) };
        let percent = (((x - bar.x) / bar.w.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as u8;
        Some(self.choose(self.settings.with(Change::SetVolume(percent))))
    }

    /// Where the volume's bar is, if it is on the screen.
    pub fn slider(&self) -> Option<Rect> {
        let Screen::Page(page @ Page::Settings) = self.screen else { return None };
        let (items, l) = self.page_layout(page);
        let place = l.places.iter().find(|p| matches!(items[p.item], Item::Slider { .. }))?;
        let r = place.rect;
        let h = TOUCH_TARGET * l.scale;
        Some(Rect::new(r.x, r.y + r.h - h, r.w, h))
    }

    /// Activate a control (also used for hardware keyboards).
    pub fn press(&mut self, button: Button) -> Option<Action> {
        self.dirty = true;
        match (button, &self.screen) {
            (Button::Mac(id), Screen::Devices) => Some(Action::Connect(id)),
            (Button::Dismiss, Screen::Devices | Screen::Page(_)) => Some(Action::Dismiss),
            (Button::Open(page), Screen::Devices | Screen::Page(_) | Screen::Streaming { .. }) => {
                self.go_to(Screen::Page(page));
                self.announcement = Some(page.title().into());
                None
            }
            (Button::Home, Screen::Page(_)) => {
                self.leave_menu();
                None
            }
            (Button::Up, Screen::Page(page)) => {
                if *page == Page::Menu {
                    self.leave_menu();
                } else {
                    self.press(Button::Open(Page::Menu));
                }
                None
            }
            (Button::Rotation(rotation), Screen::Page(Page::Settings)) => self.choose(PhoneSettings { rotation, ..self.settings }),
            (Button::TouchInput(touch), Screen::Page(Page::Settings)) => self.choose(PhoneSettings { touch, ..self.settings }),
            (Button::Scaling(scaling), Screen::Page(Page::Settings)) => self.choose(PhoneSettings { scaling, ..self.settings }),
            (Button::Resolution(resolution), Screen::Page(Page::Settings)) => self.choose(PhoneSettings { resolution, ..self.settings }),
            (Button::Change(change), Screen::Page(Page::Settings)) => self.choose(self.settings.with(change)),
            (Button::NextLeaf, Screen::Page(_)) => {
                self.turn(1);
                None
            }
            (Button::PreviousLeaf, Screen::Page(_)) => {
                self.turn(-1);
                None
            }
            (Button::Options(id), Screen::Devices | Screen::Page(Page::Trusted)) => {
                let listed = self.macs.iter().map(|m| (m.id, &m.name)).chain(self.trusted.iter().map(|m| (m.id, &m.name)));
                let name = listed.into_iter().find(|m| m.0 == id)?.1.clone();
                self.from_trusted = self.screen != Screen::Devices;
                self.go_to(Screen::Forgetting(id));
                self.announcement = Some(format!("Forget {name}?"));
                self.about_to_forget = name;
                None
            }
            (Button::More, Screen::Devices) => {
                self.first += self.devices_layout().rows.len();
                if self.first >= self.macs.len() {
                    self.first = 0;
                }
                None
            }
            (Button::Forget, Screen::Forgetting(id)) => {
                let id = *id;
                self.leave_question();
                Some(Action::Forget(id))
            }
            (Button::Keep, Screen::Forgetting(_)) => {
                self.leave_question();
                None
            }
            (Button::Matches, Screen::Comparing { number, confirmed: false }) => {
                let number = number.clone();
                self.go_to(Screen::Comparing { number: number.clone(), confirmed: true });
                self.announcement = Some("Now click Allow on the Mac".into());
                Some(Action::Confirm(number))
            }
            (Button::Cancel, Screen::Comparing { .. } | Screen::Connecting | Screen::Reconnecting) => {
                self.go_to(Screen::Devices);
                self.announcement = Some("Cancelled".into());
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

    fn choose(&mut self, settings: PhoneSettings) -> Option<Action> {
        if self.settings == settings {
            return None; // was chosen already
        }
        self.set_settings(settings);
        self.announcement = Some("Changed".into());
        Some(Action::Set(settings))
    }

    fn leave_question(&mut self) {
        self.go_to(if self.from_trusted { Screen::Page(Page::Trusted) } else { Screen::Devices });
    }

    fn leave_menu(&mut self) {
        if self.connected {
            self.go_to(Screen::Streaming { menu: false });
            // The picture may be placed differently now, without a button.
            self.hint = self.picture;
            self.announcement = Some("Back to the picture".into());
        } else {
            self.go_to(Screen::Devices);
            self.announcement = Some("SideScreen".into());
        }
    }

    /// Show the next (1) or the previous (-1) leaf, if there is one.
    fn turn(&mut self, by: isize) {
        let Screen::Page(page) = self.screen else { return };
        let (_, l) = self.page_layout(page);
        let to = l.leaf.saturating_add_signed(by).min(l.leaves - 1);
        if to != l.leaf {
            self.leaf = to;
            self.pressed = None;
            // Turning on goes on with Enter.
            let (_, l) = self.page_layout(page);
            let used = if by > 0 { Button::NextLeaf } else { Button::PreviousLeaf };
            if self.focus.is_some() && !self.controls().iter().any(|(b, _)| *b == used) {
                self.focus = Some(if by > 0 { Button::PreviousLeaf } else { Button::NextLeaf });
            }
            self.announcement = Some(format!("Page {} of {}", l.leaf + 1, l.leaves));
            self.dirty = true;
        }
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
            Screen::Comparing { .. } | Screen::Connecting | Screen::Reconnecting => Back::Handled(self.press(Button::Cancel)),
            Screen::Forgetting(_) => Back::Handled(self.press(Button::Keep)),
            Screen::Page(_) => Back::Handled(self.press(Button::Up)),
            Screen::Devices => Back::LeaveApp,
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

    /// The Enter key: presses the highlighted control. Without one nothing
    /// happens, so that no question is answered by accident.
    pub fn enter(&mut self) -> Option<Action> {
        let highlighted = self.focus.filter(|f| self.controls().iter().any(|(b, _)| b == f))?;
        self.press(highlighted)
    }

    // ── Screen readers ────────────────────────────────────────────────────

    /// What is on screen, in reading order.
    pub fn nodes(&self) -> Vec<Node> {
        let mut out = Vec::new();
        let mut add = |label: String, rect| out.push(Node { label, rect });
        match self.screen {
            Screen::Devices => {
                let l = self.devices_layout();
                add("SideScreen".into(), l.title);
                add(Button::Open(Page::Menu).spoken(), l.menu);
                add(self.state_text(), l.subtitle);
                for (mac, row) in self.visible_macs(&l) {
                    let action = if mac.status == Status::Available { ", button" } else { "" };
                    let (_, state) = status_text(mac);
                    add(format!("{}, {state}{action}", mac.name), if mac.trusted { row.tap } else { row.panel });
                    if mac.trusted {
                        add(format!("Options for {}, button", mac.name), row.options);
                    }
                }
                if let Some(r) = l.more {
                    add(Button::More.spoken(), r);
                }
                if l.empty.is_some() {
                    add(LOOKING.into(), l.empty.unwrap_or(l.help));
                }
                add(self.help().0.replace('\n', " "), l.help);
                if let Some(r) = l.dismiss {
                    add(Button::Dismiss.spoken(), r);
                }
            }
            Screen::Page(page) => {
                let (items, l) = self.page_layout(page);
                add(Button::Up.spoken(), l.back);
                add(page.title().into(), l.title);
                for p in &l.places {
                    let item = &items[p.item];
                    if !matches!(item, Item::Link { .. }) {
                        add(item.spoken(), p.words);
                    }
                    for ((_, spoken), r) in item.buttons().into_iter().zip(&p.buttons) {
                        add(spoken, *r);
                    }
                }
                if let Some([previous, number, next]) = l.footer {
                    if l.leaf > 0 {
                        add(Button::PreviousLeaf.spoken(), previous);
                    }
                    add(format!("Page {} of {}", l.leaf + 1, l.leaves), number);
                    if l.leaf + 1 < l.leaves {
                        add(Button::NextLeaf.spoken(), next);
                    }
                }
            }
            _ => {
                if let Some((l, buttons)) = self.card() {
                    let (headline, body) = self.card_text(self.dialog_name());
                    add(headline, l.headline);
                    if let (Some(r), Screen::Comparing { number, .. }) = (l.number, &self.screen) {
                        add(spaced(number), r);
                    }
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
                    StreamLayout::Panel { state, tip, button } => {
                        add(format!("Connected to {}", self.host), state);
                        add(self.tip().into(), tip);
                        add(Button::Disconnect.spoken(), button);
                    }
                }
            }
        }
        out
    }

    /// The Mac that the dialog on screen is about.
    fn dialog_name(&self) -> &str {
        if matches!(self.screen, Screen::Forgetting(_)) { &self.about_to_forget } else { &self.host }
    }

    /// The text beside or below the list, and whether it is an error.
    fn help(&self) -> (String, Tone) {
        if let Some(m) = &self.message {
            return m.clone();
        }
        let text = match (self.available(), self.missing) {
            (1.., _) => "Tap your Mac to use this phone as its screen.".into(),
            (0, Missing::MacApp) => "The cable works, but SideScreen does not answer on the Mac.\nOpen it there. It then stays in the menu bar.".into(),
            // Next to a list there is less room.
            (0, missing) if !self.macs.is_empty() => match missing {
                Missing::Debugging => "USB debugging is off on this phone. Turn it on in the developer options.",
                Missing::Cable => "This phone notices no USB cable. Connect it to the Mac.",
                _ => "Open SideScreen on the Mac and connect it with a USB data cable. If this phone asks, tap Allow.",
            }
            .into(),
            (0, missing) => {
                let lead = match missing {
                    Missing::Debugging => "USB debugging is off on this phone.",
                    Missing::Cable => "This phone notices no USB cable.",
                    _ => "No Mac was found yet. Please check:",
                };
                format!("{lead}\n{STEPS}")
            }
        };
        (text, Tone::Info)
    }

    fn available(&self) -> usize {
        self.macs.iter().filter(|m| m.status != Status::Disconnected).count()
    }

    /// The connection and the search in one line.
    fn state_text(&self) -> String {
        if self.available() > 0 { "Not connected. Mac found." } else { "Not connected. Looking for a Mac." }.into()
    }

    /// Below an upright phone's picture.
    fn tip(&self) -> &'static str {
        match self.settings {
            PhoneSettings { touch: false, .. } => "Touch is off.",
            PhoneSettings { rotation: Rotation::Portrait, .. } => "The settings can let the picture turn.",
            _ => "Turn the phone sideways for a larger picture.",
        }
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
            (Screen::Comparing { confirmed: false, .. }, _) => (
                "Is it the same number?".into(),
                format!("{mac} must show this number now. If it does not, cancel."),
            ),
            (Screen::Comparing { confirmed: true, .. }, _) => {
                ("Now allow it on the Mac".into(), format!("Click Allow on {mac}."))
            }
            (Screen::Connecting, _) => ("Connecting".into(), format!("Connecting to {mac}.")),
            (Screen::Forgetting(_), _) => (
                "Forget this Mac?".into(),
                {
                    let is_connected = |id| self.connected && self.macs.iter().any(|m| m.id == id && m.status == Status::Connected);
                    let end = if matches!(self.screen, Screen::Forgetting(id) if is_connected(id)) { " This ends the connection." } else { "" };
                    format!("This phone will no longer trust {mac}. To use it again, compare the number on both screens.{end}")
                },
            ),
            (Screen::Reconnecting, _) => (
                "Reconnecting".into(),
                format!("The connection to {mac} broke. Check the cable. SideScreen keeps trying for a minute."),
            ),
            (Screen::Streaming { menu: true }, video) => {
                let size = video.map_or(String::new(), |(_, (w, h))| format!(", {w}×{h}"));
                let touch = if self.settings.touch { "" } else { " Touch is off." };
                ("Disconnect from the Mac?".into(), format!("Connected to {mac} over USB{size}.{touch}"))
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
            Button::Mac(_) | Button::Options(_) => "button".into(),
            Button::More => "More Macs, button".into(),
            Button::Dismiss => "Dismiss this message, button".into(),
            Button::Open(page) => format!("{}, button", page.title()),
            Button::Home => "Home, button".into(),
            Button::Rotation(_) | Button::TouchInput(_) | Button::Scaling(_) | Button::Resolution(_) | Button::Change(_) => "button".into(),
            Button::Up => "Back, button".into(),
            Button::NextLeaf => "Next page, button".into(),
            Button::PreviousLeaf => "Previous page, button".into(),
            Button::Matches => "Same number, button".into(),
            Button::Cancel => "Cancel, button".into(),
            Button::Forget => "Forget, button".into(),
            Button::Keep => "Keep, button".into(),
            Button::Menu => "Connection menu, button".into(),
            Button::Resume => "Keep using, button".into(),
            Button::Disconnect => "Disconnect, button".into(),
        }
    }
}

const LOOKING: &str = "Looking for your Mac";

/// So that a screen reader says each digit.
fn spaced(number: &str) -> String {
    number.chars().map(String::from).collect::<Vec<_>>().join(" ")
}

/// The state of a Mac in words, and whether it is an active one.
fn status_text(mac: &Mac) -> (bool, &'static str) {
    match mac.status {
        Status::Available if mac.trusted => (true, "Available"),
        Status::Available => (true, "Available, not trusted yet"),
        Status::Connecting => (true, "Connecting"),
        Status::Connected => (true, "Connected"),
        Status::Disconnected => (false, "Disconnected"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidescreen_core::phone::ScreenMode;

    /// Everything `show_devices` is called with, at its longest.
    pub(crate) const MESSAGES: [&str; 12] = [
        "Disconnected.",
        "Sita's MacBook Pro no longer trusts this phone. Connect again to ask it.",
        "Sita's MacBook Pro is showing its screen on another phone.",
        "The connection to Sita's MacBook Pro broke. Check the cable.",
        "The connection to the Mac is gone. Check the cable.",
        "This Mac is not connected. Plug in its USB cable.",
        "The Mac is asking about another phone. Answer that first.",
        "The Mac refused a moment ago. Try again in 120 seconds.",
        "The Mac and phone apps have different versions. Update both.",
        "The connection is not secure. Unplug the cable and try again.",
        "Screen capture could not start (error -1000). Check the Screen Recording permission.",
        "This phone could not save the Mac. Is its storage full?",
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

    fn mac(id: u8, name: &str, status: Status) -> Mac {
        Mac { id: [id; 32], name: name.into(), status, trusted: true }
    }

    pub(crate) fn macs(n: u8) -> Vec<Mac> {
        (0..n)
            .map(|i| mac(i, &format!("Sita's MacBook Pro {i}"), if i == 0 { Status::Available } else { Status::Disconnected }))
            .collect()
    }

    fn phone() -> Ui {
        sized((1080.0, 2400.0), Metrics { density: 2.625, ..Metrics::default() })
    }

    fn with_macs(n: u8) -> Ui {
        let mut u = phone();
        u.set_macs(macs(n), Missing::Unknown);
        u
    }

    fn tap(u: &mut Ui, b: Button) -> Option<Action> {
        let (x, y) = u.position_of(b).unwrap_or_else(|| panic!("{b:?} is not on screen"));
        assert_eq!(u.touch(Touch::Down, x, y), None);
        u.touch(Touch::Up, x, y)
    }

    fn says(u: &Ui, text: &str) -> bool {
        u.nodes().iter().any(|n| n.label.contains(text))
    }

    #[test]
    fn a_tap_on_a_mac_is_all_it_takes() {
        let mut u = with_macs(2);
        assert_eq!(tap(&mut u, Button::Mac([0; 32])), Some(Action::Connect([0; 32])));
        assert_eq!(tap(&mut u, Button::Mac([1; 32])), Some(Action::Connect([1; 32])), "the app explains why not");
    }

    #[test]
    fn nothing_is_shown_that_was_not_found() {
        let mut u = phone();
        assert_eq!(u.controls().len(), 1, "only the menu can act");
        assert!(says(&u, "USB data cable") && says(&u, "Looking for a Mac"));
        u.set_macs(Vec::new(), Missing::MacApp);
        assert!(says(&u, "Open it there"));
    }

    #[test]
    fn every_state_is_shown_in_words() {
        for (status, trusted, text) in [
            (Status::Available, true, "MacBook, Available, button"),
            (Status::Available, false, "MacBook, Available, not trusted yet, button"),
            (Status::Connecting, true, "MacBook, Connecting"),
            (Status::Connected, true, "MacBook, Connected"),
            (Status::Disconnected, true, "MacBook, Disconnected"),
        ] {
            let mut u = phone();
            u.set_macs(vec![Mac { id: [1; 32], name: "MacBook".into(), status, trusted }], Missing::Unknown);
            assert!(u.nodes().iter().any(|n| n.label == text), "{:?}", u.nodes());
        }
    }

    #[test]
    fn the_number_is_confirmed_only_by_its_own_button() {
        let mut u = with_macs(1);
        u.show_number("MacBook", "482913");
        assert!(says(&u, "4 8 2 9 1 3"));
        assert_eq!(u.enter(), None, "Enter alone must not confirm");
        assert_eq!(tap(&mut u, Button::Matches), Some(Action::Confirm("482913".into())));
        assert!(says(&u, "Click Allow on MacBook") && says(&u, "4 8 2 9 1 3"));
        assert_eq!(u.position_of(Button::Matches), None, "confirmed only once");
        assert_eq!(tap(&mut u, Button::Cancel), Some(Action::Cancel));
        assert_eq!(u.screen, Screen::Devices);
    }

    #[test]
    fn everything_that_waits_can_be_cancelled() {
        let starts: [fn(&mut Ui); 3] =
            [|u| u.show_connecting("MacBook"), |u| u.show_reconnecting(), |u| u.show_number("MacBook", "123456")];
        for by_back_key in [false, true] {
            for start in starts {
                let mut u = with_macs(1);
                start(&mut u);
                let action = if by_back_key {
                    match u.back() {
                        Back::Handled(a) => a,
                        Back::LeaveApp => panic!("back must not close the app"),
                    }
                } else {
                    tap(&mut u, Button::Cancel)
                };
                assert_eq!((action, &u.screen), (Some(Action::Cancel), &Screen::Devices));
            }
        }
        assert_eq!(phone().back(), Back::LeaveApp);
    }

    #[test]
    fn a_mac_can_be_forgotten_after_a_question() {
        let mut u = with_macs(2);
        assert_eq!(tap(&mut u, Button::Options([1; 32])), None);
        assert!(says(&u, "Forget this Mac?") && says(&u, "Sita's MacBook Pro 1"));
        assert_eq!(tap(&mut u, Button::Keep), None);
        tap(&mut u, Button::Options([1; 32]));
        assert_eq!(u.back(), Back::Handled(None));
        tap(&mut u, Button::Options([1; 32]));
        assert_eq!(tap(&mut u, Button::Forget), Some(Action::Forget([1; 32])));
        assert_eq!(u.screen, Screen::Devices);
        // There is nothing to forget about a Mac that is not trusted.
        u.set_macs(vec![Mac { trusted: false, ..macs(1).remove(0) }], Missing::Unknown);
        assert_eq!(u.position_of(Button::Options([0; 32])), None);
    }

    #[test]
    fn a_message_stays_until_the_app_takes_it_away() {
        let mut u = with_macs(1);
        u.set_message(Some(("Something is wrong.", Tone::Error)));
        assert_eq!(u.take_announcement().as_deref(), Some("Something is wrong."));
        u.set_macs(macs(2), Missing::Unknown);
        u.set_message(Some(("Something is wrong.", Tone::Error)));
        assert_eq!(u.take_announcement(), None, "said once");
        assert!(says(&u, "Something is wrong."));
        assert_eq!(tap(&mut u, Button::Dismiss), Some(Action::Dismiss));
        u.set_message(Some(("Something else.", Tone::Error)));
        assert!(says(&u, "Something else.") && !says(&u, "Something is wrong."));
        u.set_message(None);
        assert!(says(&u, "Tap your Mac") && u.position_of(Button::Dismiss).is_none());
        u.set_message(Some(("Not secure.", Tone::Warning)));
        assert!(says(&u, "Not secure.") && u.position_of(Button::Dismiss).is_none(), "a warning cannot be dismissed");
    }

    /// The first screen explains every step, starting with the Mac app, and
    /// blames the cable only if the phone notices none.
    #[test]
    fn without_a_mac_every_step_is_explained_honestly() {
        for missing in [Missing::Debugging, Missing::Cable, Missing::Unknown] {
            let mut u = phone();
            u.set_macs(Vec::new(), missing);
            let (help, tone) = u.help();
            assert_eq!(tone, Tone::Info);
            let steps = ["1. Open SideScreen on the Mac", "2. Connect", "USB data cable", "3. Turn on USB debugging", "4. Tap Allow", "5. Wait until your Mac appears"];
            let places: Vec<_> = steps.iter().map(|s| help.find(s).unwrap_or_else(|| panic!("{s:?} is missing: {help}"))).collect();
            assert!(places.is_sorted(), "{help}");
        }
        let help = |missing, n: usize| {
            let mut u = phone();
            u.set_macs((0..n).map(|i| mac(i as u8, "MacBook", Status::Disconnected)).collect(), missing);
            u.help().0
        };
        for n in [0, 2] {
            for missing in [Missing::Debugging, Missing::Unknown, Missing::MacApp] {
                assert!(!help(missing, n).contains("no USB cable"), "{missing:?}");
            }
            assert!(help(Missing::Cable, n).contains("notices no USB cable"));
            assert!(help(Missing::Debugging, n).contains("USB debugging is off"));
            assert!(help(Missing::MacApp, n).contains("The cable works") && help(Missing::MacApp, n).contains("Open it there"));
            for missing in [Missing::Debugging, Missing::Cable, Missing::Unknown, Missing::MacApp] {
                let text = help(missing, n).to_lowercase();
                assert!(!["wi-fi", "wifi", "wireless", "network"].iter().any(|w| text.contains(w)), "{text}");
            }
        }
    }

    /// The list can change at any moment, also under the finger.
    #[test]
    fn a_tap_never_reaches_a_mac_that_just_took_the_place() {
        let mut u = with_macs(2);
        let (x, y) = u.position_of(Button::Mac([0; 32])).unwrap();
        u.touch(Touch::Down, x, y);
        u.set_macs(vec![mac(7, "Another Mac", Status::Available)], Missing::Unknown);
        assert_eq!(u.touch(Touch::Up, x, y), None);
    }

    #[test]
    fn long_lists_have_pages() {
        for (size, metrics) in screens() {
            let mut u = sized(size, metrics);
            u.set_macs(macs(9), Missing::Unknown);
            let mut seen = std::collections::HashSet::new();
            for _ in 0..12 {
                seen.extend(u.controls().into_iter().filter_map(|(b, _)| if let Button::Mac(id) = b { Some(id[0]) } else { None }));
                if u.position_of(Button::More).is_some() {
                    tap(&mut u, Button::More);
                }
            }
            assert_eq!(seen.len(), 9, "{size:?} {metrics:?}");
        }
    }

    #[test]
    fn sliding_off_a_button_cancels_it() {
        let mut u = with_macs(1);
        let (x, y) = u.position_of(Button::Mac([0; 32])).unwrap();
        u.touch(Touch::Down, x, y);
        u.touch(Touch::Move, 0.0, 0.0);
        assert_eq!(u.touch(Touch::Up, x, y), None);
    }

    #[test]
    fn waiting_animates_slowly_and_a_still_screen_not_at_all() {
        let mut u = with_macs(1);
        let now = Instant::now();
        assert_eq!(u.tick(now), None);
        u.take_dirty();
        u.show_connecting("MacBook");
        let mut redraws = 0;
        for ms in 0..4000 {
            u.tick(now + Duration::from_millis(ms));
            redraws += u32::from(u.take_dirty());
        }
        assert!((9..=12).contains(&redraws), "{redraws} redraws in 4 s");
    }

    #[test]
    fn a_quick_tap_stays_visible_for_a_moment() {
        let mut u = with_macs(1);
        tap(&mut u, Button::Mac([0; 32]));
        let now = Instant::now();
        assert!(u.flash.is_some());
        assert_eq!(u.tick(now), Some(now + FLASH_TIME));
        assert_eq!(u.tick(now + FLASH_TIME), None);
        assert!(u.flash.is_none());
    }

    #[test]
    fn everything_can_be_reached_with_arrow_keys() {
        let all = [Screen::Devices].into_iter().chain(PAGES.map(Screen::Page));
        for (screen, (size, metrics)) in all.flat_map(|s| screens().into_iter().map(move |m| (s.clone(), m))) {
            let mut u = sized(size, metrics);
            u.set_macs(macs(9), Missing::Unknown);
            u.set_trusted(trusted(9));
            u.set_message(Some(("Message.", Tone::Error)));
            u.screen = screen;
            u.leaf = 1;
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
        let mut u = with_macs(1);
        assert_eq!(u.enter(), None);
        u.move_focus(Direction::Next);
        u.move_focus(Direction::Next);
        assert_eq!(u.enter(), Some(Action::Connect([0; 32])));
    }

    #[test]
    fn controls_fit_on_every_screen_without_overlapping() {
        for (size, metrics) in screens() {
            let what = format!("{size:?} {metrics:?}");
            let area = Area::new(size, &metrics);
            let mut u = sized(size, metrics);
            for (n, message) in [0, 1, 2, 9].into_iter().flat_map(|n| [(n, None), (n, Some(("Message.", Tone::Info)))]) {
                u.set_macs(macs(n), Missing::Unknown);
                u.set_message(message);
                let l = u.devices_layout();
                let mut all: Vec<Rect> = l.rows.iter().map(|r| r.panel).collect();
                all.extend([l.sign, l.title, l.subtitle, l.help, l.menu]);
                all.extend(l.hero);
                all.extend(l.more);
                all.extend(l.dismiss);
                all.extend(l.empty);
                check(&all, &area, &format!("{n} Macs, {what}"));
                for r in &l.rows {
                    check(&[r.name, r.status, r.options], &Area { rect: r.panel, ..area }, &what);
                }
                assert!(n == 0 || !l.rows.is_empty(), "{what}");
                // Smaller than 48 dp only where a window cannot hold them.
                let (w, h) = (size.0 / metrics.density, size.1 / metrics.density);
                if w.max(h) >= 640.0 && w.min(h) >= 360.0 && metrics.insets == [0.0; 4] {
                    for (b, r) in u.controls() {
                        let side = r.w.min(r.h) / metrics.density;
                        assert!(side >= TOUCH_TARGET - 0.1, "{b:?} is {side} dp on {what}");
                    }
                }
            }
            for screen in [
                Screen::Comparing { number: "123456".into(), confirmed: false },
                Screen::Comparing { number: "123456".into(), confirmed: true },
                Screen::Connecting,
                Screen::Reconnecting,
                Screen::Forgetting([0; 32]),
                Screen::Streaming { menu: false },
                Screen::Streaming { menu: true },
            ] {
                u.screen = screen;
                check_card(&u, &area, &what);
            }
            u.connected = true;
            u.set_macs(vec![Mac { status: Status::Connected, ..macs(1).remove(0) }], Missing::Unknown);
            u.screen = Screen::Forgetting([0; 32]);
            check_card(&u, &area, &what);
            let u = streaming(size, metrics);
            check(&u.controls().iter().map(|c| c.1).collect::<Vec<_>>(), &area, &what);
        }
    }

    #[test]
    fn a_screen_reader_hears_every_control_and_change() {
        let mut u = phone();
        u.set_macs(macs(2), Missing::Unknown);
        assert_eq!(u.take_announcement().as_deref(), Some("Sita's MacBook Pro 0 is available"));
        assert_eq!(u.take_announcement(), None);
        u.show_number("MacBook", "123456");
        assert!(u.take_announcement().unwrap().contains("1 2 3 4 5 6"));
        u.show_devices();
        u.set_message(Some(("Refused.", Tone::Error)));
        assert_eq!(u.take_announcement().as_deref(), Some("Refused."));
        u.show_connected("Test Mac");
        assert_eq!(u.take_announcement().as_deref(), Some("Connected to Test Mac"));
        u.show_reconnecting();
        assert!(u.take_announcement().unwrap().contains("Reconnecting"));
        // Every control has a node in the same place.
        let mut many = with_macs(9);
        many.set_message(Some(("Message.", Tone::Error)));
        for u in [u, many] {
            for (b, r) in u.controls() {
                assert!(u.nodes().iter().any(|n| n.rect == r), "{b:?}");
            }
        }
    }

    /// Connected, with a 16:9 picture.
    pub(crate) fn streaming(size: (f32, f32), metrics: Metrics) -> Ui {
        let mut u = sized(size, metrics);
        u.show_connected("Test Mac");
        let k = (size.0 / 1920.0).min(size.1 / 1080.0);
        let (w, h) = (1920.0 * k, 1080.0 * k);
        u.set_video(Some((Rect::new((size.0 - w) / 2.0, (size.1 - h) / 2.0, w, h), (1920, 1080))));
        u.show_picture();
        u
    }

    pub(crate) const PAGES: [Page; 6] = [Page::Menu, Page::Trusted, Page::Help, Page::Settings, Page::Diagnostics, Page::About];

    fn trusted(n: u8) -> Vec<TrustedMac> {
        macs(n).into_iter().map(|m| TrustedMac { id: m.id, name: m.name, key: "1a2b3c4d".into(), since: (m.id[0] != 1).then(|| "25 Dec 2026".into()) }).collect()
    }

    fn about() -> About {
        About { version: "1.2.3".into(), build: "42a6b45".into(), android: "9 (API 28)".into(), phone: "Pixel 6 Pro".into() }
    }

    /// Every leaf of a page.
    fn leaves(u: &mut Ui, page: Page, mut look: impl FnMut(&Ui)) {
        u.go_to(Screen::Page(page));
        let mut turned = 0;
        loop {
            look(u);
            if u.position_of(Button::NextLeaf).is_none() {
                break;
            }
            tap(u, Button::NextLeaf);
            turned += 1;
            assert!(turned < 60, "{page:?} never ends");
        }
        for _ in 0..turned {
            tap(u, Button::PreviousLeaf);
        }
        assert_eq!((u.leaf, u.position_of(Button::PreviousLeaf)), (0, None));
    }

    fn read(u: &mut Ui, page: Page) -> String {
        let mut out = String::new();
        leaves(u, page, |u| out.extend(u.nodes().iter().map(|n| n.label.clone() + "\n")));
        out
    }

    #[test]
    fn the_menu_leads_everywhere_and_back() {
        let mut u = with_macs(1);
        for page in PAGES.into_iter().filter(|p| *p != Page::Menu) {
            assert_eq!(tap(&mut u, Button::Open(Page::Menu)), None);
            assert_eq!(tap(&mut u, Button::Open(page)), None);
            assert_eq!(u.screen, Screen::Page(page));
            assert_eq!(u.take_announcement().as_deref(), Some(page.title()));
            // Back key and button do the same.
            assert_eq!(u.back(), Back::Handled(None));
            assert_eq!(u.screen, Screen::Page(Page::Menu));
            tap(&mut u, Button::Open(page));
            tap(&mut u, Button::Up);
            assert_eq!(u.screen, Screen::Page(Page::Menu));
            assert_eq!(u.back(), Back::Handled(None));
            assert_eq!(u.screen, Screen::Devices);
        }
        tap(&mut u, Button::Open(Page::Menu));
        tap(&mut u, Button::Home);
        assert_eq!((u.back(), &u.screen), (Back::LeaveApp, &Screen::Devices));
    }

    #[test]
    fn pages_go_on_with_the_picture_behind_them() {
        let mut u = streaming((2400.0, 1080.0), Metrics { density: 2.625, ..Metrics::default() });
        tap(&mut u, Button::Menu);
        tap(&mut u, Button::Open(Page::Menu));
        assert!(u.is_connected() && !u.controls_mac(), "touches belong to the page");
        assert_eq!(u.overlay().map(|r| (r.w, r.h)), Some((2400.0, 1080.0)));
        assert!(says(&u, "Back to the picture") && says(&u, "Connected to Test Mac"));
        tap(&mut u, Button::Open(Page::Help));
        u.back();
        tap(&mut u, Button::Home);
        assert!(u.screen == Screen::Streaming { menu: false } && u.controls_mac() && u.hint);
        // The connection ends or breaks while a page is open.
        u.go_to(Screen::Page(Page::About));
        u.show_devices();
        assert!(u.screen == Screen::Page(Page::About) && !u.is_connected(), "nobody is thrown out of a page");
        u.back();
        u.back();
        assert_eq!(u.screen, Screen::Devices);
        let mut u = streaming((2400.0, 1080.0), Metrics { density: 2.625, ..Metrics::default() });
        u.go_to(Screen::Page(Page::About));
        u.show_reconnecting();
        assert_eq!(u.screen, Screen::Reconnecting);
        // The first picture arrives behind a page.
        let mut u = phone();
        u.show_connected("Test Mac");
        u.go_to(Screen::Page(Page::About));
        u.show_picture();
        u.go_to(Screen::Streaming { menu: false });
        assert!(u.controls_mac());
    }

    #[test]
    fn trusted_macs_can_be_seen_and_forgotten() {
        let mut u = with_macs(3);
        assert!(read(&mut u, Page::Trusted).contains("No trusted Macs"));
        u.set_trusted(trusted(3));
        let text = read(&mut u, Page::Trusted);
        for part in ["Sita's MacBook Pro 0, Trusted. Available, ID 1a2b3c4d, Trusted since 25 Dec 2026", "Sita's MacBook Pro 1, Trusted. Disconnected, ID 1a2b3c4d\n", "Forget Sita's MacBook Pro 2, button"] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
        for by in [Button::Keep, Button::Forget] {
            tap(&mut u, Button::Options([1; 32]));
            assert!(says(&u, "no longer trust Sita's MacBook Pro 1") && says(&u, "compare the number"));
            let action = tap(&mut u, by);
            assert_eq!(action, (by == Button::Forget).then_some(Action::Forget([1; 32])));
            assert_eq!(u.screen, Screen::Page(Page::Trusted), "back where it was asked");
        }
        // The app reports how it went; a failure is not a success.
        u.set_trusted(trusted(3).into_iter().filter(|m| m.id[0] != 1).collect());
        u.set_message(Some(("this could not be saved", Tone::Warning)));
        let text = read(&mut u, Page::Trusted);
        assert!(!text.contains("Pro 1") && text.contains("could not be saved") && !text.contains("Dismiss"));
        assert!(read(&mut u, Page::Help).contains("could not be saved"), "a warning is seen everywhere");
        u.set_message(Some(("Forgotten.", Tone::Info)));
        assert!(!read(&mut u, Page::Help).contains("Forgotten."));
        u.go_to(Screen::Page(Page::Trusted));
        assert_eq!(tap(&mut u, Button::Dismiss), Some(Action::Dismiss));
        // It says so if this ends the connection.
        u.show_connected("Sita's MacBook Pro 0");
        u.set_macs(vec![Mac { status: Status::Connected, ..macs(1).remove(0) }], Missing::Unknown);
        u.go_to(Screen::Page(Page::Trusted));
        tap(&mut u, Button::Options([0; 32]));
        assert!(says(&u, "This ends the connection."));
        u.press(Button::Keep);
        tap(&mut u, Button::Options([2; 32]));
        assert!(!says(&u, "This ends the connection."));
        u.show_devices();
        assert_eq!(u.screen, Screen::Forgetting([2; 32]), "a question stays");
    }

    #[test]
    fn help_covers_every_step_over_usb_only() {
        let text = read(&mut phone(), Page::Help);
        assert!(text.contains("SideScreen uses USB only. Wi-Fi and network connections are not supported."));
        for part in ["Applications", "USB data cable", "Developer options", "tap Allow", "Same number", "trusted Mac", "Disconnect", "Screen Recording"] {
            assert!(text.contains(part), "{part:?} is missing");
        }
        let rest = text.replace(pages::USB_ONLY, "").to_lowercase();
        assert!(!["wi-fi", "wireless", "network"].iter().any(|w| rest.contains(w)));
    }

    #[test]
    fn about_shows_what_the_app_reports() {
        let mut u = phone();
        u.set_about(about());
        let text = read(&mut u, Page::About);
        for part in ["Version: 1.2.3", "Build: 42a6b45", "Android: 9 (API 28)", "This phone: Pixel 6 Pro", pages::USB_ONLY, "MIT"] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
        assert!(read(&mut u, Page::Menu).contains("Version 1.2.3"));
    }

    #[test]
    fn settings_show_what_is_used_and_report_every_change() {
        let mut u = phone();
        u.go_to(Screen::Page(Page::Settings));
        let text = read(&mut u, Page::Settings);
        for label in ["Screen rotation: Auto, selected, button", "Screen rotation: Portrait, button", "Touch controls the Mac: On, selected, button", "Picture size: Fit, selected, button"] {
            assert!(text.lines().any(|l| l == label), "{label:?} is missing in {text}");
        }
        let start = PhoneSettings::default();
        assert_eq!(tap_setting(&mut u, Button::Rotation(Rotation::Auto)), None, "nothing changes");
        let portrait = PhoneSettings { rotation: Rotation::Portrait, ..start };
        assert_eq!(tap_setting(&mut u, Button::Rotation(Rotation::Portrait)), Some(Action::Set(portrait)));
        let text = read(&mut u, Page::Settings);
        assert!(text.contains("Screen rotation: Portrait, selected") && !text.contains("Screen rotation: Auto, selected"));
        assert_eq!(tap_setting(&mut u, Button::TouchInput(false)), Some(Action::Set(PhoneSettings { touch: false, ..portrait })));
        let all = PhoneSettings { rotation: Rotation::Portrait, touch: false, scaling: Scaling::Fill, ..start };
        assert_eq!(tap_setting(&mut u, Button::Scaling(Scaling::Fill)), Some(Action::Set(all)));
        for resolution in [Resolution::Qhd, Resolution::Hd, Resolution::FullHd] {
            assert_eq!(tap_setting(&mut u, Button::Resolution(resolution)), Some(Action::Set(PhoneSettings { resolution, ..all })));
            assert!(read(&mut u, Page::Settings).contains(&format!("Resolution: {}, selected", resolution.name())));
        }
        u.back();
        assert!(says(&u, "Settings, Touch is off, button"));
        // While streaming, the state of touch is visible, too.
        for touch in [true, false] {
            let mut u = streaming((1080.0, 2400.0), Metrics { density: 2.625, ..Metrics::default() });
            u.set_settings(PhoneSettings { touch, ..start });
            assert_eq!(says(&u, "Touch is off"), !touch);
            u.back();
            assert_eq!(says(&u, "Touch is off"), !touch);
        }
        // An older Mac app does not know the choice, and the phone says so.
        let mut u = streaming((1080.0, 2400.0), Metrics { density: 2.625, ..Metrics::default() });
        u.go_to(Screen::Page(Page::Settings));
        assert!(!read(&mut u, Page::Settings).contains("Update SideScreen on the Mac"));
        u.set_host_limits(false);
        assert!(read(&mut u, Page::Settings).contains("Update SideScreen on the Mac"));
        // Loaded settings are shown, not reported as a change.
        let mut u = phone();
        u.set_settings(all);
        u.go_to(Screen::Page(Page::Settings));
        let text = read(&mut u, Page::Settings);
        assert!(text.contains("Picture size: Fill, selected") && text.contains("Touch controls the Mac: Off, selected"));
    }

    /// Turn to the leaf of the settings that has this button, and tap it.
    fn tap_setting(u: &mut Ui, b: Button) -> Option<Action> {
        while u.position_of(Button::PreviousLeaf).is_some() {
            u.press(Button::PreviousLeaf);
        }
        while u.position_of(b).is_none() && u.position_of(Button::NextLeaf).is_some() {
            u.press(Button::NextLeaf);
        }
        tap(u, b)
    }

    #[test]
    fn every_new_setting_can_be_reached_and_changed() {
        for (size, metrics) in [((1080.0, 2400.0), 2.625), ((720.0, 1280.0), 2.0), ((1280.0, 720.0), 2.0), ((2560.0, 1600.0), 2.0)].map(|(s, d)| (s, Metrics { density: d, ..Metrics::default() })) {
            let mut u = sized(size, metrics);
            u.go_to(Screen::Page(Page::Settings));
            let mut expected = PhoneSettings::default();
            for change in [
                Change::Mode(ScreenMode::Extend),
                Change::Resolution(Resolution::Custom),
                Change::Width(-100),
                Change::Height(10),
                Change::Fps(30),
                Change::Scaling(Scaling::Custom),
                Change::Zoom(25),
                Change::Across(10),
                Change::Down(-10),
                Change::Stretch(true),
                Change::Volume(-10),
                Change::Muted(true),
                Change::Audio(false),
                Change::ResetAll,
            ] {
                let button = match change {
                    Change::Resolution(r) => Button::Resolution(r),
                    Change::Scaling(c) => Button::Scaling(c),
                    other => Button::Change(other),
                };
                expected = expected.with(change);
                assert_eq!(tap_setting(&mut u, button), Some(Action::Set(expected)), "{change:?} on {size:?}");
            }
        }
    }

    #[test]
    fn audio_is_only_called_active_while_it_is_heard() {
        let mut u = streaming((1080.0, 2400.0), Metrics { density: 2.625, ..Metrics::default() });
        u.go_to(Screen::Page(Page::Settings));
        for (sound, said) in [
            (Sound::Unknown, "Waiting for the Mac's sound."),
            (Sound::Waiting, "Waiting for the Mac's sound."),
            (Sound::Failed("No output.".into()), "Audio unavailable. No output."),
            (Sound::Playing, "Audio active."),
        ] {
            u.set_live(None, sound);
            let text = read(&mut u, Page::Settings);
            assert!(text.contains(said), "{said:?} in {text}");
            assert_eq!(text.contains("Audio active"), said == "Audio active.");
        }
        u.set_settings(PhoneSettings { muted: true, ..PhoneSettings::default() });
        assert!(read(&mut u, Page::Settings).contains("Audio muted."));
        u.set_live(None, Sound::Failed("Gone.".into()));
        assert!(read(&mut u, Page::Settings).contains("Audio unavailable"), "muted does not hide a failure");
    }

    #[test]
    fn the_volume_follows_a_dragging_finger() {
        let mut u = phone();
        u.go_to(Screen::Page(Page::Settings));
        while u.slider().is_none() {
            assert!(u.position_of(Button::NextLeaf).is_some(), "no volume bar");
            u.press(Button::NextLeaf);
        }
        let bar = u.slider().unwrap();
        let y = bar.center().1;
        let volume = |a: Option<Action>| match a {
            Some(Action::Set(s)) => Some(s.volume),
            _ => None,
        };
        assert_eq!(volume(u.touch(Touch::Down, bar.x + bar.w / 2.0, y)), Some(50));
        assert_eq!(volume(u.touch(Touch::Move, bar.x - 50.0, y - 500.0)), Some(0));
        assert_eq!(volume(u.touch(Touch::Move, bar.x + bar.w * 2.0, y)), Some(100));
        assert_eq!(u.touch(Touch::Up, bar.x + bar.w, y), None, "was chosen already");
        assert_eq!(u.screen, Screen::Page(Page::Settings));
    }



    #[test]
    fn diagnostics_never_make_anything_up() {
        let mut u = phone();
        u.set_about(about());
        let text = read(&mut u, Page::Diagnostics);
        for part in ["State: Not connected", "USB debugging: Not available", "Power by cable: Not available", "USB connection: No Mac can be reached", "Search: Looking for a Mac",
            "Trusted Macs: 0", "Last connected: Not available", "Last error: None since the start", "Resolution: Not available", "Shown per second: Not available",
            "Shown so far: Not available", "Version: 1.2.3", "Android: 9 (API 28)"] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
        u.set_macs(Vec::new(), Missing::MacApp);
        assert!(read(&mut u, Page::Diagnostics).contains("USB connection: Works, but SideScreen does not answer"));

        let known = Diagnostics {
            debugging: Some(true), power: Some(false), rate: Some(29.6), pictures: Some(1234),
            last_error: Some("Connection lost (14:05)".into()), last_connection: Some("25 Dec 2026, 14:04".into()),
        };
        // Values of the picture belong to a connection.
        u.set_macs(macs(1), Missing::Unknown);
        u.set_trusted(trusted(1));
        u.set_diagnostics(known.clone());
        let text = read(&mut u, Page::Diagnostics);
        assert!(text.contains("Search: Mac found") && text.contains("Shown per second: Not available") && text.contains("Shown so far: Not available"));
        let mut u = streaming((1080.0, 2400.0), Metrics { density: 2.625, ..Metrics::default() });
        u.set_trusted(trusted(1));
        u.set_diagnostics(known.clone());
        let text = read(&mut u, Page::Diagnostics);
        for part in ["State: Connected to Test Mac", "USB debugging: On", "Power by cable: No", "USB connection: Works", "Trusted Macs: 1", "Last connected: 25 Dec 2026, 14:04",
            "Last error: Connection lost (14:05)", "Resolution: 1920 × 1080", "Shown per second: 30 pictures", "Shown so far: 1234 pictures"] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
        // A new value is drawn, the same one is not.
        u.go_to(Screen::Page(Page::Diagnostics));
        u.take_dirty();
        u.set_diagnostics(known.clone());
        assert!(!u.take_dirty());
        u.set_diagnostics(Diagnostics { pictures: Some(1235), ..known });
        assert!(u.take_dirty());
    }

    #[test]
    fn pages_fit_on_every_screen() {
        for (size, metrics) in screens() {
            let what = format!("{size:?} {metrics:?}");
            let area = Area::new(size, &metrics);
            let mut u = sized(size, metrics);
            u.set_macs(macs(3), Missing::Unknown);
            u.set_trusted(trusted(3));
            u.set_about(about());
            u.set_message(Some((MESSAGES[10], Tone::Error)));
            for page in PAGES {
                let mut seen = 0;
                leaves(&mut u, page, |u| {
                    let (items, l) = u.page_layout(page);
                    let mut all: Vec<Rect> = l.places.iter().map(|p| p.rect).collect();
                    all.extend([l.back, l.title]);
                    all.extend(l.footer.into_iter().flatten());
                    check(&all, &area, &format!("{page:?}, {what}"));
                    for p in &l.places {
                        assert_eq!(p.item, seen, "{page:?} skips nothing on {what}");
                        seen += 1;
                        let item = &items[p.item];
                        assert_eq!(p.buttons.len(), item.buttons().len(), "{item:?}");
                        let mut parts = p.buttons.clone();
                        parts.extend((!matches!(item, Item::Link { .. })).then_some(p.words));
                        check(&parts, &Area { rect: p.rect, ..area }, &what);
                    }
                    assert!(!matches!(l.places.last().map(|p| &items[p.item]), Some(Item::Heading(_))), "a headline alone on {what}");
                    let (w, h) = (size.0 / metrics.density, size.1 / metrics.density);
                    if w.min(h) >= 360.0 && w.max(h) >= 640.0 && metrics.insets == [0.0; 4] {
                        for (b, r) in u.controls() {
                            assert!(r.w.min(r.h) / metrics.density >= TOUCH_TARGET - 0.1, "{b:?} is too small on {what}");
                        }
                    }
                    for (b, r) in u.controls() {
                        assert!(u.nodes().iter().any(|n| n.rect == r && n.label.ends_with("button")), "{b:?} is silent");
                    }
                });
                assert_eq!(seen, u.items(page).len(), "{page:?} on {what}");
            }
        }
    }

    #[test]
    fn a_swipe_turns_the_page_and_presses_nothing() {
        let mut u = phone();
        u.go_to(Screen::Page(Page::Help));
        let swipe = |u: &mut Ui, from: f32, to: f32| {
            u.touch(Touch::Down, 500.0, from);
            u.touch(Touch::Move, 500.0, (from + to) / 2.0);
            u.touch(Touch::Up, 500.0, to)
        };
        assert_eq!(swipe(&mut u, 1500.0, 500.0), None);
        assert_eq!((u.leaf, u.screen.clone()), (1, Screen::Page(Page::Help)));
        swipe(&mut u, 500.0, 1500.0);
        assert_eq!(u.leaf, 0);
        swipe(&mut u, 500.0, 1500.0);
        assert_eq!(u.leaf, 0, "nothing before the first");
        // With keys, too.
        u.focus = Some(Button::NextLeaf);
        while u.position_of(Button::NextLeaf).is_some() {
            assert_eq!(u.enter(), None);
        }
        assert_eq!(u.focus, Some(Button::PreviousLeaf));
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
        let mut u = phone();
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

    fn check_card(u: &Ui, area: &Area, what: &str) {
        let (l, _) = u.card().unwrap();
        check(&[l.panel], area, what);
        let mut parts = l.buttons.clone();
        parts.extend(l.link);
        parts.extend(l.number);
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
}
