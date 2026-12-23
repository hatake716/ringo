//! Synthesizes a WCAG-contrast-checked 16-color Linux VT palette for `tuigreet`
//! synchronized with 5 active Ringo accent colors (derived from fixed 9 colors,
//! Matugen dynamic wallpaper palette, or manual/Neovim custom palette).
//!
//! ANSI slot mapping (Linux VT safe — normal slots 1..5 work as both FG and BG):
//!   0  (black)        : deep accent-tinted obsidian backdrop & container
//!   1  (red)          : Accent 4 (`error` / traffic-light red / stripe 4)
//!   2  (green)        : Accent 1 (`tertiary` / traffic-light green / stripe 1)
//!   3  (yellow)       : Accent 2 (`primary` in Matugen/Manual / traffic-light yellow / stripe 2)
//!   4  (blue)         : Accent 3 (5th bridge or fixed `primary` / stripe 3)
//!   5  (magenta)      : Accent 5 (`secondary` / stripe 5)
//!   6  (cyan)         : soft primary accent highlight (`greet` fallback)
//!   7  (gray)         : secondary label text (`prompt` / `action`)
//!   8  (darkgray)     : accent-tinted login card border
//!   9  (lightred)     : Specular highlight for Accent 4
//!   10 (lightgreen)   : Specular highlight for Accent 1
//!   11 (lightyellow)  : Specular highlight for Accent 2
//!   12 (lightblue)    : vivid primary accent (`button` / `title`)
//!   13 (lightmagenta) : Specular highlight for Accent 5
//!   14 (lightcyan)    : Specular highlight for Accent 3
//!   15 (white)        : primary text (`time` / `text` / `input`)

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage};

use crate::matugen::Rgb;

pub const DEFAULT_STATE_DIR: &str = "/home/takeshi/.local/state/ringo-appearance-apply";
pub const DEFAULT_OUTPUT_PATH: &str = "/var/lib/ringo-tuigreet/palette.txt";
pub const DEFAULT_FASTFETCH_LOGO_PATH: &str = "/var/lib/ringo-tuigreet/fastfetch-logo.txt";
pub const DEFAULT_PLYMOUTH_LOGO_PATH: &str = "/var/lib/ringo-tuigreet/plymouth-logo.png";
pub const DEFAULT_PLYMOUTH_RUNTIME_LOGO_PATH: &str = "/run/plymouth/ringo-theme/ringo-logo.png";
pub const PLYMOUTH_LOGO_CELL_PX: u32 = 25;
pub const RINGO_EMBLEM_GRID_RAW: &str = ringo_common::emblem::GRID_RAW;
pub const FALLBACK_ACCENT_HEX: &str = "#0a84ff";
const MAX_STATE_BYTES: u64 = 1024 * 1024;

/// Default 5-accent macOS Blue (`#0a84ff`) prism VT palette matching
/// `build_vt_palette("#0a84ff", None)` and `console.colors` in `tuigreet.nix`.
pub const DEFAULT_VT_PALETTE: [&str; 16] = [
    "0d1a2a", // 0: black (deep obsidian blue backdrop)
    "5b76ff", // 1: red (Accent 4: Indigo)
    "29ffe3", // 2: green (Accent 1: Aqua Teal)
    "19d1ff", // 3: yellow (Accent 2: Sky Cyan)
    "0a84ff", // 4: blue (Accent 3: macOS System Blue)
    "8966ff", // 5: magenta (Accent 5: Violet)
    "60afff", // 6: cyan (soft accent highlight)
    "999ea9", // 7: gray (secondary label)
    "4b63ab", // 8: darkgray (accent-tinted border)
    "8fa2ff", // 9: lightred (Specular 4)
    "6dffec", // 10: lightgreen (Specular 1)
    "63e0ff", // 11: lightyellow (Specular 2)
    "168aff", // 12: lightblue (button / title accent)
    "af97ff", // 13: lightmagenta (Specular 5)
    "58abff", // 14: lightcyan (Specular 3)
    "f3f4f8", // 15: white (primary text)
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatugenDarkHints {
    pub primary: Option<String>,
    pub secondary: Option<String>,
    pub tertiary: Option<String>,
    pub surface: Option<String>,
    pub surface_container_lowest: Option<String>,
    pub outline: Option<String>,
    pub on_surface: Option<String>,
    pub on_surface_variant: Option<String>,
    pub error: Option<String>,
}

fn parse_rgb(raw: &str) -> Option<Rgb> {
    let trimmed = raw.trim();
    if let Some(rgb) = Rgb::from_hex(trimmed) {
        return Some(rgb);
    }
    ringo_common::color::parse_hex_rgb(trimmed).map(|[r, g, b]| Rgb { r, g, b })
}

fn rgb_to_hsl(rgb: Rgb) -> (f64, f64, f64) {
    let r = (rgb.r as f64) / 255.0;
    let g = (rgb.g as f64) / 255.0;
    let b = (rgb.b as f64) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) * 0.5;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = if l <= 0.5 {
        d / (max + min)
    } else {
        d / (2.0 - max - min)
    };
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    ((h * 60.0).rem_euclid(360.0), s, l)
}

fn hsl_to_rgb(h_deg: f64, s: f64, l: f64) -> Rgb {
    let h = h_deg.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c * 0.5;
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
    Rgb {
        r: ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        g: ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        b: ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    }
}

fn shift_hsl(rgb: Rgb, dh: f64, ds: f64, dl: f64) -> Rgb {
    let (h, s, l) = rgb_to_hsl(rgb);
    hsl_to_rgb(h + dh, s + ds, l + dl)
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

fn shortest_hue_midpoint(a: f64, b: f64) -> f64 {
    let diff = (b - a + 540.0).rem_euclid(360.0) - 180.0;
    (a + diff * 0.5).rem_euclid(360.0)
}

fn largest_gap_midpoint(hues: &[f64]) -> f64 {
    let mut sorted = hues.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut best_gap = -1.0;
    let mut best_mid = 0.0;
    for i in 0..sorted.len() {
        let cur = sorted[i];
        let next = if i + 1 < sorted.len() {
            sorted[i + 1]
        } else {
            sorted[0] + 360.0
        };
        let gap = next - cur;
        if gap > best_gap {
            best_gap = gap;
            best_mid = (cur + gap * 0.5).rem_euclid(360.0);
        }
    }
    best_mid
}

/// Extracts or synthesizes 5 harmonious, distinct accent colors from `raw_primary`
/// and optional active Matugen/manual dark mode hints.
/// Returns `[accent_0, accent_1, accent_2, accent_3, accent_4]` mapped to VT slots `[2, 3, 4, 1, 5]`.
pub fn extract_five_accents(raw_primary: Rgb, hints: Option<&MatugenDarkHints>) -> [Rgb; 5] {
    if let Some(h) = hints {
        let c_primary = raw_primary;
        let c_secondary = h
            .secondary
            .as_deref()
            .and_then(parse_rgb)
            .unwrap_or_else(|| shift_hsl(raw_primary, 42.0, 0.0, 0.04));
        let c_tertiary = h
            .tertiary
            .as_deref()
            .and_then(parse_rgb)
            .unwrap_or_else(|| shift_hsl(raw_primary, -42.0, 0.0, 0.06));
        let c_error = h
            .error
            .as_deref()
            .and_then(parse_rgb)
            .unwrap_or_else(|| shift_hsl(raw_primary, 22.0, 0.05, 0.02));

        let (hp, sp, lp) = rgb_to_hsl(c_primary);
        let (he, se, le) = rgb_to_hsl(c_error);
        let (hs, _, _) = rgb_to_hsl(c_secondary);
        let (ht, _, _) = rgb_to_hsl(c_tertiary);
        let existing_hues = [hp, hs, ht, he];
        let gap_mid = largest_gap_midpoint(&existing_hues);
        let candidates = [
            shortest_hue_midpoint(hp, he),
            (hp + 32.0).rem_euclid(360.0),
            (hp + 328.0).rem_euclid(360.0),
            gap_mid,
        ];
        let chosen_h = candidates
            .into_iter()
            .find(|&cand| existing_hues.iter().all(|&eh| hue_distance(cand, eh) >= 18.0))
            .unwrap_or(gap_mid);
        let c_bridge = hsl_to_rgb(
            chosen_h,
            sp.max(se).clamp(0.65, 0.95),
            ((lp + le) * 0.5).clamp(0.54, 0.72),
        );

        [c_tertiary, c_primary, c_bridge, c_error, c_secondary]
    } else {
        let (h, s, _l) = rgb_to_hsl(raw_primary);
        if s < 0.18 {
            // Achromatic / slate / graphite: refined 5-tone titanium cool-silver harmony.
            [
                hsl_to_rgb((h + 336.0).rem_euclid(360.0), 0.24, 0.78),
                hsl_to_rgb((h + 348.0).rem_euclid(360.0), 0.22, 0.70),
                raw_primary,
                hsl_to_rgb((h + 16.0).rem_euclid(360.0), 0.26, 0.60),
                hsl_to_rgb((h + 32.0).rem_euclid(360.0), 0.28, 0.68),
            ]
        } else {
            // Chromatic fixed accent: 5-color macOS Liquid Glass prism centered on raw_primary.
            [
                shift_hsl(raw_primary, -38.0, 0.04, 0.06),
                shift_hsl(raw_primary, -18.0, 0.02, 0.03),
                raw_primary,
                shift_hsl(raw_primary, 20.0, 0.03, 0.02),
                shift_hsl(raw_primary, 44.0, 0.04, 0.05),
            ]
        }
    }
}

fn ensure_min_contrast(color: Rgb, bg: Rgb, min_ratio: f64, lighten: bool) -> Rgb {
    if color.contrast_ratio(bg) >= min_ratio {
        return color;
    }
    for step in 1..=20 {
        let t = (step as f64) * 0.05;
        let candidate = if lighten {
            color.mix_white(t)
        } else {
            color.mix_black(t)
        };
        if candidate.contrast_ratio(bg) >= min_ratio {
            return candidate;
        }
    }
    if lighten {
        Rgb { r: 255, g: 255, b: 255 }
    } else {
        Rgb { r: 0, g: 0, b: 0 }
    }
}

fn clamp_dark_luminance(color: Rgb, max_lum: f64) -> Rgb {
    if color.luminance() <= max_lum {
        return color;
    }
    for step in 1..=20 {
        let candidate = color.mix_black((step as f64) * 0.05);
        if candidate.luminance() <= max_lum {
            return candidate;
        }
    }
    Rgb { r: 0x0d, g: 0x11, b: 0x17 }
}

fn default_vt_colors() -> [Rgb; 16] {
    let mut out = [Rgb { r: 0, g: 0, b: 0 }; 16];
    for (i, hex) in DEFAULT_VT_PALETTE.iter().enumerate() {
        out[i] = parse_rgb(hex).expect("valid DEFAULT_VT_PALETTE entry");
    }
    out
}

/// Returns the default 16-color VT palette as `Rgb` values.
pub fn default_vt_palette_colors() -> [Rgb; 16] {
    default_vt_colors()
}

/// Returns the non-empty rows of the canonical 20×20 Ringo emblem bitmap.
pub fn emblem_grid() -> Vec<&'static str> {
    RINGO_EMBLEM_GRID_RAW
        .lines()
        .filter(|line| !line.is_empty())
        .collect()
}

/// Maps a Ringo emblem grid symbol to its corresponding VT palette slot color.
pub fn emblem_cell_color(ch: char, colors: &[Rgb; 16]) -> Option<Rgb> {
    match ch {
        '0' => Some(colors[2]),
        '1' => Some(colors[3]),
        '2' => Some(colors[4]),
        '3' => Some(colors[1]),
        '4' => Some(colors[5]),
        'A' => Some(colors[10]),
        'B' => Some(colors[11]),
        'C' => Some(colors[14]),
        'D' => Some(colors[9]),
        'E' => Some(colors[13]),
        _ => None,
    }
}

/// Renders the canonical 20×20 Ringo emblem as a 40×20 TrueColor block logo for fastfetch.
/// Transparent cells emit plain spaces with reset foreground so terminal backgrounds show through.
pub fn render_fastfetch_logo(colors: &[Rgb; 16]) -> String {
    let mut out = String::new();
    for line in emblem_grid() {
        let mut active: Option<Rgb> = None;
        for ch in line.chars() {
            match emblem_cell_color(ch, colors) {
                Some(c) => {
                    if active != Some(c) {
                        out.push_str(&format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b));
                        active = Some(c);
                    }
                    out.push_str("██");
                }
                None => {
                    if active.is_some() {
                        out.push_str("\x1b[0m");
                        active = None;
                    }
                    out.push_str("  ");
                }
            }
        }
        if active.is_some() {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
    out
}

/// Renders the canonical 20×20 Ringo emblem as a 500×500 transparent RGBA PNG for Plymouth.
pub fn render_plymouth_logo_png(colors: &[Rgb; 16]) -> Result<Vec<u8>, String> {
    let grid = emblem_grid();
    let rows = grid.len() as u32;
    let cols = grid.first().map(|r| r.chars().count()).unwrap_or(0) as u32;
    if rows == 0 || cols == 0 {
        return Err("ringo emblem grid is empty".to_string());
    }
    let width = cols * PLYMOUTH_LOGO_CELL_PX;
    let height = rows * PLYMOUTH_LOGO_CELL_PX;
    let mut img = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));

    for (row_idx, line) in grid.iter().enumerate() {
        for (col_idx, ch) in line.chars().enumerate() {
            if let Some(c) = emblem_cell_color(ch, colors) {
                let x0 = (col_idx as u32) * PLYMOUTH_LOGO_CELL_PX;
                let y0 = (row_idx as u32) * PLYMOUTH_LOGO_CELL_PX;
                let px = Rgba([c.r, c.g, c.b, 255]);
                for y in y0..(y0 + PLYMOUTH_LOGO_CELL_PX).min(height) {
                    for x in x0..(x0 + PLYMOUTH_LOGO_CELL_PX).min(width) {
                        img.put_pixel(x, y, px);
                    }
                }
            }
        }
    }

    let mut buf = Vec::new();
    let encoder = PngEncoder::new(&mut buf);
    encoder
        .write_image(img.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|e| format!("encode plymouth PNG: {e}"))?;
    Ok(buf)
}

/// Builds a contrast-checked 16-color macOS dark VT palette derived from `accent_hex`
/// (expanded into 5 harmonious accent colors + 5 specular highlights) and optional
/// active Matugen/manual dark mode color hints.
pub fn build_vt_palette(accent_hex: &str, hints: Option<&MatugenDarkHints>) -> [Rgb; 16] {
    let fallback = parse_rgb(FALLBACK_ACCENT_HEX).expect("valid fallback accent");
    let raw_accent = parse_rgb(accent_hex).unwrap_or(fallback);
    let obsidian = Rgb { r: 0x0d, g: 0x11, b: 0x17 };

    // Slot 0 (black): deep macOS obsidian backdrop tinted with active hue.
    let hint_bg = hints.and_then(|h| {
        h.surface_container_lowest
            .as_deref()
            .and_then(parse_rgb)
            .or_else(|| h.surface.as_deref().and_then(parse_rgb))
    });
    let bg = match hint_bg {
        Some(surface) => clamp_dark_luminance(surface, 0.03).blend(obsidian, 0.15),
        None => clamp_dark_luminance(obsidian.blend(raw_accent, 0.08), 0.03),
    };

    // 5 harmonious accent colors + 5 specular highlights.
    let five = extract_five_accents(raw_accent, hints);
    let a = [
        ensure_min_contrast(five[0], bg, 4.5, true),
        ensure_min_contrast(five[1], bg, 4.5, true),
        ensure_min_contrast(five[2], bg, 4.5, true),
        ensure_min_contrast(five[3], bg, 4.5, true),
        ensure_min_contrast(five[4], bg, 4.5, true),
    ];
    let hi = [
        ensure_min_contrast(a[0].mix_white(0.32), bg, 6.8, true),
        ensure_min_contrast(a[1].mix_white(0.32), bg, 6.8, true),
        ensure_min_contrast(a[2].mix_white(0.32), bg, 6.8, true),
        ensure_min_contrast(a[3].mix_white(0.32), bg, 6.8, true),
        ensure_min_contrast(a[4].mix_white(0.32), bg, 6.8, true),
    ];

    // Slot 12 (lightblue): vivid primary accent for button / title.
    let accent_vivid = ensure_min_contrast(raw_accent, bg, 5.0, true);
    // Slot 6 (cyan): soft primary accent highlight / greet fallback.
    let soft_accent = ensure_min_contrast(raw_accent.mix_white(0.32), bg, 7.5, true);

    // Slot 8 (darkgray): subtle border tinted with primary & accent 5.
    let border_base = hints
        .and_then(|h| h.outline.as_deref().and_then(parse_rgb))
        .map(|o| o.blend(raw_accent, 0.30).blend(a[4], 0.20))
        .unwrap_or_else(|| {
            Rgb { r: 0x3a, g: 0x3f, b: 0x4b }
                .blend(raw_accent, 0.35)
                .blend(a[4], 0.25)
        });
    let border = ensure_min_contrast(border_base, bg, 2.8, true);

    // Slot 15 (white): crisp primary text (time / text / input).
    let macos_white = Rgb { r: 0xf5, g: 0xf5, b: 0xf7 };
    let white_base = hints
        .and_then(|h| h.on_surface.as_deref().and_then(parse_rgb))
        .map(|s| s.blend(macos_white, 0.50))
        .unwrap_or_else(|| macos_white.blend(raw_accent.mix_white(0.85), 0.08));
    let white = ensure_min_contrast(white_base, bg, 12.0, true);

    // Slot 7 (gray): secondary label text (prompt / action).
    let gray_base = hints
        .and_then(|h| h.on_surface_variant.as_deref().and_then(parse_rgb))
        .unwrap_or_else(|| Rgb { r: 0x98, g: 0x98, b: 0x9d }.blend(raw_accent.mix_white(0.60), 0.12));
    let gray = ensure_min_contrast(gray_base, bg, 5.0, true);

    [
        bg,           // 0: black (backdrop & container)
        a[3],         // 1: red (Accent 4: error / traffic red / stripe 4)
        a[0],         // 2: green (Accent 1: tertiary / traffic green / stripe 1)
        a[1],         // 3: yellow (Accent 2: primary / traffic yellow / stripe 2)
        a[2],         // 4: blue (Accent 3: 5th bridge or fixed primary / stripe 3)
        a[4],         // 5: magenta (Accent 5: secondary / stripe 5)
        soft_accent,  // 6: cyan (soft accent / greet fallback)
        gray,         // 7: gray (prompt / action)
        border,       // 8: darkgray (login card border)
        hi[3],        // 9: lightred (Specular 4)
        hi[0],        // 10: lightgreen (Specular 1)
        hi[1],        // 11: lightyellow (Specular 2)
        accent_vivid, // 12: lightblue (button / title accent)
        hi[4],        // 13: lightmagenta (Specular 5)
        hi[2],        // 14: lightcyan (Specular 3)
        white,        // 15: white (time / text / input)
    ]
}

fn read_regular_file_bounded(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_STATE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn extract_str(val: &serde_json::Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_matugen_dark_hints(raw: &str) -> Option<MatugenDarkHints> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    if val.get("active").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let dark = val.get("dark")?;
    if !dark.is_object() {
        return None;
    }
    Some(MatugenDarkHints {
        primary: extract_str(dark, "primary"),
        secondary: extract_str(dark, "secondary"),
        tertiary: extract_str(dark, "tertiary"),
        surface: extract_str(dark, "surface"),
        surface_container_lowest: extract_str(dark, "surface_container_lowest"),
        outline: extract_str(dark, "outline"),
        on_surface: extract_str(dark, "on_surface"),
        on_surface_variant: extract_str(dark, "on_surface_variant"),
        error: extract_str(dark, "error"),
    })
}

fn parse_accent_json_color(raw: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    extract_str(&val, "color")
        .or_else(|| extract_str(&val, "light"))
        .or_else(|| extract_str(&val, "source"))
        .filter(|s| parse_rgb(s).is_some())
}

/// Resolves the 16-color VT palette from `ringo-appearance-apply` state files.
/// Falls back to `DEFAULT_VT_PALETTE` when no valid state file exists.
pub fn resolve_palette_from_state_dir(state_dir: &Path) -> [Rgb; 16] {
    let hints = read_regular_file_bounded(&state_dir.join("matugen-palette.json"))
        .and_then(|raw| parse_matugen_dark_hints(&raw));

    let accent_from_json = read_regular_file_bounded(&state_dir.join("accent.json"))
        .and_then(|raw| parse_accent_json_color(&raw));

    let accent_hex = accent_from_json.or_else(|| {
        hints
            .as_ref()
            .and_then(|h| h.primary.as_deref())
            .filter(|s| parse_rgb(s).is_some())
            .map(ToString::to_string)
    });

    match accent_hex {
        Some(hex) => build_vt_palette(&hex, hints.as_ref()),
        None => default_vt_colors(),
    }
}

/// Formats 16 ANSI colors as 16 plain lowercase 6-hex-digit lines (no `#`).
pub fn format_palette_file(colors: &[Rgb; 16]) -> String {
    let mut out = String::with_capacity(16 * 7);
    for c in colors {
        out.push_str(&format!("{:02x}{:02x}{:02x}\n", c.r, c.g, c.b));
    }
    out
}

/// Atomically writes `content` to `output_path` (`0644`), refusing symlinks.
/// Returns `Ok(true)` if the file changed, `Ok(false)` if already identical.
pub fn write_bytes_atomic(output_path: &Path, content: &[u8]) -> Result<bool, String> {
    match fs::symlink_metadata(output_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink output: {}", output_path.display()));
            }
            if meta.file_type().is_file() {
                if let Ok(existing) = fs::read(output_path) {
                    if existing == content {
                        return Ok(false);
                    }
                }
            } else {
                return Err(format!("output path is not a regular file: {}", output_path.display()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat {}: {e}", output_path.display())),
    }

    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Ok(pmeta) = fs::symlink_metadata(parent) {
        if pmeta.file_type().is_symlink() {
            return Err(format!("refusing symlink output directory: {}", parent.display()));
        }
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(parent)
        .map_err(|e| format!("create {}: {e}", parent.display()))?;

    let fname = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    let tmp_path = parent.join(format!(".{fname}.tmp.{}", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o644)
            .open(&tmp_path)
            .map_err(|e| format!("open temp {}: {e}", tmp_path.display()))?;
        f.write_all(content)
            .map_err(|e| format!("write temp {}: {e}", tmp_path.display()))?;
        f.flush()
            .map_err(|e| format!("flush temp {}: {e}", tmp_path.display()))?;
        drop(f);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("chmod temp {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, output_path)
            .map_err(|e| format!("rename to {}: {e}", output_path.display()))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res.map(|()| true)
}

/// Atomically writes `content` to `output_path` (`0644`), refusing symlinks.
/// Returns `Ok(true)` if the file changed, `Ok(false)` if already identical.
pub fn write_palette_atomic(output_path: &Path, content: &str) -> Result<bool, String> {
    write_bytes_atomic(output_path, content.as_bytes())
}

/// Output destinations synchronized from a single resolved Ringo accent palette.
pub struct SyncTargets<'a> {
    pub palette_path: &'a Path,
    pub fastfetch_logo_path: Option<&'a Path>,
    pub plymouth_logo_path: Option<&'a Path>,
    pub plymouth_runtime_logo_path: Option<&'a Path>,
}

/// Resolves the active Ringo accent palette from `state_dir` and writes all requested
/// tuigreet, fastfetch, and Plymouth assets atomically.
pub fn sync_tuigreet_assets(state_dir: &Path, targets: &SyncTargets<'_>) -> Result<bool, String> {
    let colors = resolve_palette_from_state_dir(state_dir);
    let mut changed = write_palette_atomic(targets.palette_path, &format_palette_file(&colors))?;

    if let Some(ff_path) = targets.fastfetch_logo_path {
        let logo = render_fastfetch_logo(&colors);
        changed |= write_bytes_atomic(ff_path, logo.as_bytes())?;
    }

    let needs_png =
        targets.plymouth_logo_path.is_some() || targets.plymouth_runtime_logo_path.is_some();
    if needs_png {
        let png = render_plymouth_logo_png(&colors)?;
        if let Some(pm_path) = targets.plymouth_logo_path {
            changed |= write_bytes_atomic(pm_path, &png)?;
        }
        if let Some(rt_path) = targets.plymouth_runtime_logo_path {
            if let Some(parent) = rt_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_dir()) {
                    changed |= write_bytes_atomic(rt_path, &png)?;
                }
            }
        }
    }

    Ok(changed)
}

/// Resolves the active Ringo accent palette from `state_dir` and writes it to `output_path`.
pub fn sync_tuigreet_palette(state_dir: &Path, output_path: &Path) -> Result<bool, String> {
    sync_tuigreet_assets(
        state_dir,
        &SyncTargets {
            palette_path: output_path,
            fastfetch_logo_path: None,
            plymouth_logo_path: None,
            plymouth_runtime_logo_path: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::os::unix::fs::symlink;

    use super::*;

    fn parse_palette_lines(text: &str) -> Vec<Rgb> {
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 16, "expected 16 palette lines");
        lines
            .into_iter()
            .map(|line| {
                assert_eq!(line.len(), 6, "invalid hex length: {line}");
                assert!(
                    line.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "expected lowercase hex: {line}"
                );
                Rgb::from_hex(&format!("#{line}")).expect("valid hex RGB")
            })
            .collect()
    }

    fn assert_five_accents_valid(label: &str, pal: &[Rgb; 16]) {
        let bg = pal[0];
        let accent_slots = [2usize, 3, 4, 1, 5];
        let hi_slots = [10usize, 11, 14, 9, 13];
        let mut seen = HashSet::new();
        for &slot in &accent_slots {
            assert!(
                pal[slot].contrast_ratio(bg) >= 4.5,
                "{label} accent slot {slot} ({}) contrast too low",
                pal[slot].hex()
            );
            assert!(
                seen.insert(pal[slot].hex()),
                "{label} accent slot {slot} duplicates another accent ({})",
                pal[slot].hex()
            );
        }
        for &slot in &hi_slots {
            assert!(
                pal[slot].contrast_ratio(bg) >= 6.8,
                "{label} highlight slot {slot} ({}) contrast too low",
                pal[slot].hex()
            );
        }
    }

    #[test]
    fn default_fallback_when_state_missing() {
        let td = tempfile::tempdir().unwrap();
        let out = td.path().join("out/palette.txt");
        assert!(sync_tuigreet_palette(td.path(), &out).unwrap());
        let text = fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, DEFAULT_VT_PALETTE);
        assert_eq!(
            format_palette_file(&build_vt_palette(FALLBACK_ACCENT_HEX, None))
                .lines()
                .collect::<Vec<_>>(),
            DEFAULT_VT_PALETTE
        );
        assert!(!sync_tuigreet_palette(td.path(), &out).unwrap());
    }

    #[test]
    fn fixed_accent_palette_syncs_and_meets_contrast() {
        let cases = [
            ("blue", "#3584e4"),
            ("yellow", "#ffbe00"),
            ("purple", "#9141ac"),
            ("slate", "#6f8396"),
        ];
        let mut blue_pal = None;
        let mut yellow_pal = None;

        for (name, hex) in cases {
            let pal = build_vt_palette(hex, None);
            let bg = pal[0];
            assert!(bg.luminance() <= 0.03, "{name} bg luminance too high: {}", bg.luminance());
            assert!(pal[15].contrast_ratio(bg) >= 12.0, "{name} text contrast");
            assert!(pal[7].contrast_ratio(bg) >= 5.0, "{name} prompt contrast");
            assert!(pal[12].contrast_ratio(bg) >= 5.0, "{name} button contrast");
            assert!(pal[6].contrast_ratio(bg) >= 7.5, "{name} greet contrast");
            assert!(pal[8].contrast_ratio(bg) >= 2.8, "{name} border contrast");
            assert_five_accents_valid(name, &pal);
            let formatted = format_palette_file(&pal);
            let parsed = parse_palette_lines(&formatted);
            assert_eq!(parsed.len(), 16);
            if name == "blue" {
                blue_pal = Some(pal);
            } else if name == "yellow" {
                yellow_pal = Some(pal);
            }
        }

        let b = blue_pal.unwrap();
        let y = yellow_pal.unwrap();
        assert_ne!(b[12], y[12], "button accent should differ between blue and yellow");
        assert_ne!(b[6], y[6], "greet accent should differ between blue and yellow");
    }

    #[test]
    fn matugen_and_manual_palette_hints_are_applied() {
        let td = tempfile::tempdir().unwrap();
        let state = td.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let out = td.path().join("tuigreet/palette.txt");

        fs::write(
            state.join("accent.json"),
            r##"{"version":1,"native":"yellow","color":"#ffbe00","light":"#c59407","source":"#ffbe00","mode":"manual"}"##,
        )
        .unwrap();
        fs::write(
            state.join("matugen-palette.json"),
            r##"{
              "active": true,
              "dark": {
                "primary": "#ffbe00",
                "secondary": "#c4a2ff",
                "tertiary": "#d7ffaf",
                "surface": "#282c34",
                "surface_container_lowest": "#1e2128",
                "outline": "#53535e",
                "on_surface": "#dacfe4",
                "on_surface_variant": "#888ca9",
                "error": "#ff5874"
              }
            }"##,
        )
        .unwrap();

        assert!(sync_tuigreet_palette(&state, &out).unwrap());
        let parsed_vec = parse_palette_lines(&fs::read_to_string(&out).unwrap());
        let parsed: [Rgb; 16] = parsed_vec.try_into().unwrap();
        assert!(parsed[0].luminance() <= 0.03);
        assert_eq!(parsed[2].hex(), "#d7ffaf", "Accent 1 should be Aurora tertiary");
        assert_eq!(parsed[3].hex(), "#ffbe00", "Accent 2 should be Aurora primary");
        assert_eq!(parsed[1].hex(), "#ff5874", "Accent 4 should be Aurora error");
        assert_eq!(parsed[5].hex(), "#c4a2ff", "Accent 5 should be Aurora secondary");
        assert_eq!(parsed[12].hex(), "#ffbe00", "button/title should match primary");
        assert_five_accents_valid("aurora", &parsed);

        // Idempotent second call reports no change.
        assert!(!sync_tuigreet_palette(&state, &out).unwrap());

        // Switching accent updates the file.
        fs::write(
            state.join("accent.json"),
            r##"{"version":1,"native":"purple","color":"#c061cb","light":"#9141ac"}"##,
        )
        .unwrap();
        fs::write(state.join("matugen-palette.json"), r#"{"active":false}"#).unwrap();
        assert!(sync_tuigreet_palette(&state, &out).unwrap());
        let parsed2: [Rgb; 16] = parse_palette_lines(&fs::read_to_string(&out).unwrap())
            .try_into()
            .unwrap();
        assert_ne!(parsed2[12], parsed[12]);
        assert!(parsed2[12].contrast_ratio(parsed2[0]) >= 5.0);
        assert!(parsed2[12].b > parsed2[12].g, "expected purple hue, got {}", parsed2[12].hex());
        assert_five_accents_valid("purple-fixed", &parsed2);
    }

    #[test]
    fn refuses_symlink_state_and_output() {
        let td = tempfile::tempdir().unwrap();
        let state = td.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let real_accent = td.path().join("real-accent.json");
        fs::write(&real_accent, r##"{"color":"#ff0000"}"##).unwrap();
        symlink(&real_accent, state.join("accent.json")).unwrap();

        // Symlinked accent.json must be ignored -> falls back to default blue palette.
        let pal = resolve_palette_from_state_dir(&state);
        assert_eq!(
            format_palette_file(&pal).lines().collect::<Vec<_>>(),
            DEFAULT_VT_PALETTE
        );

        // Symlinked output path must be refused.
        let real_out = td.path().join("real-out.txt");
        fs::write(&real_out, "untouched").unwrap();
        let sym_out = td.path().join("palette.txt");
        symlink(&real_out, &sym_out).unwrap();
        assert!(sync_tuigreet_palette(&state, &sym_out).is_err());
        assert_eq!(fs::read_to_string(&real_out).unwrap(), "untouched");
    }

    fn strip_ansi(input: &str) -> String {
        let mut out = String::new();
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn emblem_grid_is_canonical_20x20() {
        let grid = emblem_grid();
        assert_eq!(grid.len(), 20);
        for (row, line) in grid.iter().enumerate() {
            assert_eq!(line.chars().count(), 20, "row {row} width mismatch");
            assert!(
                line.chars()
                    .all(|c| matches!(c, '.' | '0'..='4' | 'A'..='E')),
                "row {row} contains invalid char: {line}"
            );
        }
        // Body rows 4..20 must be strictly left-right symmetric (unbitten).
        for row in 4..20 {
            let chars: Vec<char> = grid[row].chars().collect();
            for col in 0..20 {
                assert_eq!(
                    chars[col] != '.',
                    chars[19 - col] != '.',
                    "row {row} col {col} is asymmetric"
                );
            }
        }
        for row in 8..=12 {
            let chars: Vec<char> = grid[row].chars().collect();
            assert_ne!(chars[0], '.', "left cheek missing at row {row}");
            assert_ne!(chars[19], '.', "right cheek missing at row {row}");
        }
    }

    #[test]
    fn fastfetch_logo_has_exact_geometry_and_truecolor_codes() {
        let colors = default_vt_palette_colors();
        let logo = render_fastfetch_logo(&colors);
        let lines: Vec<&str> = logo.lines().collect();
        assert_eq!(lines.len(), 20);
        for (row, line) in lines.iter().enumerate() {
            let plain = strip_ansi(line);
            assert_eq!(plain.chars().count(), 40, "row {row} visible width != 40");
            assert!(
                plain.chars().all(|c| c == ' ' || c == '█'),
                "row {row} has unexpected char: {plain:?}"
            );
        }
        assert!(!logo.contains("48;"), "must not emit background color codes");
        assert!(!logo.contains("40m"), "must not emit black background code");
        for slot in [1usize, 2, 3, 4, 5, 9, 10, 11, 13, 14] {
            let c = colors[slot];
            let seq = format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b);
            assert!(logo.contains(&seq), "missing TrueColor sequence for slot {slot}: {seq:?}");
        }
    }

    #[test]
    fn plymouth_logo_png_matches_palette_and_dimensions() {
        let colors = default_vt_palette_colors();
        let png = render_plymouth_logo_png(&colors).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(img.width(), 500);
        assert_eq!(img.height(), 500);
        assert_eq!(img.get_pixel(0, 0).0[3], 0, "corner must be transparent");

        let checks = [
            ('A', 10usize, 280u32, 12u32), // col 11, row 0
            ('0', 2usize, 305u32, 12u32),  // col 12, row 0
            ('1', 3usize, 30u32, 180u32),  // col 1, row 7
            ('2', 4usize, 12u32, 260u32),  // col 0, row 10
            ('2', 4usize, 487u32, 260u32), // col 19, row 10 (right cheek, unbitten)
            ('3', 1usize, 30u32, 330u32),  // col 1, row 13
            ('4', 5usize, 60u32, 410u32),  // col 2, row 16
        ];
        for (sym, slot, x, y) in checks {
            let c = colors[slot];
            assert_eq!(
                img.get_pixel(x, y).0,
                [c.r, c.g, c.b, 255],
                "pixel ({x},{y}) for '{sym}' slot {slot} mismatch"
            );
        }
    }

    #[test]
    fn sync_tuigreet_assets_writes_all_targets_and_refuses_symlinks() {
        let td = tempfile::tempdir().unwrap();
        let state = td.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let out_dir = td.path().join("out");
        let rt_dir = td.path().join("runtime");

        let palette_path = out_dir.join("palette.txt");
        let ff_path = out_dir.join("fastfetch-logo.txt");
        let pm_path = out_dir.join("plymouth-logo.png");
        let rt_path = rt_dir.join("ringo-logo.png");

        // Runtime dir missing -> skipped cleanly.
        let targets = SyncTargets {
            palette_path: &palette_path,
            fastfetch_logo_path: Some(&ff_path),
            plymouth_logo_path: Some(&pm_path),
            plymouth_runtime_logo_path: Some(&rt_path),
        };
        assert!(sync_tuigreet_assets(&state, &targets).unwrap());
        assert!(palette_path.is_file());
        assert!(ff_path.is_file());
        assert!(pm_path.is_file());
        assert!(!rt_path.exists());

        // Idempotent repeat call reports no change.
        assert!(!sync_tuigreet_assets(&state, &targets).unwrap());

        // When runtime dir exists, runtime PNG is written.
        fs::create_dir_all(&rt_dir).unwrap();
        assert!(sync_tuigreet_assets(&state, &targets).unwrap());
        assert_eq!(fs::read(&pm_path).unwrap(), fs::read(&rt_path).unwrap());

        // Updating accent updates all outputs.
        let ff_before = fs::read_to_string(&ff_path).unwrap();
        let pm_before = fs::read(&pm_path).unwrap();
        fs::write(
            state.join("accent.json"),
            r##"{"version":1,"native":"purple","color":"#c061cb","light":"#9141ac"}"##,
        )
        .unwrap();
        assert!(sync_tuigreet_assets(&state, &targets).unwrap());
        assert_ne!(fs::read_to_string(&ff_path).unwrap(), ff_before);
        assert_ne!(fs::read(&pm_path).unwrap(), pm_before);
        assert_eq!(fs::read(&pm_path).unwrap(), fs::read(&rt_path).unwrap());

        // Symlinked fastfetch output is refused.
        let real_ff = td.path().join("real-ff.txt");
        fs::write(&real_ff, "keep").unwrap();
        let sym_ff = out_dir.join("sym-ff.txt");
        symlink(&real_ff, &sym_ff).unwrap();
        let bad_targets = SyncTargets {
            palette_path: &palette_path,
            fastfetch_logo_path: Some(&sym_ff),
            plymouth_logo_path: None,
            plymouth_runtime_logo_path: None,
        };
        assert!(sync_tuigreet_assets(&state, &bad_targets).is_err());
        assert_eq!(fs::read_to_string(&real_ff).unwrap(), "keep");
    }
}
