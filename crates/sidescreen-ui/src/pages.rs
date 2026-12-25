//! What the menu and the pages behind it say, and where it goes.
//!
//! A page is a list of parts below each other. If they do not all fit, they are
//! spread over several leaves, to be turned with buttons, a swipe or keys: that
//! works the same for fingers, keyboards and screen readers.

use crate::canvas::Rect;
use crate::layout::{Area, TOUCH_TARGET};
use crate::{Button, Font, MacId, Status, Tone, Ui};

/// The menu and what it leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Menu,
    Trusted,
    Help,
    About,
}

impl Page {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Page::Menu => "Menu",
            Page::Trusted => "Trusted Macs",
            Page::Help => "Help",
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
}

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
    /// The button in it, unless it is one as a whole.
    pub button: Option<Rect>,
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
            let button = match &items[i] {
                Item::Mac { .. } => {
                    let bw = 60.0 + 28.0 * f;
                    Some(px(left + inner - bw - 12.0, y + (heights[i] - TOUCH_TARGET) / 2.0, bw, TOUCH_TARGET))
                }
                Item::Message(_, tone) if *tone != Tone::Warning => Some(px(left + inner - TOUCH_TARGET, y, TOUCH_TARGET, TOUCH_TARGET)),
                _ => None,
            };
            places.push(Place { item: i, rect: px(left, y, inner, heights[i]), button });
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
        (_, Item::Heading(_)) => 20.0,
        (Item::Heading(_), _) => 4.0,
        (Item::Fact(..), Item::Fact(..)) => 6.0,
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
            Item::Link { .. } => 48.0 * f + 14.0,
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
        }
    }

    /// The part as one button, or the button in it, and its spoken name.
    pub fn button(&self) -> Option<(Button, String)> {
        match self {
            Item::Link { button, .. } => Some((*button, self.spoken())),
            Item::Mac { id, name, .. } => Some((Button::Options(*id), format!("Forget {name}, button"))),
            Item::Message(_, tone) if *tone != Tone::Warning => Some((Button::Dismiss, "Dismiss this message, button".into())),
            _ => None,
        }
    }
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
            if *tone == Tone::Warning || page == Page::Trusted {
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

pub(crate) const USB_ONLY: &str = "SideScreen uses USB only. Wi-Fi and network connections are not supported.";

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
