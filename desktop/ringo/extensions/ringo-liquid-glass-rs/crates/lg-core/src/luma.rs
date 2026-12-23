//! Scene luminance sampling (8% trimmed mean + bright-pixel floor), glass tone transfer,
//! WCAG contrast hysteresis, and adaptive text color mixing.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassTone {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub tint_r: f64,
    pub tint_g: f64,
    pub tint_b: f64,
    pub tint_strength: f64,
}

impl Default for GlassTone {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            tint_r: 1.0,
            tint_g: 1.0,
            tint_b: 1.0,
            tint_strength: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPreference {
    Auto,
    Light,
    Dark,
}

impl TextPreference {
    pub fn parse(s: &str) -> Self {
        match s {
            "light" | "white" => Self::Light,
            "dark" | "black" => Self::Dark,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdaptiveColorMode {
    CrossFade,
    RgbLerp,
}

impl AdaptiveColorMode {
    pub fn parse(s: &str) -> Self {
        if s == "rgb-lerp" {
            Self::RgbLerp
        } else {
            Self::CrossFade
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CrossFade => "cross-fade",
            Self::RgbLerp => "rgb-lerp",
        }
    }
}

/// Converts normalized sRGB `[0, 1]` channel to linear light.
#[inline]
pub fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Computes BT.709 relative luminance `[0.0, 1.0]` from sRGB `[0.0, 1.0]` channels.
#[inline]
pub fn srgb_luminance(r: f64, g: f64, b: f64) -> f64 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

/// Applies glass shader brightness/contrast/tint adjustments to a backdrop luminance `[0, 1]`.
pub fn toned_luminance(raw_luma: f64, tone: &GlassTone) -> f64 {
    let c = ((raw_luma - 0.5) * tone.contrast + 0.5) * tone.brightness;
    let tint_luma = srgb_luminance(tone.tint_r, tone.tint_g, tone.tint_b);
    let mixed = c + (tint_luma - c) * tone.tint_strength.clamp(0.0, 1.0);
    mixed.clamp(0.0, 1.0)
}

/// Samples premultiplied RGBA_8888 pixels with an 8% trimmed mean and bright-pixel floor (`>= 35%` >= 0.35 -> `>= 0.45`).
pub fn sample_contrast_luminance(
    rgba_pre: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    tone: Option<&GlassTone>,
) -> f64 {
    if width == 0 || height == 0 || rgba_pre.is_empty() {
        return 0.5;
    }

    let mut samples = Vec::with_capacity(width * height);
    let mut bright_count = 0usize;

    for y in 0..height {
        let row_start = y * stride;
        if row_start + width * 4 > rgba_pre.len() {
            break;
        }
        let row = &rgba_pre[row_start..row_start + width * 4];
        for px in row.chunks_exact(4) {
            let a = px[3];
            if a == 0 {
                continue;
            }
            let inv_a = 1.0 / (a as f64);
            let r = (px[0] as f64 * inv_a).clamp(0.0, 1.0);
            let g = (px[1] as f64 * inv_a).clamp(0.0, 1.0);
            let b = (px[2] as f64 * inv_a).clamp(0.0, 1.0);
            let raw = srgb_luminance(r, g, b);
            let luma = match tone {
                Some(t) => toned_luminance(raw, t),
                None => raw,
            };
            if luma >= 0.35 {
                bright_count += 1;
            }
            samples.push(luma);
        }
    }

    let n = samples.len();
    if n == 0 {
        return 0.5;
    }

    samples.sort_by(|a, b| a.total_cmp(b));
    let trim = (n as f64 * 0.08).floor() as usize;
    let slice = if trim * 2 < n {
        &samples[trim..n - trim]
    } else {
        &samples[..]
    };
    let mean = slice.iter().sum::<f64>() / slice.len().max(1) as f64;
    if (bright_count as f64 / n as f64) >= 0.35 {
        mean.max(0.45)
    } else {
        mean
    }
}

/// Computes WCAG 2.x contrast ratio (`[1.0, 21.0]`) between two relative luminances.
pub fn wcag_contrast_ratio(l1: f64, l2: f64) -> f64 {
    let hi = l1.max(l2) + 0.05;
    let lo = l1.min(l2) + 0.05;
    hi / lo
}

/// Hysteresis state machine deciding dark (`true`) vs light (`false`) foreground text.
#[derive(Debug, Clone, Copy)]
pub struct ContrastHysteresis {
    dark_text: bool,
    last_luma: f64,
}

impl Default for ContrastHysteresis {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ContrastHysteresis {
    pub fn new(initial_dark_text: bool) -> Self {
        Self {
            dark_text: initial_dark_text,
            last_luma: if initial_dark_text { 0.85 } else { 0.15 },
        }
    }

    pub fn is_dark_text(&self) -> bool {
        self.dark_text
    }

    pub fn last_luma(&self) -> f64 {
        self.last_luma
    }

    /// Updates polarity for `bg_luma` given `pref` and optional `min_contrast` floor (default ~4.5 for auto).
    pub fn update(&mut self, bg_luma: f64, pref: TextPreference, min_contrast: Option<f64>) -> bool {
        self.last_luma = bg_luma;
        let white_contrast = wcag_contrast_ratio(1.0, bg_luma);
        let black_contrast = wcag_contrast_ratio(0.0, bg_luma);

        match pref {
            TextPreference::Dark => {
                let threshold = min_contrast.unwrap_or(3.0);
                // Keep dark text as long as contrast against backdrop stays >= threshold,
                // switching back to light text only if contrast collapses below threshold.
                self.dark_text = if self.dark_text {
                    black_contrast >= threshold || black_contrast >= white_contrast
                } else {
                    black_contrast >= threshold + 0.4 || (black_contrast > white_contrast && bg_luma > 0.52)
                };
            }
            TextPreference::Light => {
                let threshold = min_contrast.unwrap_or(3.0);
                self.dark_text = if self.dark_text {
                    !(white_contrast >= threshold + 0.4 || (white_contrast > black_contrast && bg_luma < 0.44))
                } else {
                    white_contrast < threshold && black_contrast > white_contrast
                };
            }
            TextPreference::Auto => {
                // Smooth perceptual hysteresis band around midpoint luminance without
                // flipping light icons to black at L=0.20.
                if self.dark_text {
                    if bg_luma < 0.42 {
                        self.dark_text = false;
                    }
                } else if bg_luma > 0.52 {
                    self.dark_text = true;
                }
            }
        }
        self.dark_text
    }
}

/// Parses `#RGB`, `#RRGGBB`, or `#RRGGBBAA` into normalized `[r, g, b, a]` in `[0.0, 1.0]`.
pub fn hex_to_rgba(hex: &str) -> [f64; 4] {
    let s = hex.trim().trim_start_matches('#');
    let parse_byte = |sub: &str| u8::from_str_radix(sub, 16).unwrap_or(0) as f64 / 255.0;
    match s.len() {
        3 => {
            let b: Vec<u8> = s.bytes().collect();
            let dup = |c: u8| {
                let n = char::from(c).to_digit(16).unwrap_or(0) as f64;
                (n * 17.0) / 255.0
            };
            [dup(b[0]), dup(b[1]), dup(b[2]), 1.0]
        }
        6 => [parse_byte(&s[0..2]), parse_byte(&s[2..4]), parse_byte(&s[4..6]), 1.0],
        8 => [
            parse_byte(&s[0..2]),
            parse_byte(&s[2..4]),
            parse_byte(&s[4..6]),
            parse_byte(&s[6..8]),
        ],
        _ => [1.0, 1.0, 1.0, 1.0],
    }
}

pub fn lerp_rgba(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

/// Crossfades via alpha so dark<->light flips never dwell in muddy mid-grey.
pub fn crossfade_rgba(from: [f64; 4], to: [f64; 4], t: f64) -> [f64; 4] {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        let a = from[3] * (1.0 - t * 2.0);
        [from[0], from[1], from[2], a]
    } else {
        let a = to[3] * ((t - 0.5) * 2.0);
        [to[0], to[1], to[2], a]
    }
}

pub fn rgba_to_css(c: [f64; 4]) -> String {
    let r = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("rgba({r}, {g}, {b}, {:.3})", c[3].clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_sampler_trims_and_applies_bright_floor() {
        // 10 pixels: 4 white (>= 0.35, 40% >= 35%), 6 dark grey (~0.10) -> floor 0.45 triggers
        let mut buf = Vec::with_capacity(40);
        for i in 0..10 {
            if i < 4 {
                buf.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                buf.extend_from_slice(&[90, 90, 90, 255]);
            }
        }
        let luma = sample_contrast_luminance(&buf, 10, 1, 40, None);
        assert!(luma >= 0.45, "expected bright floor >= 0.45, got {luma}");
    }

    #[test]
    fn hysteresis_prevents_flip_at_borderline_luma() {
        let mut h = ContrastHysteresis::new(false);
        assert!(!h.update(0.47, TextPreference::Auto, None));
        assert!(h.update(0.80, TextPreference::Auto, None));
        assert!(h.update(0.47, TextPreference::Auto, None));
        assert!(!h.update(0.20, TextPreference::Auto, None));
    }

    #[test]
    fn crossfade_dips_alpha_at_midpoint() {
        let c = crossfade_rgba([1.0, 1.0, 1.0, 1.0], [0.0, 0.0, 0.0, 1.0], 0.5);
        assert!(c[3] < 0.01);
        assert_eq!(hex_to_rgba("#336699"), [0.2, 0.4, 0.6, 1.0]);
    }
}
