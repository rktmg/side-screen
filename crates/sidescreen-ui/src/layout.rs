//! Where everything goes, for any window size, density and text size.
//!
//! Sizes are designed in dp (1/160 inch). Each arrangement has a smallest and
//! a comfortable size for every row. The arrangement that needs the least
//! shrinking wins, and spare height is shared between its rows.

use crate::canvas::Rect;
use crate::{Button, CODE_LEN};

/// Smallest control the Android guidelines consider easy to hit.
pub const TOUCH_TARGET: f32 = 48.0;

/// Properties of the phone's screen that affect the layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Pixels per dp.
    pub density: f32,
    /// The user's text size setting; 1.0 is normal.
    pub font_scale: f32,
    /// Pixels at the left, top, right and bottom hidden by a camera cut-out.
    pub insets: [f32; 4],
}

impl Default for Metrics {
    fn default() -> Self {
        Self { density: 1.0, font_scale: 1.0, insets: [0.0; 4] }
    }
}

/// The usable part of the window.
#[derive(Debug, Clone, Copy)]
pub struct Area {
    /// Pixels.
    pub rect: Rect,
    /// Pixels per dp.
    pub density: f32,
    pub font_scale: f32,
}

impl Area {
    pub fn new((width, height): (f32, f32), m: &Metrics) -> Self {
        // Android does not report turning the phone by 180 degrees, so the
        // cut-out may be on either of two opposite sides.
        let x = m.insets[0].max(m.insets[2]).clamp(0.0, width / 4.0);
        let y = m.insets[1].max(m.insets[3]).clamp(0.0, height / 4.0);
        Self {
            rect: Rect::new(x, y, width - 2.0 * x, height - 2.0 * y),
            density: m.density.max(0.1),
            font_scale: m.font_scale.clamp(0.85, 1.3),
        }
    }

    fn dp(&self) -> (f32, f32) {
        (self.rect.w / self.density, self.rect.h / self.density)
    }

    /// Tablets are held further away and have room to spare.
    fn largest_scale(&self) -> f32 {
        let (w, h) = self.dp();
        (w.min(h) / 480.0).clamp(1.0, 1.35)
    }
}

/// A row of the design: smallest and comfortable height, in dp.
#[derive(Clone, Copy)]
struct Row(f32, f32);

struct Arrangement {
    landscape: bool,
    subtitle: bool,
}

/// The connect screen. All values are pixels.
#[derive(Debug, Clone)]
pub struct ConnectLayout {
    /// Pixels per dp after shrinking or enlarging; use it for line widths.
    pub scale: f32,
    /// Pixels per dp for text.
    pub text: f32,
    pub title: Rect,
    pub subtitle: Option<Rect>,
    pub label: Rect,
    pub boxes: [Rect; CODE_LEN],
    pub connect: Rect,
    pub message: Rect,
    pub keys: [(Button, Rect); 11],
}

const TITLE: usize = 1;
const SUBTITLE: usize = 2;
const LABEL: usize = 4;
const BOXES: usize = 6;
const CONNECT: usize = 8;
const MESSAGE: usize = 10;

impl Arrangement {
    /// Everything but the keypad, from top to bottom: the parts above and the
    /// gaps between them. The first row is the margin.
    fn rows(&self, f: f32) -> [Row; 11] {
        let l = self.landscape;
        let gap = |a, b| Row(a, b);
        [
            if l { gap(16.0, 36.0) } else { gap(16.0, 40.0) },
            Row(46.0 * f, 46.0 * f),
            if self.subtitle { Row(26.0 * f, 26.0 * f) } else { Row(0.0, 0.0) },
            if l { gap(6.0, 22.0) } else { gap(8.0, 30.0) },
            Row(24.0 * f, 24.0 * f),
            gap(8.0, 10.0),
            if l { Row(52.0, 72.0) } else { Row(54.0, 72.0) },
            gap(10.0, 22.0),
            Row(TOUCH_TARGET.max(36.0 * f), 60.0),
            gap(8.0, 14.0),
            Row(72.0 * f, 75.0 * f),
        ]
    }

    /// Key height, gap between keys, and the margin above and below.
    fn keypad(&self) -> [Row; 3] {
        if self.landscape {
            [Row(TOUCH_TARGET, 82.0), Row(8.0, 12.0), Row(16.0, 36.0)]
        } else {
            [Row(TOUCH_TARGET, 76.0), Row(8.0, 12.0), Row(16.0, 32.0)]
        }
    }

    fn smallest(&self, f: f32) -> (f32, f32) {
        let left: f32 = self.rows(f).iter().map(|r| r.0).sum();
        let [key, gap, margin] = self.keypad();
        let keys = 4.0 * key.0 + 3.0 * gap.0;
        if self.landscape {
            (640.0, (left + margin.0).max(keys + 2.0 * margin.0))
        } else {
            (320.0, left + 2.0 * margin.0 + keys)
        }
    }

    fn scale(&self, area: &Area) -> f32 {
        let (w, h) = area.dp();
        let (min_w, min_h) = self.smallest(area.font_scale);
        (w / min_w).min(h / min_h).min(area.largest_scale())
    }
}

/// `a` at 0, `b` at 1.
fn mix(r: Row, t: f32) -> f32 {
    r.0 + (r.1 - r.0) * t
}

/// How far `available` lies between the smallest and the comfortable total.
fn slack(available: f32, smallest: f32, comfortable: f32) -> f32 {
    ((available - smallest) / (comfortable - smallest).max(1.0)).clamp(0.0, 1.0)
}

impl ConnectLayout {
    pub fn new(area: &Area) -> Self {
        let options = [(true, true), (false, true), (true, false), (false, false)]
            .map(|(landscape, subtitle)| Arrangement { landscape, subtitle });
        // The first one wins if several fit equally well.
        let wide = area.rect.w >= area.rect.h;
        let best = options
            .iter()
            .map(|a| {
                let preferred = if a.landscape == wide { 1.001 } else { 1.0 };
                // Dropping the subtitle must be worth it.
                let complete = if a.subtitle { 1.03 } else { 1.0 };
                (a, a.scale(area) * preferred * complete)
            })
            .reduce(|a, b| if b.1 > a.1 { b } else { a })
            .map_or(&options[0], |(a, _)| a);
        Self::arrange(best, area)
    }

    fn arrange(a: &Arrangement, area: &Area) -> Self {
        let fit = a.scale(area);
        let k = area.density * fit; // pixels per dp of the design
        let f = area.font_scale;
        let (w, h) = (area.rect.w / k, area.rect.h / k);
        let rows = a.rows(f);
        let [key, gap, margin] = a.keypad();
        let sum = |rows: &[Row]| rows.iter().fold((0.0, 0.0), |s, r| (s.0 + r.0, s.1 + r.1));
        let left = sum(&rows);
        let keys = sum(&[key, key, key, key, gap, gap, gap]);

        // Columns, all in dp of the design.
        let (content_x, content_w, pad_x, pad_w);
        let (t, t_keys, top, pad_top);
        if a.landscape {
            let s = slack(w, 640.0, 956.0);
            content_w = mix(Row(320.0, 408.0), s);
            pad_w = mix(Row(256.0, 348.0), s);
            let between = mix(Row(24.0, 88.0), s);
            content_x = (w - content_w - between - pad_w) / 2.0;
            pad_x = content_x + content_w + between;
            t = slack(h, left.0 + margin.0, left.1 + 16.0);
            t_keys = slack(h, keys.0 + 2.0 * margin.0, keys.1 + 2.0 * margin.1);
            let used: f32 = rows.iter().map(|r| mix(*r, t)).sum::<f32>() + 16.0;
            top = ((h - used) / 2.0).max(0.0);
            pad_top = (h - 4.0 * mix(key, t_keys) - 3.0 * mix(gap, t_keys)) / 2.0;
        } else {
            content_w = (w - 48.0).min(440.0);
            content_x = (w - content_w) / 2.0;
            (pad_x, pad_w) = (content_x, content_w);
            t = slack(h, left.0 + keys.0 + 2.0 * margin.0, left.1 + keys.1 + 2.0 * margin.1);
            t_keys = t;
            let above: f32 = rows.iter().map(|r| mix(*r, t)).sum();
            let used = above + 4.0 * mix(key, t) + 3.0 * mix(gap, t) + 2.0 * mix(margin, t);
            // Spare room goes above and below; the keypad stays in reach.
            top = ((h - used) / 2.0).max(0.0);
            pad_top = top + above + mix(margin, t);
        }

        let px = |x: f32, y: f32, w: f32, h: f32| {
            Rect::new(area.rect.x + x * k, area.rect.y + y * k, w * k, h * k)
        };
        let row = |i: usize| {
            let y = top + rows[..i].iter().map(|r| mix(*r, t)).sum::<f32>();
            px(content_x, y, content_w, mix(rows[i], t))
        };
        let boxes = row(BOXES);
        let box_gap = if content_w > 380.0 { 9.6 } else { 8.0 };
        let box_w = (content_w - box_gap * (CODE_LEN - 1) as f32) / CODE_LEN as f32;
        let (key_h, gap) = (mix(key, t_keys), mix(gap, t_keys));
        let key_w = (pad_w - 2.0 * 12.0) / 3.0;
        use Button::{Backspace, Digit};
        let keys = [
            (Digit(1), 0, 0), (Digit(2), 1, 0), (Digit(3), 2, 0),
            (Digit(4), 0, 1), (Digit(5), 1, 1), (Digit(6), 2, 1),
            (Digit(7), 0, 2), (Digit(8), 1, 2), (Digit(9), 2, 2),
            (Digit(0), 1, 3), (Backspace, 2, 3),
        ]
        .map(|(b, column, line)| {
            let x = pad_x + column as f32 * (key_w + 12.0);
            (b, px(x, pad_top + line as f32 * (key_h + gap), key_w, key_h))
        });

        Self {
            scale: k,
            text: k * f,
            title: row(TITLE),
            subtitle: a.subtitle.then(|| row(SUBTITLE)),
            label: row(LABEL),
            boxes: std::array::from_fn(|i| {
                let x = boxes.x + i as f32 * (box_w + box_gap) * k;
                Rect::new(x, boxes.y, box_w * k, boxes.h)
            }),
            connect: row(CONNECT),
            message: row(MESSAGE),
            keys,
        }
    }
}

/// A dialog in the middle of the screen: headline, text, up to two buttons.
#[derive(Debug, Clone)]
pub struct CardLayout {
    pub scale: f32,
    pub text: f32,
    pub panel: Rect,
    /// Progress dots above the headline, if wanted.
    pub dots: Option<Rect>,
    pub headline: Rect,
    pub body: Rect,
    pub buttons: Vec<Rect>,
}

impl CardLayout {
    pub fn new(area: &Area, dots: bool, body_lines: usize, buttons: usize) -> Self {
        let f = area.font_scale;
        let (w, h) = area.dp();
        let side_by_side = |w: f32| buttons < 2 || w >= 340.0 * f;
        let height = |w: f32| {
            let button_rows = if buttons == 0 { 0.0 } else if side_by_side(w) { 1.0 } else { buttons as f32 };
            let dots = if dots { 32.0 } else { 0.0 };
            24.0 + dots + 44.0 * f + 25.0 * f * body_lines as f32 + button_rows * 72.0 + 24.0
        };
        let width = (w - 32.0).clamp(240.0, 460.0);
        let k = area.density * area.largest_scale().min((h - 16.0) / height(width)).min((w - 16.0) / width);
        let card_h = height(width);
        let x = area.rect.x + (area.rect.w - width * k) / 2.0;
        let y = area.rect.y + (area.rect.h - card_h * k) / 2.0;
        let px = |dx: f32, dy: f32, w: f32, h: f32| Rect::new(x + dx * k, y + dy * k, w * k, h * k);
        let inner = width - 48.0;
        let mut top = 24.0;
        let dots = dots.then(|| px(24.0, top, inner, 20.0));
        if dots.is_some() {
            top += 32.0;
        }
        let headline = px(24.0, top, inner, 38.0 * f);
        let body_h = 25.0 * f * body_lines as f32;
        let body = px(24.0, top + 44.0 * f, inner, body_h);
        top += 44.0 * f + body_h + 16.0;
        let buttons = (0..buttons)
            .map(|i| {
                if side_by_side(width) {
                    let n = buttons as f32;
                    let bw = (inner - 16.0 * (n - 1.0)) / n;
                    px(24.0 + i as f32 * (bw + 16.0), top, bw, 56.0)
                } else {
                    px(24.0, top + i as f32 * 72.0, inner, 56.0)
                }
            })
            .collect();
        Self { scale: k, text: k * f, panel: px(0.0, 0.0, width, card_h), dots, headline, body, buttons }
    }
}

/// What is shown beside the video while streaming.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamLayout {
    /// The video fills the screen: only the Back key opens the menu.
    Nothing,
    /// A round menu button in the black bar next to the video.
    Button(Rect),
    /// Room below the video for the state in words and a full-size button.
    Panel { state: Rect, tip: Rect, button: Rect },
}

impl StreamLayout {
    /// `video` is where the picture is, in pixels.
    pub fn new(area: &Area, video: Rect) -> Self {
        let d = area.density;
        let f = area.font_scale;
        let safe = area.rect;
        let below = safe.y + safe.h - (video.y + video.h);
        let right = safe.x + safe.w - (video.x + video.w);
        if below >= (24.0 + 58.0 * f + 16.0 + 56.0 + 16.0) * d {
            let w = (safe.w - 48.0 * d).min(440.0 * d);
            let x = safe.x + (safe.w - w) / 2.0;
            let y = video.y + video.h + 24.0 * d;
            return Self::Panel {
                state: Rect::new(x, y, w, 32.0 * f * d),
                tip: Rect::new(x, y + 32.0 * f * d, w, 26.0 * f * d),
                button: Rect::new(x, y + (58.0 * f + 16.0) * d, w, 56.0 * d),
            };
        }
        let size = TOUCH_TARGET * d;
        if right >= size + 4.0 * d {
            let x = video.x + video.w + (right - size) / 2.0;
            Self::Button(Rect::new(x, safe.y + 20.0 * d, size, size))
        } else if below >= size + 4.0 * d {
            let y = video.y + video.h + (below - size) / 2.0;
            Self::Button(Rect::new(safe.x + safe.w - size - 20.0 * d, y, size, size))
        } else {
            Self::Nothing
        }
    }
}
