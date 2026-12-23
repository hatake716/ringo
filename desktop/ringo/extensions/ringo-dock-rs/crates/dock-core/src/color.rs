use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn parse_css(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if let Some(hex) = s.strip_prefix('#') {
            return match hex.len() {
                3 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                    Some(Self::new(r * 17, g * 17, b * 17, 255))
                }
                6 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    Some(Self::new(r, g, b, 255))
                }
                8 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                    Some(Self::new(r, g, b, a))
                }
                _ => None,
            };
        }

        if let Some(inner) = s.strip_prefix("rgba(").and_then(|v| v.strip_suffix(')')) {
            let parts: Vec<&str> = inner.split(',').collect();
            if parts.len() == 4 {
                let r = parts[0].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                let g = parts[1].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                let b = parts[2].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                let a_f = parts[3].trim().parse::<f64>().ok()?.clamp(0.0, 1.0);
                return Some(Self::new(r, g, b, (a_f * 255.0).round() as u8));
            }
        }

        if let Some(inner) = s.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
            let parts: Vec<&str> = inner.split(',').collect();
            if parts.len() == 3 {
                let r = parts[0].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                let g = parts[1].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                let b = parts[2].trim().parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
                return Some(Self::new(r, g, b, 255));
            }
        }

        None
    }

    pub fn with_alpha_f64(self, alpha: f64) -> Self {
        Self {
            a: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
            ..self
        }
    }

    pub fn alpha_f64(self) -> f64 {
        f64::from(self.a) / 255.0
    }

    pub fn to_css_rgba(self) -> String {
        Self::format_css_rgba(self.r, self.g, self.b, self.alpha_f64())
    }

    pub fn to_css_rgba_alpha(self, alpha: f64) -> String {
        Self::format_css_rgba(self.r, self.g, self.b, alpha.clamp(0.0, 1.0))
    }

    pub fn format_css_rgba(r: u8, g: u8, b: u8, alpha: f64) -> String {
        format!("rgba({r}, {g}, {b}, {:.3})", alpha.clamp(0.0, 1.0))
    }

    pub fn to_css_rgb(self) -> String {
        format!("rgb({}, {}, {})", self.r, self.g, self.b)
    }

    /// Approximate HSL lightness tweak matching dash-to-dock backlit gradients.
    pub fn adjust_luminance(self, factor: f64) -> Self {
        let apply = |c: u8| -> u8 {
            let base = f64::from(c) / 255.0;
            let next = if factor >= 0.0 {
                base + (1.0 - base) * factor.clamp(0.0, 1.0)
            } else {
                base * (1.0 + factor.clamp(-1.0, 0.0))
            };
            (next.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        Self::new(apply(self.r), apply(self.g), apply(self.b), self.a)
    }
}

/// Extract dominant color from tightly packed or strided RGB/RGBA pixel buffer.
/// Replicates Dash-to-Dock's quantization heuristic while avoiding white/gray dominance.
pub fn extract_dominant_color(
    pixels: &[u8],
    width: usize,
    height: usize,
    rowstride: usize,
    n_channels: usize,
) -> Option<Rgba> {
    if width == 0 || height == 0 || n_channels < 3 {
        return None;
    }

    // 4-bit per channel quantization (4096 buckets max).
    let mut bucket_counts: HashMap<u16, (u64, u64, u64, u64)> = HashMap::new();
    let step = ((width * height) / 1024).clamp(1, 4);

    let mut idx = 0usize;
    for y in 0..height {
        let row_start = y * rowstride;
        if row_start + width * n_channels > pixels.len() {
            break;
        }
        for x in 0..width {
            idx += 1;
            if idx % step != 0 {
                continue;
            }
            let p = row_start + x * n_channels;
            let r = pixels[p];
            let g = pixels[p + 1];
            let b = pixels[p + 2];
            let a = if n_channels >= 4 { pixels[p + 3] } else { 255 };
            if a < 128 {
                continue;
            }
            // Skip near-neutral dark/light grays unless nothing else exists.
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let sat = u64::from(max_c - min_c);
            let weight = if sat > 24 { 4 + sat / 16 } else { 1 };

            let key = ((u16::from(r >> 4)) << 8) | ((u16::from(g >> 4)) << 4) | u16::from(b >> 4);
            let entry = bucket_counts.entry(key).or_insert((0, 0, 0, 0));
            entry.0 += weight;
            entry.1 += u64::from(r) * weight;
            entry.2 += u64::from(g) * weight;
            entry.3 += u64::from(b) * weight;
        }
    }

    let (_, best) = bucket_counts.into_iter().max_by_key(|(_, v)| v.0)?;
    if best.0 == 0 {
        return None;
    }
    Some(Rgba::new(
        (best.1 / best.0).min(255) as u8,
        (best.2 / best.0).min(255) as u8,
        (best.3 / best.0).min(255) as u8,
        255,
    ))
}

/// Bounded LRU cache for app dominant icon colors.
#[derive(Debug)]
pub struct ColorCache {
    cap: usize,
    map: HashMap<(String, i32), Rgba>,
    order: VecDeque<(String, i32)>,
}

impl ColorCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&mut self, app_id: &str, icon_size: i32) -> Option<Rgba> {
        let key = (app_id.to_string(), icon_size);
        let val = self.map.get(&key).copied()?;
        self.touch(&key);
        Some(val)
    }

    pub fn insert(&mut self, app_id: &str, icon_size: i32, color: Rgba) {
        let key = (app_id.to_string(), icon_size);
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), color);
            self.touch(&key);
            return;
        }
        if self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.map.insert(key.clone(), color);
        self.order.push_back(key);
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &(String, i32)) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hex_and_rgba_colors() {
        assert_eq!(Rgba::parse_css("#3584e4"), Some(Rgba::new(53, 132, 228, 255)));
        assert_eq!(Rgba::parse_css("#abc"), Some(Rgba::new(170, 187, 204, 255)));
        assert_eq!(
            Rgba::parse_css("rgba(10, 20, 30, 0.5)"),
            Some(Rgba::new(10, 20, 30, 128))
        );
    }

    #[test]
    fn extract_dominant_prefers_saturated_icon_pixels() {
        // 8x8 RGBA icon: border transparent/gray, core vibrant blue.
        let mut buf = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..8 {
                let p = (y * 8 + x) * 4;
                if (2..6).contains(&x) && (2..6).contains(&y) {
                    buf[p] = 30;
                    buf[p + 1] = 120;
                    buf[p + 2] = 240;
                    buf[p + 3] = 255;
                } else {
                    buf[p] = 240;
                    buf[p + 1] = 240;
                    buf[p + 2] = 240;
                    buf[p + 3] = 200;
                }
            }
        }
        let dom = extract_dominant_color(&buf, 8, 8, 32, 4).unwrap();
        assert!(dom.b > dom.r + 100);
    }

    #[test]
    fn lru_color_cache_evicts_oldest() {
        let mut cache = ColorCache::new(2);
        cache.insert("a.desktop", 48, Rgba::new(1, 2, 3, 255));
        cache.insert("b.desktop", 48, Rgba::new(4, 5, 6, 255));
        assert!(cache.get("a.desktop", 48).is_some());
        cache.insert("c.desktop", 48, Rgba::new(7, 8, 9, 255));
        assert!(cache.get("b.desktop", 48).is_none());
        assert!(cache.get("a.desktop", 48).is_some());
    }
}
