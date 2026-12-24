//! RGBA8 drawing surface (premultiplied alpha) with anti-aliased shapes.

use crate::font::Font;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// `rgb(0x112233)`
pub const fn rgb(hex: u32) -> Color {
    Color { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8, a: 255 }
}

impl Color {
    pub const fn alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    /// The smallest rectangle around both.
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, (self.x + self.w).max(o.x + o.w) - x, (self.y + self.h).max(o.y + o.h) - y)
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
}

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, pixels: vec![0; width * height * 4] }
    }

    pub fn clear(&mut self, c: Color) {
        let px = premultiply(c, 255);
        for p in self.pixels.chunks_exact_mut(4) {
            p.copy_from_slice(&px);
        }
    }

    fn blend(&mut self, x: usize, y: usize, c: Color, coverage: u8) {
        if coverage == 0 {
            return;
        }
        let src = premultiply(c, coverage);
        let i = (y * self.width + x) * 4;
        let inv = 255 - u32::from(src[3]);
        for (d, s) in self.pixels[i..i + 4].iter_mut().zip(src) {
            *d = (u32::from(s) + (u32::from(*d) * inv + 127) / 255).min(255) as u8;
        }
    }

    /// Filled rounded rectangle.
    pub fn round_rect(&mut self, r: Rect, radius: f32, c: Color) {
        self.shape(r, |x, y| rounded_box(r, radius, x, y), c);
    }

    /// Rounded rectangle outline of the given thickness, drawn inside `r`.
    pub fn round_rect_outline(&mut self, r: Rect, radius: f32, thickness: f32, c: Color) {
        self.shape(r, |x, y| {
            let d = rounded_box(r, radius, x, y);
            d.max(-thickness - d)
        }, c);
    }

    /// Straight line with round ends.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), thickness: f32, c: Color) {
        let h = thickness / 2.0;
        let (x0, x1) = (a.0.min(b.0) - h, a.0.max(b.0) + h);
        let (y0, y1) = (a.1.min(b.1) - h, a.1.max(b.1) + h);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        self.shape(Rect::new(x0, y0, x1 - x0, y1 - y0), |x, y| {
            let t = (((x - a.0) * dx + (y - a.1) * dy) / len2).clamp(0.0, 1.0);
            (x - a.0 - t * dx).hypot(y - a.1 - t * dy) - h
        }, c);
    }

    /// Fill where the signed distance (pixels, negative inside) is below zero.
    fn shape(&mut self, bounds: Rect, distance: impl Fn(f32, f32) -> f32, c: Color) {
        let x0 = (bounds.x - 1.0).max(0.0) as usize;
        let y0 = (bounds.y - 1.0).max(0.0) as usize;
        let x1 = ((bounds.x + bounds.w + 2.0).max(0.0) as usize).min(self.width);
        let y1 = ((bounds.y + bounds.h + 2.0).max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = distance(x as f32 + 0.5, y as f32 + 0.5);
                self.blend(x, y, c, ((0.5 - d).clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
    }

    /// Draw one line of text with its baseline at `y`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, font: &mut Font, text: &str, x: f32, y: f32, size: f32, align: Align, c: Color) {
        let mut pen = match align {
            Align::Left => x,
            Align::Center => x - font.text_width(text, size) / 2.0,
        };
        for ch in text.chars() {
            let g = font.glyph(ch, size);
            let gx = (pen + 0.5).floor() as i32 + g.left;
            let gy = (y + 0.5).floor() as i32 - g.top;
            for row in 0..g.height {
                let py = gy + row as i32;
                if py < 0 || py as usize >= self.height {
                    continue;
                }
                for col in 0..g.width {
                    let px = gx + col as i32;
                    if px >= 0 && (px as usize) < self.width {
                        self.blend(px as usize, py as usize, c, g.coverage[row * g.width + col]);
                    }
                }
            }
            pen += g.advance;
        }
    }
}

fn premultiply(c: Color, coverage: u8) -> [u8; 4] {
    let a = (u32::from(c.a) * u32::from(coverage) + 127) / 255;
    let m = |v: u8| ((u32::from(v) * a + 127) / 255) as u8;
    [m(c.r), m(c.g), m(c.b), a as u8]
}

/// Signed distance to a rounded rectangle.
fn rounded_box(r: Rect, radius: f32, x: f32, y: f32) -> f32 {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0);
    let (cx, cy) = r.center();
    let qx = (x - cx).abs() - r.w / 2.0 + radius;
    let qy = (y - cy).abs() - r.h / 2.0 + radius;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// Break text into lines no wider than `max_width`.
pub fn wrap(font: &mut Font, text: &str, size: f32, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && font.text_width(&candidate, size) > max_width {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(c: &Canvas, x: usize, y: usize) -> &[u8] {
        &c.pixels[(y * c.width + x) * 4..][..4]
    }

    #[test]
    fn opaque_fill_and_corner() {
        let mut c = Canvas::new(20, 20);
        c.round_rect(Rect::new(2.0, 2.0, 16.0, 16.0), 6.0, rgb(0xff0000));
        assert_eq!(px(&c, 10, 10), &[255, 0, 0, 255]);
        assert_eq!(px(&c, 2, 2), &[0, 0, 0, 0]);
        assert_eq!(px(&c, 10, 2), &[255, 0, 0, 255]);
    }

    #[test]
    fn half_transparent_over_white() {
        let mut c = Canvas::new(4, 4);
        c.clear(rgb(0xffffff));
        c.round_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 0.0, rgb(0x000000).alpha(128));
        let v = px(&c, 2, 2);
        assert!((126..=128).contains(&v[0]) && v[3] == 255, "{v:?}");
    }

    #[test]
    fn shapes_outside_the_canvas_are_clipped() {
        let mut c = Canvas::new(8, 8);
        c.round_rect(Rect::new(-50.0, -50.0, 500.0, 500.0), 4.0, rgb(0x00ff00));
        c.line((-10.0, -10.0), (100.0, 100.0), 3.0, rgb(0xffffff));
        c.round_rect(Rect::new(100.0, 100.0, 5.0, 5.0), 1.0, rgb(0xffffff));
        assert_eq!(px(&c, 7, 0), &[0, 255, 0, 255]);
    }
}
