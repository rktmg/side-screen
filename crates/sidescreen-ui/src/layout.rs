//! Where everything goes, for any window size, density and text size.
//!
//! Sizes are designed in dp (1/160 inch) and only shrunk if the window is too
//! small for them.

use crate::canvas::Rect;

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
    pub(crate) fn largest_scale(&self) -> f32 {
        let (w, h) = self.dp();
        (w.min(h) / 480.0).clamp(1.0, 1.35)
    }
}

/// The list of Macs. All values are pixels.
#[derive(Debug, Clone)]
pub struct DevicesLayout {
    /// Pixels per dp for shapes and for text.
    pub scale: f32,
    pub text: f32,
    pub sign: Rect,
    pub title: Rect,
    /// The Mac, the phone and the cable, if there is room to spare.
    pub hero: Option<Rect>,
    /// Opens the menu, beside the title.
    pub menu: Rect,
    pub subtitle: Rect,
    /// A message, or what to do next.
    pub help: Rect,
    /// One place per Mac that fits, from the top.
    pub rows: Vec<RowLayout>,
    /// Shows the next Macs, if there are more than fit.
    pub more: Option<Rect>,
    /// Takes a message away, beside it.
    pub dismiss: Option<Rect>,
    /// In place of the first Mac while there is none.
    pub empty: Option<Rect>,
}

#[derive(Debug, Clone, Copy)]
pub struct RowLayout {
    pub panel: Rect,
    /// Where a tap connects.
    pub tap: Rect,
    /// Button for removing the Mac, at the end of the row.
    pub options: Rect,
    pub name: Rect,
    pub status: Rect,
}

/// Least height for the drawing, in dp.
const HERO: f32 = 96.0;
const OPTIONS: f32 = 56.0;
const ROW_GAP: f32 = 12.0;
/// Lines of text below or beside the list, and in place of it: every step
/// that leads to the first connection.
const HELP_LINES: f32 = 4.0;
const GUIDE_LINES: f32 = 10.0;

impl DevicesLayout {
    /// `count` Macs. `dismiss`: the text is a message that can be taken away.
    pub fn new(area: &Area, count: usize, dismiss: bool) -> Self {
        let f = area.font_scale;
        let (w, h) = area.dp();
        let landscape = w > h && w >= 560.0;
        let margin = if w.min(h) < 380.0 { 16.0 } else { 24.0 };
        let help_h = 25.0 * f * match (count, dismiss) {
            (0, _) => GUIDE_LINES,
            (_, false) => HELP_LINES,
            (_, true) => HELP_LINES + 1.0, // narrower
        };
        let row_h = (28.0 + 24.0) * f + 24.0;
        let head_h = 72.0 * f;
        // What must fit below each other: one Mac, and a button for the rest.
        let list_min = row_h + if count > 1 { ROW_GAP + TOUCH_TARGET } else { 0.0 };
        let needed = if landscape && count == 0 {
            (head_h + 16.0 + row_h).max(help_h)
        } else if landscape {
            (head_h + 16.0 + help_h).max(list_min)
        } else { head_h + 16.0 + list_min + 16.0 + help_h
        };
        let fit = (h / (needed + 2.0 * margin)).min(w / 300.0).min(area.largest_scale());
        let k = area.density * fit;
        let (w, h) = (area.rect.w / k, area.rect.h / k);
        let px = |x: f32, y: f32, w: f32, h: f32| Rect::new(area.rect.x + x * k, area.rect.y + y * k, w * k, h * k);

        let inner = (w - 2.0 * margin).min(if landscape { 960.0 } else { 520.0 });
        let left = (w - inner) / 2.0;
        // A little air above the title on tall screens.
        let spare = (h - 2.0 * margin - needed).max(0.0);
        let top = margin + (spare / 5.0).min(if landscape { 60.0 } else { 40.0 });
        let (mut list_x, mut list_y, mut list_w, mut list_h);
        let mut help: (f32, f32, f32);
        let mut hero = None;
        let column = if landscape { inner * 0.42 } else { inner };
        if landscape {
            list_x = left + column + 32.0;
            (list_y, list_w) = (top, inner - column - 32.0);
            list_h = h - top - margin;
            help = (left, top + head_h + 16.0, column);
            if count == 0 {
                // The steps need the larger side.
                (help, list_x, list_y, list_w) = ((list_x, list_y, list_w), help.0, help.1, column);
                list_h -= head_h + 16.0;
            }
            let y = if count == 0 { list_y + row_h } else { help.1 + help_h } + 12.0;
            if h - margin - y >= HERO {
                hero = Some((left, y, column, (h - margin - y).min(column * 0.5)));
            }
        } else {
            (list_x, list_y, list_w) = (left, top + head_h + 16.0, inner);
            list_h = h - margin - help_h - 16.0 - list_y;
            // Right below the list, not at the far end of the screen.
            let used = (count.max(1) as f32 * (row_h + ROW_GAP) - ROW_GAP).min(list_h);
            let free = list_h - used - 8.0;
            if free >= HERO {
                let hero_h = free.min(inner * 0.5).min(210.0);
                hero = Some((left, list_y, inner, hero_h));
                list_y += hero_h + 8.0;
                list_h -= hero_h + 8.0;
            }
            help = (left, list_y + used + 16.0, inner);
        }
        let dismiss = dismiss.then(|| {
            help.2 -= TOUCH_TARGET + 8.0;
            px(help.0 + help.2 + 8.0, help.1 - 11.0, TOUCH_TARGET, TOUCH_TARGET)
        });
        let help = px(help.0, help.1, help.2, help_h);

        let fitting = ((list_h + ROW_GAP + 0.5) / (row_h + ROW_GAP)) as usize;
        let all = count <= fitting;
        let shown = if all { count } else { (((list_h - TOUCH_TARGET + 0.5) / (row_h + ROW_GAP)) as usize).max(1) };
        let rows = (0..shown)
            .map(|i| {
                let y = list_y + i as f32 * (row_h + ROW_GAP);
                let options_w = OPTIONS;
                let text_w = list_w - 20.0 - options_w - 8.0;
                RowLayout {
                    panel: px(list_x, y, list_w, row_h),
                    tap: px(list_x, y, list_w - options_w, row_h),
                    options: px(list_x + list_w - options_w, y, options_w, row_h),
                    name: px(list_x + 20.0, y + 12.0, text_w, 28.0 * f),
                    status: px(list_x + 20.0, y + 12.0 + 28.0 * f, text_w, 24.0 * f),
                }
            })
            .collect();
        let more = (!all).then(|| px(list_x, list_y + shown as f32 * (row_h + ROW_GAP), list_w, TOUCH_TARGET));
        Self {
            scale: k,
            text: k * f,
            sign: px(left, top + 23.0 * f - 17.0, 34.0, 34.0),
            title: px(left + 46.0, top, column - 46.0 - TOUCH_TARGET - 8.0, 46.0 * f),
            hero: hero.map(|(x, y, w, h)| px(x, y, w, h)),
            menu: px(left + column - TOUCH_TARGET, top + (46.0 * f - TOUCH_TARGET) / 2.0, TOUCH_TARGET, TOUCH_TARGET),
            subtitle: px(left, top + (46.0 * f).max(23.0 * f + TOUCH_TARGET / 2.0), column, 26.0 * f),
            help,
            rows,
            more,
            dismiss,
            empty: (count == 0).then(|| px(list_x, list_y, list_w, row_h)),
        }
    }
}

/// A dialog in the middle of the screen: headline, perhaps a number, text, up
/// to three buttons.
#[derive(Debug, Clone)]
pub struct CardLayout {
    pub scale: f32,
    pub text: f32,
    pub panel: Rect,
    /// The Mac, the phone and the cable above the headline, if wanted.
    pub link: Option<Rect>,
    pub headline: Rect,
    /// The number to compare, if wanted.
    pub number: Option<Rect>,
    pub body: Rect,
    pub buttons: Vec<Rect>,
}

/// The drawing in a dialog and the gap below it.
const LINK: f32 = 92.0;

impl CardLayout {
    pub fn new(area: &Area, link: bool, number: bool, body_lines: usize, buttons: usize) -> Self {
        let f = area.font_scale;
        let (w, h) = area.dp();
        let side_by_side = |w: f32| match buttons {
            0 | 1 => true,
            2 => w >= 340.0 * f,
            _ => w >= 440.0 * f,
        };
        let height = |w: f32| {
            let button_rows = if buttons == 0 { 0.0 } else if side_by_side(w) { 1.0 } else { buttons as f32 };
            let link = if link { LINK } else { 0.0 };
            let number = if number { 72.0 * f } else { 0.0 };
            24.0 + link + 44.0 * f + number + 25.0 * f * body_lines as f32 + button_rows * 72.0 + 24.0
        };
        let width = (w - 32.0).clamp(240.0, 460.0);
        let k = area.density * area.largest_scale().min((h - 16.0) / height(width)).min((w - 16.0) / width);
        let card_h = height(width);
        let x = area.rect.x + (area.rect.w - width * k) / 2.0;
        let y = area.rect.y + (area.rect.h - card_h * k) / 2.0;
        let px = |dx: f32, dy: f32, w: f32, h: f32| Rect::new(x + dx * k, y + dy * k, w * k, h * k);
        let inner = width - 48.0;
        let mut top = 24.0;
        let link = link.then(|| px(24.0, top, inner, LINK - 16.0));
        if link.is_some() {
            top += LINK;
        }
        let headline = px(24.0, top, inner, 38.0 * f);
        top += 44.0 * f;
        let number = number.then(|| px(24.0, top, inner, 64.0 * f));
        if number.is_some() {
            top += 72.0 * f;
        }
        let body_h = 25.0 * f * body_lines as f32;
        let body = px(24.0, top, inner, body_h);
        top += body_h + 16.0;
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
        Self { scale: k, text: k * f, panel: px(0.0, 0.0, width, card_h), link, headline, number, body, buttons }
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
