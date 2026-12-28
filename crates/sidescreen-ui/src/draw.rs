//! Paints the screens. One set of colors, sizes and shapes for all of them.

use crate::canvas::{rgb, wrap, Align, Canvas, Color, Rect};
use crate::layout::{Area, DevicesLayout, RowLayout, StreamLayout};
use crate::pages::{fact_columns, is_wide, Item, Page, HEADING, TEXT as TEXT_SIZE};
use crate::{status_text, Button, Font, Missing, Screen, Status, Tone, Ui, LOOKING};

// Copper, as in a cable, and the green it turns to: that is where the colors come
// from. Copper is what the user can do, green is what works.
const BACKGROUND: Color = rgb(0x0a191c);
const PANEL: Color = rgb(0x14292d);
const PRESSED: Color = rgb(0x31545a);
const BORDER: Color = rgb(0x55797f);
const TEXT: Color = rgb(0xf3efe6);
const MUTED: Color = rgb(0x9db5b6);
/// Text on copper.
const INK: Color = rgb(0x1c0f06);
const ACCENT: Color = rgb(0xe8935a);
const ACCENT_PRESSED: Color = rgb(0xc4703a);
const ACCENT_TEXT: Color = rgb(0xf5b88c);
const DANGER: Color = rgb(0xb3261e);
const DANGER_PRESSED: Color = rgb(0x861a14);
const ERROR_TEXT: Color = rgb(0xff9d9d);
const CONNECTED: Color = rgb(0x5fd6b0);

/// Text is never made smaller than this part of its designed size.
const SMALLEST_TEXT: f32 = 0.7;

/// A button's look apart from its caption.
struct Style {
    fill: Color,
    pressed: Color,
    border: Option<Color>,
    text: Color,
}

const OUTLINED: Style = Style { fill: PANEL, pressed: PRESSED, border: Some(BORDER), text: TEXT };
const PRIMARY: Style = Style { fill: ACCENT, pressed: ACCENT_PRESSED, border: None, text: INK };
const DESTRUCTIVE: Style = Style { fill: DANGER, pressed: DANGER_PRESSED, border: None, text: TEXT };

struct Painter<'a> {
    c: &'a mut Canvas,
    font: &'a mut Font,
    /// Pixels per dp for shapes and for text.
    scale: f32,
    text: f32,
}

impl Painter<'_> {
    /// One line in `r`, vertically centered by cap height, shortened to fit.
    fn line(&mut self, text: &str, r: Rect, size: f32, align: Align, color: Color) {
        let mut px = size * self.text;
        while self.font.text_width(text, px) > r.w && px > size * self.text * SMALLEST_TEXT {
            px *= 0.95;
        }
        let text = shorten(self.font, text, px, r.w);
        let x = if align == Align::Center { r.center().0 } else { r.x };
        self.c.text(self.font, &text, x, r.center().1 + px * 0.355, px, align, color);
    }

    /// One line in bold: the phone's font comes in one weight, so it is drawn
    /// twice.
    fn strong(&mut self, text: &str, r: Rect, size: f32, align: Align, color: Color) {
        let d = (size * self.text * 0.03).round().max(1.0);
        let r = Rect { w: r.w - d, ..r };
        self.line(text, r, size, align, color);
        self.line(text, Rect { x: r.x + d, ..r }, size, align, color);
    }

    /// Several lines from the top of `r`, or in its middle if they are
    /// centered; smaller if there is too much text. If it has several parts,
    /// the first one stands out.
    fn paragraph(&mut self, text: &str, r: Rect, size: f32, align: Align, color: Color) {
        let (px, lines) = fit(self.font, text, r, size * self.text);
        let height = px * 1.38;
        let spare = (r.h - height * lines.len() as f32).max(0.0);
        let top = if align == Align::Center { r.y + spare / 2.0 } else { r.y };
        let has_parts = text.contains('\n');
        for (i, line) in lines.iter().enumerate() {
            let line_box = Rect::new(r.x, top + i as f32 * height, r.w, height);
            let x = if align == Align::Center { r.center().0 } else { r.x + line.indent };
            let color = if has_parts && line.part == 0 { TEXT } else { color };
            self.c.text(self.font, &line.text, x, line_box.center().1 + px * 0.355, px, align, color);
        }
    }

    fn button(&mut self, caption: &str, r: Rect, size: f32, style: &Style, pressed: bool) {
        let radius = 14.0 * self.scale;
        self.c.round_rect(r, radius, if pressed { style.pressed } else { style.fill });
        if let Some(border) = style.border {
            self.c.round_rect_outline(r, radius, 1.5 * self.scale, border);
        }
        let pad = 8.0 * self.scale;
        self.line(caption, Rect::new(r.x + pad, r.y, r.w - 2.0 * pad, r.h), size, Align::Center, style.text);
    }

    /// Several to choose from, in one track. The one in use has a check mark, so
    /// that it does not only differ in color.
    fn options_track(&mut self, places: &[Rect]) {
        let Some(all) = places.iter().copied().reduce(|a, b| a.union(&b)) else { return };
        self.c.round_rect(all, 14.0 * self.scale, PANEL);
        self.c.round_rect_outline(all, 14.0 * self.scale, 1.2 * self.scale, BORDER);
    }

    fn option(&mut self, name: &str, r: Rect, used: bool, pressed: bool) {
        let s = self.scale;
        let thumb = Rect::new(r.x + 4.0 * s, r.y + 4.0 * s, r.w - 8.0 * s, r.h - 8.0 * s);
        let (fill, color) = match (used, pressed) {
            (true, false) => (Some(ACCENT), INK),
            (true, true) => (Some(ACCENT_PRESSED), INK),
            (false, true) => (Some(PRESSED), TEXT),
            (false, false) => (None, TEXT),
        };
        if let Some(fill) = fill {
            self.c.round_rect(thumb, 10.0 * s, fill);
        }
        let mark = if used { 20.0 * s } else { 0.0 };
        let room = thumb.w - mark - 8.0 * s;
        let width = self.font.text_width(name, 17.0 * self.text).min(room);
        let x = r.x + (r.w - mark - width) / 2.0;
        if used {
            self.check((x, r.center().1), color);
        }
        self.line(name, Rect::new(x + mark, r.y, width + 1.0, r.h), 17.0, Align::Left, color);
    }

    /// ✓ with its left end at this point.
    fn check(&mut self, (x, y): (f32, f32), color: Color) {
        let s = self.scale;
        self.c.line((x, y), (x + 4.5 * s, y + 4.5 * s), 2.2 * s, color);
        self.c.line((x + 4.5 * s, y + 4.5 * s), (x + 13.0 * s, y - 5.0 * s), 2.2 * s, color);
    }

    /// The Mac, the phone and what is between them. It shows only what the phone
    /// knows. `step`: something is going on, and a light moves along the cable.
    fn link(&mut self, r: Rect, link: Link, step: Option<u32>) {
        let u = (r.h / 134.0).min(r.w / 290.0);
        let (cx, cy) = (r.center().0, r.center().1 - 16.0 * u);
        let at = |x: f32, y: f32| (cx + x * u, cy + y * u);
        let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(cx + x * u, cy + y * u, w * u, h * u);
        let (mac, phone) = match link {
            Link::Live => (CONNECTED, CONNECTED),
            Link::Ready => (ACCENT, TEXT),
            _ => (BORDER, TEXT),
        };
        // From the Mac's side to the socket at the bottom of the phone.
        let cable = |t: f32| {
            let curve = |p: [(f32, f32); 4], t: f32| {
                let (a, b, c, d) = ((1.0 - t).powi(3), 3.0 * t * (1.0 - t).powi(2), 3.0 * t * t * (1.0 - t), t.powi(3));
                at(a * p[0].0 + b * p[1].0 + c * p[2].0 + d * p[3].0, a * p[0].1 + b * p[1].1 + c * p[2].1 + d * p[3].1)
            };
            if t < 0.5 {
                curve([(-14.0, 31.0), (34.0, 31.0), (16.0, 76.0), (64.0, 76.0)], t * 2.0)
            } else {
                curve([(64.0, 76.0), (104.0, 76.0), (118.0, 72.0), (118.0, 42.0)], t * 2.0 - 1.0)
            }
        };
        const PIECES: usize = 40;
        let color = match link {
            Link::Live => CONNECTED,
            Link::Ready => ACCENT,
            _ => BORDER,
        };
        let end = if link == Link::Unplugged { PIECES / 2 } else { PIECES };
        for i in (0..end).filter(|i| link != Link::Unknown || i % 4 < 2) {
            self.c.line(cable(i as f32 / PIECES as f32), cable((i + 1) as f32 / PIECES as f32), 4.5 * u, color);
        }
        if link == Link::Unplugged {
            self.c.round_rect(rect(62.0, 69.0, 16.0, 14.0), 3.0 * u, color);
            self.c.round_rect(rect(77.0, 72.0, 8.0, 8.0), 1.5 * u, color);
        } else {
            self.c.round_rect(rect(112.0, 40.0, 12.0, 14.0), 3.0 * u, color);
        }
        // The Mac
        self.c.round_rect(rect(-128.0, -44.0, 100.0, 68.0), 7.0 * u, PANEL);
        self.c.round_rect_outline(rect(-128.0, -44.0, 100.0, 68.0), 7.0 * u, 4.0 * u, mac);
        self.c.line(at(-138.0, 31.0), at(-18.0, 31.0), 6.0 * u, mac);
        // The phone
        self.c.round_rect(rect(96.0, -46.0, 44.0, 86.0), 9.0 * u, PANEL);
        self.c.round_rect_outline(rect(96.0, -46.0, 44.0, 86.0), 9.0 * u, 4.0 * u, phone);
        // What the Mac shows, and the same on the phone once it is connected.
        if matches!(link, Link::Live | Link::Ready) {
            self.c.round_rect(rect(-114.0, -30.0, 46.0, 30.0), 3.0 * u, mac.alpha(200));
            self.c.round_rect(rect(-62.0, -30.0, 20.0, 40.0), 3.0 * u, mac.alpha(90));
        }
        if link == Link::Live {
            self.c.round_rect(rect(106.0, -30.0, 24.0, 32.0), 3.0 * u, phone.alpha(200));
            self.c.round_rect(rect(106.0, 8.0, 24.0, 14.0), 3.0 * u, phone.alpha(90));
        }
        if let Some(step) = step {
            let (x, y) = cable((step % 3) as f32 * 0.3 + if link == Link::Unplugged { 0.0 } else { 0.2 });
            let d = 13.0 * u;
            self.c.round_rect(Rect::new(x - d / 2.0, y - d / 2.0, d, d), d / 2.0, ACCENT_TEXT);
        }
    }

    /// Two screens, one in front of the other: the app's sign.
    fn sign(&mut self, r: Rect) {
        let u = r.w / 34.0;
        let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(r.x + x * u, r.y + y * u, w * u, h * u);
        self.c.round_rect_outline(rect(0.0, 4.0, 28.0, 20.0), 4.0 * u, 2.6 * u, TEXT);
        self.c.line((r.x + 9.0 * u, r.y + 29.0 * u), (r.x + 17.0 * u, r.y + 29.0 * u), 2.6 * u, TEXT);
        self.c.round_rect(rect(19.0, 9.0, 16.0, 25.0), 5.0 * u, BACKGROUND);
        self.c.round_rect(rect(21.0, 11.0, 12.0, 21.0), 3.0 * u, ACCENT);
    }

    /// A small picture for each page, in a round field.
    fn icon(&mut self, button: Button, (x, y): (f32, f32)) {
        let (s, c) = (self.scale, ACCENT_TEXT);
        let at = |dx: f32, dy: f32| (x + dx * s, y + dy * s);
        self.c.round_rect(Rect::new(x - 19.0 * s, y - 19.0 * s, 38.0 * s, 38.0 * s), 12.0 * s, BACKGROUND);
        let strokes: &[&[(f32, f32)]] = match button {
            Button::Home => &[&[(-9.0, 0.0), (0.0, -8.5), (9.0, 0.0)], &[(-6.0, 0.0), (-6.0, 8.0), (6.0, 8.0), (6.0, 0.0)]],
            Button::Open(Page::Trusted) => &[&[(-8.0, -6.0), (0.0, -9.5), (8.0, -6.0), (7.0, 3.0), (0.0, 9.5), (-7.0, 3.0), (-8.0, -6.0)], &[(-3.5, 0.0), (-0.8, 2.8), (3.8, -2.8)]],
            Button::Open(Page::Help) => &[&[(-4.0, -4.5), (-1.5, -8.0), (2.5, -7.5), (4.5, -4.5), (3.0, -1.0), (0.0, 1.0), (0.0, 3.0)], &[(0.0, 8.0), (0.0, 8.1)]],
            Button::Open(Page::Settings) => &[&[(-9.0, -5.0), (9.0, -5.0)], &[(-9.0, 5.0), (9.0, 5.0)], &[(3.0, -8.0), (3.0, -2.0)], &[(-3.0, 2.0), (-3.0, 8.0)]],
            Button::Open(Page::Diagnostics) => &[&[(-10.0, 1.0), (-5.0, 1.0), (-2.0, -7.5), (2.0, 8.0), (5.0, 1.0), (10.0, 1.0)]],
            _ => &[&[(0.0, -8.0), (0.0, -7.9)], &[(0.0, -2.5), (0.0, 8.5)]],
        };
        for stroke in strokes {
            for ends in stroke.windows(2) {
                self.c.line(at(ends[0].0, ends[0].1), at(ends[1].0, ends[1].1), 2.3 * s, c);
            }
        }
    }

    fn focus_ring(&mut self, r: Rect) {
        let d = 4.0 * self.scale;
        let r = Rect::new(r.x - d, r.y - d, r.w + 2.0 * d, r.h + 2.0 * d);
        self.c.round_rect_outline(r, 16.0 * self.scale, 2.5 * self.scale, ACCENT_TEXT);
    }

    fn dot(&mut self, x: f32, y: f32, diameter: f32, color: Color) {
        let d = diameter * self.scale;
        self.c.round_rect(Rect::new(x - d / 2.0, y - d / 2.0, d, d), d / 2.0, color);
    }

    /// ☰
    fn bars(&mut self, r: Rect) {
        let ((x, y), s) = (r.center(), self.scale);
        for dy in [-7.0, 0.0, 7.0] {
            self.c.line((x - 11.0 * s, y + dy * s), (x + 11.0 * s, y + dy * s), 2.4 * s, TEXT);
        }
    }

    /// ‹ for -1 and › for 1
    fn arrow(&mut self, (x, y): (f32, f32), side: f32, color: Color) {
        let s = self.scale;
        for dy in [-7.0, 7.0] {
            self.c.line((x - side * 3.5 * s, y + dy * s), (x + side * 3.5 * s, y), 2.2 * s, color);
        }
    }

    /// ×
    fn cross(&mut self, r: Rect) {
        let ((x, y), d) = (r.center(), 7.0 * self.scale);
        self.c.line((x - d, y - d), (x + d, y + d), 2.2 * self.scale, TEXT);
        self.c.line((x - d, y + d), (x + d, y - d), 2.2 * self.scale, TEXT);
    }

    /// Three dots below each other: more to choose from.
    fn options(&mut self, r: Rect, color: Color) {
        let (x, y) = r.center();
        for dy in [-8.0, 0.0, 8.0] {
            self.dot(x, y + dy * self.scale, 4.5, color);
        }
    }
}

/// What is known about the way between the Mac and the phone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Unplugged,
    Unknown,
    /// The cable works, but nobody answers on the Mac.
    Idle,
    Ready,
    Live,
}

struct Line {
    text: String,
    indent: f32,
    /// Which part of the text it belongs to.
    part: usize,
}

/// Every "\n" begins a new part. The text of a numbered one is lined up.
fn break_lines(font: &mut Font, text: &str, px: f32, width: f32) -> Vec<Line> {
    let mut out = Vec::new();
    for (part, text) in text.split('\n').enumerate() {
        let number = text.split_once(". ").map(|(n, _)| n).filter(|n| n.parse::<u8>().is_ok());
        let number = number.map_or(String::new(), |n| format!("{n}. "));
        let indent = font.text_width(&number, px);
        for (i, line) in wrap(font, &text[number.len()..], px, width - indent).into_iter().enumerate() {
            let (text, indent) = if i == 0 { (format!("{number}{line}"), 0.0) } else { (line, indent) };
            out.push(Line { text, indent, part });
        }
    }
    out
}

/// Text size and lines for a paragraph in `r`. Ends with "…" if not all fits.
fn fit(font: &mut Font, text: &str, r: Rect, size: f32) -> (f32, Vec<Line>) {
    let mut px = size;
    loop {
        let mut lines = break_lines(font, text, px, r.w);
        let room = ((r.h / (px * 1.38) + 0.05) as usize).max(1);
        if lines.len() <= room {
            return (px, lines);
        }
        if px <= size * SMALLEST_TEXT {
            lines.truncate(room);
            if let Some(last) = lines.last_mut() {
                last.text = shorten(font, &format!("{}…", last.text), px, r.w - last.indent);
            }
            return (px, lines);
        }
        px *= 0.95;
    }
}

/// On a wide row a caption says what a tap does. The whole row is the button.
fn connect_mark(row: &RowLayout, trusted: bool, scale: f32) -> Option<Rect> {
    let right = if trusted { row.options.x } else { row.panel.x + row.panel.w - 14.0 * scale };
    let (w, h) = (100.0 * scale, 40.0 * scale);
    (row.panel.w >= 350.0 * scale).then(|| Rect::new(right - w, row.panel.center().1 - h / 2.0, w, h))
}

fn readable_text(text: &str, font: &Font) -> String {
    text.chars().filter(|c| font.has(*c)).collect()
}

/// The parts of a name that the phone's font can show. Names in other scripts
/// often contain a readable part, such as "MacBook".
fn readable(name: &str, font: &Font) -> String {
    let shown: String = name.chars().map(|c| if font.has(c) { c } else { ' ' }).collect();
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    if shown.chars().filter(|c| c.is_alphanumeric()).count() >= 2 { shown } else { "Mac".into() }
}

/// Cut off with "…" if wider than `max_width`.
fn shorten(font: &mut Font, text: &str, size: f32, max_width: f32) -> String {
    if font.text_width(text, size) <= max_width {
        return text.into();
    }
    let mut kept: String = text.trim_end_matches('…').into();
    while !kept.is_empty() && font.text_width(&format!("{kept}…"), size) > max_width {
        kept.pop();
    }
    format!("{}…", kept.trim_end())
}

impl Ui {
    fn is_pressed(&self, b: Button) -> bool {
        self.pressed == Some(b) || self.flash.is_some_and(|(f, _)| f == b)
    }

    fn mac(&self, font: &Font) -> String {
        let name = self.dialog_name();
        if name.is_empty() { "the Mac".into() } else { readable(name, font) }
    }

    /// The part of the screen that covers or surrounds the video. `None` if
    /// there is only video.
    pub fn overlay(&self) -> Option<Rect> {
        let full = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        if !matches!(self.screen, Screen::Streaming { .. }) || self.card().is_some() {
            return Some(full);
        }
        let layout = self.stream_layout();
        let hint = self.hint_box(&layout);
        let beside = match layout {
            StreamLayout::Nothing => None,
            StreamLayout::Button(r) => Some(r),
            StreamLayout::Panel { state, button, .. } => Some(state.union(&button)),
        };
        let both = match (hint, beside) {
            (Some(a), Some(b)) => a.union(&b),
            (a, b) => a.or(b)?,
        };
        // Room for smooth edges and the focus ring.
        let m = 6.0 * self.metrics.density;
        let (x, y) = ((both.x - m).max(0.0).floor(), (both.y - m).max(0.0).floor());
        Some(Rect::new(
            x,
            y,
            (both.x + both.w + m).min(self.size.0).ceil() - x,
            (both.y + both.h + m).min(self.size.1).ceil() - y,
        ))
    }

    /// The panel below the video already says what the hint would.
    fn hint_box(&self, layout: &StreamLayout) -> Option<Rect> {
        if !self.hint || matches!(layout, StreamLayout::Panel { .. }) {
            return None;
        }
        let a = self.area();
        let (w, h) = ((a.rect.w - 32.0 * a.density).min(400.0 * a.density * a.font_scale), 44.0 * a.density * a.font_scale);
        let mut r = Rect::new(a.rect.x + (a.rect.w - w) / 2.0, a.rect.y + a.rect.h - h - 24.0 * a.density, w, h);
        if let StreamLayout::Button(b) = layout {
            if b.x < r.x + r.w && b.y + b.h > r.y {
                r.y = b.y - h - 16.0 * a.density; // above the menu button
            }
        }
        Some(r)
    }

    pub fn draw(&self, c: &mut Canvas, font: &mut Font) {
        let area = self.area();
        match self.screen {
            Screen::Devices => {
                c.clear(BACKGROUND);
                self.draw_devices(c, font, &self.devices_layout());
            }
            Screen::Page(page) => {
                c.clear(BACKGROUND);
                self.draw_page(c, font, page);
            }
            Screen::Comparing { .. } | Screen::Connecting | Screen::Reconnecting | Screen::Forgetting(_) => {
                c.clear(BACKGROUND);
                self.draw_card(c, font);
            }
            Screen::Streaming { menu } => {
                // Dim the video behind the menu. There is none behind the
                // "waiting" dialog.
                c.clear(match (menu, self.picture) {
                    (_, false) => BACKGROUND,
                    (true, true) => rgb(0x000000).alpha(140),
                    (false, true) => BACKGROUND.alpha(0),
                });
                if self.card().is_some() {
                    self.draw_card(c, font);
                } else {
                    self.draw_beside_video(c, font, &area);
                }
            }
        }
    }

    /// What the drawing of the Mac and the phone shows, and whether it moves.
    fn link(&self) -> (Link, Option<u32>) {
        match self.screen {
            Screen::Connecting | Screen::Comparing { .. } => (Link::Ready, Some(self.dots)),
            Screen::Streaming { .. } => (Link::Live, Some(self.dots)),
            Screen::Reconnecting => (Link::Unknown, Some(self.dots)),
            _ if self.available() > 0 => (Link::Ready, None),
            _ => (match self.missing {
                Missing::Cable => Link::Unplugged,
                Missing::MacApp => Link::Idle,
                Missing::Unknown | Missing::Debugging => Link::Unknown,
            }, self.macs.is_empty().then_some(self.dots)),
        }
    }

    fn draw_devices(&self, c: &mut Canvas, font: &mut Font, l: &DevicesLayout) {
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        p.sign(l.sign);
        p.strong("SideScreen", l.title, 32.0, Align::Left, TEXT);
        if self.is_pressed(Button::Open(Page::Menu)) {
            p.c.round_rect(l.menu, 12.0 * l.scale, PRESSED);
        }
        p.bars(l.menu);
        p.line(&self.state_text(), l.subtitle, 19.0, Align::Left, MUTED);

        if let Some(r) = l.hero {
            let (link, step) = self.link();
            p.link(r, link, step);
        }
        for (mac, row) in self.visible_macs(l) {
            let radius = 16.0 * l.scale;
            let ready = mac.status == Status::Available;
            let pressed = self.is_pressed(Button::Mac(mac.id));
            p.c.round_rect(row.panel, radius, if pressed { PRESSED } else { PANEL });
            if ready {
                p.c.round_rect_outline(row.panel, radius, 1.5 * l.scale, ACCENT);
            }
            let (active, state) = status_text(mac);
            let name = readable(&mac.name, p.font);
            let connect = ready.then(|| connect_mark(row, mac.trusted, l.scale)).flatten();
            let free = connect.map_or(f32::MAX, |r| r.x - row.name.x - 8.0 * l.scale);
            let narrow = |r: Rect| Rect { w: r.w.min(free), ..r };
            p.strong(&name, narrow(row.name), 20.0, Align::Left, if active { TEXT } else { MUTED });
            // On a pressed row the quieter color would be hard to read.
            let color = if pressed { TEXT } else { MUTED };
            p.dot(row.status.x + 5.0 * l.scale, row.status.center().1, 10.0, if active { CONNECTED } else { BORDER });
            let lead = 20.0 * l.scale;
            let status = narrow(row.status);
            let text = Rect::new(status.x + lead, status.y, status.w - lead, status.h);
            p.line(state, text, 16.0, Align::Left, color);
            if let Some(r) = connect {
                p.button("Connect", r, 17.0, &PRIMARY, pressed);
            }
            if mac.trusted {
                if self.is_pressed(Button::Options(mac.id)) {
                    p.c.round_rect(row.options, radius, PRESSED);
                }
                p.options(row.options, TEXT);
            }
        }
        if let Some(r) = l.more {
            p.button("More", r, 18.0, &OUTLINED, self.is_pressed(Button::More));
        }
        let (help, tone) = self.help();
        if let Some(r) = l.empty {
            // Nothing to list yet: say so, and that the app keeps looking.
            p.c.round_rect(r, 16.0 * l.scale, PANEL);
            let pad = 20.0 * l.scale;
            let mark = Rect::new(r.x + pad, r.y, 26.0 * l.scale, r.h);
            // A light that comes and goes, for those who do not look at the drawing.
            for i in 0..3 {
                let on = self.dots % 3 == i;
                p.dot(mark.x + (4.0 + 9.0 * i as f32) * l.scale, r.center().1, if on { 8.0 } else { 5.0 }, if on { ACCENT_TEXT } else { BORDER });
            }
            let x = mark.x + mark.w + 14.0 * l.scale;
            p.strong(LOOKING, Rect::new(x, r.y, r.x + r.w - pad - x, r.h), 18.0, Align::Left, TEXT);
        }
        p.paragraph(&help, l.help, 18.0, Align::Left, if tone == Tone::Info { MUTED } else { ERROR_TEXT });
        if let Some(r) = l.dismiss {
            if self.is_pressed(Button::Dismiss) {
                p.c.round_rect(r, 12.0 * l.scale, PRESSED);
            }
            p.cross(r);
        }
        self.draw_focus(&mut p);
    }

    fn draw_page(&self, c: &mut Canvas, font: &mut Font, page: Page) {
        let (items, l) = self.page_layout(page);
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        let s = l.scale;
        let radius = 12.0 * s;
        if self.is_pressed(Button::Up) {
            p.c.round_rect(l.back, radius, PRESSED);
        }
        p.arrow(l.back.center(), -1.0, TEXT);
        p.strong(page.title(), l.title, 25.0, Align::Left, TEXT);
        for place in &l.places {
            let r = place.rect;
            let inside = |x: f32, y: f32, w: f32, h: f32| Rect::new(r.x + x * s, r.y + y * l.text, r.w - (x + w) * s, h * l.text);
            match &items[place.item] {
                Item::Heading(t) => p.strong(t, r, HEADING, Align::Left, TEXT),
                Item::Text(t) => p.paragraph(t, r, TEXT_SIZE, Align::Left, MUTED),
                Item::Message(t, tone) => {
                    let color = if *tone == Tone::Info { TEXT } else { ERROR_TEXT };
                    p.paragraph(t, place.words, TEXT_SIZE, Align::Left, color);
                    for b in place.buttons.iter().copied() {
                        if self.is_pressed(Button::Dismiss) {
                            p.c.round_rect(b, radius, PRESSED);
                        }
                        p.cross(b);
                    }
                }
                Item::Fact(name, value) => {
                    let [(a, aw), (b, bw)] = fact_columns(r.w / s).map(|(x, w)| (x * s, w * s));
                    p.paragraph(name, Rect { x: r.x + a, w: aw, ..r }, TEXT_SIZE, Align::Left, MUTED);
                    p.paragraph(value, Rect { x: r.x + b, w: bw, ..r }, TEXT_SIZE, Align::Left, TEXT);
                }
                Item::Link { button, title, note } => {
                    let pressed = self.is_pressed(*button);
                    p.c.round_rect(r, radius, if pressed { PRESSED } else { PANEL });
                    p.icon(*button, (r.x + 31.0 * s, r.center().1));
                    let top = 7.0 * s / l.text;
                    let (at, below) = if is_wide(r.w / s + 0.1) {
                        let half = r.w * 0.45;
                        (Rect { x: r.x + 64.0 * s, w: half - 72.0 * s, ..r }, Rect { x: r.x + half, w: r.w - half - 40.0 * s, ..r })
                    } else {
                        (inside(64.0, top, 40.0, 26.0), inside(64.0, top + 26.0, 40.0, 22.0))
                    };
                    p.strong(title, at, 18.0, Align::Left, TEXT);
                    let note = readable_text(note, p.font);
                    p.line(&note, below, 15.0, Align::Left, if pressed { TEXT } else { MUTED });
                    p.arrow((r.x + r.w - 20.0 * s, r.center().1), 1.0, if pressed { TEXT } else { MUTED });
                }
                Item::Mac { id, name, lines } => {
                    p.c.round_rect(r, radius, PANEL);
                    let end = (r.w - place.words.w) / s;
                    let top = 12.0 * s / l.text;
                    let name = readable(name, p.font);
                    p.strong(&name, inside(16.0, top, end, 28.0), 19.0, Align::Left, TEXT);
                    for (i, line) in lines.iter().enumerate() {
                        p.line(line, inside(16.0, top + 28.0 + 22.0 * i as f32, end, 22.0), 15.0, Align::Left, MUTED);
                    }
                    for b in &place.buttons {
                        p.button("Forget", *b, 17.0, &OUTLINED, self.is_pressed(Button::Options(*id)));
                    }
                }
                Item::Preview { screen, picture } => {
                    let scale = (r.w / screen.0).min(r.h / screen.1);
                    let (w, h) = (screen.0 * scale, screen.1 * scale);
                    let phone = Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h);
                    p.c.round_rect(phone, 6.0 * s, PANEL);
                    let [x, y, pw, ph] = *picture;
                    p.c.round_rect(Rect::new(phone.x + x * w, phone.y + y * h, pw * w, ph * h), 3.0 * s, BORDER);
                    p.c.round_rect_outline(phone, 6.0 * s, 1.5 * s, TEXT);
                }
                Item::Slider { title, percent } => {
                    p.strong(title, Rect { h: 28.0 * l.text, ..r }, HEADING, Align::Left, TEXT);
                    p.line(&format!("{percent}%"), Rect { x: r.x + r.w - 80.0 * s, w: 80.0 * s, h: 28.0 * l.text, ..r }, TEXT_SIZE, Align::Center, MUTED);
                    let y = r.y + r.h - 24.0 * s;
                    let track = Rect::new(r.x + 12.0 * s, y - 4.0 * s, r.w - 24.0 * s, 8.0 * s);
                    p.c.round_rect(track, 4.0 * s, PANEL);
                    p.c.round_rect_outline(track, 4.0 * s, 1.2 * s, BORDER);
                    let done = track.w * f32::from(*percent) / 100.0;
                    p.c.round_rect(Rect { w: done, ..track }, 4.0 * s, ACCENT);
                    p.dot(track.x + done, y, 22.0 * s, ACCENT_TEXT);
                }
                Item::Choice { title, note, options } => {
                    let (w, head) = (place.words, 28.0 * l.text);
                    p.strong(title, Rect { h: head, ..w }, HEADING, Align::Left, TEXT);
                    p.paragraph(note, Rect { y: w.y + head, h: w.h - head, ..w }, TEXT_SIZE, Align::Left, MUTED);
                    p.options_track(&place.buttons);
                    for ((button, name, used), b) in options.iter().zip(&place.buttons) {
                        p.option(name, *b, *used, self.is_pressed(*button));
                    }
                }
            }
        }
        if let Some([previous, number, next]) = l.footer {
            if l.leaf > 0 {
                p.button("Previous", previous, 17.0, &OUTLINED, self.is_pressed(Button::PreviousLeaf));
            }
            p.line(&format!("{} / {}", l.leaf + 1, l.leaves), number, 16.0, Align::Center, MUTED);
            if l.leaf + 1 < l.leaves {
                p.button("Next", next, 17.0, &OUTLINED, self.is_pressed(Button::NextLeaf));
            }
        }
        self.draw_focus(&mut p);
    }

    fn draw_focus(&self, p: &mut Painter) {
        if let Some((_, r)) = self.focus.and_then(|f| self.controls().into_iter().find(|(b, _)| *b == f)) {
            p.focus_ring(r);
        }
    }

    fn draw_card(&self, c: &mut Canvas, font: &mut Font) {
        let Some((l, buttons)) = self.card() else { return };
        let (headline, body) = self.card_text(&self.mac(font));
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        p.c.round_rect(l.panel, 24.0 * l.scale, PANEL);
        if let Some(r) = l.link {
            let (link, step) = self.link();
            p.link(r, link, step);
        }
        p.strong(&headline, l.headline, 24.0, Align::Center, TEXT);
        if let (Some(r), Screen::Comparing { number, .. }) = (l.number, &self.screen) {
            // One field per digit, in two groups, as on the Mac.
            let n = number.chars().count().max(1) as f32;
            let (gap, middle) = (6.0 * l.scale, 18.0 * l.scale);
            let w = ((r.w - gap * (n - 2.0) - middle) / n).min(50.0 * l.text);
            let mut x = r.center().0 - (w * n + gap * (n - 2.0) + middle) / 2.0;
            for (i, digit) in number.chars().enumerate() {
                let field = Rect::new(x, r.y, w, r.h);
                p.c.round_rect(field, 10.0 * l.scale, BACKGROUND);
                p.strong(&digit.to_string(), field, 38.0, Align::Center, ACCENT_TEXT);
                x += w + if i + 1 == number.chars().count() / 2 { middle } else { gap };
            }
        }
        p.paragraph(&body, l.body, 18.0, Align::Center, if self.late { TEXT } else { MUTED });
        for (button, r) in buttons.iter().zip(&l.buttons) {
            let (caption, style) = match button {
                Button::Disconnect if buttons.len() > 1 => ("Disconnect", &DESTRUCTIVE),
                Button::Disconnect => ("Disconnect", &OUTLINED),
                Button::Resume => ("Keep using", &OUTLINED),
                Button::Matches => ("Same number", &PRIMARY),
                Button::Open(page) => (page.title(), &OUTLINED),
                Button::Forget => ("Forget", &DESTRUCTIVE),
                Button::Keep => ("Keep", &OUTLINED),
                _ => ("Cancel", &OUTLINED),
            };
            p.button(caption, *r, 21.0, style, self.is_pressed(*button));
        }
        self.draw_focus(&mut p);
    }

    fn draw_beside_video(&self, c: &mut Canvas, font: &mut Font, area: &Area) {
        let layout = self.stream_layout();
        let connected = format!("Connected to {}", self.mac(font));
        let d = area.density;
        let mut p = Painter { c, font, scale: d, text: d * area.font_scale };
        let pressed = self.is_pressed(Button::Menu);
        if let Some(r) = self.hint_box(&layout) {
            p.c.round_rect(r, r.h / 2.0, BACKGROUND.alpha(235));
            let text = match (&layout, self.settings.touch) {
                (StreamLayout::Nothing, true) => "Connected. Go back to disconnect.",
                (StreamLayout::Nothing, false) => "Touch is off. Go back to disconnect.",
                (_, false) => "Connected. Touch is off.",
                _ => &connected,
            };
            p.state_line(text, Rect::new(r.x + 16.0 * d, r.y, r.w - 32.0 * d, r.h), Align::Center);
        }
        match layout {
            StreamLayout::Nothing => {}
            StreamLayout::Button(r) => {
                p.c.round_rect(r, r.w / 2.0, if pressed { PRESSED } else { PANEL });
                p.c.round_rect_outline(r, r.w / 2.0, 1.2 * d, BORDER);
                p.options(r, TEXT);
                p.dot(r.x + r.w - 7.0 * d, r.y + 7.0 * d, 11.0, CONNECTED);
            }
            StreamLayout::Panel { state, tip, button } => {
                p.state_line(&connected, state, Align::Center);
                p.line(self.tip(), tip, 16.0, Align::Center, MUTED);
                p.button("Disconnect", button, 21.0, &OUTLINED, pressed);
            }
        }
    }
}

impl Painter<'_> {
    /// Text after a green dot, centered together.
    fn state_line(&mut self, text: &str, r: Rect, align: Align) {
        let lead = 20.0 * self.scale;
        let width = self.font.text_width(text, 18.0 * self.text).min(r.w - lead);
        let x = if align == Align::Center { r.x + (r.w - lead - width) / 2.0 } else { r.x };
        self.dot(x + 5.0 * self.scale, r.center().1, 10.0, CONNECTED);
        self.line(text, Rect::new(x + lead, r.y, width + 1.0, r.h), 18.0, Align::Left, TEXT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Missing;

    /// Contrast ratio as defined by WCAG 2.
    fn contrast(a: Color, b: Color) -> f32 {
        let light = |c: Color| {
            let f = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_on_every_surface() {
        for style in [OUTLINED, PRIMARY, DESTRUCTIVE] {
            for fill in [style.fill, style.pressed] {
                let r = contrast(style.text, fill);
                assert!(r >= 4.5, "{r:.2}: {:?} on {fill:?}", style.text);
            }
        }
        for color in [TEXT, MUTED, ERROR_TEXT, ACCENT_TEXT] {
            for surface in [BACKGROUND, PANEL] {
                assert!(contrast(color, surface) >= 4.5, "{color:?} on {surface:?}");
            }
        }
        // Shapes that say something, and the edges of controls.
        for color in [BORDER, ACCENT, CONNECTED] {
            assert!(contrast(color, PANEL) >= 3.0 && contrast(color, BACKGROUND) >= 3.0, "{color:?}");
        }
    }

    /// What Android shows while the app starts must not flash in another color.
    #[test]
    fn the_app_starts_in_its_own_color() {
        let styles = include_str!("../../../platforms/android/res/values/styles.xml");
        let Color { r, g, b, .. } = BACKGROUND;
        assert!(styles.contains(&format!("\"background\">#{r:02X}{g:02X}{b:02X}<")));
    }

    #[test]
    fn the_hint_never_covers_the_menu_button() {
        for (size, metrics) in crate::tests::screens() {
            let ui = crate::tests::streaming(size, metrics);
            let layout = ui.stream_layout();
            if let (Some(h), StreamLayout::Button(b)) = (ui.hint_box(&layout), &layout) {
                let apart = h.x + h.w <= b.x || b.y + b.h <= h.y || h.y + h.h <= b.y;
                assert!(apart && h.y >= 0.0, "{h:?} and {b:?} on {size:?} {metrics:?}");
            }
        }
    }

    /// Every message the app can show, in full, on every kind of screen.
    #[test]
    fn no_message_is_cut_off() {
        let Some(mut font) = Font::load(&["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]) else { return };
        for (size, metrics) in crate::tests::screens() {
            let mut ui = Ui::new();
            ui.resize(size.0 as usize, size.1 as usize);
            ui.set_metrics(metrics);
            let helps: Vec<String> = crate::tests::MESSAGES.iter().map(|m| m.to_string()).collect();
            for n in [0, 1, 9] {
                let all = [Missing::Debugging, Missing::Cable, Missing::Unknown, Missing::MacApp];
                let own = all.map(|missing| {
                    let mut macs = crate::tests::macs(n);
                    macs.iter_mut().for_each(|m| m.status = Status::Disconnected);
                    ui.set_macs(macs, missing);
                    ui.help().0
                });
                ui.set_message(None);
                let l = ui.devices_layout();
                for text in &own {
                    let (_, lines) = fit(&mut font, text, l.help, 18.0 * l.text);
                    assert!(!lines.iter().any(|l| l.text.ends_with('…')), "{text:?} on {size:?} {metrics:?}");
                }
                ui.set_message(Some(("With a button beside it.", Tone::Error)));
                let l = ui.devices_layout();
                assert!(l.dismiss.is_some());
                for text in &helps {
                    let (_, lines) = fit(&mut font, text, l.help, 18.0 * l.text);
                    assert!(!lines.iter().any(|l| l.text.ends_with('…')), "{text:?} on {size:?} {metrics:?}");
                }
            }
            ui.set_message(None);
            ui.set_font(&mut font);
            ui.set_trusted(vec![crate::TrustedMac { id: [1; 32], name: "Sita's MacBook Pro".into(), key: "1a2b3c4d".into(), since: Some("25 Dec 2026".into()) }]);
            for page in crate::tests::PAGES {
                for (leaf, message) in (0..30).flat_map(|leaf| [(leaf, None), (leaf, Some((crate::tests::MESSAGES[10], Tone::Warning)))]) {
                    ui.screen = Screen::Page(page);
                    ui.leaf = leaf;
                    ui.set_message(message);
                    let (items, l) = ui.page_layout(page);
                    if l.leaf < leaf {
                        break;
                    }
                    for p in &l.places {
                        let Rect { x, y, w, h } = p.words;
                        let texts = match &items[p.item] {
                            Item::Text(t) | Item::Message(t, _) => vec![(t.as_str(), p.words)],
                            Item::Choice { note, .. } => vec![(note.as_str(), Rect::new(x, y, w, h - 28.0 * l.text))],
                            Item::Fact(name, value) => {
                                let [(_, a), (_, b)] = fact_columns(w / l.scale).map(|(x, w)| (x * l.scale, w * l.scale));
                                vec![(*name, Rect::new(x, y, a, h)), (value, Rect::new(x, y, b, h))]
                            }
                            _ => Vec::new(),
                        };
                        for (t, r) in texts {
                            let (px, lines) = fit(&mut font, t, r, TEXT_SIZE * l.text);
                            assert!(!lines.iter().any(|l| l.text.ends_with('…')) && px > TEXT_SIZE * l.text * 0.9, "{t:?} on {size:?} {metrics:?}");
                        }
                    }
                }
            }
            ui.set_message(None);
            ui.show_number("Sita's MacBook Pro", "123456");
            let mut check = |ui: &Ui| {
                let (l, _) = ui.card().expect("a dialog");
                let (_, body) = ui.card_text(&ui.host);
                let (_, lines) = fit(&mut font, &body, l.body, 18.0 * l.text);
                assert!(!lines.iter().any(|l| l.text.ends_with('…')), "{body:?} on {size:?} {metrics:?}");
            };
            check(&ui);
            for other in [Screen::Comparing { number: "1".into(), confirmed: true }, Screen::Connecting, Screen::Forgetting([0; 32])] {
                ui.screen = other;
                check(&ui);
            }
            ui.show_connected("Sita's MacBook Pro");
            check(&ui);
            ui.late = true;
            check(&ui);
            ui.set_video(Some((Rect::default(), (1920, 1080))));
            ui.back();
            check(&ui);
            ui.show_reconnecting();
            check(&ui);
        }
    }

    #[test]
    fn names_the_font_cannot_show_keep_their_readable_part() {
        let Some(font) = Font::load(&["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]) else { return };
        for (name, shown) in [
            ("Ram's MacBook Pro", "Ram's MacBook Pro"),
            ("रामको MacBook Pro", "MacBook Pro"),
            ("रामको म्याक", "Mac"),
            ("ラムのMacBook Air", "MacBook Air"),
            ("😀", "Mac"),
        ] {
            assert_eq!(readable(name, &font), shown);
        }
    }

    #[test]
    fn outlines_and_symbols_stand_out() {
        for color in [BORDER, ACCENT_TEXT, ERROR_TEXT, CONNECTED] {
            assert!(contrast(color, BACKGROUND) >= 3.0, "{color:?}");
        }
        assert!(contrast(BORDER, PANEL) >= 3.0, "{:.2}", contrast(BORDER, PANEL));
    }
}
