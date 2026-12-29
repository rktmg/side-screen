//! What the menu and the pages behind it say, and where it goes.
//!
//! A page is a list of parts below each other. If they do not all fit, they are
//! spread over several leaves, to be turned with buttons, a swipe or keys: that
//! works the same for fingers, keyboards and screen readers.

use crate::canvas::Rect;
use crate::layout::{Area, TOUCH_TARGET};
use crate::{Button, Font, MacId, Missing, Status, Tone, Ui};
use sidescreen_core::phone::{is_supported_size, Change, PhoneSettings, Resolution, Rotation, Scaling, ScreenMode};
use sidescreen_input::Placement;

/// The menu and what it leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Menu,
    Trusted,
    Help,
    Settings,
    Diagnostics,
    About,
}

impl Page {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Page::Menu => "Menu",
            Page::Trusted => "Trusted Macs",
            Page::Help => "Help",
            Page::Settings => "Settings",
            Page::Diagnostics => "Diagnostics",
            Page::About => "About",
        }
    }
}

/// A Mac that this phone trusts. Nothing in here is secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedMac {
    pub id: MacId,
    pub name: String,
    /// The beginning of its public key.
    pub key: String,
    /// The day of the first connection, if it is known.
    pub since: Option<String>,
}

/// This app and the phone it runs on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct About {
    pub version: String,
    pub build: String,
    pub android: String,
    pub phone: String,
}

/// What the app has measured or was told. `None` if it does not know.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Diagnostics {
    pub debugging: Option<bool>,
    pub power: Option<bool>,
    /// Pictures shown: per second, and since the connection began.
    pub rate: Option<f32>,
    pub pictures: Option<u64>,
    pub last_error: Option<String>,
    pub last_connection: Option<String>,
}

/// What the Mac says that it shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Shown {
    pub extended: bool,
    /// The size of that screen.
    pub width: u32,
    pub height: u32,
    /// Pictures per second at most.
    pub fps: u16,
    /// Why something that was asked for is not so.
    pub note: String,
    /// The size of the picture that the decoder plays, or zeroes.
    pub video: (u32, u32),
}

/// What is known about the Mac's sound.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Sound {
    /// Not connected, so nothing is known.
    #[default]
    Unknown,
    /// Asked for, not heard yet.
    Waiting,
    /// It is being played now.
    Playing,
    /// Why it cannot be.
    Failed(String),
}

/// One part of a page.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item {
    Heading(&'static str),
    Text(String),
    /// Something the user should know now; can be dismissed unless it is a warning.
    Message(String, Tone),
    /// A name and its value.
    Fact(&'static str, String),
    /// Leads somewhere else.
    Link { button: Button, title: &'static str, note: String },
    Mac { id: MacId, name: String, lines: Vec<String> },
    /// One of several; `true` marks the one in use.
    Choice { title: &'static str, note: String, options: Vec<(Button, &'static str, bool)> },
    /// Where the picture will be on the phone's screen: the screen's width by
    /// height, and the picture in parts of it (left, top, width, height).
    Preview { screen: (f32, f32), picture: [f32; 4] },
    /// A level from 0 to 100 that a finger can drag.
    Slider { title: &'static str, percent: u8 },
}

/// Buttons beside each other in a choice.
pub(crate) fn columns(options: usize) -> usize {
    match options {
        0..=3 => options.max(1),
        4 => 2,
        _ => 3,
    }
}

/// Height of the buttons of a choice, in dp.
fn choice_height(options: usize) -> f32 {
    let rows = options.div_ceil(columns(options)) as f32;
    rows * TOUCH_TARGET + (rows - 1.0).max(0.0) * 4.0
}

const PREVIEW: f32 = 120.0;

/// Sizes in dp at normal text size.
pub(crate) const TEXT: f32 = 17.0;
pub(crate) const HEADING: f32 = 20.0;
const LINE: f32 = 24.0;
const GAP: f32 = 12.0;
const HEADER: f32 = 56.0;
const FOOTER: f32 = TOUCH_TARGET + GAP;

/// How wide text is before it is drawn, in parts of its size.
pub(crate) struct Widths([f32; 95]);

impl Widths {
    /// Wider than most fonts.
    pub fn unknown() -> Self {
        Self([0.6; 95])
    }

    pub fn of(font: &mut Font) -> Self {
        Self(std::array::from_fn(|i| font.text_width(&char::from(b' ' + i as u8).to_string(), 100.0) / 100.0))
    }

    fn width(&self, text: &str) -> f32 {
        text.chars().map(|c| (c as usize).checked_sub(32).and_then(|i| self.0.get(i)).copied().unwrap_or(0.7)).sum()
    }

    /// Lines that `text` needs. `room` is in parts of its size.
    pub fn lines(&self, text: &str, room: f32) -> usize {
        let (mut lines, mut used) = (1, 0.0);
        for word in text.split_whitespace() {
            let w = self.width(word);
            let space = if used > 0.0 { self.0[0] } else { 0.0 };
            if used > 0.0 && used + space + w > room {
                lines += 1;
                used = w;
            } else {
                used += space + w;
            }
        }
        lines
    }
}

/// Where a part is, in pixels.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub item: usize,
    pub rect: Rect,
    /// The part of it that is not a button.
    pub words: Rect,
    /// In the order of [`Item::buttons`].
    pub buttons: Vec<Rect>,
}

#[derive(Debug, Clone)]
pub(crate) struct PageLayout {
    /// Pixels per dp for shapes and for text.
    pub scale: f32,
    pub text: f32,
    pub back: Rect,
    pub title: Rect,
    /// The parts on this leaf.
    pub places: Vec<Place>,
    pub leaf: usize,
    pub leaves: usize,
    /// "Previous", which leaf it is, and "Next", if there are several.
    pub footer: Option<[Rect; 3]>,
}

impl PageLayout {
    pub fn new(area: &Area, items: &[Item], leaf: usize, widths: &Widths) -> Self {
        let f = area.font_scale;
        let margin = 16.0;
        let (mut k, step) = (area.density * area.largest_scale(), 0.95);
        // The largest part must fit on a leaf.
        let (w, h, heights) = loop {
            let (w, h) = (area.rect.w / k, area.rect.h / k);
            let inner = (w - 2.0 * margin).min(620.0);
            let heights: Vec<f32> = items.iter().map(|i| i.height(inner, f, widths)).collect();
            let room = h - HEADER - FOOTER - margin;
            let together = units(items).map(|u| height_of(items, &heights, u)).fold(0.0, f32::max);
            if w >= 288.0 && together <= room || k < area.density * 0.3 {
                break (w, h, heights);
            }
            k *= step;
        };
        let inner = (w - 2.0 * margin).min(620.0);
        let left = (w - inner) / 2.0;
        let px = |x: f32, y: f32, w: f32, h: f32| Rect::new(area.rect.x + x * k, area.rect.y + y * k, w * k, h * k);

        let mut starts = spread(items, &heights, h - HEADER - margin);
        if starts.len() > 1 {
            starts = spread(items, &heights, h - HEADER - FOOTER - margin);
        }
        let leaves = starts.len();
        let leaf = leaf.min(leaves - 1);
        let end = starts.get(leaf + 1).copied().unwrap_or(items.len());
        let mut y = HEADER;
        let mut places = Vec::new();
        for i in starts[leaf]..end {
            if i > starts[leaf] {
                y += gap(&items[i - 1], &items[i]);
            }
            let rect = px(left, y, inner, heights[i]);
            let beside = |w: f32| px(left, y, inner - w, heights[i]);
            let (words, buttons) = match &items[i] {
                Item::Mac { .. } => {
                    let bw = 60.0 + 28.0 * f;
                    (beside(bw + 20.0), vec![px(left + inner - bw - 12.0, y + (heights[i] - TOUCH_TARGET) / 2.0, bw, TOUCH_TARGET)])
                }
                Item::Message(_, tone) if *tone != Tone::Warning => {
                    (beside(TOUCH_TARGET + 8.0), vec![px(left + inner - TOUCH_TARGET, y, TOUCH_TARGET, TOUCH_TARGET)])
                }
                Item::Link { .. } => (rect, vec![rect]),
                Item::Choice { options, .. } => {
                    let across = columns(options.len());
                    let bw = inner / across as f32;
                    let grid = choice_height(options.len());
                    let top = y + heights[i] - grid;
                    let buttons = (0..options.len())
                        .map(|b| px(left + (b % across) as f32 * bw, top + (b / across) as f32 * (TOUCH_TARGET + 4.0), bw, TOUCH_TARGET))
                        .collect();
                    (px(left, y, inner, heights[i] - grid - 8.0), buttons)
                }
                _ => (rect, Vec::new()),
            };
            places.push(Place { item: i, rect, words, buttons });
            y += heights[i];
        }
        let footer = (leaves > 1).then(|| {
            let (y, bw) = (h - margin - TOUCH_TARGET, ((inner - 2.0 * GAP) / 3.0).min(150.0));
            [(left, bw), (left + bw + GAP, inner - 2.0 * (bw + GAP)), (left + inner - bw, bw)].map(|(x, w)| px(x, y, w, TOUCH_TARGET))
        });
        Self {
            scale: k,
            text: k * f,
            back: px(left - 8.0, 4.0, TOUCH_TARGET, TOUCH_TARGET),
            title: px(left + 48.0, 4.0, inner - 48.0, TOUCH_TARGET),
            places,
            leaf,
            leaves,
            footer,
        }
    }
}

fn gap(above: &Item, below: &Item) -> f32 {
    match (above, below) {
        (_, Item::Heading(_)) | (Item::Choice { .. }, _) => 20.0,
        (Item::Heading(_), _) => 4.0,
        (Item::Fact(..), Item::Fact(..)) => 6.0,
        (Item::Link { .. }, Item::Link { .. }) => 8.0,
        _ => GAP,
    }
}

/// Parts that stay together: a headline and what follows it.
fn units(items: &[Item]) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at;
        while matches!(items.get(at), Some(Item::Heading(_))) {
            at += 1;
        }
        at = (at + 1).min(items.len());
        (start < items.len()).then_some(start..at)
    })
}

fn height_of(items: &[Item], heights: &[f32], unit: std::ops::Range<usize>) -> f32 {
    unit.clone().map(|i| heights[i] + if i > unit.start { gap(&items[i - 1], &items[i]) } else { 0.0 }).sum()
}

/// The first part of every leaf, each with `room` dp.
fn spread(items: &[Item], heights: &[f32], room: f32) -> Vec<usize> {
    let mut starts = vec![0];
    let mut used = 0.0;
    for unit in units(items) {
        let own = height_of(items, heights, unit.clone());
        let before = if used > 0.0 { gap(&items[unit.start - 1], &items[unit.start]) } else { 0.0 };
        if used > 0.0 && used + before + own > room {
            starts.push(unit.start);
            used = own;
        } else {
            used += before + own;
        }
    }
    starts
}

impl Item {
    /// In dp, for text of the scale `f` in a column of `width` dp.
    fn height(&self, width: f32, f: f32, widths: &Widths) -> f32 {
        // A little less than there is, because glyphs are placed on pixels.
        let lines = |text: &str, width: f32| widths.lines(text, width * 0.98 / (TEXT * f)) as f32 * LINE * f;
        match self {
            Item::Heading(_) => 28.0 * f,
            Item::Text(t) => lines(t, width),
            Item::Message(t, Tone::Warning) => lines(t, width),
            Item::Message(t, _) => lines(t, width - TOUCH_TARGET - 8.0).max(TOUCH_TARGET),
            Item::Fact(name, value) => {
                let [(_, a), (_, b)] = fact_columns(width);
                lines(name, a).max(lines(value, b))
            }
            Item::Link { .. } if is_wide(width) => TOUCH_TARGET,
            Item::Link { .. } => 48.0 * f + 14.0,
            Item::Choice { note, options, .. } => 28.0 * f + lines(note, width) + 8.0 + choice_height(options.len()),
            Item::Preview { .. } => PREVIEW,
            Item::Slider { .. } => 28.0 * f + TOUCH_TARGET,
            Item::Mac { lines, .. } => (28.0 + 22.0 * lines.len() as f32) * f + 24.0,
        }
    }

    /// What a screen reader reads out for the whole part.
    pub fn spoken(&self) -> String {
        match self {
            Item::Heading(t) => (*t).into(),
            Item::Text(t) | Item::Message(t, _) => t.clone(),
            Item::Fact(name, value) => format!("{name}: {value}"),
            Item::Link { title, note, .. } => format!("{title}, {note}, button"),
            Item::Mac { name, lines, .. } => format!("{name}, {}", lines.join(", ")),
            Item::Choice { title, note, .. } => format!("{title}. {note}"),
            Item::Preview { .. } => "Preview of the picture on this phone".into(),
            Item::Slider { title, percent } => format!("{title}, {percent} percent"),
        }
    }

    /// The part as one button, or the buttons in it, and their spoken names.
    pub fn buttons(&self) -> Vec<(Button, String)> {
        match self {
            Item::Link { button, .. } => vec![(*button, self.spoken())],
            Item::Mac { id, name, .. } => vec![(Button::Options(*id), format!("Forget {name}, button"))],
            Item::Message(_, tone) if *tone != Tone::Warning => vec![(Button::Dismiss, "Dismiss this message, button".into())],
            Item::Choice { title, options, .. } => options
                .iter()
                .map(|(button, name, used)| (*button, format!("{title}: {name}{}, button", if *used { ", selected" } else { "" })))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Room for a link and its note beside each other, in dp.
pub(crate) fn is_wide(width: f32) -> bool {
    width >= 480.0
}

/// Start and width of a name and its value.
pub(crate) fn fact_columns(width: f32) -> [(f32, f32); 2] {
    let first = (width * 0.42).min(230.0);
    [(0.0, first - 8.0), (first, width - first)]
}

impl Ui {
    pub(crate) fn items(&self, page: Page) -> Vec<Item> {
        let text = |t: &str| Item::Text(t.into());
        let mut out = Vec::new();
        if let Some((message, tone)) = &self.message {
            // A warning is seen everywhere, anything else where it belongs.
            if *tone == Tone::Warning || matches!(page, Page::Trusted | Page::Settings) {
                out.push(Item::Message(message.clone(), *tone));
            }
        }
        match page {
            Page::Menu => {
                let link = |button, title, note: String| Item::Link { button, title, note };
                out.push(if self.connected {
                    link(Button::Home, "Back to the picture", format!("Connected to {}", self.host))
                } else {
                    link(Button::Home, "Home", self.state_text())
                });
                let trusted = match self.trusted.len() {
                    0 => "None yet".into(),
                    1 => "1 Mac".into(),
                    n => format!("{n} Macs"),
                };
                out.push(link(Button::Open(Page::Trusted), Page::Trusted.title(), trusted));
                out.push(link(Button::Open(Page::Help), Page::Help.title(), "Connecting, step by step".into()));
                let touch = if self.settings.touch { "Resolution, rotation, touch" } else { "Touch is off" };
                out.push(link(Button::Open(Page::Settings), Page::Settings.title(), touch.into()));
                out.push(link(Button::Open(Page::Diagnostics), Page::Diagnostics.title(), "What works and what does not".into()));
                out.push(link(Button::Open(Page::About), Page::About.title(), format!("Version {}", self.about.version)));
            }
            Page::Trusted if self.trusted.is_empty() => {
                out.push(Item::Heading("No trusted Macs"));
                out.push(text("Connect to a Mac from the first screen. Once you have compared the number on both screens, it is listed here."));
            }
            Page::Trusted => {
                out.push(text("These Macs can use this phone as their screen without a new number. Forgetting one takes that away."));
                for mac in &self.trusted {
                    let state = match self.macs.iter().find(|m| m.id == mac.id) {
                        Some(m) if m.status == Status::Connected => "Connected",
                        Some(m) if m.status == Status::Connecting => "Connecting",
                        Some(m) if m.status == Status::Available && !m.trusted => "Available, but does not trust this phone",
                        Some(m) if m.status == Status::Available => "Available",
                        _ => "Disconnected",
                    };
                    let mut lines = vec![format!("Trusted. {state}"), format!("ID {}", mac.key)];
                    lines.extend(mac.since.as_ref().map(|day| format!("Trusted since {day}")));
                    out.push(Item::Mac { id: mac.id, name: mac.name.clone(), lines });
                }
            }
            Page::Help => {
                for (title, body) in HELP {
                    out.push(Item::Heading(title));
                    out.extend(body.iter().map(|t| text(t)));
                }
            }
            Page::Settings => self.settings_page(&mut out),
            Page::Diagnostics => out.extend(self.diagnosis()),
            Page::About => {
                let about = &self.about;
                out.push(text("SideScreen shows your Mac's screen on this phone, over USB."));
                out.push(Item::Fact("Version", about.version.clone()));
                out.push(Item::Fact("Build", about.build.clone()));
                out.push(Item::Fact("Android", about.android.clone()));
                out.push(Item::Fact("This phone", about.phone.clone()));
                out.push(Item::Heading("Connection"));
                out.push(text(USB_ONLY));
                out.push(Item::Heading("Security"));
                out.push(text("The picture and all input are encrypted. A Mac must be confirmed once, with a number on both screens. This phone's secret key stays on this phone."));
                out.push(Item::Heading("Source"));
                out.push(text("github.com/rktmg/side-screen, MIT license"));
            }
        }
        out
    }
}

impl Ui {
    /// Display mode, resolution, frame rate, picture size, rotation, touch,
    /// sound and the rest, in this order.
    fn settings_page(&self, out: &mut Vec<Item>) {
        let s = self.settings;
        let set = |change: Change, name: &'static str| (Button::Change(change), name, s.with(change) == s);
        // A step, which is never shown as chosen.
        let step = |change: Change, name: &'static str| (Button::Change(change), name, false);
        let choice = |title, note: String, options| Item::Choice { title, note, options };
        let shown = self.shown.as_ref().filter(|_| self.connected);

        let now = match shown {
            Some(d) if d.extended => " Now: a desktop of its own.",
            Some(_) => " Now: a copy of a screen of the Mac.",
            None => "",
        };
        out.push(choice(
            "Display mode",
            format!("Extend adds a second desktop to the Mac. Mirror shows what its screen shows.{now}"),
            ScreenMode::ALL.map(|m| set(Change::Mode(m), m.name())).into(),
        ));

        let (w, h) = s.size(self.screen_size());
        let mut note = match s.resolution {
            Resolution::Native => format!("This phone's screen: {w} × {h}."),
            _ => format!("Asks for {w} × {h}."),
        };
        if let Some(d) = shown {
            note.push_str(&format!(" The Mac shows {} × {}.", d.width, d.height));
            if d.video != (0, 0) {
                note.push_str(&format!(" The picture is {} × {}.", d.video.0, d.video.1));
            }
            if !d.note.is_empty() {
                note.push(' ');
                note.push_str(&d.note);
            }
        }
        if self.connected && !self.host_limits {
            note.push_str(" Update SideScreen on the Mac to choose this.");
        }
        if s.mode != ScreenMode::Extend {
            note.push_str(" Without Extend, never more than the Mac's screen has.");
        }
        // 4K only where something has that many pixels.
        let has_4k = self.screen_size().0.max(self.screen_size().1) >= 3840
            || shown.is_some_and(|d| d.width.max(d.height) >= 3840)
            || s.resolution == Resolution::Uhd;
        let options = Resolution::ALL.into_iter().filter(|r| *r != Resolution::Uhd || has_4k);
        out.push(choice("Resolution", note, options.map(|r| (Button::Resolution(r), r.name(), s.resolution == r)).collect()));
        if s.resolution == Resolution::Custom {
            let note = |name: &str, value: u32| {
                let support = if is_supported_size(s.custom) {
                    "Supported."
                } else {
                    "Not supported: 1080p is used. The longer side is 640 to 3840, the shorter 360 to 2160."
                };
                format!("{name}: {value}. {support}")
            };
            for (title, value, change) in [
                ("Custom width", s.custom.0, Change::Width as fn(i32) -> Change),
                ("Custom height", s.custom.1, Change::Height as fn(i32) -> Change),
            ] {
                let options = [(-100, "−100"), (-10, "−10"), (-2, "−2"), (100, "+100"), (10, "+10"), (2, "+2")];
                out.push(choice(title, note(title, value), options.map(|(by, name)| step(change(by), name)).into()));
            }
        }

        let now = shown.map_or(String::new(), |d| format!(" Now: at most {}.", d.fps));
        out.push(choice(
            "Frame rate",
            format!("Pictures per second, at most.{now}"),
            vec![set(Change::Fps(0), "As on Mac"), set(Change::Fps(30), "30"), set(Change::Fps(60), "60")],
        ));

        let how = match s.scaling {
            Scaling::Fit => "All of the Mac's screen, with black bars where the shapes differ.",
            Scaling::Fill => "No black bars; the edges are cut off.",
            Scaling::Native => "One pixel of the picture on one pixel of the phone.",
            Scaling::Custom => "Your own size and place.",
        };
        out.push(choice("Picture size", how.into(), Scaling::ALL.map(|c| (Button::Scaling(c), c.name(), s.scaling == c)).into()));
        if s.scaling != Scaling::Fit {
            out.push(self.preview());
        }
        if s.scaling == Scaling::Custom {
            let p = s.picture;
            out.push(choice(
                "Zoom",
                format!("{}% of the size that fits.", p.zoom),
                [(-25, "−25"), (-5, "−5"), (5, "+5"), (25, "+25")].map(|(by, n)| step(Change::Zoom(by), n)).into(),
            ));
            out.push(choice(
                "Position",
                format!("Across {}, down {}. 0 is the middle.", p.across, p.down),
                vec![
                    step(Change::Across(-10), "Left"),
                    step(Change::Down(-10), "Up"),
                    step(Change::Across(10), "Right"),
                    step(Change::Down(10), "Down"),
                    step(Change::Center, "Center"),
                ],
            ));
            out.push(choice(
                "Shape",
                "Keep the picture's shape, or stretch it to the phone's.".into(),
                vec![set(Change::Stretch(false), "Keep"), set(Change::Stretch(true), "Stretch")],
            ));
        }
        if s.scaling != Scaling::Fit {
            out.push(choice("Reset picture", "Back to Fit.".into(), vec![step(Change::ResetPicture, "Reset picture")]));
        }

        let rotation = |r| {
            let name = match r {
                Rotation::Auto => "Auto",
                Rotation::Portrait => "Portrait",
                Rotation::Landscape => "Landscape",
            };
            (Button::Rotation(r), name, s.rotation == r)
        };
        out.push(choice(
            "Screen rotation",
            "Auto follows the way you hold this phone.".into(),
            [Rotation::Auto, Rotation::Portrait, Rotation::Landscape].map(rotation).into(),
        ));
        out.push(choice(
            "Touch controls the Mac",
            "When off, the picture goes on, but touches and pointers on it do nothing. A keyboard still works.".into(),
            vec![(Button::TouchInput(true), "On", s.touch), (Button::TouchInput(false), "Off", !s.touch)],
        ));

        out.push(choice(
            "Audio",
            format!("The sound of the Mac on this phone. {}", self.sound_text()),
            vec![set(Change::Audio(true), "On"), set(Change::Audio(false), "Off")],
        ));
        if s.audio {
            out.push(Item::Slider { title: "Volume", percent: s.volume });
            out.push(choice(
                "Volume steps",
                "On top of this phone's media volume.".into(),
                vec![
                    step(Change::Volume(-10), "Quieter"),
                    (Button::Change(Change::Muted(!s.muted)), if s.muted { "Unmute" } else { "Mute" }, s.muted),
                    step(Change::Volume(10), "Louder"),
                ],
            ));
        }

        out.push(Item::Heading("Advanced"));
        out.push(choice(
            "All settings",
            "Forget every choice on this page. Trusted Macs stay.".into(),
            vec![(Button::Change(Change::ResetAll), "Reset to default", s == PhoneSettings::default())],
        ));
    }

    /// The sound in one sentence. "Audio active" only while it is heard.
    fn sound_text(&self) -> String {
        let s = self.settings;
        match &self.sound {
            _ if !s.audio => "Audio off.".into(),
            _ if !self.connected => "Connect to hear it.".into(),
            Sound::Failed(why) => format!("Audio unavailable. {why}"),
            Sound::Playing if s.muted || s.volume == 0 => "Audio muted.".into(),
            Sound::Playing => "Audio active.".into(),
            Sound::Unknown | Sound::Waiting => "Waiting for the Mac's sound.".into(),
        }
    }

    /// The phone's screen as the picture sees it.
    fn screen_size(&self) -> (u32, u32) {
        (self.size.0.max(1.0) as u32, self.size.1.max(1.0) as u32)
    }

    fn preview(&self) -> Item {
        let s = self.settings;
        let screen = self.screen_size();
        let stream = self.video.map_or_else(|| s.size(screen), |(_, size)| size);
        let picture = arrange(s, stream, screen).map_or([0.0, 0.0, 1.0, 1.0], |p| {
            [p.x / screen.0 as f32, p.y / screen.1 as f32, p.w / screen.0 as f32, p.h / screen.1 as f32]
        });
        Item::Preview { screen: (screen.0 as f32, screen.1 as f32), picture }
    }

    /// Only what is known; nothing is estimated.
    fn diagnosis(&self) -> Vec<Item> {
        let d = &self.diagnostics;
        let or_not = |v: Option<String>| v.unwrap_or_else(|| "Not available".into());
        let yes_no = |v: Option<bool>, yes: &str, no: &str| or_not(v.map(|v| if v { yes } else { no }.into()));
        let found = self.connected || self.available() > 0;
        let link = match self.missing {
            _ if found => "Works",
            Missing::MacApp => "Works, but SideScreen does not answer on the Mac",
            _ => "No Mac can be reached",
        };
        let search = match (self.connected, found) {
            (true, _) => "Connected",
            (_, true) => "Mac found",
            _ => "Looking for a Mac",
        };
        let live = |v: Option<String>| or_not(v.filter(|_| self.connected));
        vec![
            Item::Text("Measured on this phone, every second while this page is open.".into()),
            Item::Heading("Connection"),
            Item::Fact("State", if self.connected { format!("Connected to {}", self.host) } else { "Not connected".into() }),
            Item::Fact("USB debugging", yes_no(d.debugging, "On", "Off")),
            Item::Fact("Power by cable", yes_no(d.power, "Yes", "No")),
            Item::Fact("USB connection", link.into()),
            Item::Fact("Search", search.into()),
            Item::Fact("Trusted Macs", self.trusted.len().to_string()),
            Item::Fact("Last connected", or_not(d.last_connection.clone())),
            Item::Fact("Last error", d.last_error.clone().unwrap_or_else(|| "None since the start".into())),
            Item::Heading("Picture"),
            Item::Fact("Resolution", live(self.video.map(|(_, (w, h))| format!("{w} × {h}")))),
            Item::Fact("Shown per second", live(d.rate.map(|r| format!("{r:.0} pictures")))),
            Item::Fact("Shown so far", live(d.pictures.map(|n| format!("{n} pictures")))),
            Item::Heading("App"),
            Item::Fact("Version", self.about.version.clone()),
            Item::Fact("Android", self.about.android.clone()),
        ]
    }
}

pub(crate) const USB_ONLY: &str = "SideScreen uses USB only. Wi-Fi and network connections are not supported.";

/// Where a picture of size `stream` goes on a screen of size `screen`.
pub fn arrange(s: PhoneSettings, stream: (u32, u32), screen: (u32, u32)) -> Option<Placement> {
    let ((w, h), (sw, sh), p) = (stream, screen, s.picture);
    match s.scaling {
        Scaling::Fit => Placement::new(false, w, h, sw, sh),
        Scaling::Fill => Placement::new(true, w, h, sw, sh),
        Scaling::Native => Placement::one_to_one(w, h, sw, sh),
        Scaling::Custom => Placement::custom((p.zoom, p.across, p.down, p.stretch), w, h, sw, sh),
    }
    .ok()
}

const HELP: [(&str, &[&str]); 9] = [
    ("USB only", &[USB_ONLY]),
    (
        "The app on the Mac",
        &[
            "Drag SideScreen from its disk image to Applications and open it. It then stays in the menu bar.",
            "The Mac also needs adb, a tool made by Google. If it is missing, the window of SideScreen says so.",
        ],
    ),
    (
        "The cable",
        &["Connect this phone to the Mac with a USB data cable. Some cables only charge: if nothing happens, try another one."],
    ),
    (
        "USB debugging",
        &[
            "In this phone's settings, open About phone and tap Build number seven times. The settings then contain Developer options.",
            "Turn on USB debugging there.",
        ],
    ),
    (
        "The question on this phone",
        &[
            "With the cable connected and SideScreen open on the Mac, this phone asks whether to allow USB debugging. Unlock it and tap Allow.",
            "No question, or refused by mistake? Unplug the cable and connect it again.",
        ],
    ),
    (
        "The first connection",
        &["Tap the Mac's name. If both screens show the same number, tap Same number here and click Allow on the Mac. If not, cancel."],
    ),
    (
        "A trusted Mac",
        &["Open SideScreen on both, connect the cable and tap the Mac's name. If the cable comes loose, SideScreen tries to connect again for a minute."],
    ),
    ("Disconnecting", &["Tap the button beside the picture, or go back, and choose Disconnect."]),
    (
        "If it does not work",
        &[
            "The window of SideScreen on the Mac says what is missing.",
            "No picture: allow Screen Recording for SideScreen on the Mac, then reopen it.",
            "Touch does nothing: allow Accessibility for SideScreen on the Mac, then reopen it.",
            "Different versions: update SideScreen on both.",
        ],
    ),
];
