//! Dynamic Material You (Matugen) wallpaper color extraction and whole-desktop
//! theme generation when `accent-color-choice == "multicolor"`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat};
use resvg::{tiny_skia, usvg};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::accent_icons::{edit_config_icons, sync_gnome_icons};
use crate::accent_io::{
    ACCENT_NAMES, AccentError, MARKER_NAME, Manifest, atomic_text, install_tree, read_marker,
    refresh_icon_cache, safe_under_trusted,
};
use crate::before_light::{BeforeLight, host_config_home, host_data_home, state_home};
use crate::ini::{IniText, read_ini};
use crate::{
    ApplyResult, KDENLIVE_RC_NAMES, edit_file, edit_kdenlive, edit_restorable,
    flatpak_config_homes, kdeglobals_spec, kvconfig_set, load_kde_scheme, log_msg, names_for,
    qtct_spec, run_cmd, strip_quotes,
};

const MACOS_DESKTOP_SCHEMA: &str = ringo_common::schemas::DESKTOP;
const MACOS_DESKTOP_DCONF_PATH: &str = ringo_common::schemas::DESKTOP_DCONF_PATH;
const BACKGROUND_SCHEMA: &str = ringo_common::schemas::BACKGROUND;
const INTERFACE_SCHEMA: &str = ringo_common::schemas::INTERFACE;

const MATUGEN_FALLBACK_HEX: &str = "#3584e4";
const MATUGEN_SAMPLE_MAX_DIM: u32 = 256;
const MATUGEN_OWNER: &str = "ringo-accent";
const MATUGEN_PREFIX: &str = "matugen-";

const ACCENT_OVERLAY_KEYS: &[&str] = &[
    "BackgroundNormal",
    "BackgroundAlternate",
    "DecorationFocus",
    "DecorationHover",
    "ForegroundNormal",
    "ForegroundInactive",
    "ForegroundActive",
    "ForegroundLink",
];
const ACCENT_PRESERVE_KEYS: &[&str] = &[
    "ForegroundNegative",
    "ForegroundPositive",
    "ForegroundNeutral",
    "ForegroundVisited",
];
const OTHER_ACCENT_KEYS: &[&str] = &[
    "DecorationFocus",
    "DecorationHover",
    "ForegroundActive",
    "ForegroundLink",
];

const QT5_ROLES: &[&str] = &[
    "WindowText",
    "Button",
    "Light",
    "Midlight",
    "Dark",
    "Mid",
    "Text",
    "BrightText",
    "ButtonText",
    "Base",
    "Window",
    "Shadow",
    "Highlight",
    "HighlightedText",
    "Link",
    "LinkVisited",
    "AlternateBase",
    "NoRole",
    "ToolTipBase",
    "ToolTipText",
    "PlaceholderText",
];
const QT6_EXTRA_ROLE: &str = "Accent";

const TOKEN_NAMES: &[&str] = &[
    "primary",
    "on_primary",
    "primary_container",
    "on_primary_container",
    "secondary",
    "on_secondary",
    "secondary_container",
    "on_secondary_container",
    "tertiary",
    "on_tertiary",
    "tertiary_container",
    "on_tertiary_container",
    "error",
    "on_error",
    "error_container",
    "on_error_container",
    "background",
    "on_background",
    "surface",
    "surface_dim",
    "surface_bright",
    "surface_container_lowest",
    "surface_container_low",
    "surface_container",
    "surface_container_high",
    "surface_container_highest",
    "on_surface",
    "on_surface_variant",
    "outline",
    "outline_variant",
    "inverse_surface",
    "inverse_on_surface",
    "inverse_primary",
    "source_color",
];

const NATIVE_ACCENT_HEX: &[(&str, &str)] = &[
    ("blue", "#3584e4"),
    ("teal", "#2190a4"),
    ("green", "#3a944a"),
    ("yellow", "#c88800"),
    ("orange", "#ed5b00"),
    ("red", "#e62d42"),
    ("pink", "#d56199"),
    ("purple", "#9141ac"),
    ("slate", "#6f8396"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().strip_prefix('#')?;
        match s.len() {
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&s[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&s[2..3], 16).ok()? * 17;
                Some(Self { r, g, b })
            }
            6 | 8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self { r, g, b })
            }
            12 => {
                let r = u16::from_str_radix(&s[0..4], 16).ok()? >> 8;
                let g = u16::from_str_radix(&s[4..8], 16).ok()? >> 8;
                let b = u16::from_str_radix(&s[8..12], 16).ok()? >> 8;
                Some(Self {
                    r: r as u8,
                    g: g as u8,
                    b: b as u8,
                })
            }
            _ => None,
        }
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn kde(self) -> String {
        format!("{},{},{}", self.r, self.g, self.b)
    }

    pub fn rgba_css(self, alpha: f64) -> String {
        format!("rgba({}, {}, {}, {alpha:.3})", self.r, self.g, self.b)
    }

    pub fn blend(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let lerp = |a: u8, b: u8| -> u8 {
            ((a as f64) * (1.0 - t) + (b as f64) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Self {
            r: lerp(self.r, other.r),
            g: lerp(self.g, other.g),
            b: lerp(self.b, other.b),
        }
    }

    pub fn mix_white(self, t: f64) -> Self {
        self.blend(
            Self {
                r: 255,
                g: 255,
                b: 255,
            },
            t,
        )
    }

    pub fn mix_black(self, t: f64) -> Self {
        self.blend(Self { r: 0, g: 0, b: 0 }, t)
    }

    pub fn luminance(self) -> f64 {
        let lin = |u: u8| -> f64 {
            let v = (u as f64) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    pub fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.luminance();
        let l2 = other.luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatugenModeTokens {
    pub primary: String,
    pub on_primary: String,
    pub primary_container: String,
    pub on_primary_container: String,
    pub secondary: String,
    pub on_secondary: String,
    pub secondary_container: String,
    pub on_secondary_container: String,
    pub tertiary: String,
    pub on_tertiary: String,
    pub tertiary_container: String,
    pub on_tertiary_container: String,
    pub error: String,
    pub on_error: String,
    pub error_container: String,
    pub on_error_container: String,
    pub background: String,
    pub on_background: String,
    pub surface: String,
    pub surface_dim: String,
    pub surface_bright: String,
    pub surface_container_lowest: String,
    pub surface_container_low: String,
    pub surface_container: String,
    pub surface_container_high: String,
    pub surface_container_highest: String,
    pub on_surface: String,
    pub on_surface_variant: String,
    pub outline: String,
    pub outline_variant: String,
    pub inverse_surface: String,
    pub inverse_on_surface: String,
    pub inverse_primary: String,
    pub source_color: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatugenExtraction {
    pub source_color: String,
    pub light: MatugenModeTokens,
    pub dark: MatugenModeTokens,
    #[serde(default)]
    pub base16_light: BTreeMap<String, String>,
    #[serde(default)]
    pub base16_dark: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WallpaperSource {
    Image { path: PathBuf, uri: String },
    SolidColor { hex: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheEntry {
    source_kind: String,
    source_key: String,
    mtime_ns: i64,
    size: u64,
    scheme_type: String,
    extraction: MatugenExtraction,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    version: u64,
    entries: BTreeMap<String, CacheEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatugenPaletteState {
    pub version: u64,
    pub active: bool,
    pub hash: String,
    pub native: String,
    pub source_color: String,
    pub light_theme: String,
    pub dark_theme: String,
    pub light_icon_theme: String,
    pub dark_icon_theme: String,
    pub light_kvantum: String,
    pub dark_kvantum: String,
    pub light_kde_colors: String,
    pub dark_kde_colors: String,
    pub light_fcitx: String,
    pub dark_fcitx: String,
    pub light: MatugenModeTokens,
    pub dark: MatugenModeTokens,
    pub base16_light: BTreeMap<String, String>,
    pub base16_dark: BTreeMap<String, String>,
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let rf = r as f64 / 255.0;
    let gf = g as f64 / 255.0;
    let bf = b as f64 / 255.0;
    let mx = rf.max(gf).max(bf);
    let mn = rf.min(gf).min(bf);
    let d = mx - mn;
    let mut h = if d == 0.0 {
        0.0
    } else if (mx - rf).abs() < f64::EPSILON {
        ((gf - bf) / d).rem_euclid(6.0)
    } else if (mx - gf).abs() < f64::EPSILON {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    h *= 60.0;
    let s = if mx == 0.0 { 0.0 } else { d / mx };
    (h, s, mx)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |f: f64| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r), to_u8(g), to_u8(b))
}

fn rgb_to_lab(rgb: Rgb) -> (f64, f64, f64) {
    let lin = |u: u8| -> f64 {
        let v = u as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = lin(rgb.r);
    let g = lin(rgb.g);
    let b = lin(rgb.b);
    let x = (r * 0.4124564 + g * 0.3575761 + b * 0.1804375) / 0.95047;
    let y = (r * 0.2126729 + g * 0.7151522 + b * 0.0721750) / 1.00000;
    let z = (r * 0.0193339 + g * 0.1191920 + b * 0.9503041) / 1.08883;
    let f = |t: f64| -> f64 {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let fx = f(x);
    let fy = f(y);
    let fz = f(z);
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

pub fn closest_native_accent(hex: &str) -> &'static str {
    let Some(rgb) = Rgb::from_hex(hex) else {
        return "blue";
    };
    let (_, sat, _) = rgb_to_hsv(rgb.r, rgb.g, rgb.b);
    let (l1, a1, b1) = rgb_to_lab(rgb);
    let chroma = (a1 * a1 + b1 * b1).sqrt();
    if sat < 0.14 || chroma < 14.0 {
        return "slate";
    }
    let mut best = "blue";
    let mut best_dist = f64::INFINITY;
    for &(name, cand_hex) in NATIVE_ACCENT_HEX {
        if name == "slate" {
            continue;
        }
        let Some(cand_rgb) = Rgb::from_hex(cand_hex) else {
            continue;
        };
        let (l2, a2, b2) = rgb_to_lab(cand_rgb);
        let dl = l1 - l2;
        let da = a1 - a2;
        let db = b1 - b2;
        // Weight hue/chroma slightly higher than lightness so dark/light shades map to their hue.
        let dist = 0.25 * dl * dl + da * da + db * db;
        if dist < best_dist {
            best_dist = dist;
            best = name;
        }
    }
    best
}

fn is_blue_hue(h: f64, s: f64) -> bool {
    (190.0..=250.0).contains(&h) && s >= 0.20
}

fn transform_blue_pixel(r: u8, g: u8, b: u8, target_hsv: (f64, f64, f64), mode: &str) -> (u8, u8, u8) {
    let (h, s, v) = rgb_to_hsv(r, g, b);
    if !is_blue_hue(h, s) {
        return (r, g, b);
    }
    let (th, ts, tv) = target_hsv;
    let ref_rgb = if mode == "light" {
        (0x08u8, 0x60u8, 0xf2u8)
    } else {
        (0x0au8, 0x84u8, 0xffu8)
    };
    let (_, mut ref_s, mut ref_v) = rgb_to_hsv(ref_rgb.0, ref_rgb.1, ref_rgb.2);
    if ref_s == 0.0 {
        ref_s = 1.0;
    }
    if ref_v == 0.0 {
        ref_v = 1.0;
    }
    let mut new_s = ts * (s / ref_s).clamp(0.0, 1.0);
    let mut new_v = (tv * (v / ref_v)).min(1.0);
    if mode == "light" {
        new_v = new_v.max(tv);
        new_s = new_s.min(ts);
    }
    let (mut nr, mut ng, mut nb) = hsv_to_rgb(th, new_s, new_v);
    if mode == "light" {
        let (tr, tg, tb) = hsv_to_rgb(th, ts, tv);
        nr = nr.max(tr.saturating_sub(1));
        ng = ng.max(tg.saturating_sub(1));
        nb = nb.max(tb.saturating_sub(1));
    }
    (nr, ng, nb)
}

fn recolor_blue_colors_in_text(text: &str, target_hsv: (f64, f64, f64), mode: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex_len = j - (i + 1);
            if matches!(hex_len, 3 | 6 | 8) {
                let raw = &text[i + 1..j];
                let (r, g, b, alpha) = if hex_len == 3 {
                    let c0 = u8::from_str_radix(&raw[0..1], 16).unwrap_or(0) * 17;
                    let c1 = u8::from_str_radix(&raw[1..2], 16).unwrap_or(0) * 17;
                    let c2 = u8::from_str_radix(&raw[2..3], 16).unwrap_or(0) * 17;
                    (c0, c1, c2, "")
                } else {
                    let c0 = u8::from_str_radix(&raw[0..2], 16).unwrap_or(0);
                    let c1 = u8::from_str_radix(&raw[2..4], 16).unwrap_or(0);
                    let c2 = u8::from_str_radix(&raw[4..6], 16).unwrap_or(0);
                    let a = if hex_len == 8 { &raw[6..8] } else { "" };
                    (c0, c1, c2, a)
                };
                let (nr, ng, nb) = transform_blue_pixel(r, g, b, target_hsv, mode);
                out.push_str(&format!("#{nr:02x}{ng:02x}{nb:02x}{alpha}"));
                i = j;
                continue;
            }
        } else if text[i..].starts_with("rgb(") || text[i..].starts_with("rgba(") {
            if let Some(rel_end) = text[i..].find(')') {
                let call = &text[i..=i + rel_end];
                if let Some(open) = call.find('(') {
                    let inner = &call[open + 1..call.len() - 1];
                    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                    if (parts.len() == 3 || parts.len() == 4)
                        && parts[0].parse::<u8>().is_ok()
                        && parts[1].parse::<u8>().is_ok()
                        && parts[2].parse::<u8>().is_ok()
                    {
                        let r = parts[0].parse::<u8>().unwrap();
                        let g = parts[1].parse::<u8>().unwrap();
                        let b = parts[2].parse::<u8>().unwrap();
                        let (nr, ng, nb) = transform_blue_pixel(r, g, b, target_hsv, mode);
                        if parts.len() == 4 {
                            out.push_str(&format!("rgba({nr},{ng},{nb},{})", parts[3]));
                        } else {
                            out.push_str(&format!("rgb({nr},{ng},{nb})"));
                        }
                        i += rel_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn command_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let p = dir.join(name);
        fs::metadata(&p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    })
}

fn unquote_gvariant_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("\\'", "'").replace("\\\\", "\\");
    }
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    strip_quotes(trimmed).to_string()
}

pub(crate) fn read_extension_key(key: &str) -> Option<String> {
    let schema_dir = std::env::var("RINGO_DESKTOP_SCHEMA_DIR")
        .ok()
        .filter(|v| !v.is_empty());
    if let Some(dir) = schema_dir {
        if let Some(cp) = run_cmd(
            &["gsettings", "--schemadir", &dir, "get", MACOS_DESKTOP_SCHEMA, key],
            5,
        ) {
            if cp.status == 0 {
                return Some(unquote_gvariant_str(&cp.stdout));
            }
        }
    }
    if command_in_path("dconf") {
        let path = format!("{MACOS_DESKTOP_DCONF_PATH}/{key}");
        if let Some(cp) = run_cmd(&["dconf", "read", &path], 5) {
            if cp.status == 0 {
                let raw = cp.stdout.trim();
                if !raw.is_empty() {
                    return Some(unquote_gvariant_str(raw));
                }
            }
        }
    }
    None
}

fn write_extension_key(key: &str, value: &str) {
    let schema_dir = std::env::var("RINGO_DESKTOP_SCHEMA_DIR")
        .ok()
        .filter(|v| !v.is_empty());
    if let Some(dir) = schema_dir {
        if let Some(cp) = run_cmd(
            &[
                "gsettings",
                "--schemadir",
                &dir,
                "set",
                MACOS_DESKTOP_SCHEMA,
                key,
                value,
            ],
            5,
        ) {
            if cp.status == 0 {
                return;
            }
        }
    }
    if command_in_path("dconf") {
        let path = format!("{MACOS_DESKTOP_DCONF_PATH}/{key}");
        let escaped = format!("'{}'", value.replace('\'', "\\'"));
        let _ = run_cmd(&["dconf", "write", &path, &escaped], 5);
    }
}

fn gsettings_get_string(schema: &str, key: &str) -> Option<String> {
    let cp = run_cmd(&["gsettings", "get", schema, key], 5)?;
    if cp.status != 0 {
        return None;
    }
    Some(strip_quotes(cp.stdout.trim()).to_string())
}

fn gsettings_set_if_diff(schema: &str, key: &str, desired: &str, result: &mut ApplyResult) {
    if let Some(cur) = gsettings_get_string(schema, key) {
        if cur == desired {
            return;
        }
    }
    match run_cmd(&["gsettings", "set", schema, key, desired], 10) {
        Some(cp) if cp.status == 0 => {}
        Some(cp) => {
            log_msg(&format!(
                "matugen: gsettings set {schema} {key} failed: {}",
                cp.stderr.trim()
            ));
            result.problems += 1;
        }
        None => {
            log_msg(&format!("matugen: gsettings set {schema} {key} failed: no result"));
            result.problems += 1;
        }
    }
}

fn is_dynamic_choice(choice: &str) -> bool {
    choice == "multicolor" || choice == "manual"
}

fn is_still_dynamic(expected: &str) -> bool {
    read_extension_key("accent-color-choice").as_deref() == Some(expected)
}

pub fn should_run_multicolor(current_native: &str) -> bool {
    let Some(choice) = read_extension_key("accent-color-choice") else {
        return false;
    };
    if !is_dynamic_choice(&choice) {
        return false;
    }
    let recorded = read_extension_key("multicolor-native-accent").unwrap_or_default();
    if recorded.is_empty() {
        return true;
    }
    recorded == current_native
}

fn manual_mode_to_matugen_tokens(
    c: &ringo_common::manual_palette::ManualModeColors,
    opposite_primary: &str,
    is_dark: bool,
) -> MatugenModeTokens {
    let fallback_bg = if is_dark {
        Rgb { r: 0x1e, g: 0x1e, b: 0x24 }
    } else {
        Rgb { r: 0xf5, g: 0xf5, b: 0xf7 }
    };
    let primary = Rgb::from_hex(&c.primary).unwrap_or(Rgb { r: 0x0a, g: 0x84, b: 0xff });
    let on_primary = Rgb::from_hex(&c.on_primary)
        .unwrap_or_else(|| Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&c.primary)).unwrap());
    let secondary = Rgb::from_hex(&c.secondary).unwrap_or(primary);
    let tertiary = Rgb::from_hex(&c.tertiary).unwrap_or(secondary);
    let surface = Rgb::from_hex(&c.surface).unwrap_or(fallback_bg);
    let surface_container = Rgb::from_hex(&c.surface_container).unwrap_or_else(|| {
        if is_dark { surface.mix_white(0.08) } else { surface.mix_black(0.05) }
    });
    let on_surface = Rgb::from_hex(&c.on_surface).unwrap_or_else(|| {
        Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&surface.hex())).unwrap()
    });
    let on_surface_variant = Rgb::from_hex(&c.on_surface_variant)
        .unwrap_or_else(|| on_surface.blend(surface, 0.35));
    let outline = Rgb::from_hex(&c.outline)
        .unwrap_or_else(|| on_surface_variant.blend(surface, 0.45));
    let error = Rgb::from_hex(&c.error).unwrap_or(Rgb { r: 0xe6, g: 0x2d, b: 0x42 });
    let on_error = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&error.hex())).unwrap();
    let on_secondary = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&secondary.hex())).unwrap();
    let on_tertiary = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&tertiary.hex())).unwrap();

    let primary_container = surface_container.blend(primary, 0.25);
    let secondary_container = surface_container.blend(secondary, 0.25);
    let tertiary_container = surface_container.blend(tertiary, 0.25);
    let error_container = surface_container.blend(error, 0.25);

    let on_primary_container = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&primary_container.hex())).unwrap();
    let on_secondary_container = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&secondary_container.hex())).unwrap();
    let on_tertiary_container = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&tertiary_container.hex())).unwrap();
    let on_error_container = Rgb::from_hex(ringo_common::manual_palette::auto_on_color(&error_container.hex())).unwrap();

    let (surface_dim, surface_bright, lowest, low, high, highest) = if is_dark {
        (
            surface.mix_black(0.18),
            surface.mix_white(0.14),
            surface.mix_black(0.24),
            surface.blend(surface_container, 0.5),
            surface_container.mix_white(0.06),
            surface_container.mix_white(0.12),
        )
    } else {
        (
            surface.mix_black(0.10),
            surface.mix_white(0.45),
            surface.mix_white(0.82),
            surface.blend(surface_container, 0.45),
            surface_container.mix_black(0.05),
            surface_container.mix_black(0.10),
        )
    };
    let outline_variant = outline.blend(surface_container, 0.45);
    let inv_primary = Rgb::from_hex(opposite_primary).unwrap_or(primary);

    MatugenModeTokens {
        primary: primary.hex(),
        on_primary: on_primary.hex(),
        primary_container: primary_container.hex(),
        on_primary_container: on_primary_container.hex(),
        secondary: secondary.hex(),
        on_secondary: on_secondary.hex(),
        secondary_container: secondary_container.hex(),
        on_secondary_container: on_secondary_container.hex(),
        tertiary: tertiary.hex(),
        on_tertiary: on_tertiary.hex(),
        tertiary_container: tertiary_container.hex(),
        on_tertiary_container: on_tertiary_container.hex(),
        error: error.hex(),
        on_error: on_error.hex(),
        error_container: error_container.hex(),
        on_error_container: on_error_container.hex(),
        background: surface.hex(),
        on_background: on_surface.hex(),
        surface: surface.hex(),
        surface_dim: surface_dim.hex(),
        surface_bright: surface_bright.hex(),
        surface_container_lowest: lowest.hex(),
        surface_container_low: low.hex(),
        surface_container: surface_container.hex(),
        surface_container_high: high.hex(),
        surface_container_highest: highest.hex(),
        on_surface: on_surface.hex(),
        on_surface_variant: on_surface_variant.hex(),
        outline: outline.hex(),
        outline_variant: outline_variant.hex(),
        inverse_surface: on_surface.hex(),
        inverse_on_surface: surface.hex(),
        inverse_primary: inv_primary.hex(),
        source_color: primary.hex(),
    }
}

pub fn build_manual_extraction(
    cfg: &ringo_common::manual_palette::ManualPaletteConfig,
    mode: &str,
) -> MatugenExtraction {
    let light = manual_mode_to_matugen_tokens(&cfg.light, &cfg.dark.primary, false);
    let dark = manual_mode_to_matugen_tokens(&cfg.dark, &cfg.light.primary, true);
    let source_color = if mode == "dark" {
        dark.primary.clone()
    } else {
        light.primary.clone()
    };
    MatugenExtraction {
        source_color,
        light,
        dark,
        base16_light: BTreeMap::new(),
        base16_dark: BTreeMap::new(),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_wallpaper_uri(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decode(path_part);
        if decoded.is_empty() {
            None
        } else {
            Some(PathBuf::from(decoded))
        }
    } else if trimmed.starts_with('/') {
        Some(PathBuf::from(trimmed))
    } else {
        None
    }
}

pub fn parse_css_color_to_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rgb) = Rgb::from_hex(trimmed) {
        return Some(rgb.hex());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            return Some(Rgb { r, g, b }.hex());
        }
    }
    None
}

fn resolve_xml_wallpaper(xml_path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(xml_path).ok()?;
    let doc = roxmltree::Document::parse(&text).ok()?;
    for tag in ["file", "to", "from"] {
        for node in doc.descendants().filter(|n| n.has_tag_name(tag)) {
            if let Some(val) = node.text().map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(p) = parse_wallpaper_uri(val) {
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

pub fn resolve_wallpaper_source(mode: &str) -> WallpaperSource {
    let options = gsettings_get_string(BACKGROUND_SCHEMA, "picture-options")
        .unwrap_or_else(|| "zoom".to_string());
    let primary_hex = gsettings_get_string(BACKGROUND_SCHEMA, "primary-color")
        .and_then(|v| parse_css_color_to_hex(&v))
        .unwrap_or_else(|| MATUGEN_FALLBACK_HEX.to_string());

    if options == "none" {
        return WallpaperSource::SolidColor { hex: primary_hex };
    }

    let uri_key = if mode == "dark" {
        "picture-uri-dark"
    } else {
        "picture-uri"
    };
    let fallback_key = if mode == "dark" {
        "picture-uri"
    } else {
        "picture-uri-dark"
    };

    for key in [uri_key, fallback_key] {
        let Some(raw_uri) = gsettings_get_string(BACKGROUND_SCHEMA, key) else {
            continue;
        };
        let Some(mut path) = parse_wallpaper_uri(&raw_uri) else {
            continue;
        };
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
        {
            if let Some(resolved) = resolve_xml_wallpaper(&path) {
                path = resolved;
            } else {
                continue;
            }
        }
        if path.is_file() {
            return WallpaperSource::Image {
                path,
                uri: raw_uri,
            };
        }
    }

    WallpaperSource::SolidColor { hex: primary_hex }
}

fn scaled_dimensions(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1, 1);
    }
    if w <= max_dim && h <= max_dim {
        return (w, h);
    }
    if w >= h {
        let nh = ((h as u64 * max_dim as u64) / w as u64).max(1) as u32;
        (max_dim, nh)
    } else {
        let nw = ((w as u64 * max_dim as u64) / h as u64).max(1) as u32;
        (nw, max_dim)
    }
}

fn save_dynamic_image_downscaled(img: DynamicImage, dst_png: &Path) -> Result<(), String> {
    let (w, h) = img.dimensions();
    let (nw, nh) = scaled_dimensions(w, h, MATUGEN_SAMPLE_MAX_DIM);
    let resized = if (nw, nh) != (w, h) {
        img.resize_exact(nw, nh, FilterType::Triangle)
    } else {
        img
    };
    resized
        .to_rgba8()
        .save_with_format(dst_png, ImageFormat::Png)
        .map_err(|e| format!("save PNG {}: {e}", dst_png.display()))
}

fn render_svg_to_png(src: &Path, dst_png: &Path) -> Result<(), String> {
    let data = fs::read(src).map_err(|e| format!("read svg {}: {e}", src.display()))?;
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(&data, &opt).map_err(|e| format!("parse svg: {e}"))?;
    let size = tree.size();
    let sw = size.width().max(1.0);
    let sh = size.height().max(1.0);
    let (tw, th) = scaled_dimensions(sw.ceil() as u32, sh.ceil() as u32, MATUGEN_SAMPLE_MAX_DIM);
    let mut pixmap =
        tiny_skia::Pixmap::new(tw, th).ok_or_else(|| "pixmap alloc failed".to_string())?;
    let sx = tw as f32 / sw;
    let sy = th as f32 / sh;
    resvg::render(&tree, tiny_skia::Transform::from_scale(sx, sy), &mut pixmap.as_mut());
    pixmap
        .save_png(dst_png)
        .map_err(|e| format!("save svg png: {e}"))
}

fn render_via_ffmpeg(src: &Path, dst_png: &Path) -> Result<(), String> {
    let filter = format!(
        "scale='min({MATUGEN_SAMPLE_MAX_DIM},iw)':'min({MATUGEN_SAMPLE_MAX_DIM},ih)':force_original_aspect_ratio=decrease"
    );
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-i"])
        .arg(src)
        .args(["-vf", &filter, "-frames:v", "1", "-y"])
        .arg(dst_png)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    Ok(())
}

fn prepare_matugen_sample_png(src: &Path, dst_png: &Path) -> Result<(), String> {
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        return render_svg_to_png(src, dst_png);
    }
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico"
    ) {
        if let Ok(img) = image::open(src) {
            if save_dynamic_image_downscaled(img, dst_png).is_ok() {
                return Ok(());
            }
        }
    }
    render_via_ffmpeg(src, dst_png)
}

fn req_token(colors: &serde_json::Map<String, Value>, name: &str, mode: &str) -> Result<String, AccentError> {
    let hex = colors
        .get(name)
        .and_then(|v| v.get(mode))
        .and_then(|v| v.get("color"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            colors
                .get(name)
                .and_then(|v| v.get("default"))
                .and_then(|v| v.get("color"))
                .and_then(|v| v.as_str())
        })
        .ok_or_else(|| AccentError(format!("matugen JSON missing colors.{name}.{mode}.color")))?;
    let Some(rgb) = Rgb::from_hex(hex) else {
        return Err(AccentError(format!("matugen invalid hex {hex:?} for {name}")));
    };
    Ok(rgb.hex())
}

fn build_mode_tokens(colors: &serde_json::Map<String, Value>, mode: &str) -> Result<MatugenModeTokens, AccentError> {
    let get = |name: &str| req_token(colors, name, mode);
    Ok(MatugenModeTokens {
        primary: get("primary")?,
        on_primary: get("on_primary")?,
        primary_container: get("primary_container")?,
        on_primary_container: get("on_primary_container")?,
        secondary: get("secondary")?,
        on_secondary: get("on_secondary")?,
        secondary_container: get("secondary_container")?,
        on_secondary_container: get("on_secondary_container")?,
        tertiary: get("tertiary")?,
        on_tertiary: get("on_tertiary")?,
        tertiary_container: get("tertiary_container")?,
        on_tertiary_container: get("on_tertiary_container")?,
        error: get("error")?,
        on_error: get("on_error")?,
        error_container: get("error_container")?,
        on_error_container: get("on_error_container")?,
        background: get("background")?,
        on_background: get("on_background")?,
        surface: get("surface")?,
        surface_dim: get("surface_dim")?,
        surface_bright: get("surface_bright")?,
        surface_container_lowest: get("surface_container_lowest")?,
        surface_container_low: get("surface_container_low")?,
        surface_container: get("surface_container")?,
        surface_container_high: get("surface_container_high")?,
        surface_container_highest: get("surface_container_highest")?,
        on_surface: get("on_surface")?,
        on_surface_variant: get("on_surface_variant")?,
        outline: get("outline")?,
        outline_variant: get("outline_variant")?,
        inverse_surface: get("inverse_surface")?,
        inverse_on_surface: get("inverse_on_surface")?,
        inverse_primary: get("inverse_primary")?,
        source_color: get("source_color")?,
    })
}

pub fn parse_matugen_json(raw: &str) -> Result<MatugenExtraction, AccentError> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| AccentError(format!("matugen JSON parse: {e}")))?;
    let colors = root
        .get("colors")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AccentError("matugen JSON missing colors object".to_string()))?;
    for &t in TOKEN_NAMES {
        if !colors.contains_key(t) {
            return Err(AccentError(format!("matugen JSON missing token {t}")));
        }
    }
    let light = build_mode_tokens(colors, "light")?;
    let dark = build_mode_tokens(colors, "dark")?;

    let mut base16_light = BTreeMap::new();
    let mut base16_dark = BTreeMap::new();
    if let Some(b16) = root.get("base16").and_then(|v| v.as_object()) {
        for (k, v) in b16 {
            if let Some(hex) = v.get("light").and_then(|m| m.get("color")).and_then(|c| c.as_str()) {
                if let Some(rgb) = Rgb::from_hex(hex) {
                    base16_light.insert(k.clone(), rgb.hex());
                }
            }
            if let Some(hex) = v.get("dark").and_then(|m| m.get("color")).and_then(|c| c.as_str()) {
                if let Some(rgb) = Rgb::from_hex(hex) {
                    base16_dark.insert(k.clone(), rgb.hex());
                }
            }
        }
    }

    Ok(MatugenExtraction {
        source_color: dark.source_color.clone(),
        light,
        dark,
        base16_light,
        base16_dark,
    })
}

fn run_matugen_cmd(args: &[String]) -> Result<MatugenExtraction, AccentError> {
    let out = Command::new("matugen")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| AccentError(format!("matugen spawn failed: {e}")))?;
    if !out.status.success() {
        return Err(AccentError(format!(
            "matugen exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_matugen_json(&stdout)
}

fn extract_with_cache(source: &WallpaperSource, mode: &str) -> Result<MatugenExtraction, AccentError> {
    let st_home = state_home();
    let cache_path = ringo_common::state::appearance_state_dir(&st_home)
        .join(ringo_common::state::MATUGEN_CACHE_FILE);
    let mut cache: CacheFile = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if cache.version != 1 {
        cache.version = 1;
        cache.entries.clear();
    }

    let (source_kind, source_key, mtime_ns, size) = match source {
        WallpaperSource::Image { path, .. } => {
            let meta = fs::metadata(path)
                .map_err(|e| AccentError(format!("wallpaper stat {}: {e}", path.display())))?;
            let mtime = meta.mtime() * 1_000_000_000 + meta.mtime_nsec();
            (
                "image".to_string(),
                path.to_string_lossy().into_owned(),
                mtime,
                meta.len(),
            )
        }
        WallpaperSource::SolidColor { hex } => {
            ("color".to_string(), hex.clone(), 0i64, 0u64)
        }
    };

    let cache_id = format!("{source_kind}:{source_key}:{mode}");
    if let Some(hit) = cache.entries.get(&cache_id) {
        if hit.source_kind == source_kind
            && hit.source_key == source_key
            && hit.mtime_ns == mtime_ns
            && hit.size == size
            && hit.scheme_type == "scheme-tonal-spot"
        {
            return Ok(hit.extraction.clone());
        }
    }

    let extraction = match source {
        WallpaperSource::Image { path, .. } => {
            let tmp_dir = ringo_common::state::appearance_state_dir(&st_home);
            fs::create_dir_all(&tmp_dir)
                .map_err(|e| AccentError(format!("cache dir: {e}")))?;
            let sample_png = tmp_dir.join(format!(".matugen-sample-{}.png", std::process::id()));
            let prep_res = prepare_matugen_sample_png(path, &sample_png);
            let run_res = match prep_res {
                Ok(()) => {
                    let args = vec![
                        "image".to_string(),
                        sample_png.to_string_lossy().into_owned(),
                        "--mode".to_string(),
                        mode.to_string(),
                        "--type".to_string(),
                        "scheme-tonal-spot".to_string(),
                        "--source-color-index".to_string(),
                        "0".to_string(),
                        "--fallback-color".to_string(),
                        MATUGEN_FALLBACK_HEX.to_string(),
                        "--dry-run".to_string(),
                        "--quiet".to_string(),
                        "--json".to_string(),
                        "hex".to_string(),
                    ];
                    run_matugen_cmd(&args)
                }
                Err(e) => {
                    log_msg(&format!("matugen: sample prep fallback ({}): {e}", path.display()));
                    let args = vec![
                        "color".to_string(),
                        "hex".to_string(),
                        MATUGEN_FALLBACK_HEX.to_string(),
                        "--mode".to_string(),
                        mode.to_string(),
                        "--type".to_string(),
                        "scheme-tonal-spot".to_string(),
                        "--dry-run".to_string(),
                        "--quiet".to_string(),
                        "--json".to_string(),
                        "hex".to_string(),
                    ];
                    run_matugen_cmd(&args)
                }
            };
            let _ = fs::remove_file(&sample_png);
            run_res?
        }
        WallpaperSource::SolidColor { hex } => {
            let args = vec![
                "color".to_string(),
                "hex".to_string(),
                hex.clone(),
                "--mode".to_string(),
                mode.to_string(),
                "--type".to_string(),
                "scheme-tonal-spot".to_string(),
                "--dry-run".to_string(),
                "--quiet".to_string(),
                "--json".to_string(),
                "hex".to_string(),
            ];
            run_matugen_cmd(&args)?
        }
    };

    if cache.entries.len() > 256 {
        cache.entries.clear();
    }
    cache.entries.insert(
        cache_id,
        CacheEntry {
            source_kind,
            source_key,
            mtime_ns,
            size,
            scheme_type: "scheme-tonal-spot".to_string(),
            extraction: extraction.clone(),
        },
    );
    if let Ok(json_text) = serde_json::to_string_pretty(&cache) {
        let _ = atomic_text(&cache_path, &(json_text + "\n"), &st_home);
    }

    Ok(extraction)
}

pub fn palette_hash(extraction: &MatugenExtraction) -> String {
    let serialized = serde_json::to_string(extraction).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    digest[..8].to_string()
}

fn accent_rgb(tokens: &MatugenModeTokens, mode: &str) -> (Rgb, Rgb, Rgb) {
    let primary = Rgb::from_hex(&tokens.primary).unwrap_or(Rgb { r: 0x35, g: 0x84, b: 0xe4 });
    let on_primary = Rgb::from_hex(&tokens.on_primary).unwrap_or(if mode == "light" {
        Rgb { r: 255, g: 255, b: 255 }
    } else {
        Rgb { r: 0x1c, g: 0x1c, b: 0x1e }
    });
    let readable = if mode == "light" {
        primary.mix_black(0.18)
    } else {
        primary.mix_white(0.18)
    };
    (primary, on_primary, readable)
}

fn ensure_contrast(fg: Rgb, bg: Rgb, min_ratio: f64, prefer_light: bool) -> Rgb {
    if fg.contrast_ratio(bg) >= min_ratio {
        return fg;
    }
    let target = if prefer_light {
        Rgb { r: 255, g: 255, b: 255 }
    } else {
        Rgb { r: 0x1c, g: 0x1c, b: 0x1e }
    };
    for step in 1..=20 {
        let cand = fg.blend(target, step as f64 / 20.0);
        if cand.contrast_ratio(bg) >= min_ratio {
            return cand;
        }
    }
    target
}

pub fn build_gtk4_matugen_css(extraction: &MatugenExtraction) -> String {
    let l = &extraction.light;
    let d = &extraction.dark;

    let render_block = |t: &MatugenModeTokens, mode: &str, indent: &str| -> String {
        let (p, on_p, ra) = accent_rgb(t, mode);
        let surf = Rgb::from_hex(&t.surface).unwrap();
        let on_surf = Rgb::from_hex(&t.on_surface).unwrap();
        let on_surf_v = Rgb::from_hex(&t.on_surface_variant).unwrap();
        let surf_lowest = Rgb::from_hex(&t.surface_container_lowest).unwrap();
        let surf_low = Rgb::from_hex(&t.surface_container_low).unwrap();
        let surf_cont = Rgb::from_hex(&t.surface_container).unwrap();
        let surf_high = Rgb::from_hex(&t.surface_container_high).unwrap();
        let outline_v = Rgb::from_hex(&t.outline_variant).unwrap();
        let err = Rgb::from_hex(&t.error).unwrap();
        let on_err = Rgb::from_hex(&t.on_error).unwrap();
        let on_p_safe = ensure_contrast(on_p, p, 4.5, on_p.luminance() > 0.5);

        let chrome_bg = surf_low.rgba_css(if mode == "light" { 0.84 } else { 0.72 });
        let chrome_backdrop = surf_cont.rgba_css(if mode == "light" { 0.92 } else { 0.80 });
        let sidebar_bg = surf_low.rgba_css(if mode == "light" { 0.92 } else { 0.66 });
        let sidebar_backdrop = surf_cont.rgba_css(if mode == "light" { 0.95 } else { 0.76 });
        let sec_sidebar_bg = surf.rgba_css(if mode == "light" { 0.92 } else { 0.70 });
        let sec_sidebar_backdrop = surf_cont.rgba_css(if mode == "light" { 0.95 } else { 0.78 });
        let card_bg = if mode == "light" {
            surf_high.rgba_css(0.55)
        } else {
            surf_high.rgba_css(0.48)
        };
        let dialog_bg = surf_cont.rgba_css(if mode == "light" { 0.96 } else { 0.90 });
        let edge_col = outline_v.rgba_css(if mode == "light" { 0.45 } else { 0.35 });
        let edge_soft = outline_v.rgba_css(if mode == "light" { 0.25 } else { 0.22 });
        let sheen_top = if mode == "light" {
            p.mix_white(0.14).hex()
        } else {
            p.mix_white(0.16).hex()
        };
        let sheen_bottom = if mode == "light" {
            p.hex()
        } else {
            p.mix_black(0.12).hex()
        };

        format!(
            "{indent}@define-color accent_bg_color {};\n\
{indent}@define-color accent_fg_color {};\n\
{indent}@define-color accent_color {};\n\
{indent}@define-color link_color {};\n\
{indent}@define-color theme_selected_bg_color {};\n\
{indent}@define-color theme_selected_fg_color {};\n\
{indent}@define-color window_bg_color {};\n\
{indent}@define-color window_fg_color {};\n\
{indent}@define-color view_bg_color {};\n\
{indent}@define-color view_fg_color {};\n\
{indent}@define-color headerbar_bg_color {chrome_bg};\n\
{indent}@define-color headerbar_fg_color {};\n\
{indent}@define-color headerbar_backdrop_color {chrome_backdrop};\n\
{indent}@define-color sidebar_bg_color {sidebar_bg};\n\
{indent}@define-color sidebar_fg_color {};\n\
{indent}@define-color sidebar_backdrop_color {sidebar_backdrop};\n\
{indent}@define-color secondary_sidebar_bg_color {sec_sidebar_bg};\n\
{indent}@define-color secondary_sidebar_fg_color {};\n\
{indent}@define-color secondary_sidebar_backdrop_color {sec_sidebar_backdrop};\n\
{indent}@define-color card_bg_color {card_bg};\n\
{indent}@define-color card_fg_color {};\n\
{indent}@define-color dialog_bg_color {dialog_bg};\n\
{indent}@define-color dialog_fg_color {};\n\
{indent}@define-color popover_bg_color {dialog_bg};\n\
{indent}@define-color popover_fg_color {};\n\
{indent}@define-color destructive_bg_color {};\n\
{indent}@define-color destructive_fg_color {};\n\
{indent}@define-color error_bg_color {};\n\
{indent}@define-color error_fg_color {};\n\
{indent}@define-color liquid_window {};\n\
{indent}@define-color liquid_view {};\n\
{indent}@define-color liquid_chrome {chrome_bg};\n\
{indent}@define-color liquid_chrome_backdrop {chrome_backdrop};\n\
{indent}@define-color liquid_sidebar {sidebar_bg};\n\
{indent}@define-color liquid_sidebar_backdrop {sidebar_backdrop};\n\
{indent}@define-color liquid_floating {dialog_bg};\n\
{indent}@define-color liquid_floating_arrow {dialog_bg};\n\
{indent}@define-color liquid_card {card_bg};\n\
{indent}@define-color liquid_fg {};\n\
{indent}@define-color liquid_settings_fg {};\n\
{indent}@define-color liquid_settings_dim {};\n\
{indent}@define-color liquid_edge {edge_col};\n\
{indent}@define-color liquid_edge_soft {edge_soft};\n\
{indent}@define-color liquid_row_separator {edge_soft};\n\
{indent}@define-color liquid_accent {};\n\
{indent}@define-color liquid_accent_sheen_top {sheen_top};\n\
{indent}@define-color liquid_accent_sheen_bottom {sheen_bottom};\n\
{indent}@define-color liquid_accent_glow {};\n\
{indent}@define-color liquid_focus_edge {};\n\
{indent}@define-color liquid_focus_ring {};\n\
{indent}:root {{\n\
{indent}  --accent-bg-color: {};\n\
{indent}  --accent-fg-color: {};\n\
{indent}  --accent-color: {};\n\
{indent}  --macos-selection-bg-color: {};\n\
{indent}  --macos-selection-fg-color: {};\n\
{indent}  --window-bg-color: {};\n\
{indent}  --window-fg-color: {};\n\
{indent}  --view-bg-color: {};\n\
{indent}  --view-fg-color: {};\n\
{indent}  --headerbar-bg-color: {chrome_bg};\n\
{indent}  --headerbar-fg-color: {};\n\
{indent}  --headerbar-backdrop-color: {chrome_backdrop};\n\
{indent}  --sidebar-bg-color: {sidebar_bg};\n\
{indent}  --sidebar-fg-color: {};\n\
{indent}  --sidebar-backdrop-color: {sidebar_backdrop};\n\
{indent}  --secondary-sidebar-bg-color: {sec_sidebar_bg};\n\
{indent}  --secondary-sidebar-fg-color: {};\n\
{indent}  --secondary-sidebar-backdrop-color: {sec_sidebar_backdrop};\n\
{indent}  --card-bg-color: {card_bg};\n\
{indent}  --card-fg-color: {};\n\
{indent}  --dialog-bg-color: {dialog_bg};\n\
{indent}  --dialog-fg-color: {};\n\
{indent}  --popover-bg-color: {dialog_bg};\n\
{indent}  --popover-fg-color: {};\n\
{indent}  --border-color: {edge_col};\n\
{indent}  --destructive-bg-color: {};\n\
{indent}  --destructive-fg-color: {};\n\
{indent}  --error-bg-color: {};\n\
{indent}  --error-fg-color: {};\n\
{indent}}}\n",
            p.hex(),
            on_p_safe.hex(),
            ra.hex(),
            ra.hex(),
            p.hex(),
            on_p_safe.hex(),
            surf.hex(),
            on_surf.hex(),
            surf_lowest.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            err.hex(),
            on_err.hex(),
            err.hex(),
            on_err.hex(),
            surf.hex(),
            surf_lowest.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf_v.hex(),
            p.hex(),
            p.rgba_css(0.24),
            p.rgba_css(if mode == "light" { 0.72 } else { 0.90 }),
            p.rgba_css(if mode == "light" { 0.45 } else { 0.22 }),
            // :root
            p.hex(),
            on_p_safe.hex(),
            ra.hex(),
            p.hex(),
            on_p_safe.hex(),
            surf.hex(),
            on_surf.hex(),
            surf_lowest.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            on_surf.hex(),
            err.hex(),
            on_err.hex(),
            err.hex(),
            on_err.hex(),
        )
    };

    format!(
        "/* Generated by ringo-appearance-apply (Matugen dynamic palette; managed). */\n\
@media (prefers-color-scheme: light) {{\n{}}}\n\
@media (prefers-color-scheme: dark) {{\n{}}}\n",
        render_block(l, "light", "  "),
        render_block(d, "dark", "  "),
    )
}

pub fn build_generic_matugen_css(extraction: &MatugenExtraction) -> String {
    let emit_vars = |t: &MatugenModeTokens, indent: &str| -> String {
        let pairs = [
            ("primary", &t.primary),
            ("on-primary", &t.on_primary),
            ("primary-container", &t.primary_container),
            ("on-primary-container", &t.on_primary_container),
            ("secondary", &t.secondary),
            ("on-secondary", &t.on_secondary),
            ("secondary-container", &t.secondary_container),
            ("on-secondary-container", &t.on_secondary_container),
            ("tertiary", &t.tertiary),
            ("on-tertiary", &t.on_tertiary),
            ("tertiary-container", &t.tertiary_container),
            ("on-tertiary-container", &t.on_tertiary_container),
            ("error", &t.error),
            ("on-error", &t.on_error),
            ("background", &t.background),
            ("on-background", &t.on_background),
            ("surface", &t.surface),
            ("surface-dim", &t.surface_dim),
            ("surface-bright", &t.surface_bright),
            ("surface-container-lowest", &t.surface_container_lowest),
            ("surface-container-low", &t.surface_container_low),
            ("surface-container", &t.surface_container),
            ("surface-container-high", &t.surface_container_high),
            ("surface-container-highest", &t.surface_container_highest),
            ("on-surface", &t.on_surface),
            ("on-surface-variant", &t.on_surface_variant),
            ("outline", &t.outline),
            ("outline-variant", &t.outline_variant),
            ("inverse-surface", &t.inverse_surface),
            ("inverse-on-surface", &t.inverse_on_surface),
            ("inverse-primary", &t.inverse_primary),
            ("source-color", &t.source_color),
        ];
        let mut s = format!("{indent}:root {{\n");
        for (k, v) in pairs {
            s.push_str(&format!("{indent}  --matugen-{k}: {v};\n"));
        }
        s.push_str(&format!("{indent}}}\n"));
        s
    };

    format!(
        "/* Generated by ringo-appearance-apply (Matugen Material You CSS variables). */\n\
{}\n@media (prefers-color-scheme: dark) {{\n{}}}\n",
        emit_vars(&extraction.light, ""),
        emit_vars(&extraction.dark, "  ")
    )
}

fn write_file_nofsync(path: &Path, data: &[u8]) -> Result<(), AccentError> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!("symlink at {}", path.display())));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| AccentError(e.to_string()))?;
    }
    fs::write(path, data).map_err(|e| AccentError(format!("write {}: {e}", path.display())))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))
        .map_err(|e| AccentError(format!("chmod {}: {e}", path.display())))?;
    Ok(())
}

fn write_text_fast_atomic(target: &Path, text: &str, trusted: &Path) -> Result<bool, AccentError> {
    safe_under_trusted(target, trusted)?;
    if fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!(
            "state file is symlink: {}",
            target.display()
        )));
    }
    let data = text.as_bytes();
    if target.is_file() {
        if let Ok(existing) = fs::read(target) {
            if existing == data {
                return Ok(false);
            }
        }
    }
    let parent = target
        .parent()
        .ok_or_else(|| AccentError("target missing parent".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| AccentError(format!("fast_atomic failed: {e}")))?;

    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut created = None;
    for attempt in 0..64u32 {
        let p = parent.join(format!(".matugen-fast-{pid}.{nonce}.{attempt}"));
        match OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
        {
            Ok(f) => {
                created = Some((f, p));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AccentError(format!("fast_atomic failed: {e}"))),
        }
    }
    let (mut f, tmp_p) = created.ok_or_else(|| AccentError("could not allocate temp file".to_string()))?;
    let write_res = (|| -> Result<(), String> {
        f.write_all(data).map_err(|e| e.to_string())?;
        drop(f);
        fs::set_permissions(&tmp_p, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
        fs::rename(&tmp_p, target).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_p);
        return Err(AccentError(format!("fast_atomic failed: {e}")));
    }
    Ok(true)
}

fn clone_dir_recursive_hardlink_or_copy(src: &Path, dst: &Path) -> Result<(), AccentError> {
    fs::create_dir_all(dst).map_err(|e| AccentError(e.to_string()))?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))
        .map_err(|e| AccentError(e.to_string()))?;
    for entry in fs::read_dir(src).map_err(|e| AccentError(e.to_string()))? {
        let entry = entry.map_err(|e| AccentError(e.to_string()))?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&sp).map_err(|e| AccentError(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(AccentError(format!("symlink in cloned source: {}", sp.display())));
        }
        if meta.is_dir() {
            clone_dir_recursive_hardlink_or_copy(&sp, &dp)?;
        } else {
            if fs::hard_link(&sp, &dp).is_err() {
                fs::copy(&sp, &dp).map_err(|e| AccentError(e.to_string()))?;
                fs::set_permissions(&dp, fs::Permissions::from_mode(0o644))
                    .map_err(|e| AccentError(e.to_string()))?;
            }
        }
    }
    Ok(())
}

fn clone_dir_hardlink_or_copy(
    src: &Path,
    target: &Path,
    trusted: &Path,
    expected_src: &str,
) -> Result<bool, AccentError> {
    if !src.is_dir() {
        return Err(AccentError(format!("clone source missing: {}", src.display())));
    }
    safe_under_trusted(target, trusted)?;
    if let Ok(meta) = fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(AccentError(format!("target is symlink: {}", target.display())));
        }
        if !meta.is_dir() {
            return Err(AccentError(format!(
                "target exists but not directory: {}",
                target.display()
            )));
        }
        match read_marker(&target.join(MARKER_NAME))? {
            Some(existing) if existing.source == expected_src => return Ok(false),
            Some(_) => {}
            None => {
                return Err(AccentError(format!(
                    "unowned target directory, refusing overwrite: {}",
                    target.display()
                )));
            }
        }
    }

    let parent = target
        .parent()
        .ok_or_else(|| AccentError("target missing parent".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| AccentError(e.to_string()))?;

    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut staging = None;
    for attempt in 0..64u32 {
        let p = parent.join(format!(".matugen-staging-{pid}.{nonce}.{attempt}"));
        match fs::create_dir(&p) {
            Ok(()) => {
                staging = Some(p);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(AccentError(e.to_string())),
        }
    }
    let staging = staging.ok_or_else(|| AccentError("could not allocate staging directory".to_string()))?;

    let mut backup: Option<PathBuf> = None;
    let res = (|| -> Result<(), AccentError> {
        clone_dir_recursive_hardlink_or_copy(src, &staging)?;
        if target.exists() {
            let bak = PathBuf::from(format!("{}.matugen-backup-{pid}", target.display()));
            fs::rename(target, &bak).map_err(|e| AccentError(e.to_string()))?;
            backup = Some(bak);
        }
        if let Err(e) = fs::rename(&staging, target) {
            if let Some(ref bak) = backup {
                if bak.exists() && !target.exists() {
                    let _ = fs::rename(bak, target);
                }
                backup = None;
            }
            return Err(AccentError(e.to_string()));
        }
        Ok(())
    })();

    if res.is_err() && staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    if let Some(bak) = backup {
        if bak.exists() {
            let _ = fs::remove_dir_all(&bak);
        }
    }
    res.map(|()| true)
}

fn clear_gtk4_matugen_css_in_roots(roots: &[(PathBuf, PathBuf, bool)], result: &mut ApplyResult) {
    let empty_css = "/* Matugen dynamic palette inactive (fixed accent selected). */\n";
    for (cfg_root, _, is_host) in roots {
        let target = cfg_root.join("gtk-4.0").join("matugen-colors.css");
        if target.is_file() && !fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
            let write_res = if *is_host {
                atomic_text(&target, empty_css, cfg_root)
            } else {
                write_text_fast_atomic(&target, empty_css, cfg_root)
            };
            match write_res {
                Ok(true) => {
                    result.changed.push(target);
                    result.kinds.insert("gtk");
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("matugen gtk4 clear {}: {e}", target.display()));
                    result.problems += 1;
                }
            }
        }
    }
}

fn write_matugen_gtk_theme(
    asset_root: &Path,
    manifest: &Manifest,
    closest_native: &str,
    mode: &str,
    tokens: &MatugenModeTokens,
    theme_name: &str,
    data_root: &Path,
    result: &mut ApplyResult,
) -> Result<(), AccentError> {
    let base_entry = manifest.entry(closest_native, mode)?;
    let target = data_root.join("themes").join(theme_name);
    let source_rel = format!("matugen/{theme_name}");
    let expected_src = {
        let resolved = fs::canonicalize(asset_root)
            .map_err(|e| AccentError(format!("cannot resolve root: {e}")))?;
        format!("{}::{source_rel}", resolved.display())
    };
    let mk = target.join(MARKER_NAME);
    if target.is_dir() {
        if let Some(existing) = read_marker(&mk)? {
            if existing.source == expected_src {
                return Ok(());
            }
        }
    }

    // Install from closest static GTK theme tree, then patch CSS/index.theme/gtk2rc.
    let _ = install_tree(asset_root, &base_entry.gtk_source, &target, data_root)?;
    let (fill, on_p, ra) = accent_rgb(tokens, mode);
    let fg = ensure_contrast(on_p, fill, 4.5, on_p.luminance() > 0.5);
    let surf = Rgb::from_hex(&tokens.surface).unwrap();
    let surf_lowest = Rgb::from_hex(&tokens.surface_container_lowest).unwrap();
    let surf_low = Rgb::from_hex(&tokens.surface_container_low).unwrap();
    let surf_cont = Rgb::from_hex(&tokens.surface_container).unwrap();
    let on_surf = Rgb::from_hex(&tokens.on_surface).unwrap();
    let on_surf_v = Rgb::from_hex(&tokens.on_surface_variant).unwrap();
    let outline_v = Rgb::from_hex(&tokens.outline_variant).unwrap();
    let target_hsv = rgb_to_hsv(fill.r, fill.g, fill.b);

    let idx_path = target.join("index.theme");
    if idx_path.is_file() {
        if let Ok(mut ini) = read_ini(&idx_path) {
            ini.set(Some("Desktop Entry"), "Name", theme_name);
            ini.set(Some("X-GNOME-Metatheme"), "GtkTheme", theme_name);
            let txt = String::from_utf8_lossy(&ini.to_bytes()).into_owned();
            write_file_nofsync(&idx_path, txt.as_bytes())?;
        }
    }

    let gtk3_css = target.join("gtk-3.0").join("gtk.css");
    if gtk3_css.is_file() {
        let orig = fs::read_to_string(&gtk3_css).unwrap_or_default();
        let recolored = recolor_blue_colors_in_text(&orig, target_hsv, mode);
        let fill_hex = fill.hex();
        let fg_hex = fg.hex();
        let ra_hex = ra.hex();
        let sheen_top = if mode == "light" {
            fill.mix_white(0.12).hex()
        } else {
            fill.hex()
        };
        let sheen_bottom = if mode == "light" {
            fill.hex()
        } else {
            fill.mix_black(0.10).hex()
        };
        let override_block = format!(
            "\n/* Matugen dynamic palette override ({theme_name}) */\n\
@define-color theme_bg_color {};\n\
@define-color theme_base_color {};\n\
@define-color theme_fg_color {};\n\
@define-color theme_text_color {};\n\
@define-color theme_selected_bg_color {fill_hex};\n\
@define-color theme_selected_fg_color {fg_hex};\n\
@define-color selected_bg_color {fill_hex};\n\
@define-color selected_fg_color {fg_hex};\n\
@define-color accent_bg_color {fill_hex};\n\
@define-color accent_fg_color {fg_hex};\n\
@define-color accent_color {ra_hex};\n\
@define-color link_color {ra_hex};\n\
@define-color liquid_window {};\n\
@define-color liquid_view {};\n\
@define-color liquid_chrome {};\n\
@define-color liquid_chrome_backdrop {};\n\
@define-color liquid_sidebar {};\n\
@define-color liquid_floating {};\n\
@define-color liquid_fg {};\n\
@define-color liquid_settings_fg {};\n\
@define-color liquid_settings_dim {};\n\
@define-color liquid_edge {};\n\
@define-color liquid_accent {fill_hex};\n\
@define-color liquid_selected {fill_hex};\n\
@define-color liquid_view_selected {fill_hex};\n\
@define-color liquid_button_checked {fill_hex};\n\
@define-color liquid_button_flat_checked {fill_hex};\n\
@define-color liquid_suggested_hover {fill_hex};\n\
@define-color liquid_suggested_active {fill_hex};\n\
@define-color liquid_accent_fg {fg_hex};\n\
@define-color liquid_focus_edge {};\n\
@define-color liquid_focus_inset {};\n\
@define-color liquid_focus_ring {};\n\
@define-color liquid_accent_sheen_top {sheen_top};\n\
@define-color liquid_accent_sheen_bottom {sheen_bottom};\n\
@define-color liquid_accent_glow {};\n\
@define-color liquid_switch_on_top {sheen_top};\n\
@define-color liquid_switch_on_glow {};\n",
            surf.hex(),
            surf_lowest.hex(),
            on_surf.hex(),
            on_surf.hex(),
            surf.hex(),
            surf_lowest.hex(),
            surf_low.rgba_css(if mode == "light" { 0.84 } else { 0.72 }),
            surf_cont.rgba_css(if mode == "light" { 0.92 } else { 0.80 }),
            surf_low.rgba_css(if mode == "light" { 0.92 } else { 0.66 }),
            surf_cont.rgba_css(if mode == "light" { 0.96 } else { 0.90 }),
            on_surf.rgba_css(0.92),
            on_surf.hex(),
            on_surf_v.hex(),
            outline_v.rgba_css(if mode == "light" { 0.45 } else { 0.35 }),
            ra.rgba_css(if mode == "light" { 0.70 } else { 0.92 }),
            ra.rgba_css(if mode == "light" { 0.35 } else { 0.70 }),
            fill.rgba_css(if mode == "light" { 0.50 } else { 0.18 }),
            fill.rgba_css(0.22),
            fill.rgba_css(0.18),
        );
        let full = format!("{recolored}{override_block}");
        write_file_nofsync(&gtk3_css, full.as_bytes())?;
        write_file_nofsync(&target.join("gtk-3.0").join("gtk-dark.css"), full.as_bytes())?;
    }

    let gtk4_css = target.join("gtk-4.0").join("gtk.css");
    if gtk4_css.is_file() {
        let orig = fs::read_to_string(&gtk4_css).unwrap_or_default();
        let recolored = recolor_blue_colors_in_text(&orig, target_hsv, mode);
        let fill_hex = fill.hex();
        let fg_hex = fg.hex();
        let ra_hex = ra.hex();
        let extra = format!(
            "\n/* Matugen dynamic palette override ({theme_name}) */\n\
@define-color accent_bg_color {fill_hex};\n\
@define-color accent_fg_color {fg_hex};\n\
@define-color accent_color {ra_hex};\n\
@define-color link_color {ra_hex};\n\
@define-color theme_selected_bg_color {fill_hex};\n\
@define-color theme_selected_fg_color {fg_hex};\n\
:root {{ --accent-bg-color: {fill_hex}; --accent-fg-color: {fg_hex}; --accent-color: {ra_hex}; }}\n"
        );
        let full = format!("{recolored}{extra}");
        write_file_nofsync(&gtk4_css, full.as_bytes())?;
        write_file_nofsync(&target.join("gtk-4.0").join("gtk-dark.css"), full.as_bytes())?;
    }

    let gtk2rc = target.join("gtk-2.0").join("gtkrc");
    if gtk2rc.is_file() {
        let mut txt = fs::read_to_string(&gtk2rc).unwrap_or_default();
        let fill_hex = fill.hex();
        let fg_hex = fg.hex();
        let ra_hex = ra.hex();
        for (key, val) in [
            ("selected_bg_color:", &fill_hex),
            ("selected_fg_color:", &fg_hex),
            ("link_color:", &ra_hex),
        ] {
            let mut updated = String::with_capacity(txt.len());
            for line in txt.split_inclusive('\n') {
                if let Some(pos) = line.find(key) {
                    if let Some(hash_pos) = line[pos..].find('#') {
                        let start = pos + hash_pos;
                        let end = line[start + 1..]
                            .find(|c: char| !c.is_ascii_hexdigit())
                            .map(|n| start + 1 + n)
                            .unwrap_or(line.len());
                        updated.push_str(&line[..start]);
                        updated.push_str(val);
                        updated.push_str(&line[end..]);
                        continue;
                    }
                }
                updated.push_str(line);
            }
            txt = updated;
        }
        write_file_nofsync(&gtk2rc, txt.as_bytes())?;
    }

    // Update ownership marker so repeat calls skip copy/rewrite.
    let marker_payload = serde_json::to_string(&crate::accent_io::MarkerData {
        owner: MATUGEN_OWNER.to_string(),
        version: 1,
        source: expected_src,
    })
    .map_err(|e| AccentError(e.to_string()))?;
    write_file_nofsync(&mk, marker_payload.as_bytes())?;
    result.changed.push(target);
    result.kinds.insert("gtk");
    Ok(())
}

fn write_matugen_icon_theme(
    asset_root: &Path,
    manifest: &Manifest,
    mode: &str,
    tokens: &MatugenModeTokens,
    icon_name: &str,
    data_root: &Path,
    result: &mut ApplyResult,
) -> Result<(), AccentError> {
    let base_entry = manifest.entry("blue", mode)?;
    let target = data_root.join("icons").join(icon_name);
    let source_rel = format!("matugen/{icon_name}");
    let expected_src = {
        let resolved = fs::canonicalize(asset_root)
            .map_err(|e| AccentError(format!("cannot resolve root: {e}")))?;
        format!("{}::{source_rel}", resolved.display())
    };
    let mk = target.join(MARKER_NAME);
    if target.is_dir() {
        if let Some(existing) = read_marker(&mk)? {
            if existing.source == expected_src {
                let _ = refresh_icon_cache(&target, data_root);
                return Ok(());
            }
        }
    }

    let _ = install_tree(asset_root, &base_entry.icon_source, &target, data_root)?;
    let (fill, _, _) = accent_rgb(tokens, mode);
    let base_pal = Rgb::from_hex(&base_entry.background).unwrap_or(Rgb { r: 0x35, g: 0x84, b: 0xe4 });
    let old_fill = base_pal.hex();
    let old_light = base_pal.mix_white(0.22).hex();
    let old_dark = base_pal.mix_black(0.36).hex();
    let old_mid = base_pal.mix_black(0.12).hex();

    let new_fill = fill.hex();
    let new_light = fill.mix_white(0.22).hex();
    let new_dark = fill.mix_black(0.36).hex();
    let new_mid = fill.mix_black(0.12).hex();

    for rel in ["places/scalable", "places@2x/scalable"] {
        let dir = target.join(rel);
        if !dir.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.extension().and_then(|s| s.to_str()) == Some("svg") {
                    if let Ok(txt) = fs::read_to_string(&p) {
                        let replaced = txt
                            .replace(&old_fill, &new_fill)
                            .replace(&old_light, &new_light)
                            .replace(&old_dark, &new_dark)
                            .replace(&old_mid, &new_mid);
                        if replaced != txt {
                            write_file_nofsync(&p, replaced.as_bytes())?;
                        }
                    }
                }
            }
        }
    }

    let idx_path = target.join("index.theme");
    if idx_path.is_file() {
        if let Ok(mut ini) = read_ini(&idx_path) {
            ini.set(Some("Icon Theme"), "Name", icon_name);
            let txt = String::from_utf8_lossy(&ini.to_bytes()).into_owned();
            write_file_nofsync(&idx_path, txt.as_bytes())?;
        }
    }

    if command_in_path("gtk-update-icon-cache") {
        let _ = Command::new("gtk-update-icon-cache")
            .args(["--force", "--ignore-theme-index"])
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let marker_payload = serde_json::to_string(&crate::accent_io::MarkerData {
        owner: MATUGEN_OWNER.to_string(),
        version: 1,
        source: expected_src,
    })
    .map_err(|e| AccentError(e.to_string()))?;
    write_file_nofsync(&mk, marker_payload.as_bytes())?;
    let _ = refresh_icon_cache(&target, data_root);
    result.changed.push(target);
    result.kinds.insert("icons");
    Ok(())
}

fn write_matugen_kvantum_theme(
    asset_root: &Path,
    manifest: &Manifest,
    mode: &str,
    tokens: &MatugenModeTokens,
    kv_name: &str,
    cfg_root: &Path,
    result: &mut ApplyResult,
) -> Result<(), AccentError> {
    let base_entry = manifest.entry("blue", mode)?;
    let target = cfg_root.join("Kvantum").join(kv_name);
    let source_rel = format!("matugen/Kvantum/{kv_name}");
    let expected_src = {
        let resolved = fs::canonicalize(asset_root)
            .map_err(|e| AccentError(format!("cannot resolve root: {e}")))?;
        format!("{}::{source_rel}", resolved.display())
    };
    let mk = target.join(MARKER_NAME);
    if target.is_dir() {
        if let Some(existing) = read_marker(&mk)? {
            if existing.source == expected_src {
                return Ok(());
            }
        }
    }

    let _ = install_tree(asset_root, &base_entry.kvantum_source, &target, cfg_root)?;
    let (fill, on_p, ra) = accent_rgb(tokens, mode);
    let fg = ensure_contrast(on_p, fill, 4.5, on_p.luminance() > 0.5);
    let surf = Rgb::from_hex(&tokens.surface).unwrap();
    let surf_lowest = Rgb::from_hex(&tokens.surface_container_lowest).unwrap();
    let surf_low = Rgb::from_hex(&tokens.surface_container_low).unwrap();
    let surf_cont = Rgb::from_hex(&tokens.surface_container).unwrap();
    let on_surf = Rgb::from_hex(&tokens.on_surface).unwrap();
    let target_hsv = rgb_to_hsv(fill.r, fill.g, fill.b);

    let old_svg = target.join(format!("{}.svg", base_entry.kvantum));
    let new_svg = target.join(format!("{kv_name}.svg"));
    if old_svg.is_file() {
        let txt = fs::read_to_string(&old_svg).unwrap_or_default();
        let recolored = recolor_blue_colors_in_text(&txt, target_hsv, mode);
        write_file_nofsync(&new_svg, recolored.as_bytes())?;
        if old_svg != new_svg {
            let _ = fs::remove_file(&old_svg);
        }
    }

    let old_kv = target.join(format!("{}.kvconfig", base_entry.kvantum));
    let new_kv = target.join(format!("{kv_name}.kvconfig"));
    if old_kv.is_file() {
        let txt = fs::read_to_string(&old_kv).unwrap_or_default();
        let recolored = recolor_blue_colors_in_text(&txt, target_hsv, mode);
        let mut ini = IniText::from_str_text(&recolored);
        let fill_hex = fill.hex();
        let fg_hex = fg.hex();
        let ra_hex = ra.hex();
        ini.set(Some("GeneralColors"), "window.color", &surf.hex());
        ini.set(Some("GeneralColors"), "base.color", &surf_lowest.hex());
        ini.set(Some("GeneralColors"), "alt.base.color", &surf_low.hex());
        ini.set(Some("GeneralColors"), "button.color", &surf_cont.hex());
        ini.set(Some("GeneralColors"), "text.color", &on_surf.hex());
        ini.set(Some("GeneralColors"), "window.text.color", &on_surf.hex());
        ini.set(Some("GeneralColors"), "button.text.color", &on_surf.hex());
        ini.set(Some("GeneralColors"), "highlight.color", &fill_hex);
        ini.set(Some("GeneralColors"), "inactive.highlight.color", &fill_hex);
        ini.set(Some("GeneralColors"), "highlight.text.color", &fg_hex);
        ini.set(Some("GeneralColors"), "inactive.highlight.text.color", &fg_hex);
        ini.set(Some("GeneralColors"), "progress.indicator.text.color", &fg_hex);
        ini.set(Some("GeneralColors"), "link.color", &ra_hex);
        ini.set(Some("GeneralColors"), "link.visited.color", &ra_hex);
        ini.set(Some("PanelButtonCommand"), "text.toggle.color", &fg_hex);
        ini.set(Some("Progressbar"), "text.press.color", &fg_hex);
        ini.set(Some("Progressbar"), "text.toggle.color", &fg_hex);
        ini.set(Some("MenuBarItem"), "text.focus.color", &fg_hex);
        ini.set(Some("MenuItem"), "text.focus.color", &fg_hex);
        ini.set(Some("MenuItem"), "highlight.text.color", &fg_hex);
        let out_txt = String::from_utf8_lossy(&ini.to_bytes()).into_owned();
        write_file_nofsync(&new_kv, out_txt.as_bytes())?;
        if old_kv != new_kv {
            let _ = fs::remove_file(&old_kv);
        }
    }

    let marker_payload = serde_json::to_string(&crate::accent_io::MarkerData {
        owner: MATUGEN_OWNER.to_string(),
        version: 1,
        source: expected_src,
    })
    .map_err(|e| AccentError(e.to_string()))?;
    write_file_nofsync(&mk, marker_payload.as_bytes())?;
    result.changed.push(target);
    result.kinds.insert("qt");
    Ok(())
}

fn build_qtct_conf_text(tokens: &MatugenModeTokens, mode: &str, is_qt6: bool) -> String {
    let (fill, on_p, ra) = accent_rgb(tokens, mode);
    let fg = ensure_contrast(on_p, fill, 4.5, on_p.luminance() > 0.5);
    let surf = Rgb::from_hex(&tokens.surface).unwrap();
    let surf_lowest = Rgb::from_hex(&tokens.surface_container_lowest).unwrap();
    let surf_low = Rgb::from_hex(&tokens.surface_container_low).unwrap();
    let surf_cont = Rgb::from_hex(&tokens.surface_container).unwrap();
    let surf_high = Rgb::from_hex(&tokens.surface_container_high).unwrap();
    let on_surf = Rgb::from_hex(&tokens.on_surface).unwrap();
    let on_surf_v = Rgb::from_hex(&tokens.on_surface_variant).unwrap();
    let inv_surf = Rgb::from_hex(&tokens.inverse_surface).unwrap();
    let inv_on_surf = Rgb::from_hex(&tokens.inverse_on_surface).unwrap();
    let tert = Rgb::from_hex(&tokens.tertiary).unwrap();

    let qcol = |c: Rgb| format!("#ff{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    let light_c = surf.mix_white(0.10);
    let midlight_c = surf.mix_white(0.05);
    let dark_c = surf.mix_black(0.18);
    let mid_c = surf.mix_black(0.10);
    let shadow_c = surf.mix_black(0.30);

    let mut roles: Vec<&str> = QT5_ROLES.to_vec();
    if is_qt6 {
        roles.push(QT6_EXTRA_ROLE);
    }

    let build_array = |active: bool| -> String {
        roles
            .iter()
            .map(|&role| {
                let mut c = match role {
                    "Highlight" | "Accent" => fill,
                    "HighlightedText" => fg,
                    "Link" => ra,
                    "LinkVisited" => tert,
                    "WindowText" | "BrightText" => on_surf,
                    "Text" => on_surf,
                    "ButtonText" => on_surf,
                    "Base" => surf_lowest,
                    "AlternateBase" => surf_low,
                    "Window" => surf,
                    "Button" => surf_cont,
                    "ToolTipBase" => inv_surf,
                    "ToolTipText" => inv_on_surf,
                    "PlaceholderText" => on_surf_v,
                    "Light" => light_c,
                    "Midlight" => midlight_c,
                    "Dark" => dark_c,
                    "Mid" => mid_c,
                    "Shadow" => shadow_c,
                    "NoRole" => surf_high,
                    _ => on_surf,
                };
                if !active
                    && matches!(
                        role,
                        "WindowText" | "Text" | "ButtonText" | "BrightText" | "PlaceholderText"
                    )
                {
                    c = c.blend(surf, 0.45);
                }
                qcol(c)
            })
            .collect::<Vec<_>>()
            .join(",")
    };

    format!(
        "[ColorScheme]\nactive_colors={}\ninactive_colors={}\ndisabled_colors={}\n",
        build_array(true),
        build_array(false),
        build_array(false),
    )
}

fn build_kde_scheme_text(
    base_colors_path: &Path,
    scheme_name: &str,
    tokens: &MatugenModeTokens,
    mode: &str,
) -> Result<String, AccentError> {
    let mut ini = read_ini(base_colors_path)
        .map_err(|e| AccentError(format!("read kde scheme {}: {e}", base_colors_path.display())))?;
    let (fill, on_p, ra) = accent_rgb(tokens, mode);
    let fg = ensure_contrast(on_p, fill, 4.5, on_p.luminance() > 0.5);
    let surf = Rgb::from_hex(&tokens.surface).unwrap();
    let surf_lowest = Rgb::from_hex(&tokens.surface_container_lowest).unwrap();
    let surf_low = Rgb::from_hex(&tokens.surface_container_low).unwrap();
    let surf_cont = Rgb::from_hex(&tokens.surface_container).unwrap();
    let surf_high = Rgb::from_hex(&tokens.surface_container_high).unwrap();
    let on_surf = Rgb::from_hex(&tokens.on_surface).unwrap();
    let on_surf_v = Rgb::from_hex(&tokens.on_surface_variant).unwrap();
    let inv_surf = Rgb::from_hex(&tokens.inverse_surface).unwrap();
    let inv_on_surf = Rgb::from_hex(&tokens.inverse_on_surface).unwrap();

    ini.set(Some("General"), "ColorScheme", scheme_name);
    ini.set(Some("General"), "Name", scheme_name);

    let fill_s = fill.kde();
    let fg_s = fg.kde();
    let ra_s = ra.kde();

    let section_roles: &[(&str, Rgb, Rgb)] = &[
        ("Colors:Window", surf, surf_low),
        ("Colors:View", surf_lowest, surf_low),
        ("Colors:Button", surf_cont, surf_high),
        ("Colors:Header", surf_low, surf_cont),
        ("Colors:Complementary", surf_cont, surf_high),
        ("Colors:Tooltip", inv_surf, inv_surf),
    ];
    for &(sec, bg, bg_alt) in section_roles {
        let fg_norm = if sec == "Colors:Tooltip" {
            inv_on_surf
        } else {
            on_surf
        };
        let fg_inact = if sec == "Colors:Tooltip" {
            inv_on_surf.blend(inv_surf, 0.35)
        } else {
            on_surf_v
        };
        ini.set(Some(sec), "BackgroundNormal", &bg.kde());
        ini.set(Some(sec), "BackgroundAlternate", &bg_alt.kde());
        ini.set(Some(sec), "ForegroundNormal", &fg_norm.kde());
        ini.set(Some(sec), "ForegroundInactive", &fg_inact.kde());
        ini.set(Some(sec), "DecorationFocus", &fill_s);
        ini.set(Some(sec), "DecorationHover", &fill_s);
        ini.set(Some(sec), "ForegroundActive", &ra_s);
        ini.set(Some(sec), "ForegroundLink", &ra_s);
    }

    ini.set(Some("Colors:Selection"), "BackgroundNormal", &fill_s);
    ini.set(Some("Colors:Selection"), "BackgroundAlternate", &fill_s);
    ini.set(Some("Colors:Selection"), "DecorationFocus", &fill_s);
    ini.set(Some("Colors:Selection"), "DecorationHover", &fill_s);
    ini.set(Some("Colors:Selection"), "ForegroundNormal", &fg_s);
    ini.set(Some("Colors:Selection"), "ForegroundInactive", &fg_s);
    ini.set(Some("Colors:Selection"), "ForegroundActive", &fg_s);
    ini.set(Some("Colors:Selection"), "ForegroundLink", &fg_s);

    Ok(String::from_utf8_lossy(&ini.to_bytes()).into_owned())
}

fn write_matugen_fcitx_theme(
    asset_root: &Path,
    manifest: &Manifest,
    closest_native: &str,
    mode: &str,
    tokens: &MatugenModeTokens,
    fc_name: &str,
    data_root: &Path,
    result: &mut ApplyResult,
) -> Result<(), AccentError> {
    let base_entry = manifest.entry(closest_native, mode)?;
    let target = data_root.join("fcitx5").join("themes").join(fc_name);
    let source_rel = format!("matugen/fcitx5/{fc_name}");
    let expected_src = {
        let resolved = fs::canonicalize(asset_root)
            .map_err(|e| AccentError(format!("cannot resolve root: {e}")))?;
        format!("{}::{source_rel}", resolved.display())
    };
    let mk = target.join(MARKER_NAME);
    if target.is_dir() {
        if let Some(existing) = read_marker(&mk)? {
            if existing.source == expected_src {
                return Ok(());
            }
        }
    }

    let _ = install_tree(asset_root, &base_entry.fcitx_source, &target, data_root)?;
    let (fill, on_p, _) = accent_rgb(tokens, mode);
    let fg = ensure_contrast(on_p, fill, 4.5, on_p.luminance() > 0.5);
    let surf_cont = Rgb::from_hex(&tokens.surface_container).unwrap();
    let surf_high = Rgb::from_hex(&tokens.surface_container_high).unwrap();
    let on_surf = Rgb::from_hex(&tokens.on_surface).unwrap();
    let on_surf_v = Rgb::from_hex(&tokens.on_surface_variant).unwrap();
    let outline_v = Rgb::from_hex(&tokens.outline_variant).unwrap();

    let conf = target.join("theme.conf");
    if conf.is_file() {
        let mut ini = read_ini(&conf).map_err(|e| AccentError(e.0))?;
        let fill_hex = fill.hex();
        let fg_hex = fg.hex();
        ini.set(Some("Metadata"), "Name", fc_name);
        ini.set(Some("InputPanel"), "NormalColor", &on_surf.hex());
        ini.set(Some("InputPanel"), "CandidateCommentColor", &on_surf_v.hex());
        ini.set(Some("InputPanel"), "HighlightBackgroundColor", &fill_hex);
        for key in [
            "HighlightCandidateColor",
            "HighlightColor",
            "HighlightCandidateLabelColor",
            "HighlightCandidateCommentColor",
        ] {
            ini.set(Some("InputPanel"), key, &fg_hex);
        }
        ini.set(Some("Menu"), "NormalColor", &on_surf.hex());
        ini.set(Some("Menu"), "HighlightCandidateColor", &fg_hex);
        let text = String::from_utf8_lossy(&ini.to_bytes()).into_owned();
        write_file_nofsync(&conf, text.as_bytes())?;
    }

    let hl_svg = target.join("highlight.svg");
    let hl_png = target.join("highlight.png");
    let hl_svg_txt = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\" viewBox=\"0 0 40 40\">\n  <rect x=\"4\" y=\"4\" width=\"32\" height=\"32\" rx=\"8\" fill=\"{}\" fill-opacity=\"{}\"/>\n  <rect x=\"4.5\" y=\"4.5\" width=\"31\" height=\"31\" rx=\"7.5\" fill=\"none\" stroke=\"#ffffff\" stroke-opacity=\"0.18\"/>\n</svg>\n",
        fill.hex(),
        if mode == "light" { "1" } else { "0.94" }
    );
    write_file_nofsync(&hl_svg, hl_svg_txt.as_bytes())?;
    render_svg_to_png_exact(&hl_svg, &hl_png, 40, 40)?;

    let panel_svg = target.join("panel.svg");
    let panel_png = target.join("panel.png");
    let panel_top = surf_high.hex();
    let panel_bot = surf_cont.hex();
    let panel_op_top = if mode == "light" { "0.95" } else { "0.86" };
    let panel_op_bot = if mode == "light" { "0.93" } else { "0.82" };
    let panel_stroke = outline_v.hex();
    let panel_svg_txt = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"48\" viewBox=\"0 0 48 48\">\n  <defs>\n    <linearGradient id=\"glass\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\">\n      <stop offset=\"0\" stop-color=\"{panel_top}\" stop-opacity=\"{panel_op_top}\"/>\n      <stop offset=\"1\" stop-color=\"{panel_bot}\" stop-opacity=\"{panel_op_bot}\"/>\n    </linearGradient>\n  </defs>\n  <rect x=\"0.5\" y=\"0.5\" width=\"47\" height=\"47\" rx=\"12\" fill=\"url(#glass)\" stroke=\"{panel_stroke}\" stroke-opacity=\"0.28\"/>\n  <path d=\"M13 1h22a11.5 11.5 0 0 1 11 8\" fill=\"none\" stroke=\"#ffffff\" stroke-opacity=\"0.16\"/>\n</svg>\n"
    );
    write_file_nofsync(&panel_svg, panel_svg_txt.as_bytes())?;
    render_svg_to_png_exact(&panel_svg, &panel_png, 48, 48)?;

    let marker_payload = serde_json::to_string(&crate::accent_io::MarkerData {
        owner: MATUGEN_OWNER.to_string(),
        version: 1,
        source: expected_src,
    })
    .map_err(|e| AccentError(e.to_string()))?;
    write_file_nofsync(&mk, marker_payload.as_bytes())?;
    result.changed.push(target);
    result.kinds.insert("fcitx");
    if data_root == host_data_home() {
        result.host_fcitx_changed = true;
    }
    Ok(())
}

fn render_svg_to_png_exact(src: &Path, dst_png: &Path, w: u32, h: u32) -> Result<(), AccentError> {
    let data = fs::read(src).map_err(|e| AccentError(format!("read {}: {e}", src.display())))?;
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(&data, &opt)
        .map_err(|e| AccentError(format!("svg parse {}: {e}", src.display())))?;
    let sz = tree.size();
    let sx = w as f32 / sz.width().max(1.0);
    let sy = h as f32 / sz.height().max(1.0);
    let mut pixmap = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| AccentError("pixmap alloc failed".to_string()))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(sx, sy), &mut pixmap.as_mut());
    pixmap
        .save_png(dst_png)
        .map_err(|e| AccentError(format!("save {}: {e}", dst_png.display())))?;
    Ok(())
}

fn kde_overlay_keys(ini: &mut IniText, generated_ini: &IniText) {
    for (section, body) in generated_ini.groups(|n| n.starts_with("Colors:")) {
        let is_selection_active = section == "Colors:Selection";
        if section == "Colors:Selection][Inactive" {
            continue;
        }
        for line_bytes in body {
            let line = String::from_utf8_lossy(&line_bytes);
            let stripped = line.trim();
            if stripped.is_empty() || stripped.starts_with(['#', ';', '[']) {
                continue;
            }
            let Some((raw_k, raw_v)) = stripped.split_once('=') else {
                continue;
            };
            let key = raw_k.trim();
            if is_selection_active {
                if ACCENT_PRESERVE_KEYS.contains(&key) || !ACCENT_OVERLAY_KEYS.contains(&key) {
                    continue;
                }
            } else if !OTHER_ACCENT_KEYS.contains(&key) {
                continue;
            }
            ini.set(Some(&section), key, raw_v.trim());
        }
    }
    if ini.has_section("Colors:Header][Inactive")
        && !generated_ini.has_section("Colors:Header][Inactive")
    {
        for &key in OTHER_ACCENT_KEYS {
            if let Some(val) = generated_ini.get(Some("Colors:Header"), key) {
                ini.set(Some("Colors:Header][Inactive"), key, &val);
            }
        }
    }
}

fn is_icon_theme_installed(active_icon: &str, data_root: &Path, host_data: &Path) -> bool {
    data_root
        .join("icons")
        .join(active_icon)
        .join("index.theme")
        .is_file()
        || host_data
            .join("icons")
            .join(active_icon)
            .join("index.theme")
            .is_file()
}

fn can_sync_multicolor_icon_direct(
    conf: &Path,
    section: &str,
    key: &str,
    active_icon: &str,
    data_root: &Path,
    host_data: &Path,
) -> bool {
    if !is_icon_theme_installed(active_icon, data_root, host_data) {
        return false;
    }
    let Ok(ini) = read_ini(conf) else {
        return false;
    };
    let Some(cur) = ini.get(Some(section), key) else {
        return false;
    };
    if cur == active_icon {
        return true;
    }
    let base_cur = ringo_common::icon_style::strip_pixel_art_wrapper(&cur);
    crate::accent_icons::is_managed_static(base_cur)
        || base_cur == "Ringo-Icons-Light"
        || base_cur == "Ringo-Icons-Dark"
}

fn try_sync_multicolor_icon_direct(
    conf: &Path,
    section: &str,
    key: &str,
    active_icon: &str,
    data_root: &Path,
    host_data: &Path,
    result: &mut ApplyResult,
) -> bool {
    if !is_icon_theme_installed(active_icon, data_root, host_data) {
        return false;
    }
    let Ok(ini) = read_ini(conf) else {
        return false;
    };
    let Some(cur) = ini.get(Some(section), key) else {
        return false;
    };
    if cur == active_icon {
        return true;
    }
    let base_cur = ringo_common::icon_style::strip_pixel_art_wrapper(&cur);
    if crate::accent_icons::is_managed_static(base_cur)
        || base_cur == "Ringo-Icons-Light"
        || base_cur == "Ringo-Icons-Dark"
    {
        edit_file(conf, "qt", result, |ini| {
            ini.set(Some(section), key, active_icon);
        });
        return true;
    }
    false
}

fn sync_multicolor_config_icons(
    conf: &Path,
    section: &str,
    key: &str,
    data_root: &Path,
    p: &RootEditParams<'_>,
    result: &mut ApplyResult,
) {
    if try_sync_multicolor_icon_direct(
        conf,
        section,
        key,
        p.active_icon,
        data_root,
        p.host_data,
        result,
    ) {
        return;
    }
    let pc_before = result.problems;
    edit_config_icons(
        p.root_path,
        p.manifest,
        p.closest_native,
        p.mode,
        data_root,
        conf,
        section,
        key,
        result,
    );
    if result.problems == pc_before {
        apply_matugen_icon_theme_if_managed(
            conf,
            section,
            key,
            p.active_icon,
            data_root,
            p.host_data,
            result,
        );
    }
}

fn apply_matugen_icon_theme_if_managed(
    conf: &Path,
    section: &str,
    key: &str,
    active_icon: &str,
    data_root: &Path,
    host_data: &Path,
    result: &mut ApplyResult,
) {
    if !is_icon_theme_installed(active_icon, data_root, host_data) {
        return;
    }
    edit_file(conf, "qt", result, |ini| {
        if let Some(cur) = ini.get(Some(section), key) {
            let base_cur = ringo_common::icon_style::strip_pixel_art_wrapper(&cur);
            if crate::accent_icons::is_managed_static(base_cur)
                || base_cur == "Ringo-Icons-Light"
                || base_cur == "Ringo-Icons-Dark"
            {
                ini.set(Some(section), key, active_icon);
            }
        }
    });
}

fn cleanup_stale_matugen_dirs(parent: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains("-matugen-") || keep.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        if path.is_dir() {
            if read_marker(&path.join(MARKER_NAME)).ok().flatten().is_some() {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

fn scan_or_purge_matugen_dirs(
    parent: &Path,
    stats: &mut crate::CacheClearStats,
    delete: bool,
) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains("-matugen-") {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) || !path.is_dir() {
            continue;
        }
        if read_marker(&path.join(MARKER_NAME))
            .ok()
            .flatten()
            .is_some_and(|m| m.owner == MATUGEN_OWNER)
        {
            let bytes = crate::dir_size_bytes(&path);
            if !delete || fs::remove_dir_all(&path).is_ok() {
                stats.removed_dirs += 1;
                stats.freed_bytes += bytes;
            }
        }
    }
}

fn scan_or_purge_matugen_files(
    parent: &Path,
    stats: &mut crate::CacheClearStats,
    delete: bool,
) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains("-matugen-") || name.ends_with(MARKER_NAME) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) || !path.is_file() {
            continue;
        }
        let mk = crate::accent_io::marker_path(&path, false);
        if read_marker(&mk)
            .ok()
            .flatten()
            .is_some_and(|m| m.owner == MATUGEN_OWNER)
        {
            let mut bytes = fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
            if mk.is_file() && !fs::symlink_metadata(&mk).is_ok_and(|m| m.file_type().is_symlink())
            {
                bytes += fs::symlink_metadata(&mk).map(|m| m.len()).unwrap_or(0);
            }
            if !delete {
                stats.removed_files += 1;
                stats.freed_bytes += bytes;
            } else if fs::remove_file(&path).is_ok() {
                if mk.is_file()
                    && !fs::symlink_metadata(&mk).is_ok_and(|m| m.file_type().is_symlink())
                {
                    let _ = fs::remove_file(&mk);
                }
                stats.removed_files += 1;
                stats.freed_bytes += bytes;
            }
        }
    }
}

fn scan_or_purge_matugen_caches(
    roots: &[(PathBuf, PathBuf, bool)],
    state_dir: &Path,
    delete: bool,
) -> crate::CacheClearStats {
    let mut stats = crate::CacheClearStats::default();
    for (cfg_root, data_root, is_host) in roots {
        scan_or_purge_matugen_dirs(&data_root.join("themes"), &mut stats, delete);
        scan_or_purge_matugen_dirs(&data_root.join("icons"), &mut stats, delete);
        scan_or_purge_matugen_dirs(&cfg_root.join("Kvantum"), &mut stats, delete);
        scan_or_purge_matugen_dirs(&data_root.join("fcitx5").join("themes"), &mut stats, delete);
        for qt_name in ["qt5ct", "qt6ct"] {
            let qt_dir = cfg_root.join(qt_name).join("colors").join("ringo-accent");
            scan_or_purge_matugen_files(&qt_dir, &mut stats, delete);
            if delete
                && qt_dir.is_dir()
                && !fs::symlink_metadata(&qt_dir).is_ok_and(|m| m.file_type().is_symlink())
                && !qt_dir.join(MARKER_NAME).exists()
                && fs::read_dir(&qt_dir).is_ok_and(|mut d| d.next().is_none())
            {
                let _ = fs::remove_dir(&qt_dir);
            }
        }
        if *is_host {
            scan_or_purge_matugen_files(&data_root.join("color-schemes"), &mut stats, delete);
        }
    }

    let cache_json = state_dir
        .join("ringo-appearance-apply")
        .join("matugen-cache.json");
    if cache_json.is_file()
        && !fs::symlink_metadata(&cache_json).is_ok_and(|m| m.file_type().is_symlink())
    {
        let bytes = fs::symlink_metadata(&cache_json)
            .map(|m| m.len())
            .unwrap_or(0);
        if !delete || fs::remove_file(&cache_json).is_ok() {
            stats.removed_files += 1;
            stats.freed_bytes += bytes;
        }
    }
    stats
}

pub fn measure_matugen_caches(
    roots: &[(PathBuf, PathBuf, bool)],
    state_dir: &Path,
) -> crate::CacheClearStats {
    scan_or_purge_matugen_caches(roots, state_dir, false)
}

pub fn purge_matugen_caches(
    roots: &[(PathBuf, PathBuf, bool)],
    state_dir: &Path,
) -> crate::CacheClearStats {
    scan_or_purge_matugen_caches(roots, state_dir, true)
}

/// Resets active dynamic-mode markers (`gtk-4.0/matugen-colors.css` and
/// `matugen-palette.json`) when switching back to a fixed accent color, while
/// keeping generated `*-matugen-*` themes/icons/Kvantum/Qt/KDE/Fcitx5 caches on disk.
pub fn cleanup_dynamic_assets(roots: &[(PathBuf, PathBuf, bool)], result: &mut ApplyResult) {
    clear_gtk4_matugen_css_in_roots(roots, result);
    let st_home = state_home();
    let palette_file = ringo_common::state::matugen_palette_path(&st_home);
    if palette_file.is_file()
        && !fs::symlink_metadata(&palette_file).is_ok_and(|m| m.file_type().is_symlink())
    {
        let _ = fs::remove_file(&palette_file);
    }
}

pub fn clear_multicolor_state(native: &str) {
    if read_extension_key("accent-color-choice")
        .as_deref()
        .is_some_and(is_dynamic_choice)
    {
        let choice = if native == "slate" { "graphite" } else { native };
        write_extension_key("accent-color-choice", choice);
    }
    let recorded = read_extension_key("multicolor-native-accent").unwrap_or_default();
    if !recorded.is_empty() {
        write_extension_key("multicolor-native-accent", "");
    }
}

struct RootEditParams<'a> {
    root_path: &'a Path,
    manifest: &'a Manifest,
    closest_native: &'a str,
    mode: &'a str,
    store: &'a BeforeLight,
    light_kde_res: &'a Option<crate::KdeScheme>,
    active_gtk: &'a str,
    active_icon: &'a str,
    active_kv: &'a str,
    active_kde: &'a str,
    active_fc: &'a str,
    light_kde: &'a str,
    dark_kde: &'a str,
    dark_fc: &'a str,
    qt5_light_txt: &'a str,
    qt5_dark_txt: &'a str,
    qt6_light_txt: &'a str,
    qt6_dark_txt: &'a str,
    gtk_ok: bool,
    icon_ok: bool,
    kv_ok: bool,
    fc_ok: bool,
    host_data: &'a Path,
}

fn apply_multicolor_root_configs(
    cfg_root: &Path,
    data_root: &Path,
    is_host: bool,
    p: &RootEditParams<'_>,
    result: &mut ApplyResult,
) {
    if p.gtk_ok {
        for gen in ["gtk-3.0", "gtk-4.0"] {
            let cs = if is_host && gen == "gtk-4.0" {
                Some(p.mode)
            } else {
                None
            };
            edit_file(&cfg_root.join(gen).join("settings.ini"), "gtk", result, |ini| {
                ini.set(Some("Settings"), "gtk-theme-name", p.active_gtk);
                if p.icon_ok {
                    ini.set(Some("Settings"), "gtk-icon-theme-name", p.active_icon);
                }
                if let Some(scheme) = cs {
                    ini.set(Some("Settings"), "gtk-interface-color-scheme", scheme);
                }
                ini.remove(Some("Settings"), "gtk-application-prefer-dark-theme");
            });
        }
    }

    if p.kv_ok {
        edit_file(
            &cfg_root.join("Kvantum").join("kvantum.kvconfig"),
            "qt",
            result,
            |ini| {
                kvconfig_set(ini, p.active_kv);
            },
        );
    }

    // qt5ct / qt6ct
    for (qt_name, light_txt, dark_txt, active_fname) in [
        ("qt5ct", p.qt5_light_txt, p.qt5_dark_txt, format!("{}.conf", p.active_kde)),
        ("qt6ct", p.qt6_light_txt, p.qt6_dark_txt, format!("{}.conf", p.active_kde)),
    ] {
        let colors_dir = cfg_root
            .join(qt_name)
            .join("colors")
            .join("ringo-accent");
        // Ensure the owned static palette directory and .ringo-accent marker exist
        // so switching back to a fixed accent never encounters an unowned directory.
        let _ = install_tree(p.root_path, qt_name, &colors_dir, cfg_root);
        let mut qt_ready = false;
        for (fname, txt) in [
            (format!("{}.conf", p.light_kde), light_txt),
            (format!("{}.conf", p.dark_kde), dark_txt),
        ] {
            let dst = colors_dir.join(&fname);
            let write_ok = if is_host {
                atomic_text(&dst, txt, cfg_root).is_ok()
            } else {
                write_text_fast_atomic(&dst, txt, cfg_root).is_ok()
            };
            if write_ok {
                let mk = crate::accent_io::marker_path(&dst, false);
                let marker = serde_json::to_string(&crate::accent_io::MarkerData {
                    owner: MATUGEN_OWNER.to_string(),
                    version: 1,
                    source: format!("matugen::{qt_name}/{fname}"),
                })
                .unwrap_or_default();
                let _ = write_text_fast_atomic(&mk, &marker, cfg_root);
                qt_ready = true;
            }
        }
        if qt_ready {
            let conf = cfg_root.join(qt_name).join(format!("{qt_name}.conf"));
            if p.icon_ok {
                let icon_direct = can_sync_multicolor_icon_direct(
                    &conf,
                    "Appearance",
                    "icon_theme",
                    p.active_icon,
                    data_root,
                    p.host_data,
                );
                let decorated = crate::accent_icons::decorate_spec(
                    qtct_spec(),
                    p.root_path.to_path_buf(),
                    p.manifest.clone(),
                    p.closest_native.to_string(),
                    p.mode.to_string(),
                    data_root.to_path_buf(),
                    "Appearance",
                    "icon_theme",
                    !icon_direct,
                );
                let pc_before = result.problems;
                edit_restorable(&conf, "qt", &decorated, p.mode, p.store, true, result);
                if result.problems == pc_before {
                    sync_multicolor_config_icons(
                        &conf,
                        "Appearance",
                        "icon_theme",
                        data_root,
                        p,
                        result,
                    );
                }
            }
            let pal_str = colors_dir.join(&active_fname).to_string_lossy().into_owned();
            edit_file(&conf, "qt", result, |ini| {
                ini.set(Some("Appearance"), "color_scheme_path", &pal_str);
                ini.set(Some("Appearance"), "custom_palette", "true");
            });
        }
    }

    // fcitx5
    if p.fc_ok {
        let classicui = cfg_root.join("fcitx5").join("conf").join("classicui.conf");
        let changed = edit_file(&classicui, "fcitx", result, |ini| {
            ini.set(None, "Theme", p.active_fc);
            ini.set(None, "DarkTheme", p.dark_fc);
            ini.set(None, "UseDarkTheme", "True");
            ini.set(None, "UseAccentColor", "False");
        });
        if changed && is_host {
            result.host_fcitx_changed = true;
        }
    }

    // KDE kdeglobals + kdenlive
    let active_kde_path = p
        .host_data
        .join("color-schemes")
        .join(format!("{}.colors", p.active_kde));
    let kg = cfg_root.join("kdeglobals");
    if active_kde_path.is_file()
        && (kg.exists() || fs::symlink_metadata(&kg).is_ok_and(|m| m.file_type().is_symlink()))
    {
        if let Ok(generated_ini) = read_ini(&active_kde_path) {
            let base_spec = kdeglobals_spec(p.light_kde_res.clone());
            let icon_direct = p.icon_ok
                && can_sync_multicolor_icon_direct(
                    &kg,
                    "Icons",
                    "Theme",
                    p.active_icon,
                    data_root,
                    p.host_data,
                );
            let decorated = crate::accent_icons::decorate_spec(
                base_spec,
                p.root_path.to_path_buf(),
                p.manifest.clone(),
                p.closest_native.to_string(),
                p.mode.to_string(),
                data_root.to_path_buf(),
                "Icons",
                "Theme",
                p.icon_ok && !icon_direct,
            );
            let pc_before = result.problems;
            if p.mode == "light" {
                if let Ok(cur_ini) = read_ini(&kg) {
                    let cur = cur_ini.get(Some("General"), "ColorScheme").unwrap_or_default();
                    if !cur.starts_with("RingoAccentLight-") {
                        edit_restorable(
                            &kg,
                            "qt",
                            &decorated,
                            p.mode,
                            p.store,
                            p.icon_ok,
                            result,
                        );
                    }
                }
            } else {
                edit_restorable(
                    &kg,
                    "qt",
                    &decorated,
                    p.mode,
                    p.store,
                    p.icon_ok,
                    result,
                );
            }

            edit_file(&kg, "qt", result, |ini| {
                kde_overlay_keys(ini, &generated_ini);
                ini.set(Some("General"), "ColorScheme", p.active_kde);
                ini.set(Some("General"), "Name", p.active_kde);
                ini.remove(Some("General"), "ColorSchemeHash");
            });

            if p.icon_ok && result.problems == pc_before {
                sync_multicolor_config_icons(
                    &kg,
                    "Icons",
                    "Theme",
                    data_root,
                    p,
                    result,
                );
            }
        }
    }

    if active_kde_path.is_file() {
        for rc_name in KDENLIVE_RC_NAMES {
            let rc = cfg_root.join(rc_name);
            if rc.exists() {
                edit_file(&rc, "kdenlive", result, |ini| {
                    edit_kdenlive(ini, p.mode, Some(p.active_kde));
                });
            }
        }
    }

    // Flatpak apps consume host themes/icons directly, so never keep duplicate
    // matugen theme/icon directories inside Flatpak data roots. All generated
    // host caches (Kvantum/Fcitx5/Qt) are retained across switches.
    if !is_host {
        cleanup_stale_matugen_dirs(&data_root.join("themes"), &[]);
        cleanup_stale_matugen_dirs(&data_root.join("icons"), &[]);
    }
}

pub fn apply_multicolor(
    root_env: &str,
    mode: &str,
) -> Option<ApplyResult> {
    if root_env.is_empty() {
        return None;
    }
    if mode != "light" && mode != "dark" {
        return None;
    }
    let current_native = gsettings_get_string(INTERFACE_SCHEMA, "accent-color")
        .filter(|s| ACCENT_NAMES.contains(&s.as_str()))
        .unwrap_or_else(|| "blue".to_string());
    if !should_run_multicolor(&current_native) {
        return None;
    }
    let choice = read_extension_key("accent-color-choice")
        .filter(|c| is_dynamic_choice(c))?;

    let mut result = ApplyResult::default();
    let root_path = Path::new(root_env);
    let manifest = match crate::accent_io::load_manifest(root_path) {
        Ok(m) => m,
        Err(e) => {
            log_msg(&format!("matugen manifest: {e}"));
            return None;
        }
    };

    let extraction = if choice == "manual" {
        let cfg = read_extension_key(ringo_common::manual_palette::MANUAL_PALETTE_KEY)
            .and_then(|raw| ringo_common::manual_palette::ManualPaletteConfig::from_json(&raw))
            .unwrap_or_default();
        build_manual_extraction(&cfg, mode)
    } else {
        let source = resolve_wallpaper_source(mode);
        match extract_with_cache(&source, mode) {
            Ok(ex) => ex,
            Err(e) => {
                log_msg(&format!("matugen extract failed ({e}); falling back to static accent"));
                return None;
            }
        }
    };

    if !is_still_dynamic(&choice) {
        return None;
    }

    let hash8 = palette_hash(&extraction);
    let closest_native = closest_native_accent(&extraction.source_color);

    let light_gtk = format!("Ringo-Light-{MATUGEN_PREFIX}{hash8}");
    let dark_gtk = format!("Ringo-Dark-{MATUGEN_PREFIX}{hash8}");
    let light_icon = light_gtk.clone();
    let dark_icon = dark_gtk.clone();
    let light_kv = format!("RingoAccentLight-{MATUGEN_PREFIX}{hash8}");
    let dark_kv = format!("RingoAccentDark-{MATUGEN_PREFIX}{hash8}");
    let light_kde = light_kv.clone();
    let dark_kde = dark_kv.clone();
    let light_fc = light_kv.clone();
    let dark_fc = dark_kv.clone();

    let host_cfg = host_config_home();
    let host_data = host_data_home();

    // 1. Keep static 18 prewarmed host GTK & icon themes present as fallback.
    for &accent_name in ACCENT_NAMES {
        for &mode_key in crate::accent_io::MODES {
            if let Ok(pe) = manifest.entry(accent_name, mode_key) {
                let _ = install_tree(
                    root_path,
                    &pe.gtk_source,
                    &host_data.join("themes").join(&pe.gtk_theme),
                    &host_data,
                );
                let _ = install_tree(
                    root_path,
                    &pe.icon_source,
                    &host_data.join("icons").join(&pe.icon_theme),
                    &host_data,
                );
            }
        }
    }

    // 2. Build dynamic assets ONCE on host.
    let host_gtk_ok = write_matugen_gtk_theme(
        root_path,
        &manifest,
        closest_native,
        "light",
        &extraction.light,
        &light_gtk,
        &host_data,
        &mut result,
    )
    .and_then(|_| {
        write_matugen_gtk_theme(
            root_path,
            &manifest,
            closest_native,
            "dark",
            &extraction.dark,
            &dark_gtk,
            &host_data,
            &mut result,
        )
    })
    .is_ok();

    let host_icon_ok = write_matugen_icon_theme(
        root_path,
        &manifest,
        "light",
        &extraction.light,
        &light_icon,
        &host_data,
        &mut result,
    )
    .and_then(|_| {
        write_matugen_icon_theme(
            root_path,
            &manifest,
            "dark",
            &extraction.dark,
            &dark_icon,
            &host_data,
            &mut result,
        )
    })
    .is_ok();

    let host_kv_ok = write_matugen_kvantum_theme(
        root_path,
        &manifest,
        "light",
        &extraction.light,
        &light_kv,
        &host_cfg,
        &mut result,
    )
    .and_then(|_| {
        write_matugen_kvantum_theme(
            root_path,
            &manifest,
            "dark",
            &extraction.dark,
            &dark_kv,
            &host_cfg,
            &mut result,
        )
    })
    .is_ok();

    let host_fc_ok = write_matugen_fcitx_theme(
        root_path,
        &manifest,
        closest_native,
        "light",
        &extraction.light,
        &light_fc,
        &host_data,
        &mut result,
    )
    .and_then(|_| {
        write_matugen_fcitx_theme(
            root_path,
            &manifest,
            closest_native,
            "dark",
            &extraction.dark,
            &dark_fc,
            &host_data,
            &mut result,
        )
    })
    .is_ok();

    for (m_key, kde_name, toks) in [
        ("light", &light_kde, &extraction.light),
        ("dark", &dark_kde, &extraction.dark),
    ] {
        if let Ok(base_e) = manifest.entry(closest_native, m_key) {
            let base_src = root_path.join(&base_e.kde_source);
            if let Ok(kde_txt) = build_kde_scheme_text(&base_src, kde_name, toks, m_key) {
                let dst = host_data
                    .join("color-schemes")
                    .join(format!("{kde_name}.colors"));
                if let Ok(changed) = atomic_text(&dst, &kde_txt, &host_data) {
                    let mk = crate::accent_io::marker_path(&dst, false);
                    let marker = serde_json::to_string(&crate::accent_io::MarkerData {
                        owner: MATUGEN_OWNER.to_string(),
                        version: 1,
                        source: format!("matugen::color-schemes/{kde_name}.colors"),
                    })
                    .unwrap_or_default();
                    let mk_changed = write_text_fast_atomic(&mk, &marker, &host_data).unwrap_or(false);
                    if changed || mk_changed {
                        result.changed.push(dst);
                        result.kinds.insert("qt");
                    }
                }
            }
        }
    }

    // Abort cleanly if user switched away from dynamic mode while themes were generating.
    if !is_still_dynamic(&choice) {
        return None;
    }

    // 3. Commit Host CSS, INI configs, state JSONs, and GSettings FIRST.
    let gtk4_css = build_gtk4_matugen_css(&extraction);
    let host_gtk4_target = host_cfg.join("gtk-4.0").join("matugen-colors.css");
    match atomic_text(&host_gtk4_target, &gtk4_css, &host_cfg) {
        Ok(true) => {
            result.changed.push(host_gtk4_target);
            result.kinds.insert("gtk");
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("matugen gtk4 css {}: {e}", host_gtk4_target.display()));
            result.problems += 1;
        }
    }
    let generic_css = build_generic_matugen_css(&extraction);
    let generic_target = host_cfg.join("matugen").join("colors.css");
    if let Ok(true) = atomic_text(&generic_target, &generic_css, &host_cfg) {
        result.changed.push(generic_target);
        result.kinds.insert("gtk");
    }

    let store = BeforeLight::new();
    let light_kde_res = load_kde_scheme(names_for("light").kde_colors).ok();
    let active_gtk = if mode == "light" { &light_gtk } else { &dark_gtk };
    let active_base_icon = if mode == "light" { &light_icon } else { &dark_icon };
    let pixel_accent_hex = if mode == "light" {
        &extraction.light.primary
    } else {
        &extraction.dark.primary
    };
    let pixel_art = host_icon_ok
        && crate::is_pixel_art_icon_style()
        && crate::ensure_pixel_art_icons_generated(pixel_accent_hex, &mut result);
    let active_icon_owned = if pixel_art {
        crate::ensure_pixel_art_wrapper(&host_data, active_base_icon, pixel_accent_hex, &mut result)
            .unwrap_or_else(|e| {
                log_msg(&format!("matugen pixel-art wrapper: {e}"));
                active_base_icon.clone()
            })
    } else {
        active_base_icon.clone()
    };
    let active_icon = &active_icon_owned;
    let active_kv = if mode == "light" { &light_kv } else { &dark_kv };
    let active_kde = if mode == "light" { &light_kde } else { &dark_kde };
    let active_fc = if mode == "light" { &light_fc } else { &dark_fc };

    let qt5_light_txt = build_qtct_conf_text(&extraction.light, "light", false);
    let qt5_dark_txt = build_qtct_conf_text(&extraction.dark, "dark", false);
    let qt6_light_txt = build_qtct_conf_text(&extraction.light, "light", true);
    let qt6_dark_txt = build_qtct_conf_text(&extraction.dark, "dark", true);

    let edit_params = RootEditParams {
        root_path,
        manifest: &manifest,
        closest_native,
        mode,
        store: &store,
        light_kde_res: &light_kde_res,
        active_gtk,
        active_icon,
        active_kv,
        active_kde,
        active_fc,
        light_kde: &light_kde,
        dark_kde: &dark_kde,
        dark_fc: &dark_fc,
        qt5_light_txt: &qt5_light_txt,
        qt5_dark_txt: &qt5_dark_txt,
        qt6_light_txt: &qt6_light_txt,
        qt6_dark_txt: &qt6_dark_txt,
        gtk_ok: host_gtk_ok,
        icon_ok: host_icon_ok,
        kv_ok: host_kv_ok,
        fc_ok: host_fc_ok,
        host_data: &host_data,
    };

    apply_multicolor_root_configs(&host_cfg, &host_data, true, &edit_params, &mut result);

    // 4. Publish state JSONs (accent.json + matugen-palette.json)
    let st_home = state_home();
    let accent_payload = serde_json::json!({
        "version": 1,
        "native": closest_native,
        "color": extraction.dark.primary,
        "light": extraction.light.primary,
        "source": extraction.source_color,
        "mode": choice,
    })
    .to_string()
        + "\n";
    let accent_target = ringo_common::state::accent_state_path(&st_home);
    match atomic_text(&accent_target, &accent_payload, &st_home) {
        Ok(true) => {
            result.changed.push(accent_target);
            result.kinds.insert("state");
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("matugen accent.json: {e}"));
            result.problems += 1;
        }
    }

    let palette_state = MatugenPaletteState {
        version: 1,
        active: true,
        hash: hash8,
        native: closest_native.to_string(),
        source_color: extraction.source_color.clone(),
        light_theme: light_gtk.clone(),
        dark_theme: dark_gtk.clone(),
        light_icon_theme: light_icon.clone(),
        dark_icon_theme: dark_icon.clone(),
        light_kvantum: light_kv.clone(),
        dark_kvantum: dark_kv.clone(),
        light_kde_colors: light_kde.clone(),
        dark_kde_colors: dark_kde.clone(),
        light_fcitx: light_fc.clone(),
        dark_fcitx: dark_fc.clone(),
        light: extraction.light.clone(),
        dark: extraction.dark.clone(),
        base16_light: extraction.base16_light.clone(),
        base16_dark: extraction.base16_dark.clone(),
    };
    if let Ok(pal_json) = serde_json::to_string_pretty(&palette_state) {
        let pal_target = ringo_common::state::matugen_palette_path(&st_home);
        match atomic_text(&pal_target, &(pal_json + "\n"), &st_home) {
            Ok(true) => {
                result.changed.push(pal_target);
                result.kinds.insert("state");
            }
            Ok(false) => {}
            Err(e) => {
                log_msg(&format!("matugen palette.json: {e}"));
                result.problems += 1;
            }
        }
    }

    // 5. Update GSettings AFTER host assets & state JSONs are committed.
    // Record multicolor-native-accent before changing accent-color so listeners treat it as internal.
    write_extension_key("multicolor-native-accent", closest_native);
    gsettings_set_if_diff(INTERFACE_SCHEMA, "accent-color", closest_native, &mut result);
    gsettings_set_if_diff(INTERFACE_SCHEMA, "gtk-theme", active_gtk, &mut result);
    gsettings_set_if_diff(INTERFACE_SCHEMA, "icon-theme", active_icon, &mut result);
    crate::console_theme::sync_dynamic_palette(&extraction, &choice, &mut result);
    crate::vscodium_theme::sync_dynamic_palette(&extraction, &choice, mode, &mut result);
    crate::opencode_theme::sync_dynamic_palette(&extraction, &choice, mode, &mut result);

    // 6. Fast Flatpak Mirror (only lightweight Kvantum, Fcitx5, qtct, and gtk4 matugen-colors.css).
    let resolved_root = fs::canonicalize(root_path).ok();
    for cfg_root in flatpak_config_homes() {
        if !is_still_dynamic(&choice) {
            return None;
        }
        let data_root = cfg_root
            .parent()
            .map(|p| p.join("data"))
            .unwrap_or_else(|| cfg_root.clone());

        let fp_gtk4_dir = cfg_root.join("gtk-4.0");
        if fp_gtk4_dir.is_dir() {
            let fp_css = fp_gtk4_dir.join("matugen-colors.css");
            match write_text_fast_atomic(&fp_css, &gtk4_css, &cfg_root) {
                Ok(true) => {
                    result.changed.push(fp_css);
                    result.kinds.insert("gtk");
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("matugen gtk4 css {}: {e}", fp_css.display()));
                    result.problems += 1;
                }
            }
        }

        if host_kv_ok {
            if let Some(ref rr) = resolved_root {
                for kv_name in [&light_kv, &dark_kv] {
                    let src = host_cfg.join("Kvantum").join(kv_name);
                    let dst = cfg_root.join("Kvantum").join(kv_name);
                    let exp = format!("{}::matugen/Kvantum/{kv_name}", rr.display());
                    match clone_dir_hardlink_or_copy(&src, &dst, &cfg_root, &exp) {
                        Ok(true) => {
                            result.changed.push(dst);
                            result.kinds.insert("qt");
                        }
                        Ok(false) => {}
                        Err(e) => {
                            log_msg(&format!("matugen flatpak kvantum {}: {e}", dst.display()));
                            result.problems += 1;
                        }
                    }
                }
            }
        }

        if host_fc_ok {
            if let Some(ref rr) = resolved_root {
                for fc_name in [&light_fc, &dark_fc] {
                    let src = host_data.join("fcitx5").join("themes").join(fc_name);
                    let dst = data_root.join("fcitx5").join("themes").join(fc_name);
                    let exp = format!("{}::matugen/fcitx5/{fc_name}", rr.display());
                    match clone_dir_hardlink_or_copy(&src, &dst, &data_root, &exp) {
                        Ok(true) => {
                            result.changed.push(dst);
                            result.kinds.insert("fcitx");
                        }
                        Ok(false) => {}
                        Err(e) => {
                            log_msg(&format!("matugen flatpak fcitx {}: {e}", dst.display()));
                            result.problems += 1;
                        }
                    }
                }
            }
        }

        if pixel_art {
            let _ = crate::ensure_pixel_art_wrapper(
                &data_root,
                active_base_icon,
                pixel_accent_hex,
                &mut result,
            );
        }
        apply_multicolor_root_configs(&cfg_root, &data_root, false, &edit_params, &mut result);
    }

    Some(result)
}

pub fn sync_icons_if_not_multicolor(result: &mut ApplyResult) {
    let current_native = gsettings_get_string(INTERFACE_SCHEMA, "accent-color")
        .filter(|s| ACCENT_NAMES.contains(&s.as_str()))
        .unwrap_or_else(|| "blue".to_string());
    if should_run_multicolor(&current_native) {
        return;
    }
    sync_gnome_icons(result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn sample_extraction() -> MatugenExtraction {
        let mk = |p: &str, on_p: &str, surf: &str, sc: &str, on_s: &str| MatugenModeTokens {
            primary: p.to_string(),
            on_primary: on_p.to_string(),
            primary_container: "#204060".to_string(),
            on_primary_container: "#e0f0ff".to_string(),
            secondary: "#607080".to_string(),
            on_secondary: "#ffffff".to_string(),
            secondary_container: "#304050".to_string(),
            on_secondary_container: "#d0e0f0".to_string(),
            tertiary: "#806070".to_string(),
            on_tertiary: "#ffffff".to_string(),
            tertiary_container: "#503040".to_string(),
            on_tertiary_container: "#f0d0e0".to_string(),
            error: "#ff4245".to_string(),
            on_error: "#ffffff".to_string(),
            error_container: "#7a1015".to_string(),
            on_error_container: "#ffdada".to_string(),
            background: surf.to_string(),
            on_background: on_s.to_string(),
            surface: surf.to_string(),
            surface_dim: surf.to_string(),
            surface_bright: sc.to_string(),
            surface_container_lowest: surf.to_string(),
            surface_container_low: sc.to_string(),
            surface_container: sc.to_string(),
            surface_container_high: sc.to_string(),
            surface_container_highest: sc.to_string(),
            on_surface: on_s.to_string(),
            on_surface_variant: "#9a9aa4".to_string(),
            outline: "#666670".to_string(),
            outline_variant: "#444450".to_string(),
            inverse_surface: on_s.to_string(),
            inverse_on_surface: surf.to_string(),
            inverse_primary: p.to_string(),
            source_color: "#e63946".to_string(),
        };
        MatugenExtraction {
            source_color: "#e63946".to_string(),
            light: mk("#b3261e", "#ffffff", "#fff8f7", "#fceae8", "#231919"),
            dark: mk("#ffb3af", "#571d1d", "#1a1111", "#271d1d", "#f1dedd"),
            base16_light: BTreeMap::new(),
            base16_dark: BTreeMap::new(),
        }
    }

    #[test]
    fn closest_native_maps_chromatic_and_neutral_colors() {
        assert_eq!(closest_native_accent("#ff2233"), "red");
        assert_eq!(closest_native_accent("#0a84ff"), "blue");
        assert_eq!(closest_native_accent("#30d158"), "green");
        assert_eq!(closest_native_accent("#9141ac"), "purple");
        assert_eq!(closest_native_accent("#ed5b00"), "orange");
        assert_eq!(closest_native_accent("#808080"), "slate");
        assert_eq!(closest_native_accent("#d8d8dc"), "slate");
    }

    #[test]
    fn parses_wallpaper_uris_and_css_colors() {
        assert_eq!(
            parse_wallpaper_uri("file:///home/takeshi/Pictures/My%20Wall%231.jpg"),
            Some(PathBuf::from("/home/takeshi/Pictures/My Wall#1.jpg"))
        );
        assert_eq!(parse_wallpaper_uri(""), None);
        assert_eq!(parse_css_color_to_hex("#3584e4"), Some("#3584e4".into()));
        assert_eq!(parse_css_color_to_hex("#f0a"), Some("#ff00aa".into()));
        assert_eq!(parse_css_color_to_hex("#35358484e4e4"), Some("#3584e4".into()));
        assert_eq!(parse_css_color_to_hex("rgb(10, 132, 255)"), Some("#0a84ff".into()));
    }

    #[test]
    fn parses_matugen_json_payload() {
        let mut colors = HashMap::new();
        for &tok in TOKEN_NAMES {
            colors.insert(
                tok,
                serde_json::json!({
                    "light": { "color": "#112233" },
                    "dark": { "color": "#aabbcc" },
                    "default": { "color": "#aabbcc" }
                }),
            );
        }
        let payload = serde_json::json!({
            "colors": colors,
            "base16": {
                "base00": { "light": { "color": "#ffffff" }, "dark": { "color": "#000000" } }
            }
        })
        .to_string();
        let ex = parse_matugen_json(&payload).unwrap();
        assert_eq!(ex.light.primary, "#112233");
        assert_eq!(ex.dark.primary, "#aabbcc");
        assert_eq!(ex.base16_light.get("base00").map(String::as_str), Some("#ffffff"));
        assert_eq!(ex.base16_dark.get("base00").map(String::as_str), Some("#000000"));
    }

    #[test]
    fn generates_gtk4_and_qtct_palettes_and_cleans_up() {
        let ex = sample_extraction();
        let css = build_gtk4_matugen_css(&ex);
        assert!(css.contains("@media (prefers-color-scheme: light)"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(css.contains("--accent-bg-color: #b3261e;"));
        assert!(css.contains("--accent-bg-color: #ffb3af;"));
        assert!(css.contains("--window-bg-color: #fff8f7;"));
        assert!(css.contains("--window-bg-color: #1a1111;"));

        let qt5 = build_qtct_conf_text(&ex.light, "light", false);
        let qt6 = build_qtct_conf_text(&ex.dark, "dark", true);
        let active5 = qt5.lines().find(|l| l.starts_with("active_colors=")).unwrap();
        let active6 = qt6.lines().find(|l| l.starts_with("active_colors=")).unwrap();
        assert_eq!(active5.split(',').count(), 21);
        assert_eq!(active6.split(',').count(), 22);

        let td = tempfile::tempdir().unwrap();
        let cfg = td.path().join("cfg");
        let data = td.path().join("data");
        let state = td.path().join("state");
        let theme_dir = data.join("themes").join("Ringo-Dark-matugen-12345678");
        fs::create_dir_all(&theme_dir).unwrap();
        fs::write(
            theme_dir.join(MARKER_NAME),
            r#"{"owner":"ringo-accent","version":1,"source":"/tmp::matugen/x"}"#,
        )
        .unwrap();
        let cache_file = state.join("ringo-appearance-apply").join("matugen-cache.json");
        fs::create_dir_all(cache_file.parent().unwrap()).unwrap();
        fs::write(&cache_file, "{}\n").unwrap();
        let gtk4_css = cfg.join("gtk-4.0").join("matugen-colors.css");
        fs::create_dir_all(gtk4_css.parent().unwrap()).unwrap();
        fs::write(&gtk4_css, ":root { --accent-bg-color: #b3261e; }\n").unwrap();

        let mut res = ApplyResult::default();
        let roots = vec![(cfg, data.clone(), true)];
        // Switching to fixed accent clears active GTK4 CSS override while keeping cached themes.
        cleanup_dynamic_assets(&roots, &mut res);
        assert!(theme_dir.exists());
        assert!(cache_file.exists());
        assert!(!fs::read_to_string(&gtk4_css).unwrap().contains("--accent-bg-color"));

        // Explicit cache purge removes generated matugen directories and matugen-cache.json.
        let stats = purge_matugen_caches(&roots, &state);
        assert!(!theme_dir.exists());
        assert!(!cache_file.exists());
        assert!(stats.removed_dirs >= 1);
        assert!(stats.removed_files >= 1);
        assert!(stats.freed_bytes > 0);
    }

    #[test]
    fn kde_overlay_updates_inactive_header_and_icon_helper_respects_managed_themes() {
        let mut target = IniText::from_bytes(
            b"[Colors:Header]\nDecorationFocus=1,2,3\n[Colors:Header][Inactive]\nBackgroundNormal=245,245,245\nDecorationFocus=113,178,125\nDecorationHover=113,178,125\nForegroundActive=35,89,44\nForegroundLink=35,89,44\n",
        );
        let generated = IniText::from_bytes(
            b"[Colors:Header]\nDecorationFocus=43,106,70\nDecorationHover=43,106,70\nForegroundActive=35,87,57\nForegroundLink=35,87,57\n",
        );
        kde_overlay_keys(&mut target, &generated);
        assert_eq!(
            target.get(Some("Colors:Header][Inactive"), "DecorationFocus").as_deref(),
            Some("43,106,70")
        );
        assert_eq!(
            target.get(Some("Colors:Header][Inactive"), "DecorationHover").as_deref(),
            Some("43,106,70")
        );
        assert_eq!(
            target.get(Some("Colors:Header][Inactive"), "ForegroundActive").as_deref(),
            Some("35,87,57")
        );
        assert_eq!(
            target.get(Some("Colors:Header][Inactive"), "ForegroundLink").as_deref(),
            Some("35,87,57")
        );
        assert_eq!(
            target.get(Some("Colors:Header][Inactive"), "BackgroundNormal").as_deref(),
            Some("245,245,245")
        );

        let td = tempfile::tempdir().unwrap();
        let data = td.path().join("data");
        let mat_icon = "Ringo-Light-matugen-a2447d98";
        fs::create_dir_all(data.join("icons").join(mat_icon)).unwrap();
        fs::write(data.join("icons").join(mat_icon).join("index.theme"), "[Icon Theme]\n").unwrap();

        let managed_conf = td.path().join("managed.conf");
        fs::write(&managed_conf, "[Appearance]\nicon_theme=Ringo-Light-green\n").unwrap();
        let custom_conf = td.path().join("custom.conf");
        fs::write(&custom_conf, "[Appearance]\nicon_theme=Papirus\n").unwrap();

        let mut res = ApplyResult::default();
        apply_matugen_icon_theme_if_managed(
            &managed_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
            &mut res,
        );
        apply_matugen_icon_theme_if_managed(
            &custom_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
            &mut res,
        );
        assert!(fs::read_to_string(&managed_conf).unwrap().contains(&format!("icon_theme={mat_icon}")));
        assert!(fs::read_to_string(&custom_conf).unwrap().contains("icon_theme=Papirus"));
    }

    #[test]
    fn direct_multicolor_icon_sync_is_idempotent_and_skips_custom() {
        let td = tempfile::tempdir().unwrap();
        let data = td.path().join("data");
        let mat_icon = "Ringo-Light-matugen-a2447d98";
        fs::create_dir_all(data.join("icons").join(mat_icon)).unwrap();
        fs::write(data.join("icons").join(mat_icon).join("index.theme"), "[Icon Theme]\n").unwrap();

        let managed_conf = td.path().join("managed.conf");
        fs::write(&managed_conf, "[Appearance]\nicon_theme=Ringo-Light-teal\n").unwrap();
        let custom_conf = td.path().join("custom.conf");
        fs::write(&custom_conf, "[Appearance]\nicon_theme=Papirus\n").unwrap();

        // First pass updates managed static theme directly to active matugen theme.
        let mut res1 = ApplyResult::default();
        assert!(try_sync_multicolor_icon_direct(
            &managed_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
            &mut res1,
        ));
        assert_eq!(res1.changed.len(), 1);
        assert!(fs::read_to_string(&managed_conf).unwrap().contains(&format!("icon_theme={mat_icon}")));

        // Second pass is a no-op with zero file rewrites.
        let mut res2 = ApplyResult::default();
        assert!(can_sync_multicolor_icon_direct(
            &managed_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
        ));
        assert!(try_sync_multicolor_icon_direct(
            &managed_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
            &mut res2,
        ));
        assert!(res2.changed.is_empty());

        // Custom icon theme is untouched and not claimed by the direct path.
        let mut res_custom = ApplyResult::default();
        assert!(!can_sync_multicolor_icon_direct(
            &custom_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
        ));
        assert!(!try_sync_multicolor_icon_direct(
            &custom_conf,
            "Appearance",
            "icon_theme",
            mat_icon,
            &data,
            &data,
            &mut res_custom,
        ));
        assert!(res_custom.changed.is_empty());
        assert!(fs::read_to_string(&custom_conf).unwrap().contains("icon_theme=Papirus"));
    }

    #[test]
    fn manual_extraction_preserves_hex_colors_in_gtk4_css() {
        let cfg = ringo_common::manual_palette::ManualPaletteConfig::from_json(
            r##"{
                "theme": "tokyonight",
                "light": {
                    "primary": "#2e7de9",
                    "on_primary": "#ffffff",
                    "secondary": "#9854f1",
                    "tertiary": "#007197",
                    "surface": "#e1e2e7",
                    "surface_container": "#d0d5e3",
                    "on_surface": "#3760bf",
                    "on_surface_variant": "#6172b0",
                    "outline": "#a8aecb",
                    "error": "#c64343"
                },
                "dark": {
                    "primary": "#7aa2f7",
                    "on_primary": "#1a1b26",
                    "secondary": "#bb9af7",
                    "tertiary": "#7dcfff",
                    "surface": "#1a1b26",
                    "surface_container": "#24283b",
                    "on_surface": "#c0caf5",
                    "on_surface_variant": "#565f89",
                    "outline": "#414868",
                    "error": "#f7768e"
                }
            }"##,
        )
        .unwrap();
        let ex = build_manual_extraction(&cfg, "dark");
        assert_eq!(ex.source_color, "#7aa2f7");
        assert_eq!(ex.light.primary, "#2e7de9");
        assert_eq!(ex.dark.primary, "#7aa2f7");
        assert_eq!(ex.dark.surface, "#1a1b26");
        let css = build_gtk4_matugen_css(&ex);
        assert!(css.contains("--accent-bg-color: #2e7de9;"));
        assert!(css.contains("--accent-bg-color: #7aa2f7;"));
        assert!(css.contains("--window-bg-color: #1a1b26;"));
        assert!(css.contains("--window-bg-color: #e1e2e7;"));
    }

    #[test]
    fn unquote_gvariant_handles_escaped_json_strings() {
        let raw = r#"'{"theme":"tokyonight","note":"a\'b\\c"}'"#;
        assert_eq!(
            unquote_gvariant_str(raw),
            r#"{"theme":"tokyonight","note":"a'b\c"}"#
        );
    }
}
