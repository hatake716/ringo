//! Glass clock signed-distance fields, marching-squares stem stretch, separable box blur,
//! and 16-bit texture encoding matching `glass.frag`'s `LG_SHAPE_TEXTURE`.

use std::collections::HashMap;

use crate::icon_analysis::signed_distance_from_mask;
use crate::truetype::{GlyphOutline, PathSink, TrueTypeFont};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TallStyle {
    Even,
    Upright,
}

impl TallStyle {
    pub fn parse(s: &str) -> Self {
        if s == "upright" {
            Self::Upright
        } else {
            Self::Even
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub advance: f64,
}

#[derive(Debug, Clone)]
pub struct Field2D {
    pub width: usize,
    pub height: usize,
    pub values: Vec<f32>,
}

/// Abstract rasterizer interface so `lg-core` stays free of Pango/Cairo while supporting `TrueTypeFont`
/// directly and Pango/Cairo in `lg-shell` for arbitrary system fonts.
pub trait FontFace {
    fn digit_height(&self) -> f64;
    fn glyph_bounds(&self, ch: char) -> GlyphBounds;
    fn kerning(&self, prev: char, cur: char) -> f64;
    /// Rasterizes `ch` horizontally scaled by `scale_x` at `(origin_x, origin_y)` into a `width x height` alpha map `[0..255]`.
    fn rasterize_glyph(
        &self,
        ch: char,
        scale_x: f64,
        scale_y: f64,
        origin_x: f64,
        origin_y: f64,
        width: usize,
        height: usize,
    ) -> Vec<u8>;
}

/// Pure-Rust supersampled scanline polygon rasterizer for `TrueTypeFont`.
struct ScanlineRasterizer {
    segments: Vec<(f64, f64, f64, f64)>,
    cur_x: f64,
    cur_y: f64,
    start_x: f64,
    start_y: f64,
}

impl ScanlineRasterizer {
    fn new() -> Self {
        Self {
            segments: Vec::new(),
            cur_x: 0.0,
            cur_y: 0.0,
            start_x: 0.0,
            start_y: 0.0,
        }
    }

    fn rasterize(&self, width: usize, height: usize) -> Vec<u8> {
        let mut out = vec![0u8; width * height];
        if self.segments.is_empty() || width == 0 || height == 0 {
            return out;
        }
        const SUB: usize = 4;
        let sub_offsets = [0.125, 0.375, 0.625, 0.875];
        let mut xs = Vec::with_capacity(32);

        for py in 0..height {
            let mut row_cov = vec![0u16; width];
            for &oy in &sub_offsets {
                let sy = py as f64 + oy;
                xs.clear();
                for &(x0, y0, x1, y1) in &self.segments {
                    let (ymin, ymax) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
                    if sy < ymin || sy >= ymax || (y1 - y0).abs() < 1e-12 {
                        continue;
                    }
                    let t = (sy - y0) / (y1 - y0);
                    let x = x0 + (x1 - x0) * t;
                    let dir = if y1 > y0 { 1i32 } else { -1i32 };
                    xs.push((x, dir));
                }
                if xs.is_empty() {
                    continue;
                }
                xs.sort_by(|a, b| a.0.total_cmp(&b.0));

                // Sub-sample X across row using nonzero winding rule.
                let mut winding = 0i32;
                let mut seg_idx = 0usize;
                for px in 0..width {
                    for &ox in &sub_offsets {
                        let sx = px as f64 + ox;
                        while seg_idx < xs.len() && xs[seg_idx].0 <= sx {
                            winding += xs[seg_idx].1;
                            seg_idx += 1;
                        }
                        if winding != 0 {
                            row_cov[px] += 1;
                        }
                    }
                }
            }
            for px in 0..width {
                let cov = (row_cov[px] as f32 / (SUB * SUB) as f32).clamp(0.0, 1.0);
                out[py * width + px] = (cov * 255.0).round() as u8;
            }
        }
        out
    }
}

impl PathSink for ScanlineRasterizer {
    fn move_to(&mut self, x: f64, y: f64) {
        self.cur_x = x;
        self.cur_y = y;
        self.start_x = x;
        self.start_y = y;
    }

    fn line_to(&mut self, x: f64, y: f64) {
        if (x - self.cur_x).hypot(y - self.cur_y) > 1e-6 {
            self.segments.push((self.cur_x, self.cur_y, x, y));
        }
        self.cur_x = x;
        self.cur_y = y;
    }

    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        let p0x = self.cur_x;
        let p0y = self.cur_y;
        let dist = (p0x - cx).hypot(p0y - cy) + (x - cx).hypot(y - cy);
        let steps = ((dist * 0.6).ceil() as usize).clamp(4, 32);
        let mut prev_x = p0x;
        let mut prev_y = p0y;
        for s in 1..=steps {
            let t = s as f64 / steps as f64;
            let u = 1.0 - t;
            let nx = u * u * p0x + 2.0 * u * t * cx + t * t * x;
            let ny = u * u * p0y + 2.0 * u * t * cy + t * t * y;
            self.segments.push((prev_x, prev_y, nx, ny));
            prev_x = nx;
            prev_y = ny;
        }
        self.cur_x = x;
        self.cur_y = y;
    }

    fn close_path(&mut self) {
        if (self.start_x - self.cur_x).hypot(self.start_y - self.cur_y) > 1e-6 {
            self.segments
                .push((self.cur_x, self.cur_y, self.start_x, self.start_y));
        }
        self.cur_x = self.start_x;
        self.cur_y = self.start_y;
    }
}

/// Pure-Rust `FontFace` backed by a parsed `TrueTypeFont`.
pub struct FileFace {
    font: TrueTypeFont,
    scale: f64,
    digit_height: f64,
    outlines: HashMap<char, GlyphOutline>,
}

impl FileFace {
    pub fn new(font: TrueTypeFont, px_size: f64) -> Self {
        let scale = px_size / font.units_per_em() as f64;
        let mut outlines = HashMap::new();
        let mut h_sum = 0.0;
        let mut h_n = 0;
        for ch in "0123456789:".chars() {
            if let Some(o) = font.glyph_outline(ch) {
                if ch.is_ascii_digit() && !o.contours.is_empty() {
                    h_sum += (o.bounds.y_max - o.bounds.y_min) as f64 * scale;
                    h_n += 1;
                }
                outlines.insert(ch, o);
            }
        }
        let digit_height = if h_n > 0 {
            h_sum / h_n as f64
        } else {
            px_size * 0.72
        };
        Self {
            font,
            scale,
            digit_height,
            outlines,
        }
    }

    fn ensure_outline(&self, ch: char) -> Option<GlyphOutline> {
        self.outlines
            .get(&ch)
            .cloned()
            .or_else(|| self.font.glyph_outline(ch))
    }
}

impl FontFace for FileFace {
    fn digit_height(&self) -> f64 {
        self.digit_height
    }

    fn glyph_bounds(&self, ch: char) -> GlyphBounds {
        if let Some(o) = self.ensure_outline(ch) {
            let x = o.bounds.x_min as f64 * self.scale;
            let y_top = -o.bounds.y_max as f64 * self.scale;
            let w = ((o.bounds.x_max - o.bounds.x_min) as f64 * self.scale).max(0.0);
            let h = ((o.bounds.y_max - o.bounds.y_min) as f64 * self.scale).max(0.0);
            let advance = o.advance_width as f64 * self.scale;
            GlyphBounds {
                x,
                y: y_top,
                width: w,
                height: h,
                advance,
            }
        } else {
            GlyphBounds {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: self.digit_height,
                advance: self.digit_height * 0.35,
            }
        }
    }

    fn kerning(&self, prev: char, cur: char) -> f64 {
        let g1 = self.font.glyph_id(prev);
        let g2 = self.font.glyph_id(cur);
        self.font.kerning(g1, g2) as f64 * self.scale
    }

    fn rasterize_glyph(
        &self,
        ch: char,
        scale_x: f64,
        scale_y: f64,
        origin_x: f64,
        origin_y: f64,
        width: usize,
        height: usize,
    ) -> Vec<u8> {
        let Some(o) = self.ensure_outline(ch) else {
            return vec![0u8; width * height];
        };
        let mut rast = ScanlineRasterizer::new();
        self.font.trace_outline(
            &o,
            self.scale * scale_x,
            self.scale * scale_y,
            origin_x,
            origin_y,
            &mut rast,
        );
        rast.rasterize(width, height)
    }
}

/// Computes Douglas-Peucker polyline simplification (`epsilon` in pixels).
pub fn douglas_peucker(pts: &[[f64; 2]], epsilon: f64) -> Vec<[f64; 2]> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let first = pts[0];
    let last = pts[pts.len() - 1];
    let dx = last[0] - first[0];
    let dy = last[1] - first[1];
    let len_sq = dx * dx + dy * dy;

    let mut max_d = 0.0;
    let mut index = 0;
    for (i, &p) in pts.iter().enumerate().take(pts.len() - 1).skip(1) {
        let d = if len_sq <= 1e-12 {
            (p[0] - first[0]).hypot(p[1] - first[1])
        } else {
            ((p[0] - first[0]) * dy - (p[1] - first[1]) * dx).abs() / len_sq.sqrt()
        };
        if d > max_d {
            max_d = d;
            index = i;
        }
    }

    if max_d > epsilon {
        let mut left = douglas_peucker(&pts[..=index], epsilon);
        let right = douglas_peucker(&pts[index..], epsilon);
        left.pop();
        left.extend(right);
        left
    } else {
        vec![first, last]
    }
}

/// Solves tridiagonal system for smooth upright stem elongation (`height > 1.0`),
/// allocating more vertical stretch to vertical segments than horizontal strokes.
pub fn upright_warp_rows(alpha: &[f32], w: usize, h: usize, target_h: usize) -> Vec<f32> {
    if h == 0 || target_h == 0 || h == target_h {
        return vec![1.0; h];
    }
    let mut weight = vec![0.0f64; h];
    for y in 0..h {
        // Rows with strong horizontal fill (bars) resist stretching; rows with vertical edges stretch smoothly.
        let mut fill = 0.0f64;
        let mut edges = 0.0f64;
        for x in 1..w {
            let a = alpha[y * w + x] as f64;
            let prev = alpha[y * w + x - 1] as f64;
            fill += a;
            edges += (a - prev).abs();
        }
        let stem_ratio = edges / fill.max(1.0);
        weight[y] = (0.3 + stem_ratio * 2.4).clamp(0.25, 2.5);
    }

    // Tridiagonal smooth diffusion across rows: (I + lambda * L) w_smooth = weight.
    let lambda = 4.0f64;
    let mut a = vec![-lambda; h];
    let mut b = vec![1.0 + 2.0 * lambda; h];
    let mut c = vec![-lambda; h];
    b[0] = 1.0 + lambda;
    b[h - 1] = 1.0 + lambda;
    a[0] = 0.0;
    c[h - 1] = 0.0;

    let mut d = weight.clone();
    for i in 1..h {
        let m = a[i] / b[i - 1];
        b[i] -= m * c[i - 1];
        d[i] -= m * d[i - 1];
    }
    let mut sol = vec![1.0f64; h];
    sol[h - 1] = (d[h - 1] / b[h - 1]).max(0.2);
    for i in (0..h - 1).rev() {
        sol[i] = ((d[i] - c[i] * sol[i + 1]) / b[i]).max(0.2);
    }

    let sum: f64 = sol.iter().sum();
    let scale = target_h as f64 / sum.max(1.0);
    sol.into_iter().map(|v| (v * scale) as f32).collect()
}

fn stretch_alpha_vertically(
    alpha: &[u8],
    w: usize,
    h: usize,
    height_mult: f64,
    style: TallStyle,
) -> (Vec<f32>, usize) {
    if (height_mult - 1.0).abs() < 0.02 || h == 0 {
        let f = alpha.iter().map(|&v| v as f32 / 255.0).collect();
        return (f, h);
    }
    let target_h = ((h as f64) * height_mult).round().max(1.0) as usize;
    let src_f: Vec<f32> = alpha.iter().map(|&v| v as f32 / 255.0).collect();
    if style == TallStyle::Even {
        let mut out = vec![0.0f32; w * target_h];
        for dy in 0..target_h {
            let sy = ((dy as f64 + 0.5) * h as f64 / target_h as f64 - 0.5)
                .clamp(0.0, (h - 1) as f64);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(h - 1);
            let t = (sy - y0 as f64) as f32;
            for x in 0..w {
                let v0 = src_f[y0 * w + x];
                let v1 = src_f[y1 * w + x];
                out[dy * w + x] = v0 + (v1 - v0) * t;
            }
        }
        return (out, target_h);
    }

    let row_heights = upright_warp_rows(&src_f, w, h, target_h);
    let mut cdf = vec![0.0f64; h + 1];
    for i in 0..h {
        cdf[i + 1] = cdf[i] + row_heights[i] as f64;
    }
    let mut out = vec![0.0f32; w * target_h];
    let mut src_row = 0usize;
    for dy in 0..target_h {
        let pos = dy as f64 + 0.5;
        while src_row + 1 < h && cdf[src_row + 1] < pos {
            src_row += 1;
        }
        let next_row = (src_row + 1).min(h - 1);
        let span = (cdf[src_row + 1] - cdf[src_row]).max(1e-6);
        let t = ((pos - cdf[src_row]) / span).clamp(0.0, 1.0) as f32;
        for x in 0..w {
            let v0 = src_f[src_row * w + x];
            let v1 = src_f[next_row * w + x];
            out[dy * w + x] = v0 + (v1 - v0) * t;
        }
    }
    (out, target_h)
}

/// Applies 3-pass separable box blur matching Gaussian sigma `radius`.
pub fn softened(field: &Field2D, radius: f64) -> Field2D {
    let w = field.width;
    let h = field.height;
    if w == 0 || h == 0 || radius < 0.5 {
        return field.clone();
    }
    let sigma = radius;
    let n_passes = 3.0f64;
    let w_ideal = ((12.0 * sigma * sigma / n_passes) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as isize;
    if wl % 2 == 0 {
        wl -= 1;
    }
    wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - n_passes * (wl * wl) as f64 - 4.0 * n_passes * wl as f64
        - 3.0 * n_passes)
        / (-4.0 * wl as f64 - 4.0);
    let m = m_ideal.round().clamp(0.0, n_passes) as usize;

    let mut cur = field.values.clone();
    let mut tmp = vec![0.0f32; w * h];

    for pass in 0..3usize {
        let box_w = if pass < m { wl } else { wu };
        let r = ((box_w - 1) / 2) as isize;
        if r <= 0 {
            continue;
        }
        let inv = 1.0 / (2 * r + 1) as f32;

        // Horizontal box blur with clamped boundary
        for y in 0..h {
            let row = &cur[y * w..(y + 1) * w];
            let dst = &mut tmp[y * w..(y + 1) * w];
            let mut sum = row[0] * (r + 1) as f32;
            for dx in 1..=r {
                sum += row[(dx as usize).min(w - 1)];
            }
            for x in 0..w {
                dst[x] = sum * inv;
                let add_idx = ((x as isize + r + 1).clamp(0, w as isize - 1)) as usize;
                let sub_idx = ((x as isize - r).clamp(0, w as isize - 1)) as usize;
                sum += row[add_idx] - row[sub_idx];
            }
        }

        // Vertical box blur with clamped boundary
        for x in 0..w {
            let mut sum = tmp[x] * (r + 1) as f32;
            for dy in 1..=r {
                sum += tmp[(dy as usize).min(h - 1) * w + x];
            }
            for y in 0..h {
                cur[y * w + x] = sum * inv;
                let add_idx = ((y as isize + r + 1).clamp(0, h as isize - 1)) as usize;
                let sub_idx = ((y as isize - r).clamp(0, h as isize - 1)) as usize;
                sum += tmp[add_idx * w + x] - tmp[sub_idx * w + x];
            }
        }
    }

    Field2D {
        width: w,
        height: h,
        values: cur,
    }
}

/// Deepest negative interior distance across `field` (positive px magnitude).
pub fn max_depth(field: &Field2D) -> f64 {
    let mut deepest = 0.0f32;
    for &v in &field.values {
        if -v > deepest {
            deepest = -v;
        }
    }
    deepest as f64
}

/// Encodes `field` (top half) and `lens` (bottom half) as `W x (2*H)` RGBA8 with 16-bit precision in `(R, G)`,
/// matching `glass.frag` (`mix(-shape_range, shape_range, (c.r * 65280.0 + c.g * 255.0) / 65535.0)`).
pub fn encode_fields(field: &Field2D, lens: &Field2D, range: f64) -> Vec<u8> {
    assert_eq!(field.width, lens.width);
    assert_eq!(field.height, lens.height);
    let w = field.width;
    let h = field.height;
    let mut out = vec![0u8; w * (h * 2) * 4];
    let encode = |d: f32| -> (u8, u8) {
        let norm = ((d as f64 + range) / (2.0 * range)).clamp(0.0, 1.0);
        let q = (norm * 65535.0).round() as u16;
        ((q >> 8) as u8, (q & 0xff) as u8)
    };
    for i in 0..w * h {
        let (hi, lo) = encode(field.values[i]);
        out[i * 4] = hi;
        out[i * 4 + 1] = lo;
        out[i * 4 + 2] = 0;
        out[i * 4 + 3] = 255;
    }
    let bot_off = w * h * 4;
    for i in 0..w * h {
        let (hi, lo) = encode(lens.values[i]);
        let dst = bot_off + i * 4;
        out[dst] = hi;
        out[dst + 1] = lo;
        out[dst + 2] = 0;
        out[dst + 3] = 255;
    }
    out
}

#[derive(Clone)]
struct CachedGlyph {
    sdf: Field2D,
    ink_x: i32,
    ink_y: i32,
    advance: f64,
}

/// Caches glyph distance fields for one font configuration and composes whole clock time strings.
pub struct GlyphFields<F: FontFace> {
    face: F,
    range: f64,
    stretch: f64,
    height: f64,
    tall_style: TallStyle,
    digit_height: f64,
    cache: HashMap<char, CachedGlyph>,
}

impl<F: FontFace> GlyphFields<F> {
    pub fn new(face: F, range: f64, stretch: f64, height: f64, tall_style: TallStyle) -> Self {
        let digit_height = face.digit_height() * height;
        Self {
            face,
            range,
            stretch,
            height,
            tall_style,
            digit_height,
            cache: HashMap::new(),
        }
    }

    pub fn digit_height(&self) -> f64 {
        self.digit_height
    }

    fn get_or_build(&mut self, ch: char) -> CachedGlyph {
        if let Some(g) = self.cache.get(&ch) {
            return g.clone();
        }
        let b = self.face.glyph_bounds(ch);
        let pad = (self.range.ceil() as usize) + 2;
        let base_w = (b.width * self.stretch).ceil().max(1.0) as usize;
        let base_h = b.height.ceil().max(1.0) as usize;

        let alpha = if b.width > 0.0 && b.height > 0.0 {
            self.face.rasterize_glyph(
                ch,
                self.stretch,
                1.0,
                -b.x * self.stretch,
                -b.y,
                base_w,
                base_h,
            )
        } else {
            vec![0u8; base_w * base_h]
        };

        let (stretched, stretched_h) =
            stretch_alpha_vertically(&alpha, base_w, base_h, self.height, self.tall_style);
        let full_w = base_w + pad * 2;
        let full_h = stretched_h + pad * 2;
        let mut padded_mask = vec![0.0f32; full_w * full_h];
        for y in 0..stretched_h {
            for x in 0..base_w {
                padded_mask[(y + pad) * full_w + (x + pad)] = stretched[y * base_w + x];
            }
        }

        let values = signed_distance_from_mask(&padded_mask, full_w, full_h);
        let glyph = CachedGlyph {
            sdf: Field2D {
                width: full_w,
                height: full_h,
                values,
            },
            ink_x: (b.x * self.stretch).floor() as i32,
            ink_y: (b.y * self.height).floor() as i32,
            advance: b.advance * self.stretch,
        };
        self.cache.insert(ch, glyph.clone());
        glyph
    }

    /// Composes combined signed-distance `Field2D` (union = min distance across glyphs) for `text`.
    pub fn field_for(&mut self, text: &str) -> Field2D {
        let chars: Vec<char> = text.chars().collect();
        let mut glyphs = Vec::with_capacity(chars.len());
        let mut cursor_x = 0.0f64;
        let mut prev_ch: Option<char> = None;

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let pad = (self.range.ceil() as i32) + 2;

        for &ch in &chars {
            if let Some(p) = prev_ch {
                cursor_x += self.face.kerning(p, ch) * self.stretch;
            }
            let g = self.get_or_build(ch);
            let gx = cursor_x.round() as i32 + g.ink_x - pad;
            let gy = g.ink_y - pad;
            min_x = min_x.min(gx);
            min_y = min_y.min(gy);
            max_x = max_x.max(gx + g.sdf.width as i32);
            max_y = max_y.max(gy + g.sdf.height as i32);
            cursor_x += g.advance;
            prev_ch = Some(ch);
            glyphs.push((g, gx, gy));
        }

        if glyphs.is_empty() || max_x <= min_x || max_y <= min_y {
            return Field2D {
                width: 4,
                height: 4,
                values: vec![self.range as f32; 16],
            };
        }

        let width = (max_x - min_x) as usize;
        let height = (max_y - min_y) as usize;
        let mut combined = vec![self.range as f32 + 8.0; width * height];
        for (g, gx, gy) in glyphs {
            let ox = (gx - min_x) as usize;
            let oy = (gy - min_y) as usize;
            for y in 0..g.sdf.height {
                for x in 0..g.sdf.width {
                    let dst = (oy + y) * width + (ox + x);
                    let src = g.sdf.values[y * g.sdf.width + x];
                    if src < combined[dst] {
                        combined[dst] = src;
                    }
                }
            }
        }

        Field2D {
            width,
            height,
            values: combined,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn douglas_peucker_and_encode_fields_preserve_geometry() {
        let pts = [[0.0, 0.0], [1.0, 0.01], [2.0, 0.0], [2.0, 3.0]];
        let simp = douglas_peucker(&pts, 0.1);
        assert_eq!(simp.len(), 3);

        let f = Field2D {
            width: 4,
            height: 4,
            values: vec![-12.0; 16],
        };
        let l = softened(&f, 2.0);
        let bytes = encode_fields(&f, &l, 48.0);
        assert_eq!(bytes.len(), 4 * 8 * 4);
        let q = ((bytes[0] as u16) << 8) | bytes[1] as u16;
        let decoded = -48.0 + (q as f64 / 65535.0) * 96.0;
        assert!((decoded - (-12.0)).abs() < 0.01);
    }

    #[test]
    fn bundled_font_builds_digit_field() {
        let candidate = Path::new("/etc/nixos/apps/liquid-glass-rs/assets/fonts/Antonio-Bold.ttf");
        if let Ok(bytes) = std::fs::read(candidate) {
            let font = TrueTypeFont::from_bytes(bytes).unwrap();
            let face = FileFace::new(font, 72.0);
            let mut fields = GlyphFields::new(face, 48.0, 1.0, 1.2, TallStyle::Upright);
            let field = fields.field_for("12:34");
            assert!(field.width > 80 && field.height > 80);
            assert!(max_depth(&field) > 2.0);
        }
    }
}
