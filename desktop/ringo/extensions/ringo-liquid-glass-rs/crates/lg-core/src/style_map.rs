//! Generates the 655,360-byte multi-plate icon style map matching `icon-style.frag`.

use crate::icon_analysis::{analyze_icon, signed_distance_from_mask, RgbaImage};

pub const MAP_VERSION: u32 = 10;
pub const MAP_SIZE: usize = 256;
pub const LENS_SIZE: usize = 128;
pub const MAP_RANGE: f32 = 16.0;
pub const LENS_RANGE: f32 = 128.0;

/// Combined 655,360-byte packed output matching `icon-style.frag`'s 3 sampler textures:
/// - `data` (256x256x4 = 262,144 bytes): R=outer dist, G=first dist, B=deeper dist, A=symbol mask
/// - `tone` (256x256x4 = 262,144 bytes): R=first tone, G=deeper tone, B=outer tone, A=255
/// - `lens` (128x256x4 = 131,072 bytes): top 16-bit outer/first dists; bottom 16-bit deeper dist + B/A halfWidths
pub const STYLE_MAP_BYTES: usize =
    MAP_SIZE * MAP_SIZE * 4 + MAP_SIZE * MAP_SIZE * 4 + LENS_SIZE * (LENS_SIZE * 2) * 4;

fn resample_f32_bilinear(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut dst = vec![0.0f32; dw * dh];
    for y in 0..dh {
        let sy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..dw {
            let sx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let v00 = src[y0 * sw + x0];
            let v10 = src[y0 * sw + x1];
            let v01 = src[y1 * sw + x0];
            let v11 = src[y1 * sw + x1];
            let top = v00 + (v10 - v00) * fx;
            let bot = v01 + (v11 - v01) * fx;
            dst[y * dw + x] = top + (bot - top) * fy;
        }
    }
    dst
}

#[inline]
fn encode_map_dist(dist_256: f32) -> u8 {
    // Matches `icon-style.frag`: field(v) = (0.5 - v) * 2.0 * MAP_RANGE
    let v = (0.5 - dist_256 / (2.0 * MAP_RANGE)).clamp(0.0, 1.0);
    (v * 255.0).round() as u8
}

#[inline]
fn encode_lens_dist16(dist_256: f32) -> (u8, u8) {
    // Matches `icon-style.frag`: lensDistance(hi, lo) = mix(-LENS_RANGE, LENS_RANGE, u16 / 65535.0)
    let norm = ((dist_256 + LENS_RANGE) / (2.0 * LENS_RANGE)).clamp(0.0, 1.0);
    let q = (norm * 65535.0).round() as u16;
    ((q >> 8) as u8, (q & 0xff) as u8)
}

#[inline]
fn max_interior_depth(sdf_256: &[f32]) -> f32 {
    let mut deepest = 0.0f32;
    for &d in sdf_256 {
        if -d > deepest {
            deepest = -d;
        }
    }
    deepest.clamp(0.0, LENS_RANGE)
}

/// Builds the exact 655,360-byte packed style map (`data || tone || lens`) from an RGBA icon.
pub fn build_style_map(image: &RgbaImage) -> Option<Vec<u8>> {
    let a = analyze_icon(image)?;
    let s = a.size;

    let outer_m256 = resample_f32_bilinear(&a.outer_mask, s, s, MAP_SIZE, MAP_SIZE);
    let first_m256 = resample_f32_bilinear(&a.first_mask, s, s, MAP_SIZE, MAP_SIZE);
    let deeper_m256 = resample_f32_bilinear(&a.deeper_mask, s, s, MAP_SIZE, MAP_SIZE);
    let symbol_m256 = resample_f32_bilinear(&a.symbol_mask, s, s, MAP_SIZE, MAP_SIZE);

    let outer_sdf256 = signed_distance_from_mask(&outer_m256, MAP_SIZE, MAP_SIZE);
    let first_sdf256 = signed_distance_from_mask(&first_m256, MAP_SIZE, MAP_SIZE);
    let deeper_sdf256 = signed_distance_from_mask(&deeper_m256, MAP_SIZE, MAP_SIZE);

    let outer_t256 = resample_f32_bilinear(&a.outer_tone, s, s, MAP_SIZE, MAP_SIZE);
    let first_t256 = resample_f32_bilinear(&a.first_tone, s, s, MAP_SIZE, MAP_SIZE);
    let deeper_t256 = resample_f32_bilinear(&a.deeper_tone, s, s, MAP_SIZE, MAP_SIZE);

    let first_half_w = max_interior_depth(&first_sdf256);
    let deeper_half_w = max_interior_depth(&deeper_sdf256);
    let first_hw_byte = ((first_half_w / LENS_RANGE).clamp(0.0, 1.0) * 255.0).round() as u8;
    let deeper_hw_byte = ((deeper_half_w / LENS_RANGE).clamp(0.0, 1.0) * 255.0).round() as u8;

    let outer_sdf128 = resample_f32_bilinear(&outer_sdf256, MAP_SIZE, MAP_SIZE, LENS_SIZE, LENS_SIZE);
    let first_sdf128 = resample_f32_bilinear(&first_sdf256, MAP_SIZE, MAP_SIZE, LENS_SIZE, LENS_SIZE);
    let deeper_sdf128 =
        resample_f32_bilinear(&deeper_sdf256, MAP_SIZE, MAP_SIZE, LENS_SIZE, LENS_SIZE);

    let mut out = vec![0u8; STYLE_MAP_BYTES];
    let map_bytes = MAP_SIZE * MAP_SIZE * 4;
    let (data_buf, rest) = out.split_at_mut(map_bytes);
    let (tone_buf, lens_buf) = rest.split_at_mut(map_bytes);

    for i in 0..MAP_SIZE * MAP_SIZE {
        data_buf[i * 4] = encode_map_dist(outer_sdf256[i]);
        data_buf[i * 4 + 1] = encode_map_dist(first_sdf256[i]);
        data_buf[i * 4 + 2] = encode_map_dist(deeper_sdf256[i]);
        data_buf[i * 4 + 3] = (symbol_m256[i].clamp(0.0, 1.0) * 255.0).round() as u8;

        tone_buf[i * 4] = (first_t256[i].clamp(0.0, 1.0) * 255.0).round() as u8;
        tone_buf[i * 4 + 1] = (deeper_t256[i].clamp(0.0, 1.0) * 255.0).round() as u8;
        tone_buf[i * 4 + 2] = (outer_t256[i].clamp(0.0, 1.0) * 255.0).round() as u8;
        tone_buf[i * 4 + 3] = 255;
    }

    let half_lens_bytes = LENS_SIZE * LENS_SIZE * 4;
    let (lens_top, lens_bot) = lens_buf.split_at_mut(half_lens_bytes);
    for i in 0..LENS_SIZE * LENS_SIZE {
        let (o_hi, o_lo) = encode_lens_dist16(outer_sdf128[i]);
        let (f_hi, f_lo) = encode_lens_dist16(first_sdf128[i]);
        lens_top[i * 4] = o_hi;
        lens_top[i * 4 + 1] = o_lo;
        lens_top[i * 4 + 2] = f_hi;
        lens_top[i * 4 + 3] = f_lo;

        let (d_hi, d_lo) = encode_lens_dist16(deeper_sdf128[i]);
        lens_bot[i * 4] = d_hi;
        lens_bot[i * 4 + 1] = d_lo;
        lens_bot[i * 4 + 2] = first_hw_byte;
        lens_bot[i * 4 + 3] = deeper_hw_byte;
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_map_produces_exact_655360_bytes_and_valid_encodings() {
        let mut data = vec![0u8; 128 * 128 * 4];
        for y in 16..112 {
            for x in 16..112 {
                let i = (y * 128 + x) * 4;
                data[i] = 40;
                data[i + 1] = 180;
                data[i + 2] = 90;
                data[i + 3] = 255;
            }
        }
        let img = RgbaImage::new(128, 128, data).unwrap();
        let buf = build_style_map(&img).unwrap();
        assert_eq!(buf.len(), 655_360);

        // Center of data map should be well inside outer plate (> 128)
        let center_data_r = buf[(128 * MAP_SIZE + 128) * 4];
        assert!(center_data_r > 180);

        // Center of lens top half should decode to negative distance (< 32768)
        let lens_off = MAP_SIZE * MAP_SIZE * 8 + (64 * LENS_SIZE + 64) * 4;
        let q = ((buf[lens_off] as u16) << 8) | buf[lens_off + 1] as u16;
        assert!(q < 32768);
    }
}
