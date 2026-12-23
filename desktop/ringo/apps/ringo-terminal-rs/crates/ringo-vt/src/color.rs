//! Terminal color representation, 256-color xterm table, parsing, and WCAG utilities.

use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parses `#rrggbb`, `#rgb`, `rrggbb`, or X11 `rgb:rr/gg/bb` / `rgb:rrrr/gggg/bbbb`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if let Some(rest) = s.strip_prefix("rgb:") {
            let mut parts = rest.split('/');
            let r = parse_x11_channel(parts.next()?)?;
            let g = parse_x11_channel(parts.next()?)?;
            let b = parse_x11_channel(parts.next()?)?;
            if parts.next().is_some() {
                return None;
            }
            return Some(Self { r, g, b });
        }
        let hex = s.strip_prefix('#').unwrap_or(s);
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        match hex.len() {
            3 => {
                let mut ch = hex.chars();
                let r = ch.next()?.to_digit(16)? as u8;
                let g = ch.next()?.to_digit(16)? as u8;
                let b = ch.next()?.to_digit(16)? as u8;
                Some(Self {
                    r: r * 17,
                    g: g * 17,
                    b: b * 17,
                })
            }
            6 => {
                let n = u32::from_str_radix(hex, 16).ok()?;
                Some(Self {
                    r: ((n >> 16) & 0xff) as u8,
                    g: ((n >> 8) & 0xff) as u8,
                    b: (n & 0xff) as u8,
                })
            }
            _ => None,
        }
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn to_x11_rgb(self) -> String {
        format!(
            "rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}",
            self.r, self.g, self.b
        )
    }

    pub fn to_f32(self) -> (f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
        )
    }

    pub fn luminance(self) -> f64 {
        let lin = |u: u8| -> f64 {
            let v = u as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    pub fn contrast_ratio(self, other: Self) -> f64 {
        let la = self.luminance();
        let lb = other.luminance();
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    pub fn blend(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Self {
            r: ((self.r as f64) * inv + (other.r as f64) * t).round() as u8,
            g: ((self.g as f64) * inv + (other.g as f64) * t).round() as u8,
            b: ((self.b as f64) * inv + (other.b as f64) * t).round() as u8,
        }
    }

    pub fn mix_white(self, t: f64) -> Self {
        self.blend(Self::new(255, 255, 255), t)
    }

    pub fn mix_black(self, t: f64) -> Self {
        self.blend(Self::new(0, 0, 0), t)
    }
}

fn parse_x11_channel(part: &str) -> Option<u8> {
    if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(part, 16).ok()?;
    let max = (1u32 << (part.len() * 4)) - 1;
    Some(((val * 255 + max / 2) / max) as u8)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    TrueColor(Rgb),
}

impl Color {
    pub fn resolve(self, ansi16: &[Rgb; 16], default_rgb: Rgb, overrides: &[Option<Rgb>; 256]) -> Rgb {
        match self {
            Color::Default => default_rgb,
            Color::Indexed(idx) => {
                if let Some(c) = overrides[idx as usize] {
                    return c;
                }
                if idx < 16 {
                    ansi16[idx as usize]
                } else {
                    XTERM_256_PALETTE[idx as usize]
                }
            }
            Color::TrueColor(rgb) => rgb,
        }
    }
}

pub static XTERM_256_PALETTE: LazyLock<[Rgb; 256]> = LazyLock::new(|| {
    let mut table = [Rgb::new(0, 0, 0); 256];
    let ansi16 = [
        Rgb::new(0x00, 0x00, 0x00),
        Rgb::new(0xcd, 0x00, 0x00),
        Rgb::new(0x00, 0xcd, 0x00),
        Rgb::new(0xcd, 0xcd, 0x00),
        Rgb::new(0x00, 0x00, 0xee),
        Rgb::new(0xcd, 0x00, 0xcd),
        Rgb::new(0x00, 0xcd, 0xcd),
        Rgb::new(0xe5, 0xe5, 0xe5),
        Rgb::new(0x7f, 0x7f, 0x7f),
        Rgb::new(0xff, 0x00, 0x00),
        Rgb::new(0x00, 0xff, 0x00),
        Rgb::new(0xff, 0xff, 0x00),
        Rgb::new(0x5c, 0x5c, 0xff),
        Rgb::new(0xff, 0x00, 0xff),
        Rgb::new(0x00, 0xff, 0xff),
        Rgb::new(0xff, 0xff, 0xff),
    ];
    table[..16].copy_from_slice(&ansi16);

    const LEVELS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
    for i in 0..216 {
        let r = LEVELS[i / 36];
        let g = LEVELS[(i / 6) % 6];
        let b = LEVELS[i % 6];
        table[16 + i] = Rgb::new(r, g, b);
    }

    for i in 0..24 {
        let v = (8 + i * 10) as u8;
        table[232 + i] = Rgb::new(v, v, v);
    }
    table
});
