//! Shared Ringo desktop constants and contracts used across Rust workspaces.

pub mod gestures;
pub mod keybindings;
pub mod screen_time;
pub mod weather;

pub mod emblem {
    /// Canonical 20×20 unbitten Ringo emblem bitmap shared across
    /// greetd/tuigreet, fastfetch, Plymouth, About This Computer, and the menu bar.
    pub const GRID_RAW: &str = include_str!("../assets/ringo-emblem-grid.txt");

    /// Returns the non-empty rows of the canonical 20×20 Ringo emblem bitmap.
    pub fn grid_rows() -> Vec<&'static str> {
        GRID_RAW
            .lines()
            .filter(|line| !line.is_empty())
            .collect()
    }

    /// Returns `(cols, rows, spans)` where each span `(row, x_start, x_end)` is a
    /// maximal contiguous horizontal run of non-`'.'` characters in that row.
    pub fn silhouette_spans() -> (usize, usize, Vec<(usize, usize, usize)>) {
        let lines = grid_rows();
        let rows = lines.len();
        let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let mut spans = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            let chars: Vec<char> = line.chars().collect();
            let mut c = 0;
            while c < chars.len() {
                if chars[c] == '.' {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < chars.len() && chars[c] != '.' {
                    c += 1;
                }
                spans.push((row, start, c));
            }
        }
        (cols, rows, spans)
    }
}

pub mod schemas {
    pub const DESKTOP: &str = "org.ringo.shell.extensions.desktop";
    pub const DESKTOP_DCONF_PATH: &str = "/org/ringo/shell/extensions/desktop";
    pub const LIQUID_GLASS: &str = "org.ringo.shell.extensions.liquid-glass";
    pub const LIQUID_GLASS_UUID: &str = "liquid-glass@ringo.local";
    pub const DOCK: &str = "org.ringo.shell.extensions.dock";
    pub const GLOBAL_MENU: &str = "org.ringo.shell.extensions.global-menu";
    pub const DESKTOP_ICONS: &str = "org.ringo.shell.extensions.desktop-icons";
    pub const APPINDICATOR: &str = "org.ringo.shell.extensions.appindicator";
    pub const BLUR: &str = "org.ringo.shell.extensions.blur";
    pub const TILING: &str = "org.ringo.shell.extensions.tiling";
    pub const BACKGROUND: &str = "org.gnome.desktop.background";
    pub const INTERFACE: &str = "org.gnome.desktop.interface";
}

pub mod notifications {
    pub const BASE_SCHEMA: &str = "org.gnome.desktop.notifications";
    pub const APP_SCHEMA: &str = "org.gnome.desktop.notifications.application";
    pub const APP_PATH_PREFIX: &str = "/org/gnome/desktop/notifications/application/";
    pub const PERMISSION_STORE_BUS: &str = "org.freedesktop.impl.portal.PermissionStore";
    pub const PERMISSION_STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
    pub const PERMISSION_STORE_IFACE: &str = "org.freedesktop.impl.portal.PermissionStore";
    pub const BACKGROUND_TABLE: &str = "background";
    pub const BACKGROUND_ID: &str = "background";
    pub const NOTIFICATIONS_TABLE: &str = "notifications";
    pub const NOTIFICATIONS_ID: &str = "notification";

    /// Strips any trailing `.desktop` suffix and trims surrounding whitespace.
    pub fn normalize_app_id(raw: &str) -> String {
        let trimmed = raw.trim();
        trimmed
            .strip_suffix(".desktop")
            .unwrap_or(trimmed)
            .to_string()
    }

    /// Ensures the returned identifier ends with `.desktop`.
    pub fn desktop_id_for_app_id(raw: &str) -> String {
        let norm = normalize_app_id(raw);
        if norm.is_empty() {
            String::new()
        } else {
            format!("{norm}.desktop")
        }
    }

    /// Converts an app ID or `.desktop` ID into the canonical GSettings child ID
    /// used under `/org/gnome/desktop/notifications/application/<child>/`.
    ///
    /// Matches GNOME Shell's canonicalization (`com.spotify.Client.desktop` ->
    /// `com-spotify-client`, `org.localsend.localsend_app` ->
    /// `org-localsend-localsend-app`, `amdgpu_top.desktop` -> `amdgpu-top`).
    pub fn child_id_for_desktop_id(raw: &str) -> String {
        let stem = normalize_app_id(raw);
        let mut out = String::with_capacity(stem.len());
        let mut prev_dash = true;
        for ch in stem.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
        while out.ends_with('-') {
            out.pop();
        }
        out
    }

    /// Full relocatable GSettings path for a notification child ID.
    pub fn app_settings_path(child_id: &str) -> String {
        format!("{APP_PATH_PREFIX}{child_id}/")
    }
}

pub mod icon_style {
    pub const KEY: &str = "app-icon-style";
    pub const DEFAULT: &str = "default";
    pub const PIXEL_ART: &str = "pixel-art";
    pub const DEFAULT_PIXEL_ART_ACCENT: &str = "#3584e4";
    pub const PIXEL_ART_THEME_NAME: &str = "Ringo-Icons-PixelArt";
    pub const PIXEL_ART_WRAPPER_PREFIX: &str = "Ringo-PixelArt-";

    /// Normalizes a raw `app-icon-style` value to `"pixel-art"` or `"default"`.
    pub fn normalize(raw: &str) -> &'static str {
        if raw.trim().eq_ignore_ascii_case(PIXEL_ART) {
            PIXEL_ART
        } else {
            DEFAULT
        }
    }

    /// Returns a lowercase 6-hex-digit slug (without `#`) for `accent_hex`,
    /// falling back to `"3584e4"` if invalid.
    pub fn accent_hex_slug(accent_hex: &str) -> String {
        let [r, g, b] = crate::color::parse_hex_rgb(accent_hex)
            .or_else(|| crate::color::parse_hex_rgb(DEFAULT_PIXEL_ART_ACCENT))
            .unwrap_or([0x35, 0x84, 0xe4]);
        format!("{r:02x}{g:02x}{b:02x}")
    }

    /// Returns the accent-tinted pixel art icon theme name (`Ringo-Icons-PixelArt-<rrggbb>`).
    pub fn pixel_art_theme_name_for_accent(accent_hex: &str) -> String {
        format!("{PIXEL_ART_THEME_NAME}-{}", accent_hex_slug(accent_hex))
    }

    /// Strips any leading `Ringo-PixelArt-` wrapper prefix and optional trailing
    /// `-<6-hex-digits>` accent slug from an icon theme name.
    ///
    /// Note: Matugen hashes are 8 hex digits, so `-matugen-<8-hex>` is never stripped.
    pub fn strip_pixel_art_wrapper(theme: &str) -> &str {
        let Some(rest) = theme.strip_prefix(PIXEL_ART_WRAPPER_PREFIX) else {
            return theme;
        };
        if rest.len() > 7 {
            let split = rest.len() - 7;
            let tail = &rest[split..];
            if tail.starts_with('-') && tail[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
                return &rest[..split];
            }
        }
        rest
    }

    /// Returns the legacy (accent-less) wrapper icon theme name for `base_theme`.
    pub fn pixel_art_wrapper_name(base_theme: &str) -> String {
        if base_theme.starts_with(PIXEL_ART_WRAPPER_PREFIX) {
            base_theme.to_string()
        } else {
            format!("{PIXEL_ART_WRAPPER_PREFIX}{base_theme}")
        }
    }

    /// Returns the accent-colored wrapper icon theme name (`Ringo-PixelArt-<base>-<rrggbb>`).
    pub fn pixel_art_wrapper_name_for_accent(base_theme: &str, accent_hex: &str) -> String {
        let base = strip_pixel_art_wrapper(base_theme);
        format!(
            "{PIXEL_ART_WRAPPER_PREFIX}{base}-{}",
            accent_hex_slug(accent_hex)
        )
    }
}

pub mod widget_style {
    pub const KEY: &str = "widget-style";
    pub const DEFAULT: &str = "default";
    pub const PIXEL_ART: &str = "pixel-art";

    /// Normalizes a raw `widget-style` value to `"pixel-art"` or `"default"`.
    pub fn normalize(raw: &str) -> &'static str {
        if raw.trim().eq_ignore_ascii_case(PIXEL_ART) {
            PIXEL_ART
        } else {
            DEFAULT
        }
    }

    /// Returns `true` when `raw` selects the 16-bit pixel-art widget design.
    pub fn is_pixel_art(raw: &str) -> bool {
        normalize(raw) == PIXEL_ART
    }
}

pub mod state {
    use std::path::{Path, PathBuf};

    pub const APPEARANCE_STATE_DIR: &str = "ringo-appearance-apply";
    pub const MATUGEN_PALETTE_FILE: &str = "matugen-palette.json";
    pub const ACCENT_FILE: &str = "accent.json";
    pub const MATUGEN_CACHE_FILE: &str = "matugen-cache.json";

    pub fn appearance_state_dir(state_home: &Path) -> PathBuf {
        state_home.join(APPEARANCE_STATE_DIR)
    }

    pub fn matugen_palette_path(state_home: &Path) -> PathBuf {
        appearance_state_dir(state_home).join(MATUGEN_PALETTE_FILE)
    }

    pub fn accent_state_path(state_home: &Path) -> PathBuf {
        appearance_state_dir(state_home).join(ACCENT_FILE)
    }
}

pub mod color {
    /// Parses `#RRGGBB` or `#RGB` (with or without leading `#`) into `[r, g, b]`.
    pub fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
        let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        match s.len() {
            3 => {
                let mut ch = s.chars();
                let r = ch.next()?.to_digit(16)? as u8;
                let g = ch.next()?.to_digit(16)? as u8;
                let b = ch.next()?.to_digit(16)? as u8;
                Some([r * 17, g * 17, b * 17])
            }
            6 => {
                let n = u32::from_str_radix(s, 16).ok()?;
                Some([((n >> 16) & 0xff) as u8, ((n >> 8) & 0xff) as u8, (n & 0xff) as u8])
            }
            _ => None,
        }
    }

    /// Parses a hex color string into normalized `[0.0..=1.0; 3]`.
    pub fn hex_to_rgb01(hex: &str) -> Option<[f64; 3]> {
        parse_hex_rgb(hex).map(|[r, g, b]| [r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0])
    }

    /// Formats `[r, g, b]` as lowercase `#rrggbb`.
    pub fn rgb_to_hex([r, g, b]: [u8; 3]) -> String {
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    /// Converts `[r, g, b]` into `(h in 0..360, s in 0..=1, v in 0..=1)`.
    pub fn rgb_to_hsv([r, g, b]: [u8; 3]) -> (f64, f64, f64) {
        let rf = r as f64 / 255.0;
        let gf = g as f64 / 255.0;
        let bf = b as f64 / 255.0;
        let mx = rf.max(gf).max(bf);
        let mn = rf.min(gf).min(bf);
        let d = mx - mn;
        let mut h = if d == 0.0 {
            0.0
        } else if mx == rf {
            ((gf - bf) / d).rem_euclid(6.0)
        } else if mx == gf {
            (bf - rf) / d + 2.0
        } else {
            (rf - gf) / d + 4.0
        };
        h *= 60.0;
        let s = if mx == 0.0 { 0.0 } else { d / mx };
        (h, s, mx)
    }

    /// Converts `(h, s, v)` back to `[r, g, b]` using round-ties-even rounding.
    pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [u8; 3] {
        let h = h.rem_euclid(360.0);
        let s = s.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let c = v * s;
        let x = v * s * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
        let m = v * (1.0 - s);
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
        [
            ((r + m) * 255.0).round_ties_even().clamp(0.0, 255.0) as u8,
            ((g + m) * 255.0).round_ties_even().clamp(0.0, 255.0) as u8,
            ((b + m) * 255.0).round_ties_even().clamp(0.0, 255.0) as u8,
        ]
    }

    fn hue_delta_deg(from: f64, to: f64) -> f64 {
        let mut d = (to - from).rem_euclid(360.0);
        if d > 180.0 {
            d -= 360.0;
        }
        d
    }

    /// Builds a crisp 5-tone Icons8 `Color Pixels` palette synced to `accent_rgb`:
    /// `[ink, shadow, accent, tint, paper]`.
    pub fn icons8_accent_palette(accent_rgb: [u8; 3]) -> [[u8; 3]; 5] {
        let (h, s, v) = rgb_to_hsv(accent_rgb);
        let is_neutral = s < 0.08;
        let s_hero = if is_neutral {
            s.max(0.10)
        } else {
            s.clamp(0.55, 0.90)
        };
        let v_hero = v.clamp(0.68, 0.94);
        let cool_dir = if is_neutral {
            0.0
        } else {
            hue_delta_deg(h, 240.0).signum()
        };
        let warm_dir = if is_neutral {
            0.0
        } else {
            hue_delta_deg(h, 50.0).signum()
        };

        let ink_raw = hsv_to_rgb(h + cool_dir * 14.0, (s_hero * 0.72).clamp(0.08, 0.75), 0.16);
        let ink = [
            (ink_raw[0] as f32 * 0.70 + 18.0 * 0.30).round().clamp(0.0, 255.0) as u8,
            (ink_raw[1] as f32 * 0.70 + 18.0 * 0.30).round().clamp(0.0, 255.0) as u8,
            (ink_raw[2] as f32 * 0.70 + 30.0 * 0.30).round().clamp(0.0, 255.0) as u8,
        ];
        let shadow = hsv_to_rgb(h + cool_dir * 8.0, (s_hero * 0.95).clamp(0.10, 0.92), 0.42);
        let accent = hsv_to_rgb(h, s_hero, v_hero);
        let tint = hsv_to_rgb(h + warm_dir * 6.0, (s_hero * 0.40).clamp(0.05, 0.45), 0.92);
        let paper = [
            (255.0 * 0.92 + accent_rgb[0] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
            (255.0 * 0.92 + accent_rgb[1] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
            (255.0 * 0.92 + accent_rgb[2] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
        ];

        [ink, shadow, accent, tint, paper]
    }
}

pub mod matugen {
    use std::path::Path;

    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct MatugenModeTokens {
        pub primary: Option<String>,
        pub on_primary: Option<String>,
        pub primary_container: Option<String>,
        pub surface: Option<String>,
        pub surface_container: Option<String>,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct MatugenPaletteFile {
        #[serde(default)]
        pub active: bool,
        pub light: Option<MatugenModeTokens>,
        pub dark: Option<MatugenModeTokens>,
    }

    pub fn load_matugen_palette(path: &Path) -> Option<MatugenPaletteFile> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

pub mod manual_palette {
    use serde::{Deserialize, Serialize};

    use crate::color;

    pub const MANUAL_PALETTE_KEY: &str = "manual-accent-palette";

    /// Normalizes `#RGB`, `#RRGGBB`, or `RRGGBB` into lowercase `#rrggbb`.
    pub fn normalize_hex(raw: &str) -> Option<String> {
        color::parse_hex_rgb(raw).map(color::rgb_to_hex)
    }

    fn relative_luminance([r, g, b]: [u8; 3]) -> f64 {
        let lin = |u: u8| -> f64 {
            let v = u as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Returns `#ffffff` or `#1c1c1e`, whichever has higher WCAG contrast on `bg_hex`.
    pub fn auto_on_color(bg_hex: &str) -> &'static str {
        let Some(bg) = color::parse_hex_rgb(bg_hex) else {
            return "#ffffff";
        };
        let white = [255, 255, 255];
        let dark = [0x1c, 0x1c, 0x1e];
        if contrast_ratio(white, bg) >= contrast_ratio(dark, bg) {
            "#ffffff"
        } else {
            "#1c1c1e"
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ManualModeColors {
        pub primary: String,
        pub on_primary: String,
        pub secondary: String,
        pub tertiary: String,
        pub surface: String,
        pub surface_container: String,
        pub on_surface: String,
        pub on_surface_variant: String,
        pub outline: String,
        pub error: String,
    }

    impl ManualModeColors {
        pub fn default_light() -> Self {
            Self {
                primary: "#0079fe".to_string(),
                on_primary: "#ffffff".to_string(),
                secondary: "#5856d6".to_string(),
                tertiary: "#00a2c7".to_string(),
                surface: "#f5f5f7".to_string(),
                surface_container: "#e9e9ee".to_string(),
                on_surface: "#1c1c1e".to_string(),
                on_surface_variant: "#5c5c66".to_string(),
                outline: "#b9b9c2".to_string(),
                error: "#e62d42".to_string(),
            }
        }

        pub fn default_dark() -> Self {
            Self {
                primary: "#0a84ff".to_string(),
                on_primary: "#ffffff".to_string(),
                secondary: "#5e5ce6".to_string(),
                tertiary: "#64d2ff".to_string(),
                surface: "#1e1e24".to_string(),
                surface_container: "#2c2c34".to_string(),
                on_surface: "#f5f5f7".to_string(),
                on_surface_variant: "#a1a1aa".to_string(),
                outline: "#4c4c56".to_string(),
                error: "#ff453a".to_string(),
            }
        }

        pub fn get(&self, role: &str) -> &str {
            match role {
                "primary" => &self.primary,
                "on_primary" => &self.on_primary,
                "secondary" => &self.secondary,
                "tertiary" => &self.tertiary,
                "surface" => &self.surface,
                "surface_container" => &self.surface_container,
                "on_surface" => &self.on_surface,
                "on_surface_variant" => &self.on_surface_variant,
                "outline" => &self.outline,
                "error" => &self.error,
                _ => &self.primary,
            }
        }

        pub fn set(&mut self, role: &str, value: String) -> bool {
            let Some(norm) = normalize_hex(&value) else {
                return false;
            };
            match role {
                "primary" => self.primary = norm,
                "on_primary" => self.on_primary = norm,
                "secondary" => self.secondary = norm,
                "tertiary" => self.tertiary = norm,
                "surface" => self.surface = norm,
                "surface_container" => self.surface_container = norm,
                "on_surface" => self.on_surface = norm,
                "on_surface_variant" => self.on_surface_variant = norm,
                "outline" => self.outline = norm,
                "error" => self.error = norm,
                _ => return false,
            }
            true
        }

        fn sanitized_from_value(val: Option<&serde_json::Value>, fallback: &Self) -> Self {
            let pick = |key: &str, fb: &str| -> String {
                val.and_then(|v| v.get(key))
                    .and_then(|v| v.as_str())
                    .and_then(normalize_hex)
                    .unwrap_or_else(|| fb.to_string())
            };
            Self {
                primary: pick("primary", &fallback.primary),
                on_primary: pick("on_primary", &fallback.on_primary),
                secondary: pick("secondary", &fallback.secondary),
                tertiary: pick("tertiary", &fallback.tertiary),
                surface: pick("surface", &fallback.surface),
                surface_container: pick("surface_container", &fallback.surface_container),
                on_surface: pick("on_surface", &fallback.on_surface),
                on_surface_variant: pick("on_surface_variant", &fallback.on_surface_variant),
                outline: pick("outline", &fallback.outline),
                error: pick("error", &fallback.error),
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ManualPaletteConfig {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub theme: Option<String>,
        pub light: ManualModeColors,
        pub dark: ManualModeColors,
    }

    impl Default for ManualPaletteConfig {
        fn default() -> Self {
            Self {
                theme: None,
                light: ManualModeColors::default_light(),
                dark: ManualModeColors::default_dark(),
            }
        }
    }

    impl ManualPaletteConfig {
        /// Parses a JSON string into a normalized `ManualPaletteConfig`.
        /// Missing or invalid color fields fall back to mode defaults.
        /// Returns `None` for empty or unparseable JSON inputs.
        pub fn from_json(raw: &str) -> Option<Self> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
            if !val.is_object() {
                return None;
            }
            let theme = val
                .get("theme")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let light = ManualModeColors::sanitized_from_value(
                val.get("light"),
                &ManualModeColors::default_light(),
            );
            let dark = ManualModeColors::sanitized_from_value(
                val.get("dark"),
                &ManualModeColors::default_dark(),
            );
            Some(Self { theme, light, dark })
        }

        pub fn to_json(&self) -> String {
            serde_json::to_string(self).unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        color, emblem, icon_style, manual_palette, matugen, notifications, schemas, state,
        widget_style,
    };

    #[test]
    fn icon_style_helpers_normalize_and_wrap() {
        assert_eq!(icon_style::normalize("pixel-art"), icon_style::PIXEL_ART);
        assert_eq!(icon_style::normalize("  PIXEL-ART "), icon_style::PIXEL_ART);
        assert_eq!(icon_style::normalize("default"), icon_style::DEFAULT);
        assert_eq!(icon_style::normalize("unknown"), icon_style::DEFAULT);
        assert_eq!(icon_style::normalize(""), icon_style::DEFAULT);

        assert_eq!(icon_style::accent_hex_slug("#E62D42"), "e62d42");
        assert_eq!(icon_style::accent_hex_slug("#f0a"), "ff00aa");
        assert_eq!(icon_style::accent_hex_slug("invalid"), "3584e4");
        assert_eq!(
            icon_style::pixel_art_theme_name_for_accent("#e62d42"),
            "Ringo-Icons-PixelArt-e62d42"
        );

        assert_eq!(
            icon_style::strip_pixel_art_wrapper("Ringo-PixelArt-Ringo-Dark-blue"),
            "Ringo-Dark-blue"
        );
        assert_eq!(
            icon_style::strip_pixel_art_wrapper("Ringo-PixelArt-Ringo-Dark-blue-3584e4"),
            "Ringo-Dark-blue"
        );
        assert_eq!(
            icon_style::strip_pixel_art_wrapper("Ringo-PixelArt-Ringo-Dark-matugen-a51d4f76-ffb3af"),
            "Ringo-Dark-matugen-a51d4f76"
        );
        assert_eq!(
            icon_style::strip_pixel_art_wrapper("Ringo-PixelArt-Ringo-Dark-matugen-a51d4f76"),
            "Ringo-Dark-matugen-a51d4f76"
        );
        assert_eq!(
            icon_style::strip_pixel_art_wrapper("Ringo-Dark-blue"),
            "Ringo-Dark-blue"
        );
        assert_eq!(
            icon_style::pixel_art_wrapper_name("Ringo-Dark-blue"),
            "Ringo-PixelArt-Ringo-Dark-blue"
        );
        assert_eq!(
            icon_style::pixel_art_wrapper_name("Ringo-PixelArt-Ringo-Dark-blue"),
            "Ringo-PixelArt-Ringo-Dark-blue"
        );
        assert_eq!(
            icon_style::pixel_art_wrapper_name_for_accent("Ringo-Dark-blue", "#E62D42"),
            "Ringo-PixelArt-Ringo-Dark-blue-e62d42"
        );
        assert_eq!(
            icon_style::pixel_art_wrapper_name_for_accent(
                "Ringo-PixelArt-Ringo-Dark-matugen-a51d4f76-3584e4",
                "#ffb3af"
            ),
            "Ringo-PixelArt-Ringo-Dark-matugen-a51d4f76-ffb3af"
        );
    }

    #[test]
    fn schema_and_state_paths_match_contract() {
        assert_eq!(schemas::DESKTOP, "org.ringo.shell.extensions.desktop");
        assert_eq!(schemas::LIQUID_GLASS, "org.ringo.shell.extensions.liquid-glass");
        assert_eq!(schemas::LIQUID_GLASS_UUID, "liquid-glass@ringo.local");
        assert_eq!(
            state::matugen_palette_path(Path::new("/tmp/state")),
            Path::new("/tmp/state/ringo-appearance-apply/matugen-palette.json")
        );
        assert_eq!(
            state::accent_state_path(Path::new("/tmp/state")),
            Path::new("/tmp/state/ringo-appearance-apply/accent.json")
        );
    }

    #[test]
    fn hex_round_trip_and_validation() {
        assert_eq!(color::parse_hex_rgb("#f6f6f8"), Some([246, 246, 248]));
        assert_eq!(color::parse_hex_rgb("#abc"), Some([0xaa, 0xbb, 0xcc]));
        assert_eq!(color::parse_hex_rgb("123456"), Some([0x12, 0x34, 0x56]));
        assert_eq!(color::parse_hex_rgb("zzzzzz"), None);
        assert_eq!(color::rgb_to_hex([246, 246, 248]), "#f6f6f8");
        let rgb = color::hex_to_rgb01("#ff0080").unwrap();
        assert!((rgb[0] - 1.0).abs() < 1e-6);
        assert!(rgb[1].abs() < 1e-6);
        assert!((rgb[2] - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn matugen_palette_round_trips_json() {
        let palette = matugen::MatugenPaletteFile {
            active: true,
            light: Some(matugen::MatugenModeTokens {
                primary: Some("#904a47".into()),
                on_primary: Some("#ffffff".into()),
                primary_container: Some("#ffdad7".into()),
                surface: Some("#fff8f7".into()),
                surface_container: Some("#fceae8".into()),
            }),
            dark: Some(matugen::MatugenModeTokens {
                primary: Some("#ffb3af".into()),
                on_primary: Some("#571d1d".into()),
                primary_container: None,
                surface: Some("#1a1111".into()),
                surface_container: Some("#271d1d".into()),
            }),
        };
        let encoded = serde_json::to_string(&palette).unwrap();
        let decoded: matugen::MatugenPaletteFile = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, palette);
    }

    #[test]
    fn manual_palette_helpers_and_json_round_trip() {
        assert_eq!(manual_palette::normalize_hex("#ABC"), Some("#aabbcc".to_string()));
        assert_eq!(manual_palette::normalize_hex("7AA2F7"), Some("#7aa2f7".to_string()));
        assert_eq!(manual_palette::normalize_hex("invalid"), None);

        assert_eq!(manual_palette::auto_on_color("#1a1b26"), "#ffffff");
        assert_eq!(manual_palette::auto_on_color("#e1e2e7"), "#1c1c1e");

        let mut cfg = manual_palette::ManualPaletteConfig::default();
        cfg.theme = Some("tokyonight".to_string());
        assert!(cfg.dark.set("primary", "#7AA2F7".to_string()));
        assert!(!cfg.dark.set("primary", "not-a-color".to_string()));
        let encoded = cfg.to_json();
        let decoded = manual_palette::ManualPaletteConfig::from_json(&encoded).unwrap();
        assert_eq!(decoded, cfg);

        // Missing/invalid fields fall back cleanly to defaults.
        let partial = manual_palette::ManualPaletteConfig::from_json(
            r##"{"theme":"  ","light":{"primary":"#f0a"},"dark":{"primary":"bad"}}"##,
        )
        .unwrap();
        assert_eq!(partial.theme, None);
        assert_eq!(partial.light.primary, "#ff00aa");
        assert_eq!(
            partial.dark.primary,
            manual_palette::ManualModeColors::default_dark().primary
        );
        assert_eq!(partial.light.surface, manual_palette::ManualModeColors::default_light().surface);
        assert!(manual_palette::ManualPaletteConfig::from_json("").is_none());
        assert!(manual_palette::ManualPaletteConfig::from_json("[]").is_none());
        assert!(manual_palette::ManualPaletteConfig::from_json("{bad").is_none());
    }

    #[test]
    fn emblem_grid_is_canonical_20x20_unbitten() {
        let lines = emblem::grid_rows();
        assert_eq!(lines.len(), 20);
        for (row, line) in lines.iter().enumerate() {
            assert_eq!(line.chars().count(), 20, "row {row} width mismatch");
            assert!(
                line.chars()
                    .all(|c| matches!(c, '.' | '0'..='4' | 'A'..='E')),
                "row {row} contains invalid char: {line}"
            );
        }

        let (cols, rows, spans) = emblem::silhouette_spans();
        assert_eq!(cols, 20);
        assert_eq!(rows, 20);
        let is_lit = |col: usize, row: usize| -> bool {
            spans
                .iter()
                .any(|&(r, s, e)| r == row && col >= s && col < e)
        };

        // Strict left-right symmetry on body rows 4..20 confirms no bite.
        for row in 4..20 {
            for col in 0..20 {
                assert_eq!(
                    is_lit(col, row),
                    is_lit(19 - col, row),
                    "row {row} col {col} is asymmetric"
                );
            }
        }

        // Plump symmetric cheeks at col 0 and col 19 on rows 8..=12.
        for row in 8..=12 {
            assert!(is_lit(0, row), "left cheek missing at row {row}");
            assert!(is_lit(19, row), "right cheek missing at row {row}");
        }

        // Leaf & stem on rows 0..=3.
        assert!(is_lit(11, 0) && is_lit(12, 0));
        assert!(is_lit(10, 1) && is_lit(11, 1) && is_lit(12, 1));
        assert!(is_lit(9, 2) && is_lit(10, 2) && is_lit(11, 2));
        assert!(is_lit(9, 3) && is_lit(10, 3));

        // Twin bottom lobes on row 19 (5..=7 and 12..=14).
        for col in 0..20 {
            let expected = (5..=7).contains(&col) || (12..=14).contains(&col);
            assert_eq!(is_lit(col, 19), expected, "row 19 col {col}");
        }

        let lit_count: usize = spans.iter().map(|&(_, s, e)| e - s).sum();
        assert_eq!(lit_count, 268);
    }

    #[test]
    fn notification_app_and_child_id_canonicalization() {
        assert_eq!(
            notifications::normalize_app_id("com.spotify.Client.desktop"),
            "com.spotify.Client"
        );
        assert_eq!(
            notifications::normalize_app_id("  com.spotify.Client  "),
            "com.spotify.Client"
        );
        assert_eq!(
            notifications::desktop_id_for_app_id("com.spotify.Client"),
            "com.spotify.Client.desktop"
        );
        assert_eq!(
            notifications::desktop_id_for_app_id("com.spotify.Client.desktop"),
            "com.spotify.Client.desktop"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("com.spotify.Client.desktop"),
            "com-spotify-client"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("org.localsend.localsend_app.desktop"),
            "org-localsend-localsend-app"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("amdgpu_top.desktop"),
            "amdgpu-top"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("com.usebottles.bottles.LINE.desktop"),
            "com-usebottles-bottles-line"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("org.nixos.SystemSettings.desktop"),
            "org-nixos-systemsettings"
        );
        assert_eq!(
            notifications::child_id_for_desktop_id("ai.opencode.desktop.desktop"),
            "ai-opencode-desktop"
        );
        assert_eq!(
            notifications::app_settings_path("com-spotify-client"),
            "/org/gnome/desktop/notifications/application/com-spotify-client/"
        );
    }

    #[test]
    fn widget_style_and_icons8_palette_contract() {
        assert_eq!(widget_style::normalize("pixel-art"), widget_style::PIXEL_ART);
        assert_eq!(widget_style::normalize(" PIXEL-ART "), widget_style::PIXEL_ART);
        assert_eq!(widget_style::normalize("default"), widget_style::DEFAULT);
        assert_eq!(widget_style::normalize("invalid"), widget_style::DEFAULT);
        assert_eq!(widget_style::normalize(""), widget_style::DEFAULT);
        assert!(widget_style::is_pixel_art("pixel-art"));
        assert!(!widget_style::is_pixel_art("default"));

        for rgb in [[0x35, 0x84, 0xe4], [0xe6, 0x2d, 0x42], [0x6f, 0x83, 0x96]] {
            let (h, s, v) = color::rgb_to_hsv(rgb);
            assert!((0.0..360.0).contains(&h));
            let rt = color::hsv_to_rgb(h, s, v);
            for i in 0..3 {
                assert!(rgb[i].abs_diff(rt[i]) <= 1, "hsv roundtrip diff for {rgb:?} -> {rt:?}");
            }

            let pal = color::icons8_accent_palette(rgb);
            let luma = |[r, g, b]: [u8; 3]| -> f64 {
                0.2126 * (r as f64) + 0.7152 * (g as f64) + 0.0722 * (b as f64)
            };
            assert!(luma(pal[0]) < luma(pal[1]), "ink < shadow failed for {rgb:?}: {pal:?}");
            assert!(luma(pal[1]) < luma(pal[2]), "shadow < accent failed for {rgb:?}: {pal:?}");
            assert!(luma(pal[2]) < luma(pal[3]), "accent < tint failed for {rgb:?}: {pal:?}");
            assert!(luma(pal[3]) < luma(pal[4]), "tint < paper failed for {rgb:?}: {pal:?}");
        }
    }
}
