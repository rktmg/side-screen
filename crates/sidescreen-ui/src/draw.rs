//! Paints the screens. One set of colors, sizes and shapes for all of them.

use crate::canvas::{rgb, wrap, Align, Canvas, Color, Rect};
use crate::layout::{Area, ConnectLayout, StreamLayout};
use crate::{Button, Font, Screen, Tone, Ui, CODE_LEN};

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

const NEUTRAL: Style = Style { fill: PANEL, pressed: PRESSED, border: None, text: TEXT };
const OUTLINED: Style = Style { fill: PANEL, pressed: PRESSED, border: Some(BORDER), text: TEXT };
const DISABLED: Style = Style { fill: PANEL, pressed: PANEL, border: None, text: MUTED };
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
    /// centered; smaller if there is too much text.
    fn paragraph(&mut self, text: &str, r: Rect, size: f32, align: Align, color: Color) {
        let (px, lines) = fit(self.font, text, r, size * self.text);
        let height = px * 1.38;
        let spare = (r.h - height * lines.len() as f32).max(0.0);
        let top = if align == Align::Center { r.y + spare / 2.0 } else { r.y };
        for (i, line) in lines.iter().enumerate() {
            let line_box = Rect::new(r.x, top + i as f32 * height, r.w, height);
            let x = if align == Align::Center { r.center().0 } else { r.x };
            self.c.text(self.font, line, x, line_box.center().1 + px * 0.355, px, align, color);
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

    fn backspace(&mut self, r: Rect, color: Color) {
        let (cx, cy) = r.center();
        let k = self.scale;
        let at = |x: f32, y: f32| (cx + x * k, cy + y * k);
        let outline = [(-19.0, 0.0), (-8.0, -12.0), (17.0, -12.0), (17.0, 12.0), (-8.0, 12.0), (-19.0, 0.0)];
        for w in outline.windows(2) {
            self.c.line(at(w[0].0, w[0].1), at(w[1].0, w[1].1), 2.6 * k, color);
        }
        self.c.line(at(-1.0, -5.0), at(9.0, 5.0), 2.6 * k, color);
        self.c.line(at(-1.0, 5.0), at(9.0, -5.0), 2.6 * k, color);
    }
}

/// Text size and lines for a paragraph in `r`. Ends with "…" if not all fits.
fn fit(font: &mut Font, text: &str, r: Rect, size: f32) -> (f32, Vec<String>) {
    let mut px = size;
    loop {
        let mut lines = wrap(font, text, px, r.w);
        let room = ((r.h / (px * 1.38) + 0.05) as usize).max(1);
        if lines.len() <= room {
            return (px, lines);
        }
        if px <= size * SMALLEST_TEXT {
            lines.truncate(room);
            if let Some(last) = lines.last_mut() {
                *last = shorten(font, &format!("{last}…"), px, r.w);
            }
            return (px, lines);
        }
        px *= 0.95;
    }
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

    /// The Mac's name, unless the phone's font cannot show it.
    fn mac<'a>(&'a self, font: &Font) -> &'a str {
        if !self.host.is_empty() && self.host.chars().all(|c| font.has(c)) { &self.host } else { "the Mac" }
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
            Screen::Connect | Screen::Connecting => {
                c.clear(BACKGROUND);
                self.draw_connect(c, font, &ConnectLayout::new(&area));
            }
            Screen::Reconnecting => {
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

    fn draw_connect(&self, c: &mut Canvas, font: &mut Font, l: &ConnectLayout) {
        let connecting = self.screen == Screen::Connecting;
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        p.line("SideScreen", l.title, 38.0, Align::Left, TEXT);
        if let Some(r) = l.subtitle {
            p.line("Your Mac's screen, over USB", r, 19.0, Align::Left, MUTED);
        }
        p.line("Enter the code shown on the Mac", l.label, 19.0, Align::Left, TEXT);

        let digits: Vec<char> = self.code.chars().collect();
        for (i, r) in l.boxes.iter().enumerate() {
            p.c.round_rect(*r, 10.0 * l.scale, PANEL);
            let (width, color) = match () {
                () if i == digits.len() && !connecting => (2.5, ACCENT_TEXT),
                () if self.tone == Tone::WrongCode => (1.5, ERROR_TEXT),
                () => (1.5, BORDER),
            };
            p.c.round_rect_outline(*r, 10.0 * l.scale, width * l.scale, color);
            if let Some(d) = digits.get(i) {
                p.line(&d.to_string(), *r, 36.0, Align::Center, if connecting { MUTED } else { TEXT });
            }
        }

        if connecting {
            p.button("Cancel", l.connect, 22.0, &OUTLINED, self.is_pressed(Button::Cancel));
            let line = Rect::new(l.message.x, l.message.y, l.message.w, 25.0 * l.text);
            let text = "Connecting to the Mac";
            p.line(text, Rect::new(line.x, line.y, line.w - 64.0 * l.scale, line.h), 18.0, Align::Left, TEXT);
            let end = p.font.text_width(text, 18.0 * l.text).min(line.w - 64.0 * l.scale);
            p.progress(line.x + end + 14.0 * l.scale, line.center().1 + 2.0 * l.scale, self.dots);
        } else {
            let style = if digits.len() == CODE_LEN { &PRIMARY } else { &DISABLED };
            p.button("Connect", l.connect, 22.0, style, self.is_pressed(Button::Connect));
            let color = if self.tone == Tone::Info { MUTED } else { ERROR_TEXT };
            p.paragraph(&self.message, l.message, 18.0, Align::Left, color);
        }

        for (button, r) in &l.keys {
            let idle = connecting || (*button == Button::Backspace && digits.is_empty());
            let style = if idle { &DISABLED } else { &NEUTRAL };
            let caption = if let Button::Digit(d) = button { d.to_string() } else { String::new() };
            p.button(&caption, *r, 32.0, style, self.is_pressed(*button));
            if *button == Button::Backspace {
                p.backspace(*r, style.text);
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
        let (headline, body) = self.card_text(self.mac(font));
        let mut p = Painter { c, font, scale: l.scale, text: l.text };
        p.c.round_rect(l.panel, 18.0 * l.scale, BACKGROUND);
        p.c.round_rect_outline(l.panel, 18.0 * l.scale, 1.5 * l.scale, BORDER);
        if let Some(r) = l.dots {
            p.progress(r.center().0 - 20.0 * l.scale, r.center().1, self.dots);
        }
        p.line(&headline, l.headline, 26.0, Align::Center, TEXT);
        p.paragraph(&body, l.body, 18.0, Align::Center, if self.late { TEXT } else { MUTED });
        for (button, r) in buttons.iter().zip(&l.buttons) {
            let (caption, style) = match button {
                Button::Disconnect if buttons.len() > 1 => ("Disconnect", &DESTRUCTIVE),
                Button::Disconnect => ("Disconnect", &OUTLINED),
                Button::Resume => ("Keep using", &OUTLINED),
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
            let text = if layout == StreamLayout::Nothing { "Connected. Go back to disconnect." } else { &connected };
            p.state_line(text, Rect::new(r.x + 16.0 * d, r.y, r.w - 32.0 * d, r.h), Align::Center);
        }
        match layout {
            StreamLayout::Nothing => {}
            StreamLayout::Button(r) => {
                p.c.round_rect(r, r.w / 2.0, if pressed { PRESSED } else { PANEL });
                p.c.round_rect_outline(r, r.w / 2.0, 1.5 * d, BORDER);
                let (x, y) = r.center();
                for dy in [-9.0, 0.0, 9.0] {
                    p.dot(x, y + dy * d, 4.5, TEXT);
                }
                p.dot(r.x + r.w - 7.0 * d, r.y + 7.0 * d, 11.0, CONNECTED);
            }
            StreamLayout::Panel { state, tip, button } => {
                p.state_line(&connected, state, Align::Center);
                p.line("Turn the phone sideways for a larger picture.", tip, 16.0, Align::Center, MUTED);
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
        for style in [NEUTRAL, OUTLINED, DISABLED, PRIMARY, DESTRUCTIVE] {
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
            let area = Area::new(size, &metrics);
            let l = ConnectLayout::new(&area);
            for text in crate::tests::MESSAGES {
                let (_, lines) = fit(&mut font, text, l.message, 18.0 * l.text);
                assert!(!lines.concat().ends_with('…'), "{text:?} on {size:?} {metrics:?}: {lines:?}");
            }
            let mut ui = Ui::new();
            ui.resize(size.0 as usize, size.1 as usize);
            ui.set_metrics(metrics);
            ui.show_connected("Sita's MacBook Pro");
            let mut check = |ui: &Ui| {
                let (l, _) = ui.card().expect("a dialog");
                let (_, body) = ui.card_text(&ui.host);
                let (_, lines) = fit(&mut font, &body, l.body, 18.0 * l.text);
                assert!(!lines.concat().ends_with('…'), "{body:?} on {size:?} {metrics:?}: {lines:?}");
            };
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
    fn outlines_and_symbols_stand_out() {
        for color in [BORDER, ACCENT_TEXT, ERROR_TEXT, CONNECTED] {
            assert!(contrast(color, BACKGROUND) >= 3.0, "{color:?}");
        }
        assert!(contrast(BORDER, PANEL) >= 3.0, "{:.2}", contrast(BORDER, PANEL));
    }
}
