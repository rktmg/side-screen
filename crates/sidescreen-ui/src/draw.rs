//! Paints the screens. One set of colors, sizes and shapes for all of them.

use crate::canvas::{rgb, wrap, Align, Canvas, Color, Rect};
use crate::layout::{Area, DevicesLayout, RowLayout, StreamLayout};
use crate::pages::{fact_columns, is_wide, Item, Page, HEADING, TEXT as TEXT_SIZE};
use crate::{status_text, Button, Font, Screen, Status, Tone, Ui, LOOKING};

const BACKGROUND: Color = rgb(0x0f172a);
const PANEL: Color = rgb(0x1e293b);
const PRESSED: Color = rgb(0x475569);
const BORDER: Color = rgb(0x64748b);
const TEXT: Color = rgb(0xf1f5f9);
const MUTED: Color = rgb(0x94a3b8);
const ACCENT: Color = rgb(0x2563eb);
const ACCENT_PRESSED: Color = rgb(0x1e40af);
const ACCENT_TEXT: Color = rgb(0x93c5fd);
const DANGER: Color = rgb(0xc81e1e);
const DANGER_PRESSED: Color = rgb(0x991b1b);
const ERROR_TEXT: Color = rgb(0xfca5a5);
const CONNECTED: Color = rgb(0x4ade80);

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
const PRIMARY: Style = Style { fill: ACCENT, pressed: ACCENT_PRESSED, border: None, text: TEXT };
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
        let radius = 12.0 * self.scale;
        self.c.round_rect(r, radius, if pressed { style.pressed } else { style.fill });
        if let Some(border) = style.border {
            self.c.round_rect_outline(r, radius, 1.5 * self.scale, border);
        }
        let pad = 8.0 * self.scale;
        self.line(caption, Rect::new(r.x + pad, r.y, r.w - 2.0 * pad, r.h), size, Align::Center, style.text);
    }

    /// One of several to choose from. The one in use has a check mark, so that
    /// it does not only differ in color.
    fn option(&mut self, name: &str, r: Rect, used: bool, pressed: bool) {
        let s = self.scale;
        let mark = if used { 20.0 * s } else { 0.0 };
        self.button("", r, 17.0, if used { &PRIMARY } else { &OUTLINED }, pressed);
        let room = r.w - mark - 12.0 * s;
        let width = self.font.text_width(name, 17.0 * self.text).min(room);
        let x = r.x + (r.w - mark - width) / 2.0;
        if used {
            let y = r.center().1;
            self.c.line((x, y), (x + 4.5 * s, y + 4.5 * s), 2.2 * s, TEXT);
            self.c.line((x + 4.5 * s, y + 4.5 * s), (x + 13.0 * s, y - 5.0 * s), 2.2 * s, TEXT);
        }
        self.line(name, Rect::new(x + mark, r.y, width + 1.0, r.h), 17.0, Align::Left, TEXT);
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

    /// Three dots, one of them lit, starting at `x`.
    fn progress(&mut self, x: f32, y: f32, step: u32) {
        for i in 0..3 {
            let color = if step % 3 == i { ACCENT_TEXT } else { BORDER };
            self.dot(x + (i as f32 * 16.0 + 4.0) * self.scale, y, 8.0, color);
        }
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

    fn draw_devices(&self, c: &mut Canvas, font: &mut Font, l: &DevicesLayout) {
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        p.line("SideScreen", l.title, 38.0, Align::Left, TEXT);
        if self.is_pressed(Button::Open(Page::Menu)) {
            p.c.round_rect(l.menu, 12.0 * l.scale, PRESSED);
        }
        p.bars(l.menu);
        p.line(&self.state_text(), l.subtitle, 19.0, Align::Left, MUTED);

        for (mac, row) in self.visible_macs(l) {
            let radius = 14.0 * l.scale;
            let ready = mac.status == Status::Available;
            let pressed = self.is_pressed(Button::Mac(mac.id));
            p.c.round_rect(row.panel, radius, if pressed { PRESSED } else { PANEL });
            if ready {
                p.c.round_rect_outline(row.panel, radius, 2.0 * l.scale, ACCENT_TEXT);
            }
            let (active, state) = status_text(mac);
            let name = readable(&mac.name, p.font);
            let connect = ready.then(|| connect_mark(row, mac.trusted, l.scale)).flatten();
            let free = connect.map_or(f32::MAX, |r| r.x - row.name.x - 8.0 * l.scale);
            let narrow = |r: Rect| Rect { w: r.w.min(free), ..r };
            p.line(&name, narrow(row.name), 21.0, Align::Left, if active { TEXT } else { MUTED });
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
            p.c.round_rect_outline(r, 14.0 * l.scale, 1.5 * l.scale, BORDER);
            let pad = 20.0 * l.scale;
            let inside = Rect::new(r.x + pad, r.y, r.w - 2.0 * pad, r.h);
            let text_w = p.font.text_width(LOOKING, 19.0 * l.text).min(inside.w - 56.0 * l.scale);
            p.line(LOOKING, Rect::new(inside.x, inside.y, text_w + 1.0, inside.h), 19.0, Align::Left, TEXT);
            p.progress(inside.x + text_w + 14.0 * l.scale, r.center().1 + 2.0 * l.scale, self.dots);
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
        p.line(page.title(), l.title, 26.0, Align::Left, TEXT);
        for place in &l.places {
            let r = place.rect;
            let inside = |x: f32, y: f32, w: f32, h: f32| Rect::new(r.x + x * s, r.y + y * l.text, r.w - (x + w) * s, h * l.text);
            match &items[place.item] {
                Item::Heading(t) => p.line(t, r, HEADING, Align::Left, TEXT),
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
                    let top = 7.0 * s / l.text;
                    let (at, below) = if is_wide(r.w / s + 0.1) {
                        let half = r.w * 0.45;
                        (Rect { x: r.x + 16.0 * s, w: half - 24.0 * s, ..r }, Rect { x: r.x + half, w: r.w - half - 40.0 * s, ..r })
                    } else {
                        (inside(16.0, top, 40.0, 26.0), inside(16.0, top + 26.0, 40.0, 22.0))
                    };
                    p.line(title, at, 19.0, Align::Left, TEXT);
                    let note = readable_text(note, p.font);
                    p.line(&note, below, 15.0, Align::Left, if pressed { TEXT } else { MUTED });
                    p.arrow((r.x + r.w - 20.0 * s, r.center().1), 1.0, if pressed { TEXT } else { MUTED });
                }
                Item::Mac { id, name, lines } => {
                    p.c.round_rect(r, radius, PANEL);
                    let end = (r.w - place.words.w) / s;
                    let top = 12.0 * s / l.text;
                    let name = readable(name, p.font);
                    p.line(&name, inside(16.0, top, end, 28.0), 20.0, Align::Left, TEXT);
                    for (i, line) in lines.iter().enumerate() {
                        p.line(line, inside(16.0, top + 28.0 + 22.0 * i as f32, end, 22.0), 15.0, Align::Left, MUTED);
                    }
                    for b in &place.buttons {
                        p.button("Forget", *b, 17.0, &OUTLINED, self.is_pressed(Button::Options(*id)));
                    }
                }
                Item::Choice { title, note, options } => {
                    let (w, head) = (place.words, 28.0 * l.text);
                    p.line(title, Rect { h: head, ..w }, HEADING, Align::Left, TEXT);
                    p.paragraph(note, Rect { y: w.y + head, h: w.h - head, ..w }, TEXT_SIZE, Align::Left, MUTED);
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
        p.c.round_rect(l.panel, 18.0 * l.scale, BACKGROUND);
        p.c.round_rect_outline(l.panel, 18.0 * l.scale, 1.5 * l.scale, BORDER);
        if let Some(r) = l.dots {
            p.progress(r.center().0 - 20.0 * l.scale, r.center().1, self.dots);
        }
        p.line(&headline, l.headline, 26.0, Align::Center, TEXT);
        if let (Some(r), Screen::Comparing { number, .. }) = (l.number, &self.screen) {
            let (left, right) = number.split_at(number.len() / 2);
            p.line(&format!("{left} {right}"), r, 52.0, Align::Center, ACCENT_TEXT);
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
                p.c.round_rect_outline(r, r.w / 2.0, 1.5 * d, BORDER);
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
            assert!(contrast(color, BACKGROUND) >= 4.5);
        }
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
                            Item::Choice { note, .. } => vec![(*note, Rect::new(x, y, w, h - 28.0 * l.text))],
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
