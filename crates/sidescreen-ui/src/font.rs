//! A small TrueType reader and anti-aliased glyph rasterizer.
//!
//! Reads `glyf` outlines (simple and composite) and `cmap` formats 4 and 12,
//! which covers the system fonts on Android. All offsets are bounds-checked:
//! a damaged font yields missing glyphs, never a panic.

use std::collections::HashMap;

/// A rasterized glyph. `left`/`top` place the bitmap relative to the pen
/// position on the baseline (`top` is measured upwards).
#[derive(Debug, Default)]
pub struct Glyph {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    pub advance: f32,
    pub coverage: Vec<u8>,
}

pub struct Font {
    data: Vec<u8>,
    glyf: usize,
    loca: usize,
    hmtx: usize,
    cmap: usize,
    cmap_format: u16,
    long_loca: bool,
    num_glyphs: u32,
    num_h_metrics: u32,
    units_per_em: f32,
    ascent: f32,
    descent: f32,
    cache: HashMap<(char, u32), Glyph>,
}

fn u8_at(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}
fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(o..o.checked_add(2)?)?.try_into().ok()?))
}
fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    u16_at(d, o).map(|v| v as i16)
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o.checked_add(4)?)?.try_into().ok()?))
}

type Point = (f32, f32);

#[derive(Clone, Copy)]
struct OutlinePoint {
    x: f32,
    y: f32,
    on_curve: bool,
}

type Contours = Vec<Vec<OutlinePoint>>;

impl Font {
    pub fn parse(data: Vec<u8>) -> Option<Font> {
        let d = &data[..];
        let tables = u16_at(d, 4)?;
        let table = |tag: &[u8; 4]| {
            (0..tables as usize).map(|i| 12 + i * 16).find_map(|r| {
                (d.get(r..r + 4)? == tag).then(|| u32_at(d, r + 8).map(|o| o as usize)).flatten()
            })
        };
        let (head, hhea, maxp) = (table(b"head")?, table(b"hhea")?, table(b"maxp")?);
        let cmap_table = table(b"cmap")?;

        // Prefer a full Unicode subtable (format 12) over a BMP one (format 4).
        let mut best: Option<(usize, u16)> = None;
        for i in 0..u16_at(d, cmap_table + 2)? as usize {
            let off = cmap_table + u32_at(d, cmap_table + 4 + i * 8 + 4)? as usize;
            match u16_at(d, off)? {
                12 => best = Some((off, 12)),
                4 if best.is_none() => best = Some((off, 4)),
                _ => {}
            }
        }
        let (cmap, cmap_format) = best?;

        let units_per_em = f32::from(u16_at(d, head + 18)?);
        if units_per_em == 0.0 {
            return None;
        }
        Some(Font {
            glyf: table(b"glyf")?,
            loca: table(b"loca")?,
            hmtx: table(b"hmtx")?,
            cmap,
            cmap_format,
            long_loca: i16_at(d, head + 50)? != 0,
            num_glyphs: u32::from(u16_at(d, maxp + 4)?),
            num_h_metrics: u32::from(u16_at(d, hhea + 34)?).max(1),
            units_per_em,
            ascent: f32::from(i16_at(d, hhea + 4)?),
            descent: f32::from(i16_at(d, hhea + 6)?),
            cache: HashMap::new(),
            data,
        })
    }

    /// Load the first usable font file.
    pub fn load(paths: &[&str]) -> Option<Font> {
        paths.iter().find_map(|p| Font::parse(std::fs::read(p).ok()?))
    }

    /// (ascent, descent) in pixels; descent is negative.
    pub fn metrics(&self, size: f32) -> (f32, f32) {
        let k = size / self.units_per_em;
        (self.ascent * k, self.descent * k)
    }

    pub fn glyph(&mut self, c: char, size: f32) -> &Glyph {
        let key = (c, size.to_bits());
        if !self.cache.contains_key(&key) {
            let g = self.rasterize(c, size).unwrap_or_default();
            self.cache.insert(key, g);
        }
        &self.cache[&key]
    }

    /// Can this character be shown?
    pub fn has(&self, c: char) -> bool {
        self.glyph_index(c).is_some_and(|g| g != 0)
    }

    pub fn text_width(&mut self, text: &str, size: f32) -> f32 {
        text.chars().map(|c| self.glyph(c, size).advance).sum()
    }

    fn glyph_index(&self, c: char) -> Option<u32> {
        let (d, t, c) = (&self.data[..], self.cmap, c as u32);
        if self.cmap_format == 12 {
            let (mut lo, mut hi) = (0usize, u32_at(d, t + 12)? as usize);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = t + 16 + mid * 12;
                if c < u32_at(d, g)? {
                    hi = mid;
                } else if c > u32_at(d, g + 4)? {
                    lo = mid + 1;
                } else {
                    return u32_at(d, g + 8)?.checked_add(c - u32_at(d, g)?);
                }
            }
            return None;
        }
        let seg2 = u16_at(d, t + 6)? as usize;
        let (ends, starts) = (t + 14, t + 16 + seg2);
        for i in (0..seg2).step_by(2) {
            if u32::from(u16_at(d, ends + i)?) < c {
                continue;
            }
            let start = u32::from(u16_at(d, starts + i)?);
            if start > c {
                return None;
            }
            let delta = u32::from(u16_at(d, starts + seg2 + i)?);
            let range_pos = starts + 2 * seg2 + i;
            let range = u16_at(d, range_pos)? as usize;
            let g = if range == 0 {
                (c + delta) & 0xffff
            } else {
                let g = u32::from(u16_at(d, range_pos + range + 2 * (c - start) as usize)?);
                if g == 0 { 0 } else { (g + delta) & 0xffff }
            };
            return (g != 0).then_some(g);
        }
        None
    }

    fn advance(&self, glyph: u32) -> Option<f32> {
        let i = glyph.min(self.num_h_metrics - 1) as usize;
        u16_at(&self.data, self.hmtx + i * 4).map(f32::from)
    }

    /// Outline in font units. `depth` bounds composite recursion.
    fn outline(&self, glyph: u32, depth: u32) -> Option<Contours> {
        if glyph >= self.num_glyphs || depth > 4 {
            return None;
        }
        let d = &self.data[..];
        let loc = |i: usize| {
            if self.long_loca {
                u32_at(d, self.loca + i * 4).map(|v| v as usize)
            } else {
                u16_at(d, self.loca + i * 2).map(|v| v as usize * 2)
            }
        };
        let (start, end) = (loc(glyph as usize)?, loc(glyph as usize + 1)?);
        if end <= start {
            return Some(Vec::new()); // blank, e.g. space
        }
        let g = self.glyf + start;
        let count = i16_at(d, g)?;
        if count < 0 {
            return self.composite(g + 10, depth);
        }

        let count = count as usize;
        let mut ends = Vec::with_capacity(count);
        for i in 0..count {
            ends.push(u16_at(d, g + 10 + i * 2)? as usize);
        }
        let points = ends.last().map_or(0, |e| e + 1);
        let mut p = g + 10 + count * 2;
        p += 2 + u16_at(d, p)? as usize; // skip hinting instructions

        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let f = u8_at(d, p)?;
            p += 1;
            let repeat = if f & 8 != 0 {
                p += 1;
                u8_at(d, p - 1)? as usize
            } else {
                0
            };
            flags.extend(std::iter::repeat_n(f, repeat + 1));
        }
        let mut read_axis = |short: u8, same: u8| -> Option<Vec<f32>> {
            let mut v = 0i32;
            let mut out = Vec::with_capacity(points);
            for &f in &flags[..points] {
                if f & short != 0 {
                    let delta = i32::from(u8_at(d, p)?);
                    p += 1;
                    v += if f & same != 0 { delta } else { -delta };
                } else if f & same == 0 {
                    v += i32::from(i16_at(d, p)?);
                    p += 2;
                }
                out.push(v as f32);
            }
            Some(out)
        };
        let xs = read_axis(2, 16)?;
        let ys = read_axis(4, 32)?;

        let mut contours = Vec::with_capacity(count);
        let mut first = 0;
        for e in ends {
            if e >= points || e + 1 < first {
                return None;
            }
            contours.push(
                (first..=e)
                    .map(|i| OutlinePoint { x: xs[i], y: ys[i], on_curve: flags[i] & 1 != 0 })
                    .collect(),
            );
            first = e + 1;
        }
        Some(contours)
    }

    fn composite(&self, mut p: usize, depth: u32) -> Option<Contours> {
        let d = &self.data[..];
        let f2dot14 = |o| i16_at(d, o).map(|v| f32::from(v) / 16384.0);
        let mut out = Vec::new();
        loop {
            let flags = u16_at(d, p)?;
            let child = u32::from(u16_at(d, p + 2)?);
            p += 4;
            let (dx, dy) = if flags & 1 != 0 {
                p += 4;
                (f32::from(i16_at(d, p - 4)?), f32::from(i16_at(d, p - 2)?))
            } else {
                p += 2;
                (f32::from(u8_at(d, p - 2)? as i8), f32::from(u8_at(d, p - 1)? as i8))
            };
            let (mut a, mut b, mut c, mut e) = (1.0, 0.0, 0.0, 1.0);
            if flags & 0x08 != 0 {
                a = f2dot14(p)?;
                e = a;
                p += 2;
            } else if flags & 0x40 != 0 {
                (a, e) = (f2dot14(p)?, f2dot14(p + 2)?);
                p += 4;
            } else if flags & 0x80 != 0 {
                (a, b, c, e) = (f2dot14(p)?, f2dot14(p + 2)?, f2dot14(p + 4)?, f2dot14(p + 6)?);
                p += 8;
            }
            for mut contour in self.outline(child, depth + 1)? {
                for q in &mut contour {
                    (q.x, q.y) = (a * q.x + c * q.y + dx, b * q.x + e * q.y + dy);
                }
                out.push(contour);
            }
            if flags & 0x20 == 0 {
                return Some(out);
            }
        }
    }

    fn rasterize(&self, c: char, size: f32) -> Option<Glyph> {
        let index = self.glyph_index(c).or_else(|| self.glyph_index('?'))?;
        let k = size / self.units_per_em;
        let advance = self.advance(index)? * k;
        let contours = self.outline(index, 0).unwrap_or_default();

        let all = || contours.iter().flatten();
        if all().next().is_none() {
            return Some(Glyph { advance, ..Glyph::default() });
        }
        let fold = |f: fn(f32, f32) -> f32, get: fn(&OutlinePoint) -> f32| all().map(get).reduce(f);
        let x0 = (fold(f32::min, |p| p.x)? * k).floor();
        let x1 = (fold(f32::max, |p| p.x)? * k).ceil();
        let y0 = (fold(f32::min, |p| p.y)? * k).floor();
        let y1 = (fold(f32::max, |p| p.y)? * k).ceil();
        let (width, height) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if width > 2048 || height > 2048 {
            return None;
        }

        let mut raster = Raster::new(width, height);
        for contour in &contours {
            // To bitmap space: y pointing down.
            let pts: Vec<OutlinePoint> = contour
                .iter()
                .map(|p| OutlinePoint { x: p.x * k - x0, y: y1 - p.y * k, on_curve: p.on_curve })
                .collect();
            raster.contour(&pts);
        }
        Some(Glyph { width, height, left: x0 as i32, top: y1 as i32, advance, coverage: raster.finish() })
    }
}

/// Exact-area scan converter. Every edge adds its signed area to the cells it
/// crosses; a running sum along each row then gives the coverage.
struct Raster {
    width: usize,
    height: usize,
    cells: Vec<f32>,
}

impl Raster {
    fn new(width: usize, height: usize) -> Self {
        Self { width, height, cells: vec![0.0; (width + 2) * height] }
    }

    fn contour(&mut self, pts: &[OutlinePoint]) {
        if pts.len() < 2 {
            return;
        }
        let mid = |a: OutlinePoint, b: OutlinePoint| ((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
        // Start on the curve; between two off-curve points the midpoint is on it.
        let first = pts[0];
        let last = pts[pts.len() - 1];
        let start: Point = if first.on_curve {
            (first.x, first.y)
        } else if last.on_curve {
            (last.x, last.y)
        } else {
            mid(first, last)
        };
        let mut pen = start;
        let mut control: Option<OutlinePoint> = None;
        for &p in pts {
            match (control, p.on_curve) {
                (None, true) => {
                    self.line(pen, (p.x, p.y));
                    pen = (p.x, p.y);
                }
                (None, false) => control = Some(p),
                (Some(c), true) => {
                    self.curve(pen, (c.x, c.y), (p.x, p.y));
                    pen = (p.x, p.y);
                    control = None;
                }
                (Some(c), false) => {
                    let m = mid(c, p);
                    self.curve(pen, (c.x, c.y), m);
                    pen = m;
                    control = Some(p);
                }
            }
        }
        match control {
            Some(c) => self.curve(pen, (c.x, c.y), start),
            None => self.line(pen, start),
        }
    }

    fn curve(&mut self, a: Point, c: Point, b: Point) {
        let deviation = ((a.0 - 2.0 * c.0 + b.0).powi(2) + (a.1 - 2.0 * c.1 + b.1).powi(2)).sqrt();
        let steps = (deviation * 2.0).sqrt().ceil().clamp(1.0, 32.0) as usize;
        let mut prev = a;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let p = (
                u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
                u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
            );
            self.line(prev, p);
            prev = p;
        }
    }

    fn line(&mut self, a: Point, b: Point) {
        if a.1 == b.1 {
            return;
        }
        let (dir, a, b) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
        let slope = (b.0 - a.0) / (b.1 - a.1);
        let stride = self.width + 2;
        let max_x = self.width as f32;
        let (y_start, y_end) = (a.1.max(0.0), b.1.min(self.height as f32));
        let mut row = y_start as usize;
        let mut y = y_start;
        while y < y_end && row < self.height {
            let next = ((row + 1) as f32).min(y_end);
            let dy = next - y;
            let xa = (a.0 + (y - a.1) * slope).clamp(0.0, max_x);
            let xb = (a.0 + (next - a.1) * slope).clamp(0.0, max_x);
            let (x0, x1) = if xa < xb { (xa, xb) } else { (xb, xa) };
            let cells = &mut self.cells[row * stride..(row + 1) * stride];
            let first = x0 as usize;
            let last = (x1.ceil() as usize).max(first + 1);
            if last == first + 1 {
                // Within one column: a trapezoid.
                let area = 1.0 - ((x0 + x1) / 2.0 - first as f32);
                cells[first] += dir * dy * area;
                cells[first + 1] += dir * dy * (1.0 - area);
            } else {
                // Spread over several columns in proportion to the overlap.
                let per_x = dy / (x1 - x0);
                let mut covered = 0.0;
                for (i, cell) in cells.iter_mut().enumerate().take(last).skip(first) {
                    let l = x0.max(i as f32);
                    let r = x1.min((i + 1) as f32);
                    let h = (r - l) * per_x;
                    let area = 1.0 - ((l + r) / 2.0 - i as f32);
                    *cell += dir * (covered + h * area);
                    // The remainder of this strip is owed to the next column.
                    covered = h * (1.0 - area);
                }
                cells[last] += dir * covered;
            }
            y = next;
            row += 1;
        }
    }

    fn finish(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width * self.height);
        for row in self.cells.chunks_exact(self.width + 2) {
            let mut sum = 0.0f32;
            for v in &row[..self.width] {
                sum += v;
                out.push((sum.abs().min(1.0) * 255.0 + 0.5) as u8);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> OutlinePoint {
        OutlinePoint { x, y, on_curve: true }
    }

    #[test]
    fn square_has_exact_coverage() {
        let mut r = Raster::new(4, 4);
        r.contour(&[p(1.0, 1.0), p(1.0, 3.0), p(2.5, 3.0), p(2.5, 1.0)]);
        let c = r.finish();
        assert_eq!(&c[0..4], &[0, 0, 0, 0]);
        assert_eq!(&c[4..8], &[0, 255, 128, 0]);
        assert_eq!(&c[8..12], &[0, 255, 128, 0]);
    }

    #[test]
    fn triangle_area_is_preserved_for_any_slope() {
        for (a, b, c) in [
            ((0.3, 0.2), (17.9, 5.1), (4.4, 18.6)),
            ((0.0, 0.0), (19.5, 0.7), (9.0, 1.9)),
            ((10.0, 0.0), (10.4, 20.0), (0.0, 20.0)),
        ] {
            let mut r = Raster::new(20, 20);
            r.contour(&[p(a.0, a.1), p(b.0, b.1), p(c.0, c.1)]);
            let got: f32 = r.finish().iter().map(|&v| f32::from(v) / 255.0).sum();
            let want = ((b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1)) / 2.0;
            assert!((got - want.abs()).abs() < 0.3, "{got} vs {want}");
        }
    }

    #[test]
    fn garbage_is_rejected_without_panicking() {
        assert!(Font::parse(Vec::new()).is_none());
        assert!(Font::parse(vec![0xff; 4096]).is_none());
    }

    /// Damaged fonts must never panic (runs only where the font exists).
    #[test]
    fn corrupted_real_font_never_panics() {
        let Ok(data) = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf") else { return };
        let mut seed = 0x1234_5678u32;
        for _ in 0..40 {
            let mut d = data.clone();
            for _ in 0..400 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let i = seed as usize % d.len();
                d[i] = (seed >> 24) as u8;
            }
            if let Some(mut f) = Font::parse(d) {
                for c in ' '..='~' {
                    f.glyph(c, 24.0);
                }
            }
        }
    }
}
