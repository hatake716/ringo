//! Pure-Rust icon segmentation and multi-plate + symbol extraction for Liquid Glass icons.

use std::collections::VecDeque;

pub const ANALYSIS_SIZE: usize = 128;

#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: usize,
    pub height: usize,
    /// Straight RGBA8 bytes (`width * height * 4`).
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: usize, height: usize, data: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 || data.len() != width * height * 4 {
            return None;
        }
        Some(Self {
            width,
            height,
            data,
        })
    }

    /// Bilinearly resamples image to `target_w x target_h`.
    pub fn resize_bilinear(&self, target_w: usize, target_h: usize) -> Self {
        if self.width == target_w && self.height == target_h {
            return self.clone();
        }
        let mut out = vec![0u8; target_w * target_h * 4];
        for y in 0..target_h {
            let sy = ((y as f64 + 0.5) * self.height as f64 / target_h as f64 - 0.5)
                .clamp(0.0, (self.height - 1) as f64);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = sy - y0 as f64;
            for x in 0..target_w {
                let sx = ((x as f64 + 0.5) * self.width as f64 / target_w as f64 - 0.5)
                    .clamp(0.0, (self.width - 1) as f64);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = sx - x0 as f64;

                let p00 = (y0 * self.width + x0) * 4;
                let p10 = (y0 * self.width + x1) * 4;
                let p01 = (y1 * self.width + x0) * 4;
                let p11 = (y1 * self.width + x1) * 4;
                let dst = (y * target_w + x) * 4;

                for c in 0..4 {
                    let v00 = self.data[p00 + c] as f64;
                    let v10 = self.data[p10 + c] as f64;
                    let v01 = self.data[p01 + c] as f64;
                    let v11 = self.data[p11 + c] as f64;
                    let top = v00 + (v10 - v00) * fx;
                    let bot = v01 + (v11 - v01) * fx;
                    out[dst + c] = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Self {
            width: target_w,
            height: target_h,
            data: out,
        }
    }
}

/// Extracted masks and tonal gradients at `ANALYSIS_SIZE x ANALYSIS_SIZE`.
#[derive(Debug, Clone)]
pub struct IconAnalysis {
    pub size: usize,
    /// Outer plate coverage `[0.0, 1.0]` (filled holes included).
    pub outer_mask: Vec<f32>,
    /// Primary inner plate coverage `[0.0, 1.0]`.
    pub first_mask: Vec<f32>,
    /// Deeper inner plate coverage `[0.0, 1.0]`.
    pub deeper_mask: Vec<f32>,
    /// Crisp symbol alpha `[0.0, 1.0]`.
    pub symbol_mask: Vec<f32>,
    /// Outer plate relative tone `[0.0, 1.0]`, neutral `0.5`.
    pub outer_tone: Vec<f32>,
    /// First inner plate relative tone `[0.0, 1.0]`.
    pub first_tone: Vec<f32>,
    /// Deeper inner plate relative tone `[0.0, 1.0]`.
    pub deeper_tone: Vec<f32>,
}

fn srgb_luma(r: u8, g: u8, b: u8) -> f32 {
    (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0
}

fn fill_exterior_holes(alpha: &[f32], size: usize) -> Vec<f32> {
    let mut visited = vec![false; size * size];
    let mut queue = VecDeque::new();
    let push_if_bg = |x: usize, y: usize, vis: &mut [bool], q: &mut VecDeque<(usize, usize)>| {
        let idx = y * size + x;
        if !vis[idx] && alpha[idx] < 0.25 {
            vis[idx] = true;
            q.push_back((x, y));
        }
    };

    for i in 0..size {
        push_if_bg(i, 0, &mut visited, &mut queue);
        push_if_bg(i, size - 1, &mut visited, &mut queue);
        push_if_bg(0, i, &mut visited, &mut queue);
        push_if_bg(size - 1, i, &mut visited, &mut queue);
    }

    while let Some((x, y)) = queue.pop_front() {
        for (nx, ny) in [
            (x.wrapping_sub(1), y),
            (x + 1, y),
            (x, y.wrapping_sub(1)),
            (x, y + 1),
        ] {
            if nx < size && ny < size {
                let idx = ny * size + nx;
                if !visited[idx] && alpha[idx] < 0.25 {
                    visited[idx] = true;
                    queue.push_back((nx, ny));
                }
            }
        }
    }

    let mut filled = vec![0.0f32; size * size];
    for i in 0..size * size {
        filled[i] = if visited[i] {
            alpha[i]
        } else {
            alpha[i].max(1.0)
        };
    }
    filled
}

fn edt_1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let mut s;
        loop {
            let r = v[k];
            s = ((f[q] + (q * q) as f32) - (f[r] + (r * r) as f32)) / (2.0 * (q as f32 - r as f32));
            if s > z[k] {
                break;
            }
            if k == 0 {
                break;
            }
            k -= 1;
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for q in 0..n {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let r = v[k];
        let diff = q as f32 - r as f32;
        d[q] = diff * diff + f[r];
    }
}

/// Exact 2D Euclidean Distance Transform returning squared distances from `mask >= 0.5`.
pub fn squared_edt_2d(mask: &[f32], width: usize, height: usize, invert: bool) -> Vec<f32> {
    const INF: f32 = 1e12;
    let mut grid = vec![INF; width * height];
    for i in 0..width * height {
        let inside = if invert { mask[i] < 0.5 } else { mask[i] >= 0.5 };
        if inside {
            grid[i] = 0.0;
        }
    }
    let max_dim = width.max(height);
    let mut f = vec![0.0f32; max_dim];
    let mut d = vec![0.0f32; max_dim];
    let mut v = vec![0usize; max_dim];
    let mut z = vec![0.0f32; max_dim + 1];

    // Columns
    for x in 0..width {
        for y in 0..height {
            f[y] = grid[y * width + x];
        }
        edt_1d(&f[..height], &mut d[..height], &mut v[..height], &mut z[..height + 1]);
        for y in 0..height {
            grid[y * width + x] = d[y];
        }
    }
    // Rows
    for y in 0..height {
        let row = &mut grid[y * width..(y + 1) * width];
        f[..width].copy_from_slice(row);
        edt_1d(&f[..width], &mut d[..width], &mut v[..width], &mut z[..width + 1]);
        row.copy_from_slice(&d[..width]);
    }
    grid
}

/// Computes signed distance field (negative inside `mask >= 0.5`, positive outside) with sub-pixel anti-aliasing.
pub fn signed_distance_from_mask(mask: &[f32], width: usize, height: usize) -> Vec<f32> {
    let any_inside = mask.iter().any(|&v| v >= 0.5);
    if !any_inside {
        return vec![128.0f32; width * height];
    }
    let d_out = squared_edt_2d(mask, width, height, false);
    let d_in = squared_edt_2d(mask, width, height, true);
    let mut sdf = vec![0.0f32; width * height];
    for i in 0..width * height {
        let out_dist = d_out[i].sqrt();
        let in_dist = d_in[i].sqrt();
        let raw = if out_dist > 0.0 {
            out_dist - 0.5 + (0.5 - mask[i]).clamp(-0.5, 0.5)
        } else {
            -(in_dist - 0.5 + (mask[i] - 0.5).clamp(-0.5, 0.5))
        };
        sdf[i] = raw;
    }
    sdf
}

/// Analyzes an app icon RGBA image into outer plate, up to two inner plates, symbol mask, and tonal maps.
pub fn analyze_icon(image: &RgbaImage) -> Option<IconAnalysis> {
    let img = image.resize_bilinear(ANALYSIS_SIZE, ANALYSIS_SIZE);
    let n = ANALYSIS_SIZE * ANALYSIS_SIZE;
    let size = ANALYSIS_SIZE;

    let mut alpha = vec![0.0f32; n];
    let mut luma = vec![0.0f32; n];
    let mut max_alpha = 0.0f32;
    let mut opaque_count = 0usize;

    for i in 0..n {
        let a = img.data[i * 4 + 3] as f32 / 255.0;
        alpha[i] = a;
        luma[i] = srgb_luma(img.data[i * 4], img.data[i * 4 + 1], img.data[i * 4 + 2]);
        if a > max_alpha {
            max_alpha = a;
        }
        if a > 0.25 {
            opaque_count += 1;
        }
    }
    if max_alpha < 0.05 || opaque_count < 8 {
        return None;
    }

    let outer_mask = fill_exterior_holes(&alpha, size);
    let outer_sdf = signed_distance_from_mask(&outer_mask, size, size);

    // Estimate dominant outer border color from pixels near the inside of the outer edge (1..=6 px in).
    let mut border_sum = [0.0f32; 4];
    for i in 0..n {
        if alpha[i] > 0.6 && outer_sdf[i] <= -1.0 && outer_sdf[i] >= -7.0 {
            border_sum[0] += img.data[i * 4] as f32 / 255.0;
            border_sum[1] += img.data[i * 4 + 1] as f32 / 255.0;
            border_sum[2] += img.data[i * 4 + 2] as f32 / 255.0;
            border_sum[3] += 1.0;
        }
    }
    let border_rgb = if border_sum[3] > 0.0 {
        [
            border_sum[0] / border_sum[3],
            border_sum[1] / border_sum[3],
            border_sum[2] / border_sum[3],
        ]
    } else {
        [0.5, 0.5, 0.5]
    };
    let border_luma = 0.2126 * border_rgb[0] + 0.7152 * border_rgb[1] + 0.0722 * border_rgb[2];

    // Measure color contrast relative to the outer plate and interior cutout holes.
    let mut diff_score = vec![0.0f32; n];
    for i in 0..n {
        if outer_mask[i] < 0.5 {
            continue;
        }
        if alpha[i] < 0.25 {
            // Cutout hole inside silhouette acts as symbol/inner plate feature.
            diff_score[i] = 1.0;
            continue;
        }
        let r = img.data[i * 4] as f32 / 255.0;
        let g = img.data[i * 4 + 1] as f32 / 255.0;
        let b = img.data[i * 4 + 2] as f32 / 255.0;
        let dr = r - border_rgb[0];
        let dg = g - border_rgb[1];
        let db = b - border_rgb[2];
        diff_score[i] = (dr * dr + dg * dg + db * db).sqrt() * alpha[i];
    }

    // Separate broad inner plates vs fine crisp symbols via edge thickness.
    let mut interior_binary = vec![0.0f32; n];
    for i in 0..n {
        if outer_sdf[i] < -3.0 && diff_score[i] > 0.20 {
            interior_binary[i] = 1.0;
        }
    }
    let interior_sdf = signed_distance_from_mask(&interior_binary, size, size);

    let mut first_mask = vec![0.0f32; n];
    let mut deeper_mask = vec![0.0f32; n];
    let mut symbol_mask = vec![0.0f32; n];

    // Regions with wide radius (-sdf >= 10.0, ~20px diameter) form layered inner plates;
    // crisp strokes/glyphs or high-contrast features become the symbol mask.
    let mut has_broad_plate = false;
    for i in 0..n {
        if interior_binary[i] >= 0.5 && interior_sdf[i] < -10.0 {
            has_broad_plate = true;
            break;
        }
    }

    for i in 0..n {
        if outer_mask[i] < 0.5 {
            continue;
        }
        if interior_binary[i] < 0.5 {
            continue;
        }
        let depth = -interior_sdf[i];
        let bright_symbol = (luma[i] - border_luma).abs() > 0.36 && depth < 12.0;
        if alpha[i] < 0.25 {
            symbol_mask[i] = (1.0 - alpha[i]).clamp(0.0, 1.0);
        } else if !has_broad_plate || bright_symbol || depth < 4.5 {
            symbol_mask[i] = ((diff_score[i] - 0.16) / 0.24).clamp(0.0, 1.0);
        } else if depth < 16.0 {
            first_mask[i] = 1.0;
        } else {
            first_mask[i] = 1.0;
            deeper_mask[i] = 1.0;
        }
    }

    let mut outer_tone = vec![0.5f32; n];
    let mut first_tone = vec![0.5f32; n];
    let mut deeper_tone = vec![0.5f32; n];
    for y in 0..size {
        let vertical_bias = 0.5 - y as f32 / size as f32;
        for x in 0..size {
            let i = y * size + x;
            let rel = (luma[i] - border_luma) * 0.75 + vertical_bias * 0.12;
            outer_tone[i] = (0.5 + rel).clamp(0.0, 1.0);
            first_tone[i] = (0.5 + (luma[i] - 0.5) * 0.65 + vertical_bias * 0.1).clamp(0.0, 1.0);
            deeper_tone[i] = (0.5 + (luma[i] - 0.5) * 0.8 + vertical_bias * 0.1).clamp(0.0, 1.0);
        }
    }

    Some(IconAnalysis {
        size,
        outer_mask,
        first_mask,
        deeper_mask,
        symbol_mask,
        outer_tone,
        first_tone,
        deeper_tone,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_icon_returns_none() {
        let img = RgbaImage::new(128, 128, vec![0u8; 128 * 128 * 4]).unwrap();
        assert!(analyze_icon(&img).is_none());
    }

    #[test]
    fn rounded_square_with_symbol_produces_outer_and_symbol() {
        let mut data = vec![0u8; 64 * 64 * 4];
        for y in 8..56 {
            for x in 8..56 {
                let i = (y * 64 + x) * 4;
                // Blue outer square with white inner cross symbol
                let is_cross = (x >= 29 && x <= 34 && y >= 18 && y <= 45)
                    || (y >= 29 && y <= 34 && x >= 18 && x <= 45);
                if is_cross {
                    data[i] = 255;
                    data[i + 1] = 255;
                    data[i + 2] = 255;
                    data[i + 3] = 255;
                } else {
                    data[i] = 20;
                    data[i + 1] = 110;
                    data[i + 2] = 220;
                    data[i + 3] = 255;
                }
            }
        }
        let img = RgbaImage::new(64, 64, data).unwrap();
        let analyzed = analyze_icon(&img).unwrap();
        assert_eq!(analyzed.size, 128);
        assert!(analyzed.outer_mask[64 * 128 + 64] > 0.5);
        assert!(analyzed.symbol_mask[64 * 128 + 64] > 0.5);
    }
}
