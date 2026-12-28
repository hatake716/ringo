//! Pure-Rust replacement for `normalize-app-icons.py`: normalizes fallback
//! application icons into `~/.local/share/icons/Ringo-Icons-Normalized` following
//! the MacTahoe 87.5% squircle standard without invoking Python, Pillow, or `rsvg-convert`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use flate2::read::GzDecoder;
use image::imageops::FilterType;
use image::{ImageFormat, Rgba, RgbaImage};
use resvg::{tiny_skia, usvg};
use serde::{Deserialize, Serialize};

use crate::before_light::{home_dir, host_data_home, state_home};
use crate::ini::replace_bytes;

pub const GENERATOR_VERSION: u32 = 1;
pub const PIXEL_ART_GENERATOR_VERSION: u32 = 4;
pub const PIXEL_ART_GRID_CACHE_VERSION: u32 = 3;
pub const PIXEL_ART_GRID_SIZE: u32 = 20; // 20x20 sprite canvas (18x18 body + 1px Icons8 stepped outline)
pub const PIXEL_ART_BODY_SIZE: u32 = 18; // 18x18 active grid (16x16 inner artwork inside chamfered badges)
pub const PIXEL_ART_OUTPUT_SIZE: u32 = 256;
pub const PIXEL_ART_CELL_PX: u32 = 11; // 20 * 11 = 220px active centered inside 256px (85.9% fill)
pub const PIXEL_ART_PAD_PX: u32 = 18; // (256 - 220) / 2
pub const PIXEL_ART_TRASH_ICONS: &[&str] = &["user-trash", "user-trash-full"];
pub const MASTER_SIZE: u32 = 512;
pub const TARGET_BODY: u32 = 448; // 87.5% of 512 (matches 56/64 and 224/256)
pub const BACKPLATE_ART_MAX: u32 = 320; // ~71.4% of 448px squircle backplate
pub const OUTPUT_SIZES: &[u32] = &[256, 128, 64, 48, 32];
pub const SCALED_OUTPUT_SIZES: &[u32] = &[128, 64, 48, 32];

/// Exact MacTahoe continuous-curvature squircle path (viewBox 0 0 16.933 16.933 -> 32..480 on 512).
const MACTAHOE_SQUIRCLE_PATH: &str = concat!(
    "M5.36 1.058c-1.53 0-2.577.457-3.26 1.2-.678.74-1.042 1.8-1.042 3v6.416",
    "c0 1.2.364 2.261 1.042 3.001.683.744 1.73 1.2 3.26 1.2h6.23",
    "c1.53 0 2.579-.456 3.26-1.2.68-.74 1.025-1.703 1.025-3V5.5",
    "c0-1.57-.345-2.502-1.024-3.242-.682-.743-1.73-1.2-3.26-1.2H6.745z",
);

const ICON_EXTS: &[&str] = &[".svg", ".svgz", ".png", ".xpm"];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NormalizeStats {
    pub processed: usize,
    pub cached: usize,
    pub skipped: usize,
    pub normalized: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct IconStateEntry {
    source: String,
    mtime_ns: i128,
    size: u64,
    status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NormalizeStateFile {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dirs_fingerprint: Option<String>,
    icons: BTreeMap<String, IconStateEntry>,
}

impl Default for NormalizeStateFile {
    fn default() -> Self {
        Self {
            version: GENERATOR_VERSION,
            accent_hex: None,
            dirs_fingerprint: None,
            icons: BTreeMap::new(),
        }
    }
}

fn lexical_abs_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut stack = Vec::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => stack.push(PathBuf::from(p.as_os_str())),
            Component::RootDir => stack.push(PathBuf::from("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Component::Normal(part) => stack.push(PathBuf::from(part)),
        }
    }
    let mut out = PathBuf::new();
    for item in stack {
        out.push(item);
    }
    out
}

fn dedup_existing(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in paths {
        let key = lexical_abs_path(&p);
        if seen.insert(key) && p.is_dir() {
            out.push(p);
        }
    }
    out
}

fn push_xdg_data_sub(candidates: &mut Vec<PathBuf>, sub: &str) {
    if let Ok(raw) = std::env::var("XDG_DATA_DIRS") {
        for part in raw.split(':') {
            if !part.is_empty() {
                candidates.push(PathBuf::from(part).join(sub));
            }
        }
    }
}

pub fn default_desktop_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let data_home = host_data_home();
    let mut candidates = vec![
        data_home.join("applications"),
        home.join(".local/share/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/run/current-system/sw/share/applications"),
    ];
    push_xdg_data_sub(&mut candidates, "applications");
    dedup_existing(candidates)
}

pub fn default_icon_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let data_home = host_data_home();
    let mut candidates = vec![
        home.join(".icons"),
        data_home.join("icons"),
        home.join(".local/share/flatpak/exports/share/icons"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
        PathBuf::from("/run/current-system/sw/share/icons"),
    ];
    push_xdg_data_sub(&mut candidates, "icons");
    dedup_existing(candidates)
}

pub fn default_pixmap_dirs() -> Vec<PathBuf> {
    let data_home = host_data_home();
    let mut candidates = vec![
        data_home.join("pixmaps"),
        PathBuf::from("/run/current-system/sw/share/pixmaps"),
    ];
    push_xdg_data_sub(&mut candidates, "pixmaps");
    dedup_existing(candidates)
}

pub fn default_output_dir() -> PathBuf {
    host_data_home().join("icons").join("Ringo-Icons-Normalized")
}

pub fn default_state_file() -> PathBuf {
    state_home()
        .join("ringo")
        .join("normalized-icons-v1.json")
}

pub fn default_pixel_art_output_dir() -> PathBuf {
    default_pixel_art_output_dir_for_accent(ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT)
}

pub fn default_pixel_art_output_dir_for_accent(accent_hex: &str) -> PathBuf {
    host_data_home()
        .join("icons")
        .join(ringo_common::icon_style::pixel_art_theme_name_for_accent(
            accent_hex,
        ))
}

pub fn default_pixel_art_state_file() -> PathBuf {
    default_pixel_art_state_file_for_accent(ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT)
}

pub fn default_pixel_art_state_file_for_accent(accent_hex: &str) -> PathBuf {
    let slug = ringo_common::icon_style::accent_hex_slug(accent_hex);
    state_home()
        .join("ringo")
        .join(format!("pixel-art-icons-{slug}-v3.json"))
}

pub fn default_pixel_art_grid_cache_dir() -> PathBuf {
    state_home().join("ringo").join("pixel-art-grid-v3")
}

pub fn default_pixel_art_primary_themes() -> Vec<String> {
    vec![
        "Ringo-Icons-Base-Dark".to_string(),
        "Ringo-Icons-Base-Light".to_string(),
        "WhiteSur-dark".to_string(),
        "WhiteSur".to_string(),
    ]
}

fn walk_desktop_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            walk_desktop_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("desktop") && path.is_file() {
            out.push(path);
        }
    }
}

fn parse_desktop_entry(path: &Path) -> Option<HashMap<String, String>> {
    let raw = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let mut in_section = false;
    let mut found_section = false;
    let mut map = HashMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec = trimmed[1..trimmed.len() - 1].trim();
            in_section = sec == "Desktop Entry";
            if in_section {
                found_section = true;
            }
            continue;
        }
        if in_section {
            if let Some(eq) = trimmed.find('=') {
                let k = trimmed[..eq].trim().to_string();
                let v = trimmed[eq + 1..].trim().to_string();
                map.insert(k, v);
            }
        }
    }

    found_section.then_some(map)
}

pub fn collect_visible_icon_names(desktop_dirs: &[PathBuf]) -> Vec<String> {
    let mut seen_desktop_ids = HashSet::new();
    let mut seen_icons = HashSet::new();
    let mut icon_names = Vec::new();

    for adir in desktop_dirs {
        if !adir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        walk_desktop_files(adir, &mut files);
        files.sort();
        for dp in files {
            let Ok(rel) = dp.strip_prefix(adir) else {
                continue;
            };
            let rel_id = rel
                .iter()
                .map(|c| c.to_string_lossy())
                .collect::<Vec<_>>()
                .join("-");
            if !seen_desktop_ids.insert(rel_id) {
                continue;
            }
            let Some(sec) = parse_desktop_entry(&dp) else {
                continue;
            };
            let entry_type = sec.get("Type").map(|s| s.as_str()).unwrap_or("Application");
            if entry_type != "Application" {
                continue;
            }
            if sec
                .get("NoDisplay")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                continue;
            }
            if sec
                .get("Hidden")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                continue;
            }
            let icon_spec = sec.get("Icon").map(|s| s.trim()).unwrap_or("");
            if icon_spec.is_empty()
                || Path::new(icon_spec).is_absolute()
                || icon_spec.ends_with("-symbolic")
            {
                continue;
            }
            if seen_icons.insert(icon_spec.to_string()) {
                icon_names.push(icon_spec.to_string());
            }
        }
    }

    icon_names.sort();
    icon_names
}

fn name_variants(icon_spec: &str) -> Vec<String> {
    if let Some((base, ext)) = icon_spec.rsplit_once('.') {
        let low = ext.to_ascii_lowercase();
        if matches!(low.as_str(), "png" | "svg" | "svgz" | "xpm") && !base.is_empty() {
            return vec![icon_spec.to_string(), base.to_string()];
        }
    }
    vec![icon_spec.to_string()]
}

pub fn exists_in_primary_apps(
    icon_spec: &str,
    icon_dirs: &[PathBuf],
    primary_themes: &[String],
) -> bool {
    let variants = name_variants(icon_spec);
    for theme in primary_themes {
        for idir in icon_dirs {
            let tdir = idir.join(theme);
            if !tdir.is_dir() {
                continue;
            }
            for app_sub in ["apps", "apps@2x"] {
                let apps_root = tdir.join(app_sub);
                let Ok(rd) = fs::read_dir(&apps_root) else {
                    continue;
                };
                for ent in rd.flatten() {
                    let size_dir = ent.path();
                    if !size_dir.is_dir() {
                        continue;
                    }
                    let Some(dir_name) = size_dir.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if dir_name.contains("symbolic") {
                        continue;
                    }
                    for name in &variants {
                        for ext in ICON_EXTS {
                            if size_dir.join(format!("{name}{ext}")).is_file() {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

fn dir_resolution_rank(rel_dir: &str) -> u32 {
    let scale = if rel_dir.contains("@2x") { 2 } else { 1 };
    let cleaned = rel_dir.replace("@2x", "");
    for part in cleaned.split('/') {
        if let Some((head, _)) = part.split_once('x') {
            if !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(v) = head.parse::<u32>() {
                    return v * scale;
                }
            }
        } else if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(v) = part.parse::<u32>() {
                return v * scale;
            }
        }
    }
    0
}

fn measure_raster_area(path: &Path, fallback_rank: u32) -> u64 {
    if let Ok((w, h)) = image::image_dimensions(path) {
        return (w as u64) * (h as u64);
    }
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xpm"))
    {
        if let Ok(bytes) = fs::read(path) {
            if let Some((w, h)) = parse_xpm_dimensions(&bytes) {
                return (w as u64) * (h as u64);
            }
        }
    }
    (fallback_rank as u64) * (fallback_rank as u64)
}

pub fn find_best_fallback_icon(
    icon_spec: &str,
    icon_dirs: &[PathBuf],
    pixmap_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let variants = name_variants(icon_spec);
    let mut best_svg: Option<PathBuf> = None;
    let mut best_png: Option<(u64, PathBuf)> = None;

    for theme in ["hicolor", "breeze"] {
        for idir in icon_dirs {
            let tdir = idir.join(theme);
            if !tdir.is_dir() {
                continue;
            }
            let Ok(lvl1) = fs::read_dir(&tdir) else {
                continue;
            };
            let mut theme_svgs: Vec<(u32, PathBuf)> = Vec::new();
            let mut theme_pngs: Vec<(u64, PathBuf)> = Vec::new();

            for e1 in lvl1.flatten() {
                let p1 = e1.path();
                if !p1.is_dir() {
                    continue;
                }
                let Ok(lvl2) = fs::read_dir(&p1) else {
                    continue;
                };
                for e2 in lvl2.flatten() {
                    let p2 = e2.path();
                    if !p2.is_dir() {
                        continue;
                    }
                    let Ok(rel_path) = p2.strip_prefix(&tdir) else {
                        continue;
                    };
                    let rel = rel_path.to_string_lossy();
                    if rel.contains("symbolic") {
                        continue;
                    }
                    let rank = dir_resolution_rank(&rel);
                    for name in &variants {
                        for ext in ICON_EXTS {
                            let cand = p2.join(format!("{name}{ext}"));
                            if !cand.is_file() {
                                continue;
                            }
                            if *ext == ".svg" || *ext == ".svgz" {
                                let svg_rank = if rel.contains("scalable") { 10_000 } else { rank };
                                theme_svgs.push((svg_rank, cand));
                            } else {
                                let area = measure_raster_area(&cand, rank);
                                theme_pngs.push((area, cand));
                            }
                        }
                    }
                }
            }

            if !theme_svgs.is_empty() && best_svg.is_none() {
                theme_svgs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                best_svg = Some(theme_svgs[0].1.clone());
            }
            if !theme_pngs.is_empty() {
                theme_pngs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let top = theme_pngs.remove(0);
                if best_png.as_ref().is_none_or(|cur| top.0 > cur.0) {
                    best_png = Some(top);
                }
            }
            if best_svg.is_some() {
                return best_svg;
            }
        }
    }

    if best_svg.is_some() {
        return best_svg;
    }
    if let Some((_, path)) = best_png {
        return Some(path);
    }

    for search_root in icon_dirs.iter().chain(pixmap_dirs.iter()) {
        if !search_root.is_dir() {
            continue;
        }
        for name in &variants {
            for ext in ["", ".svg", ".svgz", ".png", ".xpm"] {
                let cand = search_root.join(format!("{name}{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn system_fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
}

fn svg_has_text_element(svg_bytes: &[u8]) -> bool {
    let needle = b"<text";
    svg_bytes
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn decompress_if_gzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut gz = GzDecoder::new(bytes);
        let mut out = Vec::new();
        gz.read_to_end(&mut out)
            .map_err(|e| format!("gzip decompress: {e}"))?;
        Ok(out)
    } else {
        Ok(bytes.to_vec())
    }
}

pub fn render_svg(
    svg_bytes: &[u8],
    width: u32,
    height: u32,
    keep_aspect: bool,
    resources_dir: Option<&Path>,
) -> Result<RgbaImage, String> {
    let raw = decompress_if_gzip(svg_bytes)?;
    let mut opt = usvg::Options::default();
    if let Some(dir) = resources_dir {
        opt.resources_dir = Some(dir.to_path_buf());
    }
    if svg_has_text_element(&raw) {
        opt.fontdb = Arc::clone(system_fontdb());
    }

    let tree = usvg::Tree::from_data(&raw, &opt).map_err(|e| format!("SVG parse error: {e}"))?;
    let sz = tree.size();
    let sw = sz.width();
    let sh = sz.height();
    if sw <= 0.0 || sh <= 0.0 || width == 0 || height == 0 {
        return Err("SVG has zero dimensions".to_string());
    }

    let (sx, sy, dx, dy) = if keep_aspect {
        let s = (width as f32 / sw).min(height as f32 / sh);
        let dx = (width as f32 - sw * s) * 0.5;
        let dy = (height as f32 - sh * s) * 0.5;
        (s, s, dx, dy)
    } else {
        (width as f32 / sw, height as f32 / sh, 0.0, 0.0)
    };

    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "Pixmap allocation failed".to_string())?;
    let transform = tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        buf.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    RgbaImage::from_raw(width, height, buf).ok_or_else(|| "RgbaImage buffer mismatch".to_string())
}

fn extract_quoted_c_strings(bytes: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'"' {
            i += 1;
            let mut cur = Vec::new();
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    cur.push(b[i + 1]);
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    break;
                }
                cur.push(b[i]);
                i += 1;
            }
            out.push(String::from_utf8_lossy(&cur).into_owned());
        }
        i += 1;
    }
    out
}

fn parse_xpm_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let strings = extract_quoted_c_strings(bytes);
    let hdr = strings.first()?;
    let mut parts = hdr.split_whitespace();
    let w = parts.next()?.parse::<u32>().ok()?;
    let h = parts.next()?.parse::<u32>().ok()?;
    Some((w, h))
}

fn parse_xpm_color(spec: &str) -> Option<[u8; 4]> {
    let low = spec.trim().to_ascii_lowercase();
    if low == "none" {
        return Some([0, 0, 0, 0]);
    }
    if let Some(hex) = low.strip_prefix('#') {
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                return Some([r, g, b, 255]);
            }
            12 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let b = u8::from_str_radix(&hex[8..10], 16).ok()?;
                return Some([r, g, b, 255]);
            }
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                return Some([r, g, b, 255]);
            }
            _ => {}
        }
    }
    match low.as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([255, 0, 0, 255]),
        "green" => Some([0, 255, 0, 255]),
        "blue" => Some([0, 0, 255, 255]),
        "yellow" => Some([255, 255, 0, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        _ => None,
    }
}

fn load_xpm(bytes: &[u8]) -> Result<RgbaImage, String> {
    let strings = extract_quoted_c_strings(bytes);
    let hdr = strings.first().ok_or_else(|| "empty XPM".to_string())?;
    let nums: Vec<usize> = hdr
        .split_whitespace()
        .filter_map(|t| t.parse::<usize>().ok())
        .collect();
    if nums.len() < 4 {
        return Err("invalid XPM header".to_string());
    }
    let (w, h, ncolors, cpp) = (nums[0], nums[1], nums[2], nums[3]);
    if w == 0 || h == 0 || cpp == 0 || strings.len() < 1 + ncolors + h {
        return Err("truncated XPM".to_string());
    }
    let mut palette: HashMap<String, [u8; 4]> = HashMap::with_capacity(ncolors);
    for line in &strings[1..1 + ncolors] {
        let code: String = line.chars().take(cpp).collect();
        let rest = &line[code.len()..];
        let mut color = [0, 0, 0, 255];
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        for pair in tokens.windows(2) {
            if matches!(pair[0], "c" | "g" | "s") {
                if let Some(rgba) = parse_xpm_color(pair[1]) {
                    color = rgba;
                    if pair[0] == "c" {
                        break;
                    }
                }
            }
        }
        palette.insert(code, color);
    }

    let mut img = RgbaImage::new(w as u32, h as u32);
    for (y, row_str) in strings[1 + ncolors..1 + ncolors + h].iter().enumerate() {
        let chars: Vec<char> = row_str.chars().collect();
        for x in 0..w {
            let start = x * cpp;
            let key: String = chars.get(start..start + cpp).unwrap_or(&[]).iter().collect();
            let px = palette.get(&key).copied().unwrap_or([0, 0, 0, 0]);
            img.put_pixel(x as u32, y as u32, Rgba(px));
        }
    }
    Ok(img)
}

pub fn load_master_image(src_path: &Path) -> Result<RgbaImage, String> {
    let ext = src_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "svg" || ext == "svgz" {
        let raw = fs::read(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
        return render_svg(&raw, MASTER_SIZE, MASTER_SIZE, true, src_path.parent());
    }

    let mut im = if ext == "xpm" {
        let raw = fs::read(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
        load_xpm(&raw)?
    } else {
        let raw = fs::read(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
        match image::load_from_memory(&raw) {
            Ok(dyn_im) => dyn_im.to_rgba8(),
            Err(_) => {
                // Handle headerless/misnamed PNG/WebP/SVG files cleanly
                if let Ok(fmt) = image::guess_format(&raw) {
                    image::load(Cursor::new(&raw), fmt)
                        .map_err(|e| format!("decode error: {e}"))?
                        .to_rgba8()
                } else if raw.windows(4).any(|w| w == b"<svg") {
                    return render_svg(&raw, MASTER_SIZE, MASTER_SIZE, true, src_path.parent());
                } else if raw.starts_with(b"/* XPM") {
                    load_xpm(&raw)?
                } else {
                    return Err(format!("unsupported image format: {}", src_path.display()));
                }
            }
        }
    };

    if im.width() != im.height() {
        let side = im.width().max(im.height());
        let mut sq = RgbaImage::new(side, side);
        let ox = ((side - im.width()) / 2) as i64;
        let oy = ((side - im.height()) / 2) as i64;
        paste_rgba_over(&mut sq, &im, ox, oy);
        im = sq;
    }

    if im.width() != MASTER_SIZE || im.height() != MASTER_SIZE {
        im = image::imageops::resize(&im, MASTER_SIZE, MASTER_SIZE, FilterType::Lanczos3);
    }
    Ok(im)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BBox {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32, // exclusive
    pub y1: u32, // exclusive
}

pub fn alpha_bbox(im: &RgbaImage, threshold: u8) -> Option<BBox> {
    let (w, h) = im.dimensions();
    let mut x0 = w;
    let mut y0 = h;
    let mut x1 = 0u32;
    let mut y1 = 0u32;
    for y in 0..h {
        for x in 0..w {
            if im.get_pixel(x, y)[3] > threshold {
                if x < x0 {
                    x0 = x;
                }
                if y < y0 {
                    y0 = y;
                }
                if x + 1 > x1 {
                    x1 = x + 1;
                }
                if y + 1 > y1 {
                    y1 = y + 1;
                }
            }
        }
    }
    if x1 > x0 && y1 > y0 {
        Some(BBox { x0, y0, x1, y1 })
    } else {
        None
    }
}

pub fn is_squircle_geometry(im: &RgbaImage, solid: BBox) -> bool {
    let w = solid.x1 - solid.x0;
    let h = solid.y1 - solid.y0;
    if w < 16 || h < 16 {
        return false;
    }
    let aspect_diff = w.abs_diff(h) as f64 / w.max(h) as f64;
    if aspect_diff > 0.035 {
        return false;
    }

    let mut opaque_count = 0usize;
    for y in solid.y0..solid.y1 {
        for x in solid.x0..solid.x1 {
            if im.get_pixel(x, y)[3] > 180 {
                opaque_count += 1;
            }
        }
    }
    let fill_ratio = opaque_count as f64 / (w as f64 * h as f64);
    if !(0.88..=0.985).contains(&fill_ratio) {
        return false;
    }

    let inset = ((w.min(h) as f64 * 0.013).round() as u32).max(4);
    let corners = [
        (solid.x0 + inset, solid.y0 + inset),
        (solid.x1 - 1 - inset, solid.y0 + inset),
        (solid.x0 + inset, solid.y1 - 1 - inset),
        (solid.x1 - 1 - inset, solid.y1 - 1 - inset),
    ];
    if corners.iter().any(|&(x, y)| im.get_pixel(x, y)[3] >= 64) {
        return false;
    }

    let cx = (solid.x0 + solid.x1) / 2;
    let cy = (solid.y0 + solid.y1) / 2;
    let midpoints = [
        (cx, solid.y0 + inset),
        (cx, solid.y1 - 1 - inset),
        (solid.x0 + inset, cy),
        (solid.x1 - 1 - inset, cy),
    ];
    if midpoints.iter().any(|&(x, y)| im.get_pixel(x, y)[3] <= 200) {
        return false;
    }

    true
}

fn gaussian_blur_alpha(alpha: &[u8], w: usize, h: usize, radius: f32) -> Vec<u8> {
    if radius <= 0.0 || w == 0 || h == 0 {
        return alpha.to_vec();
    }
    let k = (radius * 3.5).ceil() as isize;
    let mut kernel = Vec::with_capacity((2 * k + 1) as usize);
    let two_sigma2 = 2.0 * radius * radius;
    let mut sum = 0.0f32;
    for d in -k..=k {
        let df = d as f32;
        let weight = (-(df * df) / two_sigma2).exp();
        kernel.push(weight);
        sum += weight;
    }
    for v in &mut kernel {
        *v /= sum;
    }

    let mut horiz = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &wt) in kernel.iter().enumerate() {
                let sx = (x as isize + (ki as isize - k)).clamp(0, w as isize - 1) as usize;
                acc += alpha[row + sx] as f32 * wt;
            }
            horiz[row + x] = acc;
        }
    }

    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &wt) in kernel.iter().enumerate() {
                let sy = (y as isize + (ki as isize - k)).clamp(0, h as isize - 1) as usize;
                acc += horiz[sy * w + x] * wt;
            }
            out[y * w + x] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn make_drop_shadow(source: &RgbaImage, dy: u32, radius: f32, opacity: f32) -> RgbaImage {
    let (w, h) = source.dimensions();
    let alpha_in: Vec<u8> = source.pixels().map(|p| p[3]).collect();
    make_drop_shadow_from_alpha(&alpha_in, w, h, dy, radius, opacity)
}

fn make_drop_shadow_from_alpha(
    alpha_mask: &[u8],
    w: u32,
    h: u32,
    dy: u32,
    radius: f32,
    opacity: f32,
) -> RgbaImage {
    let blurred = gaussian_blur_alpha(alpha_mask, w as usize, h as usize, radius);
    let mut shadow = RgbaImage::new(w, h);
    let wu = w as usize;
    for y in dy..h {
        let src_y = (y - dy) as usize;
        for x in 0..wu {
            let a = ((blurred[src_y * wu + x] as f32) * opacity)
                .round()
                .clamp(0.0, 255.0) as u8;
            if a > 0 {
                shadow.put_pixel(x as u32, y, Rgba([0, 0, 0, a]));
            }
        }
    }
    shadow
}

fn blend_pixel_over(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    if src[3] == 0 {
        return dst;
    }
    if src[3] == 255 || dst[3] == 0 {
        return src;
    }
    let sa = src[3] as f32 / 255.0;
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let inv_sa = 1.0 - sa;
    let blend_c = |sc: u8, dc: u8| -> u8 {
        let val = ((sc as f32 * sa) + (dc as f32 * da * inv_sa)) / out_a;
        val.round().clamp(0.0, 255.0) as u8
    };
    [
        blend_c(src[0], dst[0]),
        blend_c(src[1], dst[1]),
        blend_c(src[2], dst[2]),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn alpha_composite(dst: &RgbaImage, src: &RgbaImage) -> RgbaImage {
    let (w, h) = dst.dimensions();
    let mut out = dst.clone();
    for y in 0..h {
        for x in 0..w {
            let dp = dst.get_pixel(x, y).0;
            let sp = src.get_pixel(x, y).0;
            out.put_pixel(x, y, Rgba(blend_pixel_over(dp, sp)));
        }
    }
    out
}

fn paste_rgba_over(dst: &mut RgbaImage, src: &RgbaImage, offset_x: i64, offset_y: i64) {
    let dw = dst.width() as i64;
    let dh = dst.height() as i64;
    let sw = src.width() as i64;
    let sh = src.height() as i64;

    let x0 = offset_x.max(0);
    let y0 = offset_y.max(0);
    let x1 = (offset_x + sw).min(dw);
    let y1 = (offset_y + sh).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    for dy in y0..y1 {
        let sy = (dy - offset_y) as u32;
        for dx in x0..x1 {
            let sx = (dx - offset_x) as u32;
            let dp = dst.get_pixel(dx as u32, dy as u32).0;
            let sp = src.get_pixel(sx, sy).0;
            dst.put_pixel(dx as u32, dy as u32, Rgba(blend_pixel_over(dp, sp)));
        }
    }
}

fn build_squircle_backplate(dark: bool) -> (RgbaImage, Vec<u8>) {
    let (top, bot, rim_top_op, rim_bot_op) = if dark {
        ("#343842", "#1e2128", "0.22", "0.28")
    } else {
        ("#ffffff", "#ececec", "0.80", "0.10")
    };

    let svg = format!(
        r##"<svg width="512" height="512" viewBox="0 0 16.933 16.933" xmlns="http://www.w3.org/2000/svg">
  <defs>
    <linearGradient id="bg" x1="8.466" y1="1.058" x2="8.466" y2="15.875" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="{top}"/>
      <stop offset="1" stop-color="{bot}"/>
    </linearGradient>
    <linearGradient id="rim" x1="8.466" y1="1.058" x2="8.466" y2="15.875" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#ffffff" stop-opacity="{rim_top_op}"/>
      <stop offset="0.5" stop-color="#ffffff" stop-opacity="0.06"/>
      <stop offset="1" stop-color="#000000" stop-opacity="{rim_bot_op}"/>
    </linearGradient>
    <clipPath id="sqClip">
      <path d="{MACTAHOE_SQUIRCLE_PATH}"/>
    </clipPath>
  </defs>
  <path d="{MACTAHOE_SQUIRCLE_PATH}" fill="url(#bg)"/>
  <path d="{MACTAHOE_SQUIRCLE_PATH}" fill="none" stroke="url(#rim)" stroke-width="0.13" clip-path="url(#sqClip)"/>
</svg>"##
    );
    let tile = render_svg(svg.as_bytes(), MASTER_SIZE, MASTER_SIZE, false, None)
        .expect("built-in squircle backplate SVG should render");

    let mask_svg = format!(
        r##"<svg width="512" height="512" viewBox="0 0 16.933 16.933" xmlns="http://www.w3.org/2000/svg"><path d="{MACTAHOE_SQUIRCLE_PATH}" fill="#ffffff"/></svg>"##
    );
    let mask_im = render_svg(mask_svg.as_bytes(), MASTER_SIZE, MASTER_SIZE, false, None)
        .expect("built-in squircle mask SVG should render");
    let mask_alpha: Vec<u8> = mask_im.pixels().map(|p| p[3]).collect();

    let shadow = make_drop_shadow_from_alpha(&mask_alpha, MASTER_SIZE, MASTER_SIZE, 5, 6.0, 0.20);
    let combined = alpha_composite(&shadow, &tile);
    (combined, mask_alpha)
}

fn get_squircle_backplate(dark: bool) -> &'static (RgbaImage, Vec<u8>) {
    static DARK_BP: OnceLock<(RgbaImage, Vec<u8>)> = OnceLock::new();
    static LIGHT_BP: OnceLock<(RgbaImage, Vec<u8>)> = OnceLock::new();
    if dark {
        DARK_BP.get_or_init(|| build_squircle_backplate(true))
    } else {
        LIGHT_BP.get_or_init(|| build_squircle_backplate(false))
    }
}

fn white_pixel_fraction(im: &RgbaImage) -> f64 {
    let mut opaque = 0usize;
    let mut white = 0usize;
    for px in im.pixels() {
        if px[3] > 128 {
            opaque += 1;
            if px[0] > 220 && px[1] > 220 && px[2] > 220 {
                white += 1;
            }
        }
    }
    if opaque == 0 {
        0.0
    } else {
        white as f64 / opaque as f64
    }
}

pub fn normalize_master(master: &RgbaImage) -> Option<RgbaImage> {
    let solid = alpha_bbox(master, 180)?;
    let vis = alpha_bbox(master, 8).unwrap_or(solid);
    let w = solid.x1 - solid.x0;
    let h = solid.y1 - solid.y0;
    let cx = (solid.x0 + solid.x1) as f64 / 2.0;
    let cy = (solid.y0 + solid.y1) as f64 / 2.0;
    let half_master = MASTER_SIZE as f64 / 2.0;

    if is_squircle_geometry(master, solid) {
        if (444..=452).contains(&w)
            && (444..=452).contains(&h)
            && (cx - half_master).abs() <= 4.0
            && (cy - half_master).abs() <= 4.0
        {
            return None;
        }

        // Branch 2: scale existing squircle body to exactly TARGET_BODY (448x448)
        let scale = TARGET_BODY as f64 / w.max(h) as f64;
        let new_w = ((master.width() as f64 * scale).round() as u32).max(1);
        let new_h = ((master.height() as f64 * scale).round() as u32).max(1);
        let scaled = image::imageops::resize(master, new_w, new_h, FilterType::Lanczos3);

        let scaled_cx = cx * scale;
        let scaled_cy = cy * scale;
        let offset_x = (half_master - scaled_cx).round() as i64;
        let offset_y = (half_master - scaled_cy).round() as i64;

        let mut canvas = RgbaImage::new(MASTER_SIZE, MASTER_SIZE);
        paste_rgba_over(&mut canvas, &scaled, offset_x, offset_y);

        let has_bottom_shadow = vis.y1.saturating_sub(solid.y1) >= 4;
        if !has_bottom_shadow {
            let shadow = make_drop_shadow(&canvas, 5, 6.0, 0.20);
            canvas = alpha_composite(&shadow, &canvas);
        }
        return Some(canvas);
    }

    // Branch 3: freeform / circular / rectangular icon placed on a MacTahoe squircle backplate
    let aw = vis.x1 - vis.x0;
    let ah = vis.y1 - vis.y0;
    if aw == 0 || ah == 0 {
        return None;
    }
    let art = image::imageops::crop_imm(master, vis.x0, vis.y0, aw, ah).to_image();
    let scale = BACKPLATE_ART_MAX as f64 / aw.max(ah) as f64;
    let tw = ((aw as f64 * scale).round() as u32).max(1);
    let th = ((ah as f64 * scale).round() as u32).max(1);
    let art_scaled = image::imageops::resize(&art, tw, th, FilterType::Lanczos3);

    let use_dark = white_pixel_fraction(&art_scaled) > 0.65;
    let (backplate, sq_mask) = get_squircle_backplate(use_dark);

    let mut fg_layer = RgbaImage::new(MASTER_SIZE, MASTER_SIZE);
    let px = ((MASTER_SIZE - tw) / 2) as i64;
    let py = ((MASTER_SIZE - th) / 2) as i64;
    paste_rgba_over(&mut fg_layer, &art_scaled, px, py);

    let art_shadow = make_drop_shadow(&fg_layer, 3, 4.0, 0.18);
    let mut fg_with_shadow = alpha_composite(&art_shadow, &fg_layer);

    for (pixel, &mask_a) in fg_with_shadow.pixels_mut().zip(sq_mask.iter()) {
        pixel[3] = pixel[3].min(mask_a);
    }
    Some(alpha_composite(backplate, &fg_with_shadow))
}

fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    replace_bytes(path, data, 0o644)
}

pub fn write_index_theme(out_dir: &Path) -> Result<bool, String> {
    let mut lines = vec![
        "[Icon Theme]".to_string(),
        "Name=Ringo-Icons-Normalized".to_string(),
        "Comment=Normalized application icons sized to MacTahoe 87.5% squircle standard".to_string(),
        "Inherits=hicolor".to_string(),
        format!(
            "Directories={}",
            OUTPUT_SIZES
                .iter()
                .map(|s| format!("apps/{s}"))
                .collect::<Vec<_>>()
                .join(",")
        ),
        format!(
            "ScaledDirectories={}",
            SCALED_OUTPUT_SIZES
                .iter()
                .map(|s| format!("apps@2x/{s}"))
                .collect::<Vec<_>>()
                .join(",")
        ),
        String::new(),
    ];
    for &s in OUTPUT_SIZES {
        lines.push(format!("[apps/{s}]"));
        lines.push(format!("Size={s}"));
        lines.push("Context=Applications".to_string());
        lines.push(if s == 256 {
            "Type=Scalable".to_string()
        } else {
            "Type=Fixed".to_string()
        });
        if s == 256 {
            lines.push("MinSize=16".to_string());
            lines.push("MaxSize=512".to_string());
        }
        lines.push(String::new());
    }
    for &s in SCALED_OUTPUT_SIZES {
        lines.push(format!("[apps@2x/{s}]"));
        lines.push(format!("Size={s}"));
        lines.push("Scale=2".to_string());
        lines.push("Context=Applications".to_string());
        lines.push("Type=Fixed".to_string());
        lines.push(String::new());
    }
    let content = lines.join("\n");
    let idx = out_dir.join("index.theme");
    if idx.is_file() && fs::read_to_string(&idx).ok().as_deref() == Some(&content) {
        return Ok(false);
    }
    atomic_write_bytes(&idx, content.as_bytes())?;
    Ok(true)
}

fn expected_outputs(out_dir: &Path, icon_name: &str) -> Vec<(PathBuf, u32)> {
    let mut out = Vec::with_capacity(OUTPUT_SIZES.len() + SCALED_OUTPUT_SIZES.len());
    for &s in OUTPUT_SIZES {
        out.push((
            out_dir.join("apps").join(s.to_string()).join(format!("{icon_name}.png")),
            s,
        ));
    }
    for &s in SCALED_OUTPUT_SIZES {
        out.push((
            out_dir
                .join("apps@2x")
                .join(s.to_string())
                .join(format!("{icon_name}.png")),
            s * 2,
        ));
    }
    out
}

fn encode_png_bytes(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img.clone())
        .write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(buf.into_inner())
}

fn write_icon_outputs(out_dir: &Path, icon_name: &str, master: &RgbaImage) -> Result<(), String> {
    let mut rendered_by_px: HashMap<u32, Vec<u8>> = HashMap::new();
    for (target_path, px) in expected_outputs(out_dir, icon_name) {
        if !rendered_by_px.contains_key(&px) {
            let resized = image::imageops::resize(master, px, px, FilterType::Lanczos3);
            let bytes = encode_png_bytes(&resized)?;
            rendered_by_px.insert(px, bytes);
        }
        atomic_write_bytes(&target_path, &rendered_by_px[&px])?;
    }
    Ok(())
}

fn remove_icon_outputs(out_dir: &Path, icon_name: &str) -> bool {
    let mut removed = false;
    for (target_path, _) in expected_outputs(out_dir, icon_name) {
        if target_path.exists() && fs::remove_file(&target_path).is_ok() {
            removed = true;
        }
    }
    removed
}

fn prune_orphan_files(out_dir: &Path, active_icons: &HashSet<&str>) -> bool {
    let mut removed = false;
    let expected_names: HashSet<String> = active_icons.iter().map(|n| format!("{n}.png")).collect();
    let subdirs = OUTPUT_SIZES
        .iter()
        .map(|s| format!("apps/{s}"))
        .chain(SCALED_OUTPUT_SIZES.iter().map(|s| format!("apps@2x/{s}")));
    for sub in subdirs {
        let d = out_dir.join(sub);
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() {
                let name_ok = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| expected_names.contains(n));
                if !name_ok && fs::remove_file(&p).is_ok() {
                    removed = true;
                }
            }
        }
    }
    removed
}

pub fn run_normalize(
    desktop_dirs: &[PathBuf],
    icon_dirs: &[PathBuf],
    pixmap_dirs: &[PathBuf],
    primary_themes: &[String],
    out_dir: &Path,
    state_file: &Path,
) -> Result<NormalizeStats, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    let out_resolved = fs::canonicalize(out_dir).unwrap_or_else(|_| lexical_abs_path(out_dir));
    let filtered_icon_dirs: Vec<PathBuf> = icon_dirs
        .iter()
        .filter(|d| {
            fs::canonicalize(d).unwrap_or_else(|_| lexical_abs_path(d)) != out_resolved
        })
        .cloned()
        .collect();

    let prev_state: NormalizeStateFile = fs::read_to_string(state_file)
        .ok()
        .and_then(|s| serde_json::from_str::<NormalizeStateFile>(&s).ok())
        .filter(|st| st.version == GENERATOR_VERSION)
        .unwrap_or_default();

    let prev_icons = prev_state.icons;
    let mut new_icons = BTreeMap::new();
    let mut changed = write_index_theme(out_dir)?;
    let mut stats = NormalizeStats::default();

    let icon_names = collect_visible_icon_names(desktop_dirs);
    for icon_name in icon_names {
        if exists_in_primary_apps(&icon_name, &filtered_icon_dirs, primary_themes) {
            stats.skipped += 1;
            if remove_icon_outputs(out_dir, &icon_name) {
                changed = true;
                stats.removed += 1;
            }
            continue;
        }

        let Some(src) = find_best_fallback_icon(&icon_name, &filtered_icon_dirs, pixmap_dirs) else {
            stats.skipped += 1;
            if remove_icon_outputs(out_dir, &icon_name) {
                changed = true;
                stats.removed += 1;
            }
            continue;
        };

        let Ok(st) = fs::metadata(&src) else {
            continue;
        };
        let mtime_ns = (st.mtime() as i128) * 1_000_000_000 + (st.mtime_nsec() as i128);
        let size = st.len();
        let src_str = src.to_string_lossy().into_owned();
        let outputs = expected_outputs(out_dir, &icon_name);

        if let Some(prev) = prev_icons.get(&icon_name) {
            if prev.source == src_str && prev.mtime_ns == mtime_ns && prev.size == size {
                if prev.status == "compliant" {
                    if remove_icon_outputs(out_dir, &icon_name) {
                        changed = true;
                    }
                    new_icons.insert(icon_name, prev.clone());
                    stats.cached += 1;
                    stats.skipped += 1;
                    continue;
                }
                if prev.status == "normalized" && outputs.iter().all(|(p, _)| p.is_file()) {
                    new_icons.insert(icon_name, prev.clone());
                    stats.cached += 1;
                    stats.normalized += 1;
                    continue;
                }
            }
        }

        stats.processed += 1;
        let master = match load_master_image(&src) {
            Ok(m) => m,
            Err(exc) => {
                eprintln!(
                    "normalize-app-icons: failed {} ({}): {}",
                    icon_name,
                    src.display(),
                    exc
                );
                continue;
            }
        };

        let Some(normalized) = normalize_master(&master) else {
            if remove_icon_outputs(out_dir, &icon_name) {
                changed = true;
                stats.removed += 1;
            }
            new_icons.insert(
                icon_name,
                IconStateEntry {
                    source: src_str,
                    mtime_ns,
                    size,
                    status: "compliant".to_string(),
                },
            );
            stats.skipped += 1;
            continue;
        };

        write_icon_outputs(out_dir, &icon_name, &normalized)?;
        new_icons.insert(
            icon_name,
            IconStateEntry {
                source: src_str,
                mtime_ns,
                size,
                status: "normalized".to_string(),
            },
        );
        changed = true;
        stats.normalized += 1;
    }

    let active_normalized: HashSet<&str> = new_icons
        .iter()
        .filter(|(_, meta)| meta.status == "normalized")
        .map(|(name, _)| name.as_str())
        .collect();
    if prune_orphan_files(out_dir, &active_normalized) {
        changed = true;
        stats.removed += 1;
    }

    let state_obj = NormalizeStateFile {
        version: GENERATOR_VERSION,
        accent_hex: None,
        dirs_fingerprint: None,
        icons: new_icons,
    };
    let mut state_payload = serde_json::to_string_pretty(&state_obj)
        .map_err(|e| format!("state JSON serialize failed: {e}"))?
        .into_bytes();
    state_payload.push(b'\n');

    if fs::read(state_file).ok().as_deref() != Some(state_payload.as_slice()) {
        atomic_write_bytes(state_file, &state_payload)?;
    }

    let cache_file = out_dir.join("icon-theme.cache");
    if changed || !cache_file.is_file() {
        let _ = Command::new("gtk-update-icon-cache")
            .args(["--force", "--ignore-theme-index"])
            .arg(out_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(stats)
}

// ---------------------------------------------------------------------------
// 16-bit Pixel Art Icon Generator (derived strictly from iPhone-style masters)
// ---------------------------------------------------------------------------

fn is_pixel_art_theme_name(name: &str) -> bool {
    name == ringo_common::icon_style::PIXEL_ART_THEME_NAME
        || name.starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX)
}

/// Finds the highest-quality non-symbolic app icon in the iPhone-style primary themes
/// (`Ringo-Icons-Base-{Dark,Light}`, `WhiteSur{-dark}`, etc.), preferring scalable SVG.
pub fn find_best_primary_app_icon(
    icon_spec: &str,
    icon_dirs: &[PathBuf],
    primary_themes: &[String],
) -> Option<PathBuf> {
    let variants = name_variants(icon_spec);
    for theme in primary_themes {
        if is_pixel_art_theme_name(theme) {
            continue;
        }
        let mut best_svg: Option<(u32, PathBuf)> = None;
        let mut best_png: Option<(u64, PathBuf)> = None;
        for idir in icon_dirs {
            let tdir = idir.join(theme);
            if !tdir.is_dir() {
                continue;
            }
            for app_sub in ["apps", "apps@2x"] {
                let apps_root = tdir.join(app_sub);
                let Ok(rd) = fs::read_dir(&apps_root) else {
                    continue;
                };
                for ent in rd.flatten() {
                    let size_dir = ent.path();
                    if !size_dir.is_dir() {
                        continue;
                    }
                    let Some(dir_name) = size_dir.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if dir_name.contains("symbolic") {
                        continue;
                    }
                    let rel = format!("{app_sub}/{dir_name}");
                    let rank = dir_resolution_rank(&rel);
                    for name in &variants {
                        for ext in ICON_EXTS {
                            let cand = size_dir.join(format!("{name}{ext}"));
                            if !cand.is_file() {
                                continue;
                            }
                            if *ext == ".svg" || *ext == ".svgz" {
                                let svg_rank = if dir_name.contains("scalable") {
                                    10_000
                                } else {
                                    rank
                                };
                                if best_svg
                                    .as_ref()
                                    .is_none_or(|cur| svg_rank > cur.0 || (svg_rank == cur.0 && cand < cur.1))
                                {
                                    best_svg = Some((svg_rank, cand));
                                }
                            } else {
                                let area = measure_raster_area(&cand, rank);
                                if best_png
                                    .as_ref()
                                    .is_none_or(|cur| area > cur.0 || (area == cur.0 && cand < cur.1))
                                {
                                    best_png = Some((area, cand));
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some((_, path)) = best_svg {
            return Some(path);
        }
        if let Some((_, path)) = best_png {
            return Some(path);
        }
    }
    None
}

#[inline]
fn rgb_luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * (rgb[0] as f32) + 0.7152 * (rgb[1] as f32) + 0.0722 * (rgb[2] as f32)) / 255.0
}

#[inline]
fn rgb_sat(rgb: [u8; 3]) -> f32 {
    let r = rgb[0] as f32 / 255.0;
    let g = rgb[1] as f32 / 255.0;
    let b = rgb[2] as f32 / 255.0;
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    if maxc > 0.001 {
        (maxc - minc) / maxc
    } else {
        0.0
    }
}

#[inline]
fn rgb_max_diff(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

#[inline]
fn perceptual_dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = (a[0] - b[0]) * 0.95;
    let dg = (a[1] - b[1]) * 1.15;
    let db = (a[2] - b[2]) * 0.85;
    let la = 0.2126 * a[0] + 0.7152 * a[1] + 0.0722 * a[2];
    let lb = 0.2126 * b[0] + 0.7152 * b[1] + 0.0722 * b[2];
    let dl = (la - lb) * 1.40;
    dr * dr + dg * dg + db * db + dl * dl
}

/// Shortest signed hue delta from `from` to `to` in `[-180, 180]`.
fn hue_delta_deg(from: f64, to: f64) -> f64 {
    let mut d = (to - from).rem_euclid(360.0);
    if d > 180.0 {
        d -= 360.0;
    }
    d
}

/// Builds a crisp 5-tone Icons8 `Color Pixels` palette synced strictly to `accent_rgb`:
/// `[ink, shadow, accent, tint, paper]`.
///
/// - `ink`: deep cool-shifted outline / dark accent stroke
/// - `shadow`: rich dark shade for secondary planes and dark tiles
/// - `accent`: hero active accent color
/// - `tint`: light warm-shifted pastel highlight
/// - `paper`: crisp near-white tinted 8% toward the active accent
pub fn build_icons8_accent_palette(accent_rgb: [u8; 3]) -> [[u8; 3]; 5] {
    let (h, s, v) = crate::accent_assets::rgb_to_hsv(accent_rgb[0], accent_rgb[1], accent_rgb[2]);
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

    let to_rgb = |hh: f64, ss: f64, vv: f64| -> [u8; 3] {
        let (r, g, b) =
            crate::accent_assets::hsv_to_rgb(hh, ss.clamp(0.0, 1.0), vv.clamp(0.0, 1.0));
        [r, g, b]
    };

    let ink_raw = to_rgb(h + cool_dir * 14.0, (s_hero * 0.72).clamp(0.08, 0.75), 0.16);
    let ink = [
        (ink_raw[0] as f32 * 0.70 + 18.0 * 0.30).round().clamp(0.0, 255.0) as u8,
        (ink_raw[1] as f32 * 0.70 + 18.0 * 0.30).round().clamp(0.0, 255.0) as u8,
        (ink_raw[2] as f32 * 0.70 + 30.0 * 0.30).round().clamp(0.0, 255.0) as u8,
    ];
    let shadow = to_rgb(h + cool_dir * 8.0, (s_hero * 0.95).clamp(0.10, 0.92), 0.42);
    let accent = to_rgb(h, s_hero, v_hero);
    let tint = to_rgb(h + warm_dir * 6.0, (s_hero * 0.40).clamp(0.05, 0.45), 0.92);
    let paper = [
        (255.0 * 0.92 + accent_rgb[0] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
        (255.0 * 0.92 + accent_rgb[1] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
        (255.0 * 0.92 + accent_rgb[2] as f32 * 0.08).round().clamp(0.0, 255.0) as u8,
    ];

    [ink, shadow, accent, tint, paper]
}

/// Computes a crisp dark accent-tinted outline color (`pal[0]`).
pub fn make_accent_outline_color(accent_rgb: [u8; 3]) -> [u8; 3] {
    build_icons8_accent_palette(accent_rgb)[0]
}

fn fit_aspect_centered(src: &RgbaImage, bbox: BBox, side: u32) -> RgbaImage {
    let bw = bbox.x1 - bbox.x0;
    let bh = bbox.y1 - bbox.y0;
    let cropped = image::imageops::crop_imm(src, bbox.x0, bbox.y0, bw, bh).to_image();
    let max_dim = bw.max(bh).max(1);
    let (dw, dh) = if (bw.abs_diff(bh) as f32) / (max_dim as f32) <= 0.06 {
        (side, side)
    } else {
        let scale = (side as f32 / bw as f32).min(side as f32 / bh as f32);
        let round_even = |v: f32| -> u32 { (((v / 2.0).round() as u32) * 2).clamp(2, side) };
        (round_even(bw as f32 * scale), round_even(bh as f32 * scale))
    };
    let resized = image::imageops::resize(&cropped, dw, dh, FilterType::Triangle);
    let mut canvas = RgbaImage::new(side, side);
    let px = ((side - dw) / 2) as i64;
    let py = ((side - dh) / 2) as i64;
    paste_rgba_over(&mut canvas, &resized, px, py);
    canvas
}

#[inline]
fn rgb_val(rgb: [u8; 3]) -> f32 {
    rgb[0].max(rgb[1]).max(rgb[2]) as f32 / 255.0
}

#[inline]
fn is_truly_dark(luma: f32, sat: f32, val: f32) -> bool {
    val <= 0.38 || (luma <= 0.25 && sat <= 0.35)
}

fn flatten_low_sat_regions(work: &mut RgbaImage) {
    use std::collections::VecDeque;

    let (w, h) = work.dimensions();
    let wu = w as usize;
    let hu = h as usize;
    let mut visited = vec![false; wu * hu];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut comp: Vec<(usize, usize)> = Vec::new();

    for sy in 0..hu {
        for sx in 0..wu {
            let sidx = sy * wu + sx;
            if visited[sidx] {
                continue;
            }
            let spx = work.get_pixel(sx as u32, sy as u32).0;
            if spx[3] < 128 || rgb_sat([spx[0], spx[1], spx[2]]) > 0.15 {
                continue;
            }
            visited[sidx] = true;
            queue.clear();
            comp.clear();
            queue.push_back((sx, sy));

            let mut min_c = [255u8; 3];
            let mut max_c = [0u8; 3];
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;

            while let Some((x, y)) = queue.pop_front() {
                let px = work.get_pixel(x as u32, y as u32).0;
                let rgb = [px[0], px[1], px[2]];
                comp.push((x, y));
                for c in 0..3 {
                    min_c[c] = min_c[c].min(rgb[c]);
                    max_c[c] = max_c[c].max(rgb[c]);
                }
                sr += rgb[0] as u64;
                sg += rgb[1] as u64;
                sb += rgb[2] as u64;

                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx >= wu || ny >= hu {
                        continue;
                    }
                    let nidx = ny * wu + nx;
                    if visited[nidx] {
                        continue;
                    }
                    let npx = work.get_pixel(nx as u32, ny as u32).0;
                    if npx[3] < 128 {
                        continue;
                    }
                    let nrgb = [npx[0], npx[1], npx[2]];
                    if rgb_sat(nrgb) <= 0.15 && rgb_max_diff(rgb, nrgb) <= 8 {
                        visited[nidx] = true;
                        queue.push_back((nx, ny));
                    }
                }
            }

            let range = (max_c[0] - min_c[0])
                .max(max_c[1] - min_c[1])
                .max(max_c[2] - min_c[2]);
            if comp.len() >= 12 && range <= 42 {
                let len = comp.len() as u64;
                let mean = [
                    ((sr + len / 2) / len) as u8,
                    ((sg + len / 2) / len) as u8,
                    ((sb + len / 2) / len) as u8,
                    255,
                ];
                for &(x, y) in &comp {
                    work.put_pixel(x as u32, y as u32, Rgba(mean));
                }
            }
        }
    }
}

fn flatten_or_strip_gradient_background(work: &mut RgbaImage) {
    use std::collections::VecDeque;

    let (w, h) = work.dimensions();
    let wu = w as usize;
    let hu = h as usize;
    let is_opaque = |x: usize, y: usize, im: &RgbaImage| im.get_pixel(x as u32, y as u32)[3] >= 128;

    let mut total_opaque = 0usize;
    let mut seeds: Vec<(usize, usize)> = Vec::new();
    let mut seed_rgbs: Vec<[u8; 3]> = Vec::new();

    for y in 0..hu {
        for x in 0..wu {
            let px = work.get_pixel(x as u32, y as u32).0;
            if px[3] < 128 {
                continue;
            }
            total_opaque += 1;

            // Avoid AA outer rim: require all 4 distance-1 neighbors opaque,
            // and at least one pixel at distance 2..=3 transparent or out-of-bounds.
            if x == 0
                || y == 0
                || x + 1 == wu
                || y + 1 == hu
                || !is_opaque(x - 1, y, work)
                || !is_opaque(x + 1, y, work)
                || !is_opaque(x, y - 1, work)
                || !is_opaque(x, y + 1, work)
            {
                continue;
            }
            let mut near_outer = false;
            'check: for dy in -3isize..=3 {
                for dx in -3isize..=3 {
                    let dist = dx.abs().max(dy.abs());
                    if dist < 2 {
                        continue;
                    }
                    let nx = x as isize + dx;
                    let ny = y as isize + dy;
                    if nx < 0
                        || ny < 0
                        || nx >= wu as isize
                        || ny >= hu as isize
                        || !is_opaque(nx as usize, ny as usize, work)
                    {
                        near_outer = true;
                        break 'check;
                    }
                }
            }
            if near_outer {
                seeds.push((x, y));
                seed_rgbs.push([px[0], px[1], px[2]]);
            }
        }
    }

    if !seeds.is_empty() && total_opaque > 0 {
        let median_chan = |ch: usize| -> u8 {
            let mut vals: Vec<u8> = seed_rgbs.iter().map(|c| c[ch]).collect();
            vals.sort_unstable();
            vals[vals.len() / 2]
        };
        let seed_rgb = [median_chan(0), median_chan(1), median_chan(2)];
        let is_light_neutral_card = rgb_sat(seed_rgb) <= 0.18 && rgb_luma(seed_rgb) >= 0.70;

        let mut bg_mask = vec![false; wu * hu];
        let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
        for &(sx, sy) in &seeds {
            let spx = work.get_pixel(sx as u32, sy as u32).0;
            let srgb = [spx[0], spx[1], spx[2]];
            if rgb_max_diff(srgb, seed_rgb) <= 95
                && (!is_light_neutral_card || (rgb_sat(srgb) <= 0.22 && rgb_luma(srgb) >= 0.58))
            {
                let idx = sy * wu + sx;
                if !bg_mask[idx] {
                    bg_mask[idx] = true;
                    queue.push_back((sx, sy));
                }
            }
        }

        while let Some((x, y)) = queue.pop_front() {
            let px = work.get_pixel(x as u32, y as u32).0;
            let rgb = [px[0], px[1], px[2]];
            let sat = rgb_sat(rgb);
            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx >= wu || ny >= hu {
                    continue;
                }
                let nidx = ny * wu + nx;
                if bg_mask[nidx] {
                    continue;
                }
                let npx = work.get_pixel(nx as u32, ny as u32).0;
                if npx[3] < 128 {
                    continue;
                }
                let nrgb = [npx[0], npx[1], npx[2]];
                if rgb_max_diff(rgb, nrgb) > 16 {
                    continue;
                }
                if (sat - rgb_sat(nrgb)).abs() > 0.14 {
                    continue;
                }
                if rgb_max_diff(nrgb, seed_rgb) > 95 {
                    continue;
                }
                if is_light_neutral_card && (rgb_sat(nrgb) > 0.22 || rgb_luma(nrgb) < 0.58) {
                    continue;
                }
                bg_mask[nidx] = true;
                queue.push_back((nx, ny));
            }
        }

        // Include 1px outer opaque rim pixels directly adjacent to flooded background pixels.
        let mut rim_add: Vec<usize> = Vec::new();
        for y in 0..hu {
            for x in 0..wu {
                let idx = y * wu + x;
                if bg_mask[idx] || !is_opaque(x, y, work) {
                    continue;
                }
                let on_outer_rim = x == 0
                    || y == 0
                    || x + 1 == wu
                    || y + 1 == hu
                    || !is_opaque(x - 1, y, work)
                    || !is_opaque(x + 1, y, work)
                    || !is_opaque(x, y - 1, work)
                    || !is_opaque(x, y + 1, work);
                if !on_outer_rim {
                    continue;
                }
                let adj_bg = [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ]
                .iter()
                .any(|&(nx, ny)| nx < wu && ny < hu && bg_mask[ny * wu + nx]);
                if adj_bg {
                    rim_add.push(idx);
                }
            }
        }
        for idx in rim_add {
            bg_mask[idx] = true;
        }

        let mut bg_count = 0usize;
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        let mut x0 = wu;
        let mut y0 = hu;
        let mut x1 = 0usize;
        let mut y1 = 0usize;
        for y in 0..hu {
            for x in 0..wu {
                let idx = y * wu + x;
                let px = work.get_pixel(x as u32, y as u32).0;
                if px[3] < 128 {
                    continue;
                }
                if bg_mask[idx] {
                    bg_count += 1;
                    sr += px[0] as u64;
                    sg += px[1] as u64;
                    sb += px[2] as u64;
                } else {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }

        if bg_count > 0 {
            let bl = bg_count as u64;
            let bg_mean_rgb = [
                ((sr + bl / 2) / bl) as u8,
                ((sg + bl / 2) / bl) as u8,
                ((sb + bl / 2) / bl) as u8,
            ];
            let bg_luma = rgb_luma(bg_mean_rgb);
            let bg_sat = rgb_sat(bg_mean_rgb);
            let bg_frac = bg_count as f32 / total_opaque as f32;
            let remaining = total_opaque.saturating_sub(bg_count);
            let kept_frac = remaining as f32 / total_opaque as f32;
            let min_side = (w.min(h) as f32 * 0.30).round() as usize; // 22px on 72px

            // Branch 1: white/silver card standalone silhouette extraction.
            if bg_luma >= 0.70
                && bg_sat <= 0.20
                && (0.16..=0.80).contains(&kept_frac)
                && x1 > x0
                && y1 > y0
                && (x1 - x0) >= min_side
                && (y1 - y0) >= min_side
            {
                let mut cleared = work.clone();
                for y in 0..hu {
                    for x in 0..wu {
                        if bg_mask[y * wu + x] {
                            cleared.put_pixel(x as u32, y as u32, Rgba([0, 0, 0, 0]));
                        }
                    }
                }
                let bbox = BBox {
                    x0: x0 as u32,
                    y0: y0 as u32,
                    x1: x1 as u32,
                    y1: y1 as u32,
                };
                *work = fit_aspect_centered(&cleared, bbox, w);
            } else if bg_frac >= 0.22 {
                // Branch 2: flatten smooth gradient tile background into one crisp solid color.
                let flat = Rgba([bg_mean_rgb[0], bg_mean_rgb[1], bg_mean_rgb[2], 255]);
                for y in 0..hu {
                    for x in 0..wu {
                        if bg_mask[y * wu + x] {
                            work.put_pixel(x as u32, y as u32, flat);
                        }
                    }
                }
            }
        }
    }

    // Gentle smoothing for subtle low-saturation interior shading (e.g. folded paper pages).
    flatten_low_sat_regions(work);
}

fn cluster_cel_colors(work: &RgbaImage) -> (Vec<Option<usize>>, Vec<[u8; 3]>) {
    let (w, h) = work.dimensions();
    let total = (w * h) as usize;
    let mut samples: Vec<[f32; 3]> = Vec::with_capacity(total);
    let mut bins: BTreeMap<(u8, u8, u8), (usize, u64, u64, u64)> = BTreeMap::new();

    for y in 0..h {
        for x in 0..w {
            let px = work.get_pixel(x, y).0;
            if px[3] >= 128 {
                let rgb = [px[0] as f32, px[1] as f32, px[2] as f32];
                samples.push(rgb);
                let key = (px[0] >> 3, px[1] >> 3, px[2] >> 3);
                let entry = bins.entry(key).or_insert((0, 0, 0, 0));
                entry.0 += 1;
                entry.1 += px[0] as u64;
                entry.2 += px[1] as u64;
                entry.3 += px[2] as u64;
            }
        }
    }
    if samples.is_empty() {
        return (vec![None; total], Vec::new());
    }

    // Deterministic histogram farthest-point seeding so small high-contrast glyphs
    // (e.g. Ghostty `>_`, OBS swirl) always get a seed even on >92%-area dark tiles.
    let mut cands: Vec<((u8, u8, u8), usize, [f32; 3])> = bins
        .iter()
        .filter(|(_, v)| v.0 >= 4)
        .map(|(&k, &(cnt, sr, sg, sb))| {
            let cf = cnt as f32;
            (k, cnt, [sr as f32 / cf, sg as f32 / cf, sb as f32 / cf])
        })
        .collect();
    if cands.is_empty() {
        cands = bins
            .iter()
            .map(|(&k, &(cnt, sr, sg, sb))| {
                let cf = cnt as f32;
                (k, cnt, [sr as f32 / cf, sg as f32 / cf, sb as f32 / cf])
            })
            .collect();
    }
    cands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut centroids: Vec<[f32; 3]> = Vec::with_capacity(4);
    centroids.push(cands[0].2);
    let min_seed_d2 = 42.0f32 * 42.0f32;
    while centroids.len() < 4 {
        let mut best_cand: Option<[f32; 3]> = None;
        let mut best_d2 = -1.0f32;
        for &(_, _, bin_rgb) in &cands {
            let min_d2 = centroids
                .iter()
                .map(|c| perceptual_dist_sq(bin_rgb, *c))
                .fold(f32::INFINITY, f32::min);
            if min_d2 > best_d2 {
                best_d2 = min_d2;
                best_cand = Some(bin_rgb);
            }
        }
        if best_d2 >= min_seed_d2 {
            if let Some(c) = best_cand {
                centroids.push(c);
                continue;
            }
        }
        break;
    }

    let mut assignments = vec![0usize; samples.len()];
    for _ in 0..8 {
        let k = centroids.len();
        let mut sums = vec![[0.0f64; 3]; k];
        let mut counts = vec![0usize; k];
        for (si, &s) in samples.iter().enumerate() {
            let mut best_ci = 0usize;
            let mut best_d = f32::INFINITY;
            for (ci, &c) in centroids.iter().enumerate() {
                let d = perceptual_dist_sq(s, c);
                if d < best_d {
                    best_d = d;
                    best_ci = ci;
                }
            }
            assignments[si] = best_ci;
            sums[best_ci][0] += s[0] as f64;
            sums[best_ci][1] += s[1] as f64;
            sums[best_ci][2] += s[2] as f64;
            counts[best_ci] += 1;
        }
        for ci in 0..k {
            if counts[ci] > 0 {
                centroids[ci] = [
                    (sums[ci][0] / counts[ci] as f64) as f32,
                    (sums[ci][1] / counts[ci] as f64) as f32,
                    (sums[ci][2] / counts[ci] as f64) as f32,
                ];
            }
        }
    }

    // Merge final centroids within Euclidean RGB distance < 20.0.
    let mut final_centroids: Vec<[f32; 3]> = Vec::new();
    let mut final_counts: Vec<usize> = Vec::new();
    let mut old_counts = vec![0usize; centroids.len()];
    for &ci in &assignments {
        old_counts[ci] += 1;
    }
    let mut order: Vec<usize> = (0..centroids.len()).filter(|&i| old_counts[i] > 0).collect();
    order.sort_by(|&a, &b| old_counts[b].cmp(&old_counts[a]).then_with(|| a.cmp(&b)));

    for idx in order {
        let c = centroids[idx];
        let cnt = old_counts[idx];
        if let Some(pos) = final_centroids.iter().position(|fc| {
            let dr = c[0] - fc[0];
            let dg = c[1] - fc[1];
            let db = c[2] - fc[2];
            (dr * dr + dg * dg + db * db).sqrt() < 20.0
        }) {
            let prev = final_counts[pos] as f32;
            let tot = prev + cnt as f32;
            final_centroids[pos] = [
                (final_centroids[pos][0] * prev + c[0] * cnt as f32) / tot,
                (final_centroids[pos][1] * prev + c[1] * cnt as f32) / tot,
                (final_centroids[pos][2] * prev + c[2] * cnt as f32) / tot,
            ];
            final_counts[pos] += cnt;
        } else {
            final_centroids.push(c);
            final_counts.push(cnt);
        }
    }

    let canonical_rgb: Vec<[u8; 3]> = final_centroids
        .iter()
        .map(|c| {
            [
                c[0].round().clamp(0.0, 255.0) as u8,
                c[1].round().clamp(0.0, 255.0) as u8,
                c[2].round().clamp(0.0, 255.0) as u8,
            ]
        })
        .collect();

    let mut pixel_cids: Vec<Option<usize>> = vec![None; total];
    for y in 0..h {
        for x in 0..w {
            let px = work.get_pixel(x, y).0;
            if px[3] < 128 {
                continue;
            }
            let s = [px[0] as f32, px[1] as f32, px[2] as f32];
            let mut best_ci = 0usize;
            let mut best_d = f32::INFINITY;
            for (ci, &c) in final_centroids.iter().enumerate() {
                let d = perceptual_dist_sq(s, c);
                if d < best_d {
                    best_d = d;
                    best_ci = ci;
                }
            }
            pixel_cids[(y * w + x) as usize] = Some(best_ci);
        }
    }

    (pixel_cids, canonical_rgb)
}

/// Extracts an 18×18 flat-clustered binary-alpha grid from a 512×512 iPhone-style
/// master icon using guarded Icons8 standalone-silhouette extraction, deterministic
/// 4-color cel clustering, salience-weighted cell voting, and chamfered badge corners.
pub fn extract_iphone_pixel_grid(iphone_master: &RgbaImage) -> Option<RgbaImage> {
    let body = alpha_bbox(iphone_master, 128)?;
    if body.x1 <= body.x0 || body.y1 <= body.y0 {
        return None;
    }

    let grid = PIXEL_ART_BODY_SIZE as usize; // 18
    let sub = 4usize;
    let work_sz = (grid * sub) as u32; // 72×72
    let mut work = fit_aspect_centered(iphone_master, body, work_sz);

    // Flatten smooth tile gradients or strip white/silver card wrappers for Icons8 silhouettes.
    flatten_or_strip_gradient_background(&mut work);

    let (pixel_cids, canonical_rgb) = cluster_cel_colors(&work);
    if canonical_rgb.is_empty() {
        return None;
    }

    // Identify dominant outer-ring background cluster if it covers >= 32% of opaque pixels.
    let wu = work_sz as usize;
    let mut total_opaque = 0usize;
    let mut cluster_counts = vec![0usize; canonical_rgb.len()];
    let mut ring_counts = vec![0usize; canonical_rgb.len()];
    for y in 0..wu {
        for x in 0..wu {
            let Some(cid) = pixel_cids[y * wu + x] else {
                continue;
            };
            total_opaque += 1;
            cluster_counts[cid] += 1;
            if x < 6 || y < 6 || x + 6 >= wu || y + 6 >= wu {
                ring_counts[cid] += 1;
            }
        }
    }
    let bg_cluster: Option<usize> = ring_counts
        .iter()
        .enumerate()
        .max_by_key(|&(_, &cnt)| cnt)
        .filter(|&(cid, &cnt)| cnt > 0 && cluster_counts[cid] * 100 >= total_opaque * 32)
        .map(|(cid, _)| cid);
    let bg_luma = bg_cluster.map(|cid| rgb_luma(canonical_rgb[cid]));

    // Salience-weighted 4×4 subpixel voting into 18×18 grid.
    let mut out = RgbaImage::new(PIXEL_ART_BODY_SIZE, PIXEL_ART_BODY_SIZE);
    let mut any_opaque = false;
    let mut opaque_cells = 0usize;

    for cy in 0..grid {
        for cx in 0..grid {
            let mut opaque_cnt = 0usize;
            let mut cell_counts = vec![0usize; canonical_rgb.len()];
            for sy in 0..sub {
                let y = cy * sub + sy;
                for sx in 0..sub {
                    let x = cx * sub + sx;
                    if let Some(cid) = pixel_cids[y * wu + x] {
                        opaque_cnt += 1;
                        cell_counts[cid] += 1;
                    }
                }
            }
            if opaque_cnt >= 8 {
                let mut best_cid = 0usize;
                let mut best_score = -1.0f32;
                for cid in 0..canonical_rgb.len() {
                    let ccnt = cell_counts[cid];
                    if ccnt == 0 {
                        continue;
                    }
                    let wt = match (bg_cluster, bg_luma) {
                        (Some(bg), _) if cid == bg => 1.0,
                        (Some(_), Some(bl)) => {
                            let contrast = (rgb_luma(canonical_rgb[cid]) - bl).abs();
                            let is_minority = cluster_counts[cid] * 100 < total_opaque * 24;
                            if is_minority && contrast >= 0.25 && ccnt >= 4 {
                                3.2
                            } else if contrast >= 0.25 {
                                1.70
                            } else {
                                1.45
                            }
                        }
                        _ => 1.0,
                    };
                    let score = ccnt as f32 * wt;
                    if score > best_score {
                        best_score = score;
                        best_cid = cid;
                    }
                }
                let rgb = canonical_rgb[best_cid];
                out.put_pixel(cx as u32, cy as u32, Rgba([rgb[0], rgb[1], rgb[2], 255]));
                any_opaque = true;
                opaque_cells += 1;
            }
        }
    }
    if !any_opaque {
        return None;
    }

    // Chamfer 3 symmetric corner pixels on full tile badges for crisp Icons8 silhouettes.
    if opaque_cells >= 275 {
        let m = PIXEL_ART_BODY_SIZE - 1;
        for (x, y) in [
            (0, 0),
            (1, 0),
            (0, 1),
            (m, 0),
            (m - 1, 0),
            (m, 1),
            (0, m),
            (1, m),
            (0, m - 1),
            (m, m),
            (m - 1, m),
            (m, m - 1),
        ] {
            out.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }

    // Gentle 1-pass despeckle to remove isolated single-pixel compression noise.
    let src_copy = out.clone();
    for y in 0..grid {
        for x in 0..grid {
            let px = src_copy.get_pixel(x as u32, y as u32).0;
            if px[3] < 128 {
                continue;
            }
            let my_rgb = [px[0], px[1], px[2]];
            let mut neighbor_rgbs = Vec::with_capacity(4);
            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx < grid && ny < grid {
                    let np = src_copy.get_pixel(nx as u32, ny as u32).0;
                    if np[3] >= 128 {
                        neighbor_rgbs.push([np[0], np[1], np[2]]);
                    }
                }
            }
            if neighbor_rgbs.iter().any(|&c| c == my_rgb) {
                continue;
            }
            if neighbor_rgbs.len() >= 3 {
                if let Some(&cand) = neighbor_rgbs.iter().find(|&&c| {
                    neighbor_rgbs.iter().filter(|&&o| o == c).count() >= 3
                }) {
                    if (rgb_luma(my_rgb) - rgb_luma(cand)).abs() < 0.22 {
                        out.put_pixel(x as u32, y as u32, Rgba([cand[0], cand[1], cand[2], 255]));
                    }
                }
            }
        }
    }

    Some(out)
}

/// Renders an 18×18 flat-clustered grid into a crisp 20×20 Icons8 `Color Pixels`-style
/// sprite synchronized strictly with `accent_rgb`:
/// - Flat 2–4 tone cel fills (zero dithering)
/// - Crisp 1px stepped dark-accent outline
/// - Zero drop shadow (binary alpha `0` or `255` only)
pub fn render_accent_pixel_art(grid_18: &RgbaImage, accent_rgb: [u8; 3]) -> Option<RgbaImage> {
    let grid = PIXEL_ART_BODY_SIZE as usize; // 18
    let canvas_sz = PIXEL_ART_GRID_SIZE as usize; // 20
    if grid_18.width() != PIXEL_ART_BODY_SIZE || grid_18.height() != PIXEL_ART_BODY_SIZE {
        return None;
    }

    let palette = build_icons8_accent_palette(accent_rgb);
    let ink = palette[0];

    // Collect distinct opaque RGBs and their counts (quantize to 4 luminance bins if >4).
    let mut color_counts: HashMap<[u8; 3], usize> = HashMap::new();
    let mut opaque_count = 0usize;
    for y in 0..grid {
        for x in 0..grid {
            let px = grid_18.get_pixel(x as u32, y as u32).0;
            if px[3] >= 128 {
                opaque_count += 1;
                *color_counts.entry([px[0], px[1], px[2]]).or_insert(0) += 1;
            }
        }
    }
    if opaque_count == 0 {
        return None;
    }

    let mut cell_cluster: Vec<Option<usize>> = vec![None; grid * grid];
    // (luma, sat, val, count)
    let mut clusters: Vec<(f32, f32, f32, usize)> = Vec::new();

    if color_counts.len() <= 4 {
        let mut sorted_entries: Vec<([u8; 3], usize, f32, f32, f32)> = color_counts
            .into_iter()
            .map(|(rgb, cnt)| (rgb, cnt, rgb_luma(rgb), rgb_sat(rgb), rgb_val(rgb)))
            .collect();
        sorted_entries.sort_by(|a, b| {
            a.2.partial_cmp(&b.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut rgb_to_idx: HashMap<[u8; 3], usize> = HashMap::new();
        for (i, (rgb, cnt, luma, sat, val)) in sorted_entries.into_iter().enumerate() {
            rgb_to_idx.insert(rgb, i);
            clusters.push((luma, sat, val, cnt));
        }
        for y in 0..grid {
            for x in 0..grid {
                let px = grid_18.get_pixel(x as u32, y as u32).0;
                if px[3] >= 128 {
                    cell_cluster[y * grid + x] = rgb_to_idx.get(&[px[0], px[1], px[2]]).copied();
                }
            }
        }
    } else {
        // Fallback for synthetic inputs with >4 unique RGBs: 4 deterministic luminance quantiles.
        let mut lumas: Vec<f32> = Vec::with_capacity(opaque_count);
        for y in 0..grid {
            for x in 0..grid {
                let px = grid_18.get_pixel(x as u32, y as u32).0;
                if px[3] >= 128 {
                    lumas.push(rgb_luma([px[0], px[1], px[2]]));
                }
            }
        }
        lumas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let q1 = lumas[lumas.len() / 4];
        let q2 = lumas[lumas.len() / 2];
        let q3 = lumas[(lumas.len() * 3) / 4];
        let mut bin_l = [0.0f64; 4];
        let mut bin_s = [0.0f64; 4];
        let mut bin_v = [0.0f64; 4];
        let mut bin_cnt = [0usize; 4];
        for y in 0..grid {
            for x in 0..grid {
                let px = grid_18.get_pixel(x as u32, y as u32).0;
                if px[3] >= 128 {
                    let rgb = [px[0], px[1], px[2]];
                    let l = rgb_luma(rgb);
                    let b = if l < q1 {
                        0
                    } else if l < q2 {
                        1
                    } else if l < q3 {
                        2
                    } else {
                        3
                    };
                    bin_l[b] += l as f64;
                    bin_s[b] += rgb_sat(rgb) as f64;
                    bin_v[b] += rgb_val(rgb) as f64;
                    bin_cnt[b] += 1;
                    cell_cluster[y * grid + x] = Some(b);
                }
            }
        }
        for b in 0..4 {
            let cnt = bin_cnt[b];
            if cnt > 0 {
                let cf = cnt as f64;
                clusters.push((
                    (bin_l[b] / cf) as f32,
                    (bin_s[b] / cf) as f32,
                    (bin_v[b] / cf) as f32,
                    cnt,
                ));
            } else {
                clusters.push((0.0, 0.0, 0.0, 0));
            }
        }
    }

    // Value+saturation-aware cluster-to-palette mapping (zero dithering).
    let role_map: Vec<usize> = match clusters.len() {
        1 => vec![2],
        2 => {
            let (l0, s0, v0, c0) = clusters[0];
            let (l1, _, _, c1) = clusters[1];
            if l1 >= 0.72 {
                if is_truly_dark(l0, s0, v0) && c0 >= c1 {
                    vec![1, 4] // Dark UI tile + bright glyph (e.g. Ghostty)
                } else {
                    vec![2, 4] // Colored brand tile + bright glyph, or bright body + dark accent
                }
            } else {
                vec![1, 3]
            }
        }
        3 => {
            let (l0, s0, v0, c0) = clusters[0];
            let l2 = clusters[2].0;
            if l2 >= 0.72 {
                if !is_truly_dark(l0, s0, v0) && c0 * 100 >= opaque_count * 45 {
                    vec![2, 3, 4] // Bright colored tile + highlight + white glyph
                } else {
                    vec![1, 2, 4]
                }
            } else {
                vec![1, 2, 3]
            }
        }
        _ => {
            let (l0, s0, v0, c0) = clusters[0];
            let l3 = clusters[3].0;
            if is_truly_dark(l0, s0, v0) && c0 * 4 < opaque_count {
                if l3 >= 0.72 {
                    vec![0, 1, 2, 4]
                } else {
                    vec![0, 1, 2, 3]
                }
            } else if l3 >= 0.72 {
                vec![1, 2, 3, 4]
            } else {
                vec![0, 1, 2, 3]
            }
        }
    };

    // Place 18×18 body centered at (1, 1) inside 20×20 canvas.
    let offset = (canvas_sz - grid) / 2; // 1
    let mut body_tone: Vec<Option<usize>> = vec![None; canvas_sz * canvas_sz];
    for y in 0..grid {
        for x in 0..grid {
            if let Some(cid) = cell_cluster[y * grid + x] {
                let tone = role_map[cid.min(role_map.len() - 1)];
                body_tone[(y + offset) * canvas_sz + (x + offset)] = Some(tone);
            }
        }
    }

    // Subtle 1px top inner highlight strictly on full chamfered badges.
    if opaque_count >= 275 {
        for x in 3..17 {
            let top_idx = canvas_sz + x; // y = 1
            let below_idx = 2 * canvas_sz + x; // y = 2
            if let (Some(t1), Some(t2)) = (body_tone[top_idx], body_tone[below_idx]) {
                if t1 == t2 {
                    body_tone[top_idx] = match t1 {
                        1 => Some(2), // shadow -> accent
                        2 => Some(3), // accent -> tint
                        other => Some(other),
                    };
                }
            }
        }
    }

    // Emit crisp 20×20 sprite: body + 1px 4-connected stepped ink outline (no drop shadow).
    let mut out = RgbaImage::new(PIXEL_ART_GRID_SIZE, PIXEL_ART_GRID_SIZE);
    for y in 0..canvas_sz {
        for x in 0..canvas_sz {
            if let Some(tone) = body_tone[y * canvas_sz + x] {
                let rgb = palette[tone];
                out.put_pixel(x as u32, y as u32, Rgba([rgb[0], rgb[1], rgb[2], 255]));
            }
        }
    }
    for y in 0..canvas_sz {
        for x in 0..canvas_sz {
            if body_tone[y * canvas_sz + x].is_some() {
                continue;
            }
            let has_neighbor = [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ]
            .iter()
            .any(|&(nx, ny)| {
                nx < canvas_sz && ny < canvas_sz && body_tone[ny * canvas_sz + nx].is_some()
            });
            if has_neighbor {
                out.put_pixel(x as u32, y as u32, Rgba([ink[0], ink[1], ink[2], 255]));
            }
        }
    }

    Some(out)
}

/// Renders a 20×20 pixel-art sprite onto a 256×256 canvas using exact `11×11` integer
/// blocks centered at `(18, 18)` (transparent margin outside `[18..238)`).
pub fn render_pixel_art_256(sprite_20: &RgbaImage) -> RgbaImage {
    let mut out = RgbaImage::new(PIXEL_ART_OUTPUT_SIZE, PIXEL_ART_OUTPUT_SIZE);
    let cell = PIXEL_ART_CELL_PX;
    let pad = PIXEL_ART_PAD_PX;
    for gy in 0..PIXEL_ART_GRID_SIZE.min(sprite_20.height()) {
        for gx in 0..PIXEL_ART_GRID_SIZE.min(sprite_20.width()) {
            let px = *sprite_20.get_pixel(gx, gy);
            if px[3] == 0 {
                continue;
            }
            let x0 = pad + gx * cell;
            let y0 = pad + gy * cell;
            for dy in 0..cell {
                for dx in 0..cell {
                    out.put_pixel(x0 + dx, y0 + dy, px);
                }
            }
        }
    }
    out
}

const PIXEL_ART_TRASH_EMPTY_GRID: [&str; 20] = [
    ".......######.......",
    "......#TTAAAS#......",
    "...####TTAAAS####...",
    "..#TTTTTTTTAAAASS#..",
    "..#TAAAAAAAAAASSS#..",
    "..################..",
    "...#TSSSSSSSSSSS#...",
    "...#TAAAAAAAAAAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "....#T#TA#TA#TS#....",
    "....#T#TA#TA#TS#....",
    "....#T#TA#TA#TS#....",
    "....#TAAAAAAAAS#....",
    "....#TSSSSSSSSS#....",
    ".....#SSSSSSSS#.....",
    "......########......",
];

const PIXEL_ART_TRASH_FULL_GRID: [&str; 20] = [
    ".....#####..........",
    "....#PPPPT#..###....",
    "...#PPPPPPT##PPT#...",
    "...#PPTTPP#PPPTS#...",
    "...#PPPPTTPPPPTS#...",
    "..################..",
    "..#TTTTTTTTAAAASS#..",
    "..################..",
    "...#TSSSSSSSSSSS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "...#TA#TA#TA#TAS#...",
    "....#T#TA#TA#TS#....",
    "....#T#TA#TA#TS#....",
    "....#T#TA#TA#TS#....",
    "....#TAAAAAAAAS#....",
    "....#TSSSSSSSSS#....",
    ".....#SSSSSSSS#.....",
    "......########......",
];

/// Renders an Icons8 `Color Pixels`-style 20×20 trash sprite (`user-trash` when `full == false`,
/// `user-trash-full` when `full == true`) strictly synchronized with `accent_rgb`.
pub fn render_pixel_art_trash_sprite(full: bool, accent_rgb: [u8; 3]) -> RgbaImage {
    let palette = build_icons8_accent_palette(accent_rgb);
    let grid = if full {
        &PIXEL_ART_TRASH_FULL_GRID
    } else {
        &PIXEL_ART_TRASH_EMPTY_GRID
    };
    let mut out = RgbaImage::new(PIXEL_ART_GRID_SIZE, PIXEL_ART_GRID_SIZE);
    for (y, row) in grid.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let rgba = match ch {
                b'#' => [palette[0][0], palette[0][1], palette[0][2], 255],
                b'S' => [palette[1][0], palette[1][1], palette[1][2], 255],
                b'A' => [palette[2][0], palette[2][1], palette[2][2], 255],
                b'T' => [palette[3][0], palette[3][1], palette[3][2], 255],
                b'P' => [palette[4][0], palette[4][1], palette[4][2], 255],
                _ => continue,
            };
            out.put_pixel(x as u32, y as u32, Rgba(rgba));
        }
    }
    out
}

/// Converts a 512×512 iPhone-style squircle master icon into a crisp 20×20
/// Icons8 `Color Pixels`-style sprite colored using `accent_rgb`.
pub fn pixelate_iphone_master_with_accent(
    iphone_master: &RgbaImage,
    accent_rgb: [u8; 3],
) -> Option<RgbaImage> {
    let grid = extract_iphone_pixel_grid(iphone_master)?;
    render_accent_pixel_art(&grid, accent_rgb)
}

/// Converts a 512×512 iPhone-style squircle master icon into a crisp 20×20
/// Icons8 `Color Pixels`-style sprite using the default Ringo blue accent.
pub fn pixelate_iphone_master(iphone_master: &RgbaImage) -> Option<RgbaImage> {
    let rgb = ringo_common::color::parse_hex_rgb(ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT)
        .unwrap_or([0x35, 0x84, 0xe4]);
    pixelate_iphone_master_with_accent(iphone_master, rgb)
}

/// Writes `index.theme` for `theme_name` (e.g. `Ringo-Icons-PixelArt-<rrggbb>`).
///
/// Emits `apps/256` and `places/256` (`Type=Scalable`) so every pixel-art icon uses exact
/// `11×11` integer blocks without intermediate downsampled blurring. Intentionally omits
/// `Inherits=` so DFS icon lookup in wrapper themes (`Ringo-PixelArt-<base>-<rrggbb>`)
/// resolves accent folders and light/dark symbolic icons from the parent theme before
/// falling back to `hicolor`.
pub fn write_pixel_art_index_theme(out_dir: &Path, theme_name: &str) -> Result<bool, String> {
    let content = format!(
        "[Icon Theme]\n\
Name={theme_name}\n\
Comment=Icons8-style accent-colored pixel art app icons generated from Ringo iPhone-style icons\n\
Directories=apps/256,places/256\n\
\n\
[apps/256]\n\
Size=256\n\
Context=Applications\n\
Type=Scalable\n\
MinSize=16\n\
MaxSize=512\n\
\n\
[places/256]\n\
Size=256\n\
Context=Places\n\
Type=Scalable\n\
MinSize=16\n\
MaxSize=512\n"
    );
    let idx = out_dir.join("index.theme");
    if idx.is_file() && fs::read_to_string(&idx).ok().as_deref() == Some(&content) {
        return Ok(false);
    }
    atomic_write_bytes(&idx, content.as_bytes())?;
    Ok(true)
}

fn pixel_art_trash_output_path(out_dir: &Path, icon_name: &str) -> PathBuf {
    out_dir.join("places/256").join(format!("{icon_name}.png"))
}

fn pixel_art_trash_outputs_present(out_dir: &Path) -> bool {
    PIXEL_ART_TRASH_ICONS
        .iter()
        .all(|name| pixel_art_trash_output_path(out_dir, name).is_file())
}

fn ensure_pixel_art_trash_icons(out_dir: &Path, accent_rgb: [u8; 3]) -> Result<bool, String> {
    let mut changed = false;
    for (icon_name, full) in [("user-trash", false), ("user-trash-full", true)] {
        let sprite_20 = render_pixel_art_trash_sprite(full, accent_rgb);
        let img256 = render_pixel_art_256(&sprite_20);
        let bytes = encode_png_bytes(&img256)?;
        let target = pixel_art_trash_output_path(out_dir, icon_name);
        if fs::read(&target).ok().as_deref() != Some(bytes.as_slice()) {
            atomic_write_bytes(&target, &bytes)?;
            changed = true;
        }
    }
    Ok(changed)
}

fn pixel_art_expected_outputs(out_dir: &Path, icon_name: &str) -> Vec<(PathBuf, u32)> {
    vec![(
        out_dir.join("apps/256").join(format!("{icon_name}.png")),
        PIXEL_ART_OUTPUT_SIZE,
    )]
}

fn write_pixel_art_icon_outputs(
    out_dir: &Path,
    icon_name: &str,
    sprite_20: &RgbaImage,
) -> Result<(), String> {
    let img256 = render_pixel_art_256(sprite_20);
    let bytes = encode_png_bytes(&img256)?;
    let target = out_dir.join("apps/256").join(format!("{icon_name}.png"));
    atomic_write_bytes(&target, &bytes)?;
    Ok(())
}

fn remove_pixel_art_icon_outputs(out_dir: &Path, icon_name: &str) -> bool {
    let mut removed = false;
    for (target_path, _) in pixel_art_expected_outputs(out_dir, icon_name) {
        if target_path.exists() && fs::remove_file(&target_path).is_ok() {
            removed = true;
        }
    }
    removed
}

fn prune_pixel_art_orphans(out_dir: &Path, active_icons: &HashSet<&str>) -> bool {
    let mut removed = false;
    let expected_names: HashSet<String> = active_icons.iter().map(|n| format!("{n}.png")).collect();
    let d = out_dir.join("apps/256");
    if let Ok(rd) = fs::read_dir(&d) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png")
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| !expected_names.contains(name))
                && fs::remove_file(&p).is_ok()
            {
                removed = true;
            }
        }
    }
    removed
}

fn has_legacy_pixel_art_subdirs(out_dir: &Path) -> bool {
    ["apps/128", "apps/64", "apps/48", "apps/32", "apps@2x"]
        .iter()
        .any(|rel| out_dir.join(rel).is_dir())
}

fn cleanup_legacy_pixel_art_subdirs(out_dir: &Path) -> bool {
    let mut removed = false;
    for rel in ["apps/128", "apps/64", "apps/48", "apps/32", "apps@2x"] {
        let p = out_dir.join(rel);
        if p.is_dir() && fs::remove_dir_all(&p).is_ok() {
            removed = true;
        }
    }
    removed
}

fn compute_pixel_art_dirs_fingerprint(
    desktop_dirs: &[PathBuf],
    filtered_icon_dirs: &[PathBuf],
    pixmap_dirs: &[PathBuf],
    primary_themes: &[String],
    out_dir: &Path,
) -> String {
    use sha2::{Digest, Sha256};

    let mut entries: Vec<String> = Vec::new();
    let mut record = |p: &Path| match fs::metadata(p) {
        Ok(meta) => entries.push(format!(
            "{}|1|{}|{}",
            p.to_string_lossy(),
            meta.mtime(),
            meta.mtime_nsec()
        )),
        Err(_) => entries.push(format!("{}|0|0|0", p.to_string_lossy())),
    };

    for d in desktop_dirs {
        record(d);
    }
    for d in filtered_icon_dirs {
        record(d);
        for theme in primary_themes {
            let td = d.join(theme);
            record(&td);
            record(&td.join("apps"));
        }
    }
    for d in pixmap_dirs {
        record(d);
    }
    record(&out_dir.join("apps/256"));
    record(&out_dir.join("places/256"));
    entries.sort();

    let mut hasher = Sha256::new();
    for line in entries {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

fn grid_cache_filename(icon_name: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(icon_name.as_bytes());
    let d = format!("{:x}", h.finalize());
    format!("{}.png", &d[..24])
}

/// Generates Icons8-style accent-colored pixel art app icons into `out_dir`, using a
/// two-stage cache:
/// - Stage 1 (`grid_cache_dir`): 18×18 flat-clustered binary-alpha grids extracted from
///   iPhone-style 512×512 masters (shared across all accent colors for instant recoloring).
/// - Stage 2 (`out_dir`, `state_file`): 20×20 accent-colored flat cel sprites rendered as
///   exact `11×11` integer blocks centered at `(18, 18)` inside `256×256` PNGs.
#[allow(clippy::too_many_arguments)]
pub fn run_pixel_art_with_accent(
    desktop_dirs: &[PathBuf],
    icon_dirs: &[PathBuf],
    pixmap_dirs: &[PathBuf],
    primary_themes: &[String],
    accent_hex: &str,
    out_dir: &Path,
    state_file: &Path,
    grid_cache_dir: &Path,
) -> Result<NormalizeStats, String> {
    let slug = ringo_common::icon_style::accent_hex_slug(accent_hex);
    let accent_norm = format!("#{slug}");
    let accent_rgb = ringo_common::color::parse_hex_rgb(&accent_norm).unwrap_or([0x35, 0x84, 0xe4]);
    let theme_name = out_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| ringo_common::icon_style::pixel_art_theme_name_for_accent(&accent_norm));

    fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    fs::create_dir_all(grid_cache_dir)
        .map_err(|e| format!("{}: {e}", grid_cache_dir.display()))?;

    let out_resolved = fs::canonicalize(out_dir).unwrap_or_else(|_| lexical_abs_path(out_dir));
    let filtered_icon_dirs: Vec<PathBuf> = icon_dirs
        .iter()
        .filter(|d| {
            fs::canonicalize(d).unwrap_or_else(|_| lexical_abs_path(d)) != out_resolved
        })
        .cloned()
        .collect();

    let prev_state: NormalizeStateFile = fs::read_to_string(state_file)
        .ok()
        .and_then(|s| serde_json::from_str::<NormalizeStateFile>(&s).ok())
        .filter(|st| {
            st.version == PIXEL_ART_GENERATOR_VERSION
                && st.accent_hex.as_deref() == Some(accent_norm.as_str())
        })
        .unwrap_or_default();

    // O(1) fast path: if directories and cached source metadata match, skip scanning
    // `.desktop` files and icon themes completely.
    let pre_fp = compute_pixel_art_dirs_fingerprint(
        desktop_dirs,
        &filtered_icon_dirs,
        pixmap_dirs,
        primary_themes,
        out_dir,
    );
    if prev_state.version == PIXEL_ART_GENERATOR_VERSION
        && prev_state.accent_hex.as_deref() == Some(accent_norm.as_str())
        && prev_state.dirs_fingerprint.as_deref() == Some(pre_fp.as_str())
        && !prev_state.icons.is_empty()
        && !has_legacy_pixel_art_subdirs(out_dir)
        && out_dir.join("index.theme").is_file()
        && out_dir.join("icon-theme.cache").is_file()
        && pixel_art_trash_outputs_present(out_dir)
        && prev_state.icons.iter().all(|(icon_name, entry)| {
            let Ok(st) = fs::metadata(&entry.source) else {
                return false;
            };
            let mtime_ns = (st.mtime() as i128) * 1_000_000_000 + (st.mtime_nsec() as i128);
            mtime_ns == entry.mtime_ns
                && st.len() == entry.size
                && pixel_art_expected_outputs(out_dir, icon_name)
                    .iter()
                    .all(|(p, _)| p.is_file())
        })
    {
        let n = prev_state.icons.len();
        return Ok(NormalizeStats {
            processed: 0,
            cached: n,
            skipped: 0,
            normalized: n,
            removed: 0,
        });
    }

    let grid_index_path = grid_cache_dir.join("index.json");
    let prev_grid_state: NormalizeStateFile = fs::read_to_string(&grid_index_path)
        .ok()
        .and_then(|s| serde_json::from_str::<NormalizeStateFile>(&s).ok())
        .filter(|st| {
            st.version == PIXEL_ART_GRID_CACHE_VERSION || st.version == PIXEL_ART_GENERATOR_VERSION
        })
        .unwrap_or_default();

    let prev_icons = prev_state.icons;
    let mut new_icons = BTreeMap::new();
    let prev_grids = prev_grid_state.icons;
    let mut new_grids = BTreeMap::new();
    let mut changed = cleanup_legacy_pixel_art_subdirs(out_dir);
    if write_pixel_art_index_theme(out_dir, &theme_name)? {
        changed = true;
    }
    let mut stats = NormalizeStats::default();

    let icon_names = collect_visible_icon_names(desktop_dirs);
    for icon_name in icon_names {
        let (src, is_primary) =
            if let Some(p) = find_best_primary_app_icon(&icon_name, &filtered_icon_dirs, primary_themes) {
                (p, true)
            } else if let Some(p) = find_best_fallback_icon(&icon_name, &filtered_icon_dirs, pixmap_dirs) {
                (p, false)
            } else {
                stats.skipped += 1;
                if remove_pixel_art_icon_outputs(out_dir, &icon_name) {
                    changed = true;
                    stats.removed += 1;
                }
                continue;
            };

        let Ok(st) = fs::metadata(&src) else {
            continue;
        };
        let mtime_ns = (st.mtime() as i128) * 1_000_000_000 + (st.mtime_nsec() as i128);
        let size = st.len();
        let src_str = src.to_string_lossy().into_owned();
        let expected_status = if is_primary {
            "pixel-primary"
        } else {
            "pixel-normalized"
        };
        let outputs = pixel_art_expected_outputs(out_dir, &icon_name);

        let entry_meta = IconStateEntry {
            source: src_str.clone(),
            mtime_ns,
            size,
            status: expected_status.to_string(),
        };

        // Fast path: output already built for this exact source & accent color.
        if let Some(prev) = prev_icons.get(&icon_name) {
            if prev.source == src_str
                && prev.mtime_ns == mtime_ns
                && prev.size == size
                && prev.status == expected_status
                && outputs.iter().all(|(p, _)| p.is_file())
            {
                new_icons.insert(icon_name.clone(), prev.clone());
                if let Some(pg) = prev_grids.get(&icon_name) {
                    new_grids.insert(icon_name, pg.clone());
                } else {
                    new_grids.insert(icon_name, entry_meta);
                }
                stats.cached += 1;
                stats.normalized += 1;
                continue;
            }
        }

        // Stage 1: reuse cached 18×18 flat-clustered grid if source unchanged, else extract.
        let grid_path = grid_cache_dir.join(grid_cache_filename(&icon_name));
        let cached_grid: Option<RgbaImage> = prev_grids.get(&icon_name).and_then(|pg| {
            if pg.source == src_str
                && pg.mtime_ns == mtime_ns
                && pg.size == size
                && pg.status == expected_status
            {
                image::open(&grid_path)
                    .ok()
                    .map(|d| d.to_rgba8())
                    .filter(|im| {
                        im.width() == PIXEL_ART_BODY_SIZE && im.height() == PIXEL_ART_BODY_SIZE
                    })
            } else {
                None
            }
        });

        let grid_18 = if let Some(g) = cached_grid {
            g
        } else {
            let raw_master = match load_master_image(&src) {
                Ok(m) => m,
                Err(exc) => {
                    eprintln!(
                        "pixel-art-icons: failed {} ({}): {}",
                        icon_name,
                        src.display(),
                        exc
                    );
                    continue;
                }
            };
            let iphone_master = if is_primary {
                raw_master
            } else {
                normalize_master(&raw_master).unwrap_or(raw_master)
            };
            let Some(extracted) = extract_iphone_pixel_grid(&iphone_master) else {
                if remove_pixel_art_icon_outputs(out_dir, &icon_name) {
                    changed = true;
                    stats.removed += 1;
                }
                stats.skipped += 1;
                continue;
            };
            if let Ok(bytes) = encode_png_bytes(&extracted) {
                let _ = atomic_write_bytes(&grid_path, &bytes);
            }
            extracted
        };

        new_grids.insert(icon_name.clone(), entry_meta.clone());

        // Stage 2: render flat Icons8-style 20×20 sprite using the active accent color.
        stats.processed += 1;
        let Some(sprite_20) = render_accent_pixel_art(&grid_18, accent_rgb) else {
            if remove_pixel_art_icon_outputs(out_dir, &icon_name) {
                changed = true;
                stats.removed += 1;
            }
            stats.skipped += 1;
            continue;
        };

        write_pixel_art_icon_outputs(out_dir, &icon_name, &sprite_20)?;
        new_icons.insert(icon_name, entry_meta);
        changed = true;
        stats.normalized += 1;
    }

    let active_pixel: HashSet<&str> = new_icons.keys().map(|n| n.as_str()).collect();
    if prune_pixel_art_orphans(out_dir, &active_pixel) {
        changed = true;
        stats.removed += 1;
    }
    if ensure_pixel_art_trash_icons(out_dir, accent_rgb)? {
        changed = true;
    }

    let post_fp = compute_pixel_art_dirs_fingerprint(
        desktop_dirs,
        &filtered_icon_dirs,
        pixmap_dirs,
        primary_themes,
        out_dir,
    );
    let state_obj = NormalizeStateFile {
        version: PIXEL_ART_GENERATOR_VERSION,
        accent_hex: Some(accent_norm),
        dirs_fingerprint: Some(post_fp),
        icons: new_icons,
    };
    let mut state_payload = serde_json::to_string_pretty(&state_obj)
        .map_err(|e| format!("pixel art state JSON serialize failed: {e}"))?
        .into_bytes();
    state_payload.push(b'\n');
    if fs::read(state_file).ok().as_deref() != Some(state_payload.as_slice()) {
        atomic_write_bytes(state_file, &state_payload)?;
    }

    let grid_state_obj = NormalizeStateFile {
        version: PIXEL_ART_GRID_CACHE_VERSION,
        accent_hex: None,
        dirs_fingerprint: None,
        icons: new_grids,
    };
    let mut grid_payload = serde_json::to_string_pretty(&grid_state_obj)
        .map_err(|e| format!("pixel art grid index JSON serialize failed: {e}"))?
        .into_bytes();
    grid_payload.push(b'\n');
    if fs::read(&grid_index_path).ok().as_deref() != Some(grid_payload.as_slice()) {
        atomic_write_bytes(&grid_index_path, &grid_payload)?;
    }

    let cache_file = out_dir.join("icon-theme.cache");
    if changed || !cache_file.is_file() {
        let _ = Command::new("gtk-update-icon-cache")
            .args(["--force", "--ignore-theme-index"])
            .arg(out_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(stats)
}

/// Generates Icons8-style pixel art app icons into `out_dir` using the default accent color.
pub fn run_pixel_art(
    desktop_dirs: &[PathBuf],
    icon_dirs: &[PathBuf],
    pixmap_dirs: &[PathBuf],
    primary_themes: &[String],
    out_dir: &Path,
    state_file: &Path,
) -> Result<NormalizeStats, String> {
    let grid_dir = state_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("pixel-art-grid-v3");
    run_pixel_art_with_accent(
        desktop_dirs,
        icon_dirs,
        pixmap_dirs,
        primary_themes,
        ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT,
        out_dir,
        state_file,
        &grid_dir,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    fn write_desktop(apps_dir: &Path, desktop_id: &str, icon_name: &str, hidden: bool) -> PathBuf {
        fs::create_dir_all(apps_dir).unwrap();
        let p = apps_dir.join(desktop_id);
        let mut content = format!(
            "[Desktop Entry]\nType=Application\nName={desktop_id}\nExec={icon_name}\nIcon={icon_name}\n"
        );
        if hidden {
            content.push_str("NoDisplay=true\n");
        }
        fs::write(&p, content).unwrap();
        p
    }

    fn write_squircle_svg(path: &Path, start: u32, size: u32, rx: u32, fill: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256"><rect x="{start}" y="{start}" width="{size}" height="{size}" rx="{rx}" fill="{fill}"/></svg>"#
        );
        fs::write(path, svg).unwrap();
    }

    fn write_squircle_png(path: &Path, size: u32, pad: u32, rx: u32, fill: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let box_sz = size - pad * 2;
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}"><rect x="{pad}" y="{pad}" width="{box_sz}" height="{box_sz}" rx="{rx}" fill="{fill}"/></svg>"#
        );
        let img = render_svg(svg.as_bytes(), size, size, false, None).unwrap();
        img.save(path).unwrap();
    }

    fn measure_solid_bbox(png_path: &Path) -> (u32, u32) {
        let im = image::open(png_path).unwrap().to_rgba8();
        let bb = alpha_bbox(&im, 180).unwrap();
        (bb.x1 - bb.x0, bb.y1 - bb.y0)
    }

    #[test]
    fn compliant_squircle_and_primary_apps_are_skipped() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-Normalized");
        let state = td.path().join("state/normalized.json");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(icons.join("hicolor")).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        write_desktop(&apps, "compliant.desktop", "compliant-app", false);
        write_squircle_svg(
            &icons.join("hicolor/scalable/apps/compliant-app.svg"),
            16,
            224,
            50,
            "#3584e4",
        );

        write_desktop(&apps, "tahoe.desktop", "tahoe-app", false);
        write_squircle_svg(
            &icons.join("Ringo-Icons-Base-Dark/apps/scalable/tahoe-app.svg"),
            24,
            200,
            40,
            "#3584e4",
        );
        write_squircle_svg(
            &icons.join("hicolor/scalable/apps/tahoe-app.svg"),
            0,
            256,
            48,
            "#3584e4",
        );

        write_desktop(&apps, "device.desktop", "device-icon", false);
        write_squircle_svg(
            &icons.join("Ringo-Icons-Base-Dark/devices/scalable/device-icon.svg"),
            0,
            256,
            48,
            "#3584e4",
        );
        write_squircle_svg(
            &icons.join("hicolor/scalable/apps/device-icon.svg"),
            0,
            256,
            48,
            "#3584e4",
        );

        let primary = vec![
            "Ringo-Icons-Base-Dark".to_string(),
            "Ringo-Icons-Base-Light".to_string(),
        ];
        let stats = run_normalize(&[apps], &[icons], &[pixmaps], &primary, &out, &state).unwrap();
        assert!(!out.join("apps/256/compliant-app.png").exists());
        assert!(!out.join("apps/256/tahoe-app.png").exists());
        assert!(out.join("apps/256/device-icon.png").exists());
        assert_eq!(stats.normalized, 1);
    }

    #[test]
    fn small_and_full_bleed_squircles_scale_to_224() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-Normalized");
        let state = td.path().join("state/normalized.json");
        fs::create_dir_all(icons.join("hicolor")).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        write_desktop(&apps, "small.desktop", "small-app", false);
        write_squircle_png(
            &icons.join("hicolor/256x256/apps/small-app.png"),
            256,
            25,
            46,
            "#288ce6",
        );

        write_desktop(&apps, "big.desktop", "big-app", false);
        write_squircle_png(
            &icons.join("hicolor/256x256/apps/big-app.png"),
            256,
            0,
            56,
            "#288ce6",
        );

        let primary = vec![
            "Ringo-Icons-Base-Dark".to_string(),
            "Ringo-Icons-Base-Light".to_string(),
        ];
        run_normalize(&[apps], &[icons], &[pixmaps], &primary, &out, &state).unwrap();

        for name in ["small-app", "big-app"] {
            let p256 = out.join(format!("apps/256/{name}.png"));
            let p128_2x = out.join(format!("apps@2x/128/{name}.png"));
            assert!(p256.is_file());
            assert!(p128_2x.is_file());
            let (w, h) = measure_solid_bbox(&p256);
            assert!(w.abs_diff(224) <= 2, "{name} width={w}");
            assert!(h.abs_diff(224) <= 2, "{name} height={h}");
        }
    }

    #[test]
    fn freeform_wide_and_white_logo_backplates_and_svgz_xpm() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-Normalized");
        let state = td.path().join("state/normalized.json");
        fs::create_dir_all(icons.join("hicolor/scalable/apps")).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        write_desktop(&apps, "wide.desktop", "wide-app", false);
        fs::write(
            icons.join("hicolor/scalable/apps/wide-app.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256"><rect x="16" y="40" width="224" height="176" rx="20" fill="#2b5797"/></svg>"##,
        )
        .unwrap();

        write_desktop(&apps, "white.desktop", "white-logo", false);
        let white_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256"><circle cx="128" cy="128" r="96" fill="none" stroke="#ffffff" stroke-width="24"/></svg>"##;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(white_svg.as_bytes()).unwrap();
        fs::write(
            icons.join("hicolor/scalable/apps/white-logo.svgz"),
            gz.finish().unwrap(),
        )
        .unwrap();

        write_desktop(&apps, "xpm.desktop", "legacy-xpm", false);
        fs::write(
            pixmaps.join("legacy-xpm.xpm"),
            concat!(
                "/* XPM */\nstatic char * legacy_xpm[] = {\n",
                "\"4 4 2 1\",\n",
                "\"  c None\",\n",
                "\"# c #3584e4\",\n",
                "\"####\",\n\"####\",\n\"####\",\n\"####\"};\n"
            ),
        )
        .unwrap();

        let primary = vec![
            "Ringo-Icons-Base-Dark".to_string(),
            "Ringo-Icons-Base-Light".to_string(),
        ];
        run_normalize(&[apps], &[icons], &[pixmaps], &primary, &out, &state).unwrap();

        let (w1, h1) = measure_solid_bbox(&out.join("apps/256/wide-app.png"));
        assert!(w1.abs_diff(224) <= 2);
        assert!(h1.abs_diff(224) <= 2);
        let im_wide = image::open(out.join("apps/256/wide-app.png"))
            .unwrap()
            .to_rgba8();
        assert!(im_wide.get_pixel(40, 40)[0] > 220);

        let (w2, h2) = measure_solid_bbox(&out.join("apps/256/white-logo.png"));
        assert!(w2.abs_diff(224) <= 2);
        assert!(h2.abs_diff(224) <= 2);
        let im_white = image::open(out.join("apps/256/white-logo.png"))
            .unwrap()
            .to_rgba8();
        assert!(im_white.get_pixel(128, 128)[0] < 70);

        let (w3, h3) = measure_solid_bbox(&out.join("apps/256/legacy-xpm.png"));
        assert!(w3.abs_diff(224) <= 2);
        assert!(h3.abs_diff(224) <= 2);
    }

    #[test]
    fn cache_reuse_and_orphan_cleanup() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-Normalized");
        let state = td.path().join("state/normalized.json");
        fs::create_dir_all(icons.join("hicolor")).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        let desktop = write_desktop(&apps, "temp.desktop", "temp-app", false);
        write_squircle_png(
            &icons.join("hicolor/256x256/apps/temp-app.png"),
            256,
            0,
            56,
            "#288ce6",
        );

        let primary = vec![
            "Ringo-Icons-Base-Dark".to_string(),
            "Ringo-Icons-Base-Light".to_string(),
        ];
        let stats1 = run_normalize(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            &out,
            &state,
        )
        .unwrap();
        assert_eq!(stats1.processed, 1);
        assert_eq!(stats1.cached, 0);
        let out_png = out.join("apps/256/temp-app.png");
        assert!(out_png.is_file());

        let mtime1 = fs::metadata(&out_png).unwrap();
        let ns1 = (mtime1.mtime() as i128) * 1_000_000_000 + (mtime1.mtime_nsec() as i128);

        let stats2 = run_normalize(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            &out,
            &state,
        )
        .unwrap();
        assert_eq!(stats2.processed, 0);
        assert_eq!(stats2.cached, 1);
        let mtime2 = fs::metadata(&out_png).unwrap();
        let ns2 = (mtime2.mtime() as i128) * 1_000_000_000 + (mtime2.mtime_nsec() as i128);
        assert_eq!(ns1, ns2);

        fs::remove_file(desktop).unwrap();
        let stats3 = run_normalize(&[apps], &[icons], &[pixmaps], &primary, &out, &state).unwrap();
        assert!(stats3.removed >= 1);
        assert!(!out_png.exists());
    }

    #[test]
    fn pixelate_iphone_master_produces_sharp_16bit_sprite() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512">
  <defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#48a8ff"/><stop offset="1" stop-color="#1d5fd6"/></linearGradient></defs>
  <rect x="32" y="32" width="448" height="448" rx="96" fill="url(#g)"/>
  <circle cx="256" cy="256" r="110" fill="#ffffff"/>
</svg>"##;
        let master = render_svg(svg.as_bytes(), MASTER_SIZE, MASTER_SIZE, false, None).unwrap();
        let px20 = pixelate_iphone_master(&master).unwrap();
        assert_eq!(px20.dimensions(), (20, 20));

        // Corners outside chamfered badge + 1px outline must remain transparent.
        assert_eq!(px20.get_pixel(0, 0)[3], 0);
        // Center white emblem should remain opaque.
        assert_eq!(px20.get_pixel(10, 10)[3], 255);

        // Strictly binary alpha (0 or 255 — no semi-transparent drop shadow).
        let mut unique_opaque = HashSet::new();
        for p in px20.pixels() {
            assert!(
                p[3] == 0 || p[3] == 255,
                "expected binary alpha only, got {}",
                p[3]
            );
            if p[3] == 255 {
                unique_opaque.insert([p[0], p[1], p[2]]);
            }
        }
        assert!(
            unique_opaque.len() <= 5,
            "expected compact Icons8 <=5-tone palette, got {} colors",
            unique_opaque.len()
        );
    }

    #[test]
    fn pixel_art_pipeline_uses_iphone_sources_nearest_scaling_and_cache() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-PixelArt");
        let state = td.path().join("state/pixel-art.json");
        fs::create_dir_all(icons.join("hicolor")).unwrap();
        fs::create_dir_all(&pixmaps).unwrap();

        // App 1: exists in primary iPhone-style theme and hicolor -> must pick primary.
        write_desktop(&apps, "primary.desktop", "primary-app", false);
        write_squircle_svg(
            &icons.join("Ringo-Icons-Base-Dark/apps/scalable/primary-app.svg"),
            16,
            224,
            48,
            "#34c759",
        );
        write_squircle_svg(
            &icons.join("hicolor/scalable/apps/primary-app.svg"),
            0,
            256,
            10,
            "#ff3b30",
        );

        // App 2: freeform fallback only -> normalized to iPhone squircle first, then pixelated.
        let freeform_desktop = write_desktop(&apps, "freeform.desktop", "freeform-app", false);
        fs::create_dir_all(icons.join("hicolor/scalable/apps")).unwrap();
        fs::write(
            icons.join("hicolor/scalable/apps/freeform-app.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256"><rect x="16" y="40" width="224" height="176" rx="20" fill="#2b5797"/></svg>"##,
        )
        .unwrap();

        let primary = default_pixel_art_primary_themes();
        let s1 = run_pixel_art(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            &out,
            &state,
        )
        .unwrap();
        assert_eq!(s1.processed, 2);
        assert_eq!(s1.normalized, 2);

        // index.theme must NOT have Inherits=, and must list apps/256 and places/256.
        let idx = fs::read_to_string(out.join("index.theme")).unwrap();
        assert!(!idx.contains("Inherits="), "pixel art index.theme must omit Inherits=");
        assert!(idx.contains("Directories=apps/256,places/256\n"));
        assert!(idx.contains("[places/256]\n"));

        // Dock trash icons (empty and full) must also be generated in places/256/ with exact 11×11 blocks.
        let assert_pixel_256_grid = |png_path: &Path| {
            let im = image::open(png_path).unwrap().to_rgba8();
            assert_eq!(im.dimensions(), (256, 256));
            assert_eq!(im.get_pixel(0, 0)[3], 0);
            assert_eq!(im.get_pixel(255, 255)[3], 0);
            for by in 0..20u32 {
                for bx in 0..20u32 {
                    let ox = PIXEL_ART_PAD_PX + bx * PIXEL_ART_CELL_PX;
                    let oy = PIXEL_ART_PAD_PX + by * PIXEL_ART_CELL_PX;
                    let first = im.get_pixel(ox, oy).0;
                    assert!(first[3] == 0 || first[3] == 255);
                    for dy in 0..PIXEL_ART_CELL_PX {
                        for dx in 0..PIXEL_ART_CELL_PX {
                            assert_eq!(im.get_pixel(ox + dx, oy + dy).0, first);
                        }
                    }
                }
            }
            im
        };
        let trash_empty = assert_pixel_256_grid(&out.join("places/256/user-trash.png"));
        let trash_full = assert_pixel_256_grid(&out.join("places/256/user-trash-full.png"));
        assert_ne!(trash_empty.as_raw(), trash_full.as_raw());

        // primary-app center pixel follows the default blue accent (#3584e4)
        let p_img = image::open(out.join("apps/256/primary-app.png")).unwrap().to_rgba8();
        assert_eq!(p_img.dimensions(), (256, 256));
        let center = p_img.get_pixel(128, 128).0;
        assert!(center[2] > center[0], "expected blue-accented center pixel, got {:?}", center);

        // Margins outside [18..238) must be transparent; every 11×11 block inside is uniform.
        assert_eq!(p_img.get_pixel(0, 0)[3], 0);
        assert_eq!(p_img.get_pixel(255, 255)[3], 0);
        for by in 0..20u32 {
            for bx in 0..20u32 {
                let ox = PIXEL_ART_PAD_PX + bx * PIXEL_ART_CELL_PX;
                let oy = PIXEL_ART_PAD_PX + by * PIXEL_ART_CELL_PX;
                let first = p_img.get_pixel(ox, oy).0;
                assert!(first[3] == 0 || first[3] == 255);
                for dy in 0..PIXEL_ART_CELL_PX {
                    for dx in 0..PIXEL_ART_CELL_PX {
                        assert_eq!(p_img.get_pixel(ox + dx, oy + dy).0, first);
                    }
                }
            }
        }

        // Cache hit on second run
        let s2 = run_pixel_art(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            &out,
            &state,
        )
        .unwrap();
        assert_eq!(s2.processed, 0);
        assert_eq!(s2.cached, 2);

        // Recoloring with red and green accents produces distinct accent-tinted icons via grid cache.
        let grid_dir = td.path().join("state/pixel-art-grid-v3");
        let red_out = td.path().join("out/Ringo-Icons-PixelArt-e62d42");
        let red_state = td.path().join("state/pixel-art-e62d42.json");
        let green_out = td.path().join("out/Ringo-Icons-PixelArt-3a944a");
        let green_state = td.path().join("state/pixel-art-3a944a.json");

        run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#e62d42",
            &red_out,
            &red_state,
            &grid_dir,
        )
        .unwrap();
        run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3a944a",
            &green_out,
            &green_state,
            &grid_dir,
        )
        .unwrap();

        let red_px = image::open(red_out.join("apps/256/primary-app.png"))
            .unwrap()
            .to_rgba8()
            .get_pixel(128, 128)
            .0;
        let green_px = image::open(green_out.join("apps/256/primary-app.png"))
            .unwrap()
            .to_rgba8()
            .get_pixel(128, 128)
            .0;
        assert!(red_px[0] > red_px[1] && red_px[0] > red_px[2], "red accent expected: {:?}", red_px);
        assert!(
            green_px[1] > green_px[0] && green_px[1] > green_px[2],
            "green accent expected: {:?}",
            green_px
        );
        assert_ne!(red_px, green_px);

        let red_trash = fs::read(red_out.join("places/256/user-trash.png")).unwrap();
        let green_trash = fs::read(green_out.join("places/256/user-trash.png")).unwrap();
        assert_ne!(red_trash, green_trash);
        let red_trash_full = fs::read(red_out.join("places/256/user-trash-full.png")).unwrap();
        let green_trash_full = fs::read(green_out.join("places/256/user-trash-full.png")).unwrap();
        assert_ne!(red_trash_full, green_trash_full);
        assert_ne!(red_trash, red_trash_full);

        // Orphan cleanup
        fs::remove_file(freeform_desktop).unwrap();
        let s3 = run_pixel_art(&[apps], &[icons], &[pixmaps], &primary, &out, &state).unwrap();
        assert!(s3.removed >= 1);
        assert!(!out.join("apps/256/freeform-app.png").exists());
    }

    #[test]
    fn pixel_art_fast_path_reuses_cache_across_accent_switches_and_invalidates_on_edit() {
        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let primary_dir = icons.join("Ringo-Icons-Base-Dark/apps/256");
        let grid_dir = td.path().join("state/pixel-art-grid-v3");
        let blue_out = td.path().join("out/Ringo-Icons-PixelArt-3584e4");
        let blue_state = td.path().join("state/pixel-art-3584e4.json");
        let red_out = td.path().join("out/Ringo-Icons-PixelArt-e62d42");
        let red_state = td.path().join("state/pixel-art-e62d42.json");

        fs::create_dir_all(&pixmaps).unwrap();
        write_desktop(&apps, "demo.desktop", "demo-app", false);
        let src_icon = primary_dir.join("demo-app.png");
        write_squircle_png(&src_icon, 256, 16, 56, "#288ce6");

        let primary = vec!["Ringo-Icons-Base-Dark".to_string()];

        // 1. Initial generation for blue
        let s_blue1 = run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3584e4",
            &blue_out,
            &blue_state,
            &grid_dir,
        )
        .unwrap();
        assert_eq!(s_blue1.processed, 1);
        assert_eq!(s_blue1.normalized, 1);

        // 2. Switch to red (blue theme dir stays cached on disk)
        let s_red = run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#e62d42",
            &red_out,
            &red_state,
            &grid_dir,
        )
        .unwrap();
        assert_eq!(s_red.processed, 1);
        assert!(blue_out.join("apps/256/demo-app.png").is_file());
        assert!(red_out.join("apps/256/demo-app.png").is_file());

        // 3. Switch back to blue hits the O(1) fast path
        let s_blue2 = run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3584e4",
            &blue_out,
            &blue_state,
            &grid_dir,
        )
        .unwrap();
        assert_eq!(s_blue2.processed, 0);
        assert_eq!(s_blue2.cached, 1);
        assert_eq!(s_blue2.normalized, 1);

        // 4. Editing the source icon in place invalidates the fast path
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_squircle_png(&src_icon, 256, 16, 56, "#ffaa00");
        let s_blue3 = run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3584e4",
            &blue_out,
            &blue_state,
            &grid_dir,
        )
        .unwrap();
        assert_eq!(s_blue3.processed, 1);
        assert_eq!(s_blue3.normalized, 1);
    }

    #[test]
    fn pixel_art_trash_sprites_are_valid_and_regenerate_if_missing() {
        let accent = [0x35, 0x84, 0xe4];
        let palette = build_icons8_accent_palette(accent);
        let ink = palette[0];

        let empty = render_pixel_art_trash_sprite(false, accent);
        let full = render_pixel_art_trash_sprite(true, accent);
        assert_eq!(empty.dimensions(), (20, 20));
        assert_eq!(full.dimensions(), (20, 20));
        assert_ne!(empty.as_raw(), full.as_raw());

        for sprite in [&empty, &full] {
            let mut opaque_colors = HashSet::new();
            for y in 0..20u32 {
                for x in 0..20u32 {
                    let px = sprite.get_pixel(x, y).0;
                    assert!(px[3] == 0 || px[3] == 255, "binary alpha required");
                    if px[3] == 255 {
                        let rgb = [px[0], px[1], px[2]];
                        opaque_colors.insert(rgb);
                        if rgb != ink {
                            for (nx, ny) in [
                                (x.checked_sub(1), Some(y)),
                                (x.checked_add(1).filter(|&v| v < 20), Some(y)),
                                (Some(x), y.checked_sub(1)),
                                (Some(x), y.checked_add(1).filter(|&v| v < 20)),
                            ] {
                                let (Some(nx), Some(ny)) = (nx, ny) else {
                                    panic!("non-ink pixel at ({x},{y}) touches canvas edge without outline");
                                };
                                assert_eq!(
                                    sprite.get_pixel(nx, ny)[3],
                                    255,
                                    "outline leak next to ({x},{y}) at ({nx},{ny})"
                                );
                            }
                        }
                    }
                }
            }
            assert!(
                opaque_colors.len() <= 5,
                "expected <=5-tone palette, got {}",
                opaque_colors.len()
            );
        }

        let td = tempfile::tempdir().unwrap();
        let apps = td.path().join("applications");
        let icons = td.path().join("icons");
        let pixmaps = td.path().join("pixmaps");
        let out = td.path().join("out/Ringo-Icons-PixelArt-3584e4");
        let state = td.path().join("state/pixel-art-3584e4.json");
        let grid_dir = td.path().join("state/pixel-art-grid-v3");
        fs::create_dir_all(&pixmaps).unwrap();
        write_desktop(&apps, "demo.desktop", "demo-app", false);
        write_squircle_png(
            &icons.join("Ringo-Icons-Base-Dark/apps/256/demo-app.png"),
            256,
            16,
            56,
            "#288ce6",
        );
        let primary = vec!["Ringo-Icons-Base-Dark".to_string()];

        run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3584e4",
            &out,
            &state,
            &grid_dir,
        )
        .unwrap();
        let trash_png = out.join("places/256/user-trash.png");
        assert!(trash_png.is_file());
        assert!(out.join("places/256/user-trash-full.png").is_file());

        fs::remove_file(&trash_png).unwrap();
        let s_regen = run_pixel_art_with_accent(
            std::slice::from_ref(&apps),
            std::slice::from_ref(&icons),
            std::slice::from_ref(&pixmaps),
            &primary,
            "#3584e4",
            &out,
            &state,
            &grid_dir,
        )
        .unwrap();
        assert!(trash_png.is_file());
        assert_eq!(s_regen.processed, 0);
        assert_eq!(s_regen.cached, 1);

        let s_fast = run_pixel_art_with_accent(
            &[apps],
            &[icons],
            &[pixmaps],
            &primary,
            "#3584e4",
            &out,
            &state,
            &grid_dir,
        )
        .unwrap();
        assert_eq!(s_fast.processed, 0);
        assert_eq!(s_fast.cached, 1);
    }
}
