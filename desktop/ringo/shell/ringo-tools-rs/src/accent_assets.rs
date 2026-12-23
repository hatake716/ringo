//! Native Rust replacement for `desktop/ringo/ui/accent-assets.py`.
//!
//! Generates 18 Ringo accent theme variants (9 accents x 2 modes) across GTK,
//! Kvantum, KDE, qt5ct/qt6ct, fcitx5, and folder icon themes, plus `manifest.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

use crate::xml_dom::{parse_str, XmlElem};

pub const ACCENTS: &[(&str, &str)] = &[
    ("blue", "#3584e4"),
    ("purple", "#9141ac"),
    ("pink", "#d56199"),
    ("red", "#e62d42"),
    ("orange", "#ed5b00"),
    ("yellow", "#c88800"),
    ("green", "#3a944a"),
    ("teal", "#2190a4"),
    ("slate", "#6f8396"),
];
pub const MODES: &[&str] = &["light", "dark"];
const LIGHT_FG: &str = "#1c1c1e";
const DARK_FG: &str = "#ffffff";
const REF_LIGHT: (u8, u8, u8) = (0x08, 0x60, 0xf2);
const REF_DARK: (u8, u8, u8) = (0x0a, 0x84, 0xff);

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

#[derive(Debug, Clone, Copy)]
pub struct AccentPalette {
    pub fill: (u8, u8, u8),
    pub foreground: (u8, u8, u8),
    pub native: (u8, u8, u8),
}

pub struct AccentArgs {
    pub gtk_themes: PathBuf,
    pub kvantum: PathBuf,
    pub fcitx_light: PathBuf,
    pub fcitx_dark: PathBuf,
    pub kde_light: PathBuf,
    pub kde_dark: PathBuf,
    pub icons: PathBuf,
    pub output: PathBuf,
}

/// Python-compatible banker's rounding (`round()` in Python 3).
fn py_round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

fn hex_to_rgb(h: &str) -> (u8, u8, u8) {
    let s = h.trim_start_matches('#');
    if s.len() == 3 {
        let b = s.as_bytes();
        let r = u8::from_str_radix(&format!("{}{}", b[0] as char, b[0] as char), 16).unwrap_or(0);
        let g = u8::from_str_radix(&format!("{}{}", b[1] as char, b[1] as char), 16).unwrap_or(0);
        let bl = u8::from_str_radix(&format!("{}{}", b[2] as char, b[2] as char), 16).unwrap_or(0);
        (r, g, bl)
    } else {
        let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(0);
        (r, g, b)
    }
}

fn rgb_to_hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

fn accent_hex(accent: &str) -> Result<&'static str, String> {
    ACCENTS
        .iter()
        .find(|(k, _)| *k == accent)
        .map(|(_, v)| *v)
        .ok_or_else(|| format!("Unknown accent: {accent}"))
}

pub fn palette(accent: &str, mode: &str) -> Result<AccentPalette, String> {
    let native = hex_to_rgb(accent_hex(accent)?);
    match mode {
        "light" => {
            let fill = (
                py_round(native.0 as f64 * 0.72 + 255.0 * 0.28) as u8,
                py_round(native.1 as f64 * 0.72 + 255.0 * 0.28) as u8,
                py_round(native.2 as f64 * 0.72 + 255.0 * 0.28) as u8,
            );
            Ok(AccentPalette {
                fill,
                foreground: hex_to_rgb(LIGHT_FG),
                native,
            })
        }
        "dark" => Ok(AccentPalette {
            fill: native,
            foreground: hex_to_rgb(DARK_FG),
            native,
        }),
        _ => Err(format!("Unknown mode: {mode}")),
    }
}

pub fn readable_accent(accent: &str, mode: &str) -> Result<(u8, u8, u8), String> {
    let native = hex_to_rgb(accent_hex(accent)?);
    if mode == "light" {
        Ok((
            py_round(native.0 as f64 * 0.60) as u8,
            py_round(native.1 as f64 * 0.60) as u8,
            py_round(native.2 as f64 * 0.60) as u8,
        ))
    } else {
        Ok((
            py_round(native.0 as f64 * 0.65 + 255.0 * 0.35) as u8,
            py_round(native.1 as f64 * 0.65 + 255.0 * 0.35) as u8,
            py_round(native.2 as f64 * 0.65 + 255.0 * 0.35) as u8,
        ))
    }
}

fn mix_white(rgb: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    (
        py_round(rgb.0 as f64 + (255.0 - rgb.0 as f64) * t) as u8,
        py_round(rgb.1 as f64 + (255.0 - rgb.1 as f64) * t) as u8,
        py_round(rgb.2 as f64 + (255.0 - rgb.2 as f64) * t) as u8,
    )
}

pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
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

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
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
    (
        py_round((r + m) * 255.0).clamp(0, 255) as u8,
        py_round((g + m) * 255.0).clamp(0, 255) as u8,
        py_round((b + m) * 255.0).clamp(0, 255) as u8,
    )
}

fn is_blue(h: f64, s: f64) -> bool {
    (190.0..=250.0).contains(&h) && s >= 0.20
}

pub fn transform_blue_pixel(
    r: u8,
    g: u8,
    b: u8,
    target_hsv: (f64, f64, f64),
    mode: &str,
) -> (u8, u8, u8) {
    let (h, s, v) = rgb_to_hsv(r, g, b);
    if !is_blue(h, s) {
        return (r, g, b);
    }
    let (th, ts, tv) = target_hsv;
    let ref_rgb = if mode == "light" { REF_LIGHT } else { REF_DARK };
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

pub fn recolor_text(text: &str, target_hsv: (f64, f64, f64), mode: &str) -> String {
    // Pass 1: hex colors (#RGB, #RRGGBB, #RRGGBBAA)
    let mut pass1 = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let len = j - (i + 1);
            let next_is_hex = j < bytes.len() && bytes[j].is_ascii_hexdigit();
            if !next_is_hex && matches!(len, 3 | 6 | 8) {
                let h = &text[i + 1..j];
                let (rgb, alpha) = if len == 3 {
                    (hex_to_rgb(h), "")
                } else if len == 6 {
                    (hex_to_rgb(h), "")
                } else {
                    (hex_to_rgb(&h[0..6]), &h[6..8])
                };
                let (nr, ng, nb) = transform_blue_pixel(rgb.0, rgb.1, rgb.2, target_hsv, mode);
                pass1.push_str(&format!("#{nr:02x}{ng:02x}{nb:02x}{alpha}"));
                i = j;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        pass1.push(ch);
        i += ch.len_utf8();
    }

    // Pass 2: rgb(...) / rgba(...)
    let mut pass2 = String::with_capacity(pass1.len());
    let pb = pass1.as_bytes();
    let mut i = 0;
    while i < pb.len() {
        let matched = if pass1[i..].starts_with("rgba(") {
            Some(("rgba(", 5))
        } else if pass1[i..].starts_with("rgb(") {
            Some(("rgb(", 4))
        } else {
            None
        };
        if let Some((_prefix, plen)) = matched {
            if let Some(close_rel) = pass1[i + plen..].find(')') {
                let inner = &pass1[i + plen..i + plen + close_rel];
                let parts: Vec<&str> = inner.split(',').map(|s| s.trim()).collect();
                let parse_u8 = |s: &str| {
                    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
                        s.parse::<u8>().ok()
                    } else {
                        None
                    }
                };
                let valid_alpha = |s: &str| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                };
                if parts.len() == 3 || (parts.len() == 4 && valid_alpha(parts[3])) {
                    if let (Some(r), Some(g), Some(b)) =
                        (parse_u8(parts[0]), parse_u8(parts[1]), parse_u8(parts[2]))
                    {
                        let (nr, ng, nb) = transform_blue_pixel(r, g, b, target_hsv, mode);
                        if parts.len() == 4 {
                            pass2.push_str(&format!("rgba({nr},{ng},{nb},{})", parts[3]));
                        } else {
                            pass2.push_str(&format!("rgb({nr},{ng},{nb})"));
                        }
                        i += plen + close_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = pass1[i..].chars().next().unwrap();
        pass2.push(ch);
        i += ch.len_utf8();
    }
    pass2
}

fn recolor_png(path: &Path, target_hsv: (f64, f64, f64), mode: &str) -> Result<(), String> {
    let mut img = image::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .to_rgba8();
    for px in img.pixels_mut() {
        let (nr, ng, nb) = transform_blue_pixel(px[0], px[1], px[2], target_hsv, mode);
        px[0] = nr;
        px[1] = ng;
        px[2] = nb;
    }
    img.save(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn recolor_control_png(path: &Path, target_hsv: (f64, f64, f64), mode: &str) -> Result<(), String> {
    let mut img = image::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .to_rgba8();
    let has_blue = img.pixels().any(|px| {
        if px[3] == 0 {
            return false;
        }
        let (h, s, _) = rgb_to_hsv(px[0], px[1], px[2]);
        is_blue(h, s)
    });
    if !has_blue {
        return Ok(());
    }
    let fg = hex_to_rgb(if mode == "light" { LIGHT_FG } else { DARK_FG });
    for px in img.pixels_mut() {
        let (h, s, _) = rgb_to_hsv(px[0], px[1], px[2]);
        if is_blue(h, s) {
            let (nr, ng, nb) = transform_blue_pixel(px[0], px[1], px[2], target_hsv, mode);
            px[0] = nr;
            px[1] = ng;
            px[2] = nb;
        } else if px[0] > 240 && px[1] > 240 && px[2] > 240 && px[3] > 0 {
            px[0] = fg.0;
            px[1] = fg.1;
            px[2] = fg.2;
        }
    }
    img.save(path).map_err(|e| format!("{}: {e}", path.display()))
}

// ---------------------------------------------------------------- Minimal INI

#[derive(Debug, Clone, Default)]
struct OrderedIni {
    sections: Vec<(String, Vec<(String, String)>)>,
}

impl OrderedIni {
    fn parse(text: &str) -> Self {
        let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut cur: Option<usize> = None;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let sec = line[1..line.len() - 1].to_string();
                if let Some(pos) = sections.iter().position(|(s, _)| s == &sec) {
                    cur = Some(pos);
                } else {
                    sections.push((sec, Vec::new()));
                    cur = Some(sections.len() - 1);
                }
                continue;
            }
            if let (Some(idx), Some((k, v))) = (cur, line.split_once('=')) {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                let items = &mut sections[idx].1;
                if let Some((_, existing)) = items.iter_mut().find(|(ek, _)| ek == &key) {
                    *existing = val;
                } else {
                    items.push((key, val));
                }
            }
        }
        Self { sections }
    }

    fn has_section(&self, sec: &str) -> bool {
        self.sections.iter().any(|(s, _)| s == sec)
    }

    fn get(&self, sec: &str, key: &str) -> Option<&str> {
        self.sections
            .iter()
            .find(|(s, _)| s == sec)
            .and_then(|(_, items)| items.iter().find(|(k, _)| k == key))
            .map(|(_, v)| v.as_str())
    }

    fn set(&mut self, sec: &str, key: &str, val: impl Into<String>) {
        let val = val.into();
        if let Some((_, items)) = self.sections.iter_mut().find(|(s, _)| s == sec) {
            if let Some((_, existing)) = items.iter_mut().find(|(k, _)| k == key) {
                *existing = val;
            } else {
                items.push((key.to_string(), val));
            }
        } else {
            self.sections
                .push((sec.to_string(), vec![(key.to_string(), val)]));
        }
    }

    fn remove_option(&mut self, sec: &str, key: &str) {
        if let Some((_, items)) = self.sections.iter_mut().find(|(s, _)| s == sec) {
            items.retain(|(k, _)| k != key);
        }
    }

    fn remove_section(&mut self, sec: &str) {
        self.sections.retain(|(s, _)| s != sec);
    }

    fn write_compact(&self) -> String {
        let mut out = String::new();
        for (i, (sec, items)) in self.sections.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&format!("[{sec}]\n"));
            for (k, v) in items {
                out.push_str(&format!("{k}={v}\n"));
            }
        }
        out
    }
}

// ---------------------------------------------------------------- FS helpers

fn copy_dir_deref(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", src.display()))?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let meta = fs::metadata(&sp).map_err(|e| format!("{}: {e}", sp.display()))?;
        if meta.is_dir() {
            copy_dir_deref(&sp, &dp)?;
        } else if meta.is_file() {
            fs::copy(&sp, &dp).map_err(|e| format!("copy {} -> {}: {e}", sp.display(), dp.display()))?;
            let mut perms = fs::metadata(&dp)
                .map_err(|e| format!("{}: {e}", dp.display()))?
                .permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&dp, perms).map_err(|e| format!("{}: {e}", dp.display()))?;
        }
    }
    let mut perms = fs::metadata(dst)
        .map_err(|e| format!("{}: {e}", dst.display()))?
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(dst, perms).map_err(|e| format!("{}: {e}", dst.display()))?;
    Ok(())
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", root.display()))?;
        let p = entry.path();
        if p.is_dir() {
            collect_files(&p, out)?;
        } else if p.is_file() {
            out.push(p);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- GResource

fn gresource_list(grc: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("gresource")
        .arg("list")
        .arg(grc)
        .output()
        .map_err(|e| format!("gresource list {}: {e}", grc.display()))?;
    if !out.status.success() {
        return Err(format!(
            "gresource list {} failed: {}",
            grc.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

struct ScopedTempDir(PathBuf);

impl ScopedTempDir {
    fn new() -> Result<Self, String> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "ringo-gresource-{}-{n}",
            std::process::id()
        ));
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
        fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(Self(p))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn process_gresource(grc: &Path, target_hsv: (f64, f64, f64), mode: &str) -> Result<(), String> {
    if !grc.exists() {
        return Ok(());
    }
    let names = gresource_list(grc)?;
    let td = ScopedTempDir::new()?;
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gresources><gresource prefix=\"/\">");
    for name in &names {
        let rel = name.trim_start_matches('/');
        if rel.is_empty() || rel.split('/').any(|p| p == "..") || rel.starts_with('/') {
            return Err(format!("Unsafe gresource path: {name}"));
        }
        let out = Command::new("gresource")
            .arg("extract")
            .arg(grc)
            .arg(name)
            .output()
            .map_err(|e| format!("gresource extract {name}: {e}"))?;
        if !out.status.success() {
            return Err(format!("gresource extract {name} failed"));
        }
        let dest = td.path().join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        fs::write(&dest, &out.stdout).map_err(|e| format!("{}: {e}", dest.display()))?;
        let ext = dest.extension().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(ext, "css" | "svg" | "rc") {
            let txt = String::from_utf8_lossy(&out.stdout).into_owned();
            fs::write(&dest, recolor_text(&txt, target_hsv, mode))
                .map_err(|e| format!("{}: {e}", dest.display()))?;
        } else if ext == "png" {
            recolor_png(&dest, target_hsv, mode)?;
        }
        xml.push_str(&format!("<file alias=\"{rel}\">{rel}</file>"));
    }
    xml.push_str("</gresource></gresources>");
    let xml_path = td.path().join("resources.xml");
    fs::write(&xml_path, xml).map_err(|e| format!("{}: {e}", xml_path.display()))?;
    let st = Command::new("glib-compile-resources")
        .arg(&xml_path)
        .arg("--sourcedir")
        .arg(td.path())
        .arg("--target")
        .arg(grc)
        .status()
        .map_err(|e| format!("glib-compile-resources: {e}"))?;
    if !st.success() {
        return Err(format!("glib-compile-resources failed for {}", grc.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------- GTK

fn append_gtk3_overrides(
    css_path: &Path,
    pal: &AccentPalette,
    accent: &str,
    mode: &str,
) -> Result<(), String> {
    let fill = pal.fill;
    let fg = pal.foreground;
    let native = pal.native;
    let ra = readable_accent(accent, mode)?;
    let fh = rgb_to_hex(fill);
    let fgh = rgb_to_hex(fg);
    let rah = rgb_to_hex(ra);
    let sheen_top = if mode == "light" {
        (
            py_round(fill.0 as f64 * 0.88 + 255.0 * 0.12) as u8,
            py_round(fill.1 as f64 * 0.88 + 255.0 * 0.12) as u8,
            py_round(fill.2 as f64 * 0.88 + 255.0 * 0.12) as u8,
        )
    } else {
        fill
    };
    let sheen_bottom = if mode == "light" {
        fh.clone()
    } else {
        rgb_to_hex((
            py_round(native.0 as f64 * 0.90) as u8,
            py_round(native.1 as f64 * 0.90) as u8,
            py_round(native.2 as f64 * 0.90) as u8,
        ))
    };
    let switch_top = if mode == "light" {
        mix_white(fill, 0.08)
    } else {
        native
    };
    let (fe_a, fi_a, fr_a) = if mode == "light" {
        ("0.70", "0.35", "0.50")
    } else {
        ("0.92", "0.70", "0.18")
    };

    let block = format!(
        "\n\
@define-color theme_selected_bg_color {fh};\n\
@define-color theme_selected_fg_color {fgh};\n\
@define-color selected_bg_color {fh};\n\
@define-color selected_fg_color {fgh};\n\
@define-color accent_bg_color {fh};\n\
@define-color accent_fg_color {fgh};\n\
@define-color accent_color {rah};\n\
@define-color link_color {rah};\n\
@define-color liquid_accent {fh};\n\
@define-color liquid_selected {fh};\n\
@define-color liquid_view_selected {fh};\n\
@define-color liquid_button_checked {fh};\n\
@define-color liquid_button_flat_checked {fh};\n\
@define-color liquid_suggested_hover {fh};\n\
@define-color liquid_suggested_active {fh};\n\
@define-color liquid_accent_fg {fgh};\n\
@define-color liquid_focus_edge rgba({},{},{},{fe_a});\n\
@define-color liquid_focus_inset rgba({},{},{},{fi_a});\n\
@define-color liquid_focus_ring rgba({},{},{},{fr_a});\n\
@define-color liquid_accent_sheen_top {};\n\
@define-color liquid_accent_sheen_bottom {sheen_bottom};\n\
@define-color liquid_accent_glow rgba({},{},{},0.22);\n\
@define-color liquid_switch_on_top {};\n\
@define-color liquid_switch_on_glow rgba({},{},{},0.18);\n\
button:link:not(:visited):not(:disabled), *:link:not(:visited):not(:disabled), link:not(:visited):not(:disabled) {{ color: @link_color; }}\n\
button:link:not(:visited):not(:disabled):hover, *:link:not(:visited):not(:disabled):hover, link:not(:visited):not(:disabled):hover {{ color: @accent_color; }}\n\
button:link:not(:visited):not(:disabled):active, *:link:not(:visited):not(:disabled):active, link:not(:visited):not(:disabled):active {{ color: @accent_color; }}\n\
*:selected *:link:not(:disabled), *:selected *:link:not(:disabled):hover, *:selected *:link:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
*:selected link:not(:disabled), *:selected link:not(:disabled):hover, *:selected link:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
link:selected:not(:disabled), link:selected:not(:disabled):hover, link:selected:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
button:link:selected:not(:disabled), *:link:selected:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
\ncheck:checked, check:indeterminate, radio:checked {{ color: @liquid_accent_fg; }}\n",
        ra.0, ra.1, ra.2,
        ra.0, ra.1, ra.2,
        fill.0, fill.1, fill.2,
        rgb_to_hex(sheen_top),
        fill.0, fill.1, fill.2,
        rgb_to_hex(switch_top),
        fill.0, fill.1, fill.2,
    );
    let mut cur = fs::read_to_string(css_path).map_err(|e| format!("{}: {e}", css_path.display()))?;
    cur.push_str(&block);
    fs::write(css_path, cur).map_err(|e| format!("{}: {e}", css_path.display()))
}

fn append_gtk4_overrides(
    css_path: &Path,
    pal: &AccentPalette,
    accent: &str,
    mode: &str,
) -> Result<(), String> {
    let native = hex_to_rgb(accent_hex(accent)?);
    let ra = readable_accent(accent, mode)?;
    let nh = rgb_to_hex(native);
    let rah = rgb_to_hex(ra);
    let fh = rgb_to_hex(pal.fill);
    let fgh = rgb_to_hex(pal.foreground);
    let block = format!(
        "\n\
@define-color accent_bg_color {nh};\n\
@define-color accent_fg_color #ffffff;\n\
@define-color accent_color {rah};\n\
@define-color link_color {rah};\n\
:root {{ --accent-bg-color: @accent_bg_color; --accent-fg-color: @accent_fg_color; --accent-color: @accent_color; }}\n\
button:link:not(:visited):not(:disabled), *:link:not(:visited):not(:disabled), link:not(:visited):not(:disabled) {{ color: @link_color; }}\n\
button:link:not(:visited):not(:disabled):hover, *:link:not(:visited):not(:disabled):hover, link:not(:visited):not(:disabled):hover {{ color: @accent_color; }}\n\
button:link:not(:visited):not(:disabled):active, *:link:not(:visited):not(:disabled):active, link:not(:visited):not(:disabled):active {{ color: @accent_color; }}\n\
*:selected *:link:not(:disabled), *:selected *:link:not(:disabled):hover, *:selected *:link:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
*:selected link:not(:disabled), *:selected link:not(:disabled):hover, *:selected link:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
link:selected:not(:disabled), link:selected:not(:disabled):hover, link:selected:not(:disabled):active {{ color: @theme_selected_fg_color; }}\n\
button:link:selected:not(:disabled), *:link:selected:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
\n\
button.suggested-action:not(:disabled), button.suggested-action:not(:disabled) label, button.suggested-action:not(:disabled) image {{ color: @theme_selected_fg_color; }}\n\
button.suggested-action:not(:disabled):hover, button.suggested-action:not(:disabled):hover label, button.suggested-action:not(:disabled):hover image {{ color: @theme_selected_fg_color; }}\n\
button.suggested-action:not(:disabled):active, button.suggested-action:not(:disabled):active label, button.suggested-action:not(:disabled):active image {{ color: @theme_selected_fg_color; }}\n\
button.suggested-action:checked:not(:disabled), button.suggested-action:checked:not(:disabled) label, button.suggested-action:checked:not(:disabled) image {{ color: @theme_selected_fg_color; }}\n\
button:checked:not(.suggested-action):not(.destructive-action):not(:disabled) {{ color: @liquid_fg; }}\n\
button:checked:not(.suggested-action):not(.destructive-action):not(:disabled) label {{ color: inherit; }}\n\
\n\
row:selected:not(:disabled), row:selected:not(:disabled) label, row:selected:not(:disabled) image {{ color: @theme_selected_fg_color; }}\n\
gridview > child:selected:not(:disabled), flowbox > flowboxchild:selected:not(:disabled), listview > row:selected:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
columnview.view:selected:not(:disabled), treeview.view:selected:not(:disabled), .view:selected:not(:disabled), iconview:selected:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
entry > text > selection, textview > text selection, label > selection, spinbutton > text > selection {{ color: @theme_selected_fg_color; }}\n\
check:checked:not(:disabled), check:indeterminate:not(:disabled), radio:checked:not(:disabled), radio:indeterminate:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
popover.menu modelbutton:hover:not(:disabled), popover.menu modelbutton:focus:not(:disabled), popover.menu modelbutton:active:not(:disabled), popover.menu modelbutton:selected:not(:disabled) {{ color: @theme_selected_fg_color; }}\n\
popover.menu modelbutton:hover:not(:disabled) label, popover.menu modelbutton:hover:not(:disabled) image, popover.menu modelbutton:hover:not(:disabled) arrow {{ color: @theme_selected_fg_color; }}\n\
\n\
@define-color theme_selected_bg_color {fh};\n\
@define-color theme_selected_fg_color {fgh};\n"
    );
    let mut cur = fs::read_to_string(css_path).map_err(|e| format!("{}: {e}", css_path.display()))?;
    cur.push_str(&block);
    fs::write(css_path, cur).map_err(|e| format!("{}: {e}", css_path.display()))
}

fn replace_gtk2_color_prop(txt: &str, key: &str, hex: &str) -> String {
    let mut out = String::with_capacity(txt.len());
    for line in txt.split_inclusive('\n') {
        if let Some(pos) = line.find(key) {
            let after_key = &line[pos + key.len()..];
            let trimmed = after_key.trim_start();
            if let Some(after_colon) = trimmed.strip_prefix(':') {
                let after_ws = after_colon.trim_start();
                if let Some(after_hash) = after_ws.strip_prefix('#') {
                    let hex_len = after_hash
                        .bytes()
                        .take_while(|b| b.is_ascii_hexdigit())
                        .count();
                    if hex_len > 0 {
                        let hash_abs = line.len() - after_hash.len() - 1;
                        out.push_str(&line[..hash_abs]);
                        out.push_str(hex);
                        out.push_str(&line[hash_abs + 1 + hex_len..]);
                        continue;
                    }
                }
            }
        }
        out.push_str(line);
    }
    out
}

pub fn gen_gtk(
    gtk_themes: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
    target_hsv: (f64, f64, f64),
) -> Result<String, String> {
    let base = if mode == "light" {
        "Ringo-Light"
    } else {
        "Ringo-Dark"
    };
    let variant = format!(
        "Ringo-{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let src = gtk_themes.join(base);
    if !src.exists() {
        return Err(format!("Required GTK source missing: {}", src.display()));
    }
    for req in [
        "gtk-3.0/gtk.css",
        "gtk-3.0/gtk.gresource",
        "gtk-4.0/gtk.css",
        "gtk-4.0/gtk.gresource",
    ] {
        let p = src.join(req);
        if !p.exists() {
            return Err(format!("Required GTK file missing: {}", p.display()));
        }
    }
    for ver in ["gtk-3.0", "gtk-4.0"] {
        let resource = src.join(ver).join("gtk.gresource");
        let entries = gresource_list(&resource)?;
        if !entries.iter().any(|e| e == "/org/gnome/theme/gtk.css") {
            return Err(format!(
                "Required entry '/org/gnome/theme/gtk.css' missing in {}",
                resource.display()
            ));
        }
    }
    let gtk2_src = src.join("gtk-2.0");
    if gtk2_src.exists() && !gtk2_src.join("gtkrc").exists() {
        return Err(format!(
            "GTK2 directory exists but missing gtkrc: {}",
            gtk2_src.join("gtkrc").display()
        ));
    }

    let dst = out_root.join("themes").join(&variant);
    if dst.exists() {
        fs::remove_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    copy_dir_deref(&src, &dst)?;

    let mut files = Vec::new();
    collect_files(&dst, &mut files)?;
    for p in &files {
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(ext, "css" | "svg" | "rc" | "gtkrc") {
            let txt = String::from_utf8_lossy(
                &fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?,
            )
            .into_owned();
            fs::write(p, recolor_text(&txt, target_hsv, mode))
                .map_err(|e| format!("{}: {e}", p.display()))?;
        } else if ext == "png" {
            let lower = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if lower.contains("check") || lower.contains("radio") {
                recolor_control_png(p, target_hsv, mode)?;
            } else {
                recolor_png(p, target_hsv, mode)?;
            }
        }
    }
    for p in &files {
        if p.extension().and_then(|s| s.to_str()) == Some("gresource") {
            process_gresource(p, target_hsv, mode)?;
        }
    }

    let idx = dst.join("index.theme");
    if idx.exists() {
        let mut ini = OrderedIni::parse(
            &fs::read_to_string(&idx).map_err(|e| format!("{}: {e}", idx.display()))?,
        );
        if ini.has_section("Desktop Entry") {
            ini.set("Desktop Entry", "Name", &variant);
        }
        if ini.has_section("X-GNOME-Metatheme") {
            ini.set("X-GNOME-Metatheme", "GtkTheme", &variant);
        }
        fs::write(&idx, ini.write_compact()).map_err(|e| format!("{}: {e}", idx.display()))?;
    }

    let gtk3_css = dst.join("gtk-3.0/gtk.css");
    if gtk3_css.exists() {
        append_gtk3_overrides(&gtk3_css, pal, accent, mode)?;
    }
    let gtk4_css = dst.join("gtk-4.0/gtk.css");
    if gtk4_css.exists() {
        append_gtk4_overrides(&gtk4_css, pal, accent, mode)?;
    }
    for ver in ["gtk-3.0", "gtk-4.0"] {
        let css = dst.join(ver).join("gtk.css");
        if css.exists() {
            fs::copy(&css, dst.join(ver).join("gtk-dark.css"))
                .map_err(|e| format!("{}: {e}", css.display()))?;
        }
    }

    let gtk2rc = dst.join("gtk-2.0/gtkrc");
    if gtk2rc.exists() {
        let ra = readable_accent(accent, mode)?;
        let txt = String::from_utf8_lossy(
            &fs::read(&gtk2rc).map_err(|e| format!("{}: {e}", gtk2rc.display()))?,
        )
        .into_owned();
        let txt = replace_gtk2_color_prop(&txt, "selected_bg_color", &rgb_to_hex(pal.fill));
        let txt = replace_gtk2_color_prop(&txt, "selected_fg_color", &rgb_to_hex(pal.foreground));
        let txt = replace_gtk2_color_prop(&txt, "link_color", &rgb_to_hex(ra));
        fs::write(&gtk2rc, txt).map_err(|e| format!("{}: {e}", gtk2rc.display()))?;
    }

    Ok(variant)
}

// ---------------------------------------------------------------- Kvantum

fn is_hex_blue(val: &str) -> bool {
    let s = val.trim();
    if let Some(rest) = s.strip_prefix('#') {
        let len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if (3..=8).contains(&len) {
            let rgb = hex_to_rgb(&rest[..len]);
            let (h, sat, _) = rgb_to_hsv(rgb.0, rgb.1, rgb.2);
            return is_blue(h, sat);
        }
    }
    false
}

fn is_hex_white(val: &str) -> bool {
    let s = val.trim();
    if let Some(rest) = s.strip_prefix('#') {
        let len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if (3..=8).contains(&len) {
            let rgb = hex_to_rgb(&rest[..len]);
            return rgb.0 > 240 && rgb.1 > 240 && rgb.2 > 240;
        }
    }
    false
}

fn style_prop(style: &str, prop: &str) -> Option<String> {
    for part in style.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            if k.trim() == prop {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn paint_is_blue(val: &str, root: &XmlElem, seen: &mut BTreeSet<String>) -> bool {
    let v = val.trim();
    if v.is_empty() || v == "none" {
        return false;
    }
    if is_hex_blue(v) {
        return true;
    }
    if let Some(rest) = v.strip_prefix("url(#") {
        if let Some(end) = rest.find(')') {
            let id = &rest[..end];
            if !seen.insert(id.to_string()) {
                return false;
            }
            if let Some(def) = root.find_by_id(id) {
                fn check_stops(e: &XmlElem, root: &XmlElem, seen: &mut BTreeSet<String>) -> bool {
                    if let Some(sc) = e.attr("stop-color") {
                        if paint_is_blue(sc, root, seen) {
                            return true;
                        }
                    }
                    if let Some(st) = e.attr("style") {
                        if let Some(sc) = style_prop(st, "stop-color") {
                            if paint_is_blue(&sc, root, seen) {
                                return true;
                            }
                        }
                    }
                    e.child_elems().any(|c| check_stops(c, root, seen))
                }
                return check_stops(def, root, seen);
            }
        }
    }
    false
}

fn elem_has_blue_fill(elem: &XmlElem, root: &XmlElem) -> bool {
    let mut seen = BTreeSet::new();
    for attr in ["fill", "stroke"] {
        if let Some(v) = elem.attr(attr) {
            if paint_is_blue(v, root, &mut seen) {
                return true;
            }
        }
    }
    if let Some(st) = elem.attr("style") {
        for prop in ["fill", "stroke"] {
            if let Some(v) = style_prop(st, prop) {
                if paint_is_blue(&v, root, &mut seen) {
                    return true;
                }
            }
        }
    }
    elem.child_elems().any(|c| elem_has_blue_fill(c, root))
}

fn fix_white_in_style(style: &str, fg_hex: &str) -> String {
    let mut parts = Vec::new();
    for part in style.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            let kt = k.trim();
            if (kt == "fill" || kt == "stroke") && is_hex_white(v) {
                parts.push(format!("{kt}:{fg_hex}"));
                continue;
            }
        }
        parts.push(part.to_string());
    }
    parts.join(";")
}

fn fix_white_in_elem(elem: &mut XmlElem, fg_hex: &str) {
    for attr in ["fill", "stroke"] {
        if elem.attr(attr).is_some_and(is_hex_white) {
            elem.set_attr(attr, fg_hex);
        }
    }
    if let Some(style) = elem.attr("style").map(|s| s.to_string()) {
        let next = fix_white_in_style(&style, fg_hex);
        if next != style {
            elem.set_attr("style", next);
        }
    }
    for c in elem.child_elems_mut() {
        fix_white_in_elem(c, fg_hex);
    }
}

fn kv_svg_glyph_fix(svg_text: &str, mode: &str) -> String {
    if mode != "light" {
        return svg_text.to_string();
    }
    let Ok(mut root) = parse_str(svg_text) else {
        return svg_text.to_string();
    };
    let snapshot = root.clone();
    let target_ids = ["checkbox-checked", "checkbox-tristate", "radio-checked"];
    let toggled_ids = [
        "arrow-toggled",
        "tarrow-toggled",
        "tree-toggled",
        "carrow-toggled",
    ];
    fn walk(elem: &mut XmlElem, root_snap: &XmlElem, target_ids: &[&str], toggled_ids: &[&str]) {
        if let Some(eid) = elem.attr("id").map(|s| s.to_string()) {
            if target_ids.iter().any(|t| eid.starts_with(t)) {
                if let Some(snap_elem) = root_snap.find_by_id(&eid) {
                    if elem_has_blue_fill(snap_elem, root_snap) {
                        fix_white_in_elem(elem, LIGHT_FG);
                    }
                }
            } else if toggled_ids.iter().any(|t| eid.starts_with(t)) {
                fix_white_in_elem(elem, LIGHT_FG);
            }
        }
        for c in elem.child_elems_mut() {
            walk(c, root_snap, target_ids, toggled_ids);
        }
    }
    walk(&mut root, &snapshot, &target_ids, &toggled_ids);
    root.serialize(true, None)
}

fn gen_kvantum(
    kvantum_dir: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
    target_hsv: (f64, f64, f64),
) -> Result<String, String> {
    let base = if mode == "light" {
        "RingoLight"
    } else {
        "RingoDark"
    };
    let variant = format!(
        "RingoAccent{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let src = kvantum_dir.join(base);
    for ext in [".svg", ".kvconfig"] {
        let p = src.join(format!("{base}{ext}"));
        if !p.exists() {
            return Err(format!("Required Kvantum file missing: {}", p.display()));
        }
    }
    let dst = out_root.join("Kvantum").join(&variant);
    if dst.exists() {
        fs::remove_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    fs::create_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let ra = readable_accent(accent, mode)?;
    let fill_hex = rgb_to_hex(pal.fill);
    let fg_hex = rgb_to_hex(pal.foreground);
    let ra_hex = rgb_to_hex(ra);

    for ext in [".svg", ".kvconfig"] {
        let sf = src.join(format!("{base}{ext}"));
        let mut txt =
            String::from_utf8_lossy(&fs::read(&sf).map_err(|e| format!("{}: {e}", sf.display()))?)
                .into_owned();
        if ext == ".svg" {
            txt = kv_svg_glyph_fix(&txt, mode);
        }
        txt = recolor_text(&txt, target_hsv, mode);
        if ext == ".kvconfig" {
            let mut ini = OrderedIni::parse(&txt);
            ini.set("GeneralColors", "highlight.color", &fill_hex);
            ini.set("GeneralColors", "inactive.highlight.color", &fill_hex);
            ini.set("GeneralColors", "highlight.text.color", &fg_hex);
            ini.set("GeneralColors", "inactive.highlight.text.color", &fg_hex);
            ini.set("GeneralColors", "progress.indicator.text.color", &fg_hex);
            ini.set("GeneralColors", "link.color", &ra_hex);
            ini.set("PanelButtonCommand", "text.toggle.color", &fg_hex);
            ini.set("Progressbar", "text.press.color", &fg_hex);
            ini.set("Progressbar", "text.toggle.color", &fg_hex);
            ini.set("MenuBarItem", "text.focus.color", &fg_hex);
            ini.set("MenuItem", "text.focus.color", &fg_hex);
            ini.set("MenuItem", "highlight.text.color", &fg_hex);
            txt = ini.write_compact();
        }
        fs::write(dst.join(format!("{variant}{ext}")), txt)
            .map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    Ok(variant)
}

// ---------------------------------------------------------------- KDE

fn gen_kde(
    kde_file: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
) -> Result<String, String> {
    let variant = format!(
        "RingoAccent{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let ra = readable_accent(accent, mode)?;
    let fill_s = format!("{},{},{}", pal.fill.0, pal.fill.1, pal.fill.2);
    let fg_s = format!("{},{},{}", pal.foreground.0, pal.foreground.1, pal.foreground.2);
    let ra_s = format!("{},{},{}", ra.0, ra.1, ra.2);
    let raw = fs::read_to_string(kde_file).map_err(|e| format!("{}: {e}", kde_file.display()))?;
    let mut ini = OrderedIni::parse(&raw);
    if ini.has_section("General") {
        ini.set("General", "ColorScheme", &variant);
        ini.set("General", "Name", &variant);
    }
    for (sec, items) in &mut ini.sections {
        if !sec.starts_with("Colors:") {
            continue;
        }
        let sl = sec.to_ascii_lowercase();
        if sl.contains("selection") && sl.contains("inactive") {
            continue;
        }
        for (k, v) in items.iter_mut() {
            let kl = k.to_ascii_lowercase();
            if sl.contains("selection") {
                if matches!(
                    kl.as_str(),
                    "foregroundnegative"
                        | "foregroundpositive"
                        | "foregroundneutral"
                        | "foregroundvisited"
                ) {
                    continue;
                } else if matches!(
                    kl.as_str(),
                    "backgroundnormal"
                        | "backgroundalternate"
                        | "decorationfocus"
                        | "decorationhover"
                ) {
                    *v = fill_s.clone();
                } else if matches!(
                    kl.as_str(),
                    "foregroundnormal"
                        | "foregroundinactive"
                        | "foregroundactive"
                        | "foregroundlink"
                ) {
                    *v = fg_s.clone();
                }
            } else if matches!(kl.as_str(), "decorationfocus" | "decorationhover") {
                *v = fill_s.clone();
            } else if matches!(kl.as_str(), "foregroundactive" | "foregroundlink") {
                *v = ra_s.clone();
            }
        }
    }
    let dst = out_root.join("color-schemes");
    fs::create_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    fs::write(dst.join(format!("{variant}.colors")), ini.write_compact())
        .map_err(|e| format!("{}: {e}", dst.display()))?;
    Ok(variant)
}

// ---------------------------------------------------------------- Qt5ct/Qt6ct

fn parse_kde_rgb(val: &str) -> Option<(u8, u8, u8)> {
    let mut parts = val.trim().split(',');
    let r = parts.next()?.trim().parse::<u8>().ok()?;
    let g = parts.next()?.trim().parse::<u8>().ok()?;
    let b = parts.next()?.trim().parse::<u8>().ok()?;
    Some((r, g, b))
}

fn gen_qtct(
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
    kde_file: &Path,
) -> Result<String, String> {
    let variant = format!(
        "RingoAccent{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let ra = readable_accent(accent, mode)?;
    let blend = |c: (u8, u8, u8), bg: (u8, u8, u8), t: f64| -> (u8, u8, u8) {
        (
            (c.0 as f64 * (1.0 - t) + bg.0 as f64 * t) as u8,
            (c.1 as f64 * (1.0 - t) + bg.1 as f64 * t) as u8,
            (c.2 as f64 * (1.0 - t) + bg.2 as f64 * t) as u8,
        )
    };
    let lighten = |c: (u8, u8, u8), t: f64| -> (u8, u8, u8) {
        (
            (c.0 as f64 + (255.0 - c.0 as f64) * t).min(255.0) as u8,
            (c.1 as f64 + (255.0 - c.1 as f64) * t).min(255.0) as u8,
            (c.2 as f64 + (255.0 - c.2 as f64) * t).min(255.0) as u8,
        )
    };
    let darken = |c: (u8, u8, u8), t: f64| -> (u8, u8, u8) {
        (
            (c.0 as f64 * (1.0 - t)).max(0.0) as u8,
            (c.1 as f64 * (1.0 - t)).max(0.0) as u8,
            (c.2 as f64 * (1.0 - t)).max(0.0) as u8,
        )
    };

    let kcp = fs::read_to_string(kde_file)
        .ok()
        .map(|s| OrderedIni::parse(&s))
        .unwrap_or_default();
    let kde_get = |sec: &str, key: &str, fb: (u8, u8, u8)| {
        kcp.get(sec, key).and_then(parse_kde_rgb).unwrap_or(fb)
    };

    let win_bg = kde_get(
        "Colors:Window",
        "BackgroundNormal",
        if mode == "light" { (255, 255, 255) } else { (28, 28, 30) },
    );
    let win_fg = kde_get(
        "Colors:Window",
        "ForegroundNormal",
        if mode == "light" { (0, 0, 0) } else { (255, 255, 255) },
    );
    let btn_bg = kde_get("Colors:Button", "BackgroundNormal", win_bg);
    let btn_fg = kde_get("Colors:Button", "ForegroundNormal", win_fg);
    let view_bg = kde_get("Colors:View", "BackgroundNormal", win_bg);
    let view_fg = kde_get("Colors:View", "ForegroundNormal", win_fg);
    let view_alt = kde_get("Colors:View", "BackgroundAlternate", view_bg);
    let view_ph = kde_get(
        "Colors:View",
        "ForegroundInactive",
        blend(view_fg, view_bg, 0.5),
    );
    let tip_bg = kde_get(
        "Colors:Tooltip",
        "BackgroundNormal",
        if mode == "light" { (242, 242, 242) } else { (50, 50, 50) },
    );
    let tip_fg = kde_get("Colors:Tooltip", "ForegroundNormal", win_fg);
    let view_visited = kde_get("Colors:View", "ForegroundVisited", ra);
    let light_c = lighten(win_bg, 0.10);
    let midlight_c = lighten(win_bg, 0.05);
    let dark_c = darken(win_bg, 0.18);
    let mid_c = darken(win_bg, 0.10);
    let shadow_c = darken(win_bg, 0.30);

    let build_arr = |extra_accent: bool, active: bool| -> String {
        let mut roles: Vec<&str> = QT5_ROLES.to_vec();
        if extra_accent {
            roles.push("Accent");
        }
        roles
            .iter()
            .map(|&role| {
                let mut c = match role {
                    "Highlight" | "Accent" => pal.fill,
                    "HighlightedText" => pal.foreground,
                    "Link" => ra,
                    "LinkVisited" => view_visited,
                    "WindowText" | "BrightText" => win_fg,
                    "Text" => view_fg,
                    "ButtonText" => btn_fg,
                    "Base" => view_bg,
                    "AlternateBase" => view_alt,
                    "Window" => win_bg,
                    "Button" => btn_bg,
                    "ToolTipBase" => tip_bg,
                    "ToolTipText" => tip_fg,
                    "PlaceholderText" => view_ph,
                    "Light" => light_c,
                    "Midlight" => midlight_c,
                    "Dark" => dark_c,
                    "Mid" => mid_c,
                    "Shadow" => shadow_c,
                    _ => win_fg,
                };
                if !active
                    && matches!(
                        role,
                        "WindowText" | "Text" | "ButtonText" | "BrightText" | "PlaceholderText"
                    )
                {
                    c = blend(c, win_bg, 0.45);
                }
                format!("#ff{:02x}{:02x}{:02x}", c.0, c.1, c.2)
            })
            .collect::<Vec<_>>()
            .join(",")
    };

    for (ver, has_accent) in [("qt5ct", false), ("qt6ct", true)] {
        let d = out_root.join(ver);
        fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        let mut ini = OrderedIni::default();
        ini.set("ColorScheme", "active_colors", build_arr(has_accent, true));
        ini.set("ColorScheme", "inactive_colors", build_arr(has_accent, false));
        ini.set("ColorScheme", "disabled_colors", build_arr(has_accent, false));
        fs::write(d.join(format!("{variant}.conf")), ini.write_compact())
            .map_err(|e| format!("{}: {e}", d.display()))?;
    }
    Ok(variant)
}

// ---------------------------------------------------------------- fcitx5

fn replace_first_attr(text: &str, attr_name: &str, new_val: &str, only_hex: bool) -> String {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(rel) = text[i..].find(attr_name) {
        let pos = i + rel;
        let after_name = &text[pos + attr_name.len()..];
        let ws_len = after_name.len() - after_name.trim_start().len();
        if let Some(after_eq) = after_name[ws_len..].strip_prefix('=') {
            let ws2 = after_eq.len() - after_eq.trim_start().len();
            if let Some(after_q) = after_eq[ws2..].strip_prefix('"') {
                if let Some(q_end) = after_q.find('"') {
                    let cur = &after_q[..q_end];
                    let ok = if only_hex {
                        cur.starts_with('#')
                            && cur.len() > 1
                            && cur[1..].bytes().all(|b| b.is_ascii_hexdigit())
                    } else {
                        !cur.is_empty() && cur.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    };
                    if ok {
                        let abs_start = text.len() - after_q.len();
                        return format!(
                            "{}{new_val}{}",
                            &text[..abs_start],
                            &text[abs_start + q_end..]
                        );
                    }
                }
            }
        }
        i = pos + attr_name.len() + (bytes.len() - bytes.len());
    }
    text.to_string()
}

fn gen_fcitx(
    src_dir: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
) -> Result<String, String> {
    let variant = format!(
        "RingoAccent{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let fill_hex = rgb_to_hex(pal.fill);
    let fg_hex = rgb_to_hex(pal.foreground);
    for rf in [
        "theme.conf",
        "highlight.svg",
        "prev.svg",
        "next.svg",
        "panel.svg",
    ] {
        let p = src_dir.join(rf);
        if !p.exists() {
            return Err(format!("Required fcitx source missing: {}", p.display()));
        }
    }
    let dst = out_root.join("fcitx5/themes").join(&variant);
    if dst.exists() {
        fs::remove_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    copy_dir_deref(src_dir, &dst)?;

    let conf = dst.join("theme.conf");
    let mut ini = OrderedIni::parse(
        &fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?,
    );
    if ini.has_section("Metadata") {
        ini.set("Metadata", "Name", &variant);
    }
    if ini.has_section("InputPanel") {
        ini.set("InputPanel", "HighlightBackgroundColor", &fill_hex);
        for k in [
            "HighlightCandidateColor",
            "HighlightColor",
            "HighlightCandidateLabelColor",
            "HighlightCandidateCommentColor",
        ] {
            if ini.get("InputPanel", k).is_some() {
                ini.set("InputPanel", k, &fg_hex);
            }
        }
    }
    if ini.get("Menu", "HighlightCandidateColor").is_some() {
        ini.set("Menu", "HighlightCandidateColor", &fg_hex);
    }
    ini.remove_section("AccentColorField");
    fs::write(&conf, ini.write_compact()).map_err(|e| format!("{}: {e}", conf.display()))?;

    let hl = dst.join("highlight.svg");
    let hl_txt = fs::read_to_string(&hl).map_err(|e| format!("{}: {e}", hl.display()))?;
    let hl_txt = replace_first_attr(&hl_txt, "fill", &fill_hex, true);
    let hl_txt = replace_first_attr(&hl_txt, "fill-opacity", "1", false);
    fs::write(&hl, hl_txt).map_err(|e| format!("{}: {e}", hl.display()))?;

    for (svg_name, png_name, size) in [
        ("highlight.svg", "highlight.png", Some((40, 40))),
        ("prev.svg", "prev.png", Some((24, 24))),
        ("next.svg", "next.png", Some((24, 24))),
        ("panel.svg", "panel.png", None),
    ] {
        let mut cmd = Command::new("rsvg-convert");
        if let Some((w, h)) = size {
            cmd.args(["-w", &w.to_string(), "-h", &h.to_string()]);
        }
        cmd.arg(dst.join(svg_name))
            .arg("-o")
            .arg(dst.join(png_name));
        let st = cmd.status().map_err(|e| format!("rsvg-convert: {e}"))?;
        if !st.success() {
            return Err(format!("rsvg-convert failed for {svg_name}"));
        }
    }

    for (_sec, items) in &ini.sections {
        for (k, v) in items {
            let kl = k.to_ascii_lowercase();
            if (kl.starts_with("image") || kl.ends_with(".png"))
                && !v.is_empty()
                && !dst.join(v).exists()
            {
                return Err(format!("Fcitx conf references missing image: {v}"));
            }
        }
    }
    Ok(variant)
}

// ---------------------------------------------------------------- Folder icons

fn replace_folder_blues(text: &str, repls: &[(&str, String); 4]) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' && i + 7 <= bytes.len() {
            let next_hex = i + 7 < bytes.len() && bytes[i + 7].is_ascii_hexdigit();
            if !next_hex {
                let candidate = text[i..i + 7].to_ascii_lowercase();
                if let Some((_, rep)) = repls.iter().find(|(k, _)| *k == candidate) {
                    out.push_str(rep);
                    changed = true;
                    i += 7;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, changed)
}

fn contains_folder_blue(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' && i + 7 <= bytes.len() {
            let next_hex = i + 7 < bytes.len() && bytes[i + 7].is_ascii_hexdigit();
            if !next_hex {
                let cand = text[i..i + 7].to_ascii_lowercase();
                if matches!(cand.as_str(), "#60c0f0" | "#83d4fb" | "#008ea2" | "#46a2d7") {
                    return true;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

fn gen_icons(
    src_root: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
    pal: &AccentPalette,
) -> Result<String, String> {
    let base_name = if mode == "light" {
        "WhiteSur"
    } else {
        "WhiteSur-dark"
    };
    let src_root_abs = fs::canonicalize(src_root)
        .map_err(|e| format!("{}: {e}", src_root.display()))?;
    let base = src_root_abs.join(base_name);
    if !base.join("index.theme").exists() || !base.join("places/scalable/folder.svg").exists() {
        return Err("Missing required source files".to_string());
    }
    let name = format!(
        "Ringo-{}-{accent}",
        if mode == "light" { "Light" } else { "Dark" }
    );
    let out_dir = out_root.join("icons").join(&name);
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    }
    fs::create_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;

    let f = pal.fill;
    let repls: [(&str, String); 4] = [
        ("#60c0f0", rgb_to_hex(f)),
        (
            "#83d4fb",
            rgb_to_hex((
                py_round(f.0 as f64 * 0.78 + 255.0 * 0.22) as u8,
                py_round(f.1 as f64 * 0.78 + 255.0 * 0.22) as u8,
                py_round(f.2 as f64 * 0.78 + 255.0 * 0.22) as u8,
            )),
        ),
        (
            "#008ea2",
            rgb_to_hex((
                py_round(f.0 as f64 * 0.64) as u8,
                py_round(f.1 as f64 * 0.64) as u8,
                py_round(f.2 as f64 * 0.64) as u8,
            )),
        ),
        (
            "#46a2d7",
            rgb_to_hex((
                py_round(f.0 as f64 * 0.88) as u8,
                py_round(f.1 as f64 * 0.88) as u8,
                py_round(f.2 as f64 * 0.88) as u8,
            )),
        ),
    ];

    let scalable_dir = base.join("places/scalable");
    let mut selected_files = BTreeSet::new();
    for entry in fs::read_dir(&scalable_dir).map_err(|e| format!("{}: {e}", scalable_dir.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", scalable_dir.display()))?;
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("svg") {
            continue;
        }
        let resolved = fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if !resolved.starts_with(&src_root_abs) {
            return Err(format!("Path traversal detected: {}", p.display()));
        }
        let txt = fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if contains_folder_blue(&txt) {
            selected_files.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    if !selected_files.contains("folder.svg") {
        return Err("folder.svg must be selected".to_string());
    }

    let rel_dirs = [
        "places/16",
        "places/22",
        "places/24",
        "places/scalable",
        "places@2x/16",
        "places@2x/22",
        "places@2x/24",
        "places@2x/scalable",
        "actions/16",
        "actions/22",
        "actions/24",
        "actions/32",
        "actions@2x/16",
        "actions@2x/22",
        "actions@2x/24",
        "actions@2x/32",
    ];
    let mut created_rels = Vec::new();
    for rel in rel_dirs {
        let src_rel = base.join(rel);
        let out_rel = out_dir.join(rel);
        let mut wrote = false;
        for filename in &selected_files {
            let src_file = src_rel.join(filename);
            if !src_file.exists() {
                continue;
            }
            let resolved =
                fs::canonicalize(&src_file).map_err(|e| format!("{}: {e}", src_file.display()))?;
            if !resolved.starts_with(&src_root_abs) {
                return Err(format!("Path traversal detected: {}", src_file.display()));
            }
            let out_file = out_rel.join(filename);
            if let Some(parent) = out_file.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            if rel.ends_with("/scalable") {
                let txt =
                    fs::read_to_string(&src_file).map_err(|e| format!("{}: {e}", src_file.display()))?;
                let (new_txt, _) = replace_folder_blues(&txt, &repls);
                fs::write(&out_file, new_txt)
                    .map_err(|e| format!("{}: {e}", out_file.display()))?;
            } else {
                fs::copy(&src_file, &out_file)
                    .map_err(|e| format!("{}: {e}", out_file.display()))?;
            }
            wrote = true;
        }
        if wrote {
            created_rels.push(rel);
        }
    }

    let idx_path = base.join("index.theme");
    let mut ini = OrderedIni::parse(
        &fs::read_to_string(&idx_path).map_err(|e| format!("{}: {e}", idx_path.display()))?,
    );
    if !ini.has_section("Icon Theme") {
        return Err("Missing Icon Theme section".to_string());
    }
    ini.set("Icon Theme", "Name", &name);
    let tahoe = if mode == "light" {
        "Ringo-Icons-Base-Light"
    } else {
        "Ringo-Icons-Base-Dark"
    };
    ini.set("Icon Theme", "Inherits", format!("{tahoe},{base_name}"));
    let created_set: BTreeSet<&str> = created_rels.iter().copied().collect();
    let filter_list = |s: &str| {
        s.split(',')
            .map(|x| x.trim())
            .filter(|x| !x.is_empty() && created_set.contains(*x))
            .collect::<Vec<_>>()
            .join(",")
    };
    let orig_d = ini.get("Icon Theme", "Directories").unwrap_or("").to_string();
    let orig_sd = ini
        .get("Icon Theme", "ScaledDirectories")
        .unwrap_or("")
        .to_string();
    ini.set("Icon Theme", "Directories", filter_list(&orig_d));
    ini.set("Icon Theme", "ScaledDirectories", filter_list(&orig_sd));
    ini.sections
        .retain(|(s, _)| s == "Icon Theme" || created_set.contains(s.as_str()));
    for rel in &created_rels {
        if !ini.has_section(rel) {
            return Err(format!("Missing section for {rel}"));
        }
    }
    fs::write(out_dir.join("index.theme"), ini.write_compact())
        .map_err(|e| format!("{}: {e}", out_dir.display()))?;
    Ok(name)
}

fn write_marker(d: &Path, accent: &str, mode: &str) -> Result<(), String> {
    let p = d.join(".ringo-accent");
    fs::write(
        &p,
        format!("owner=ringo-accent\nversion=1\naccent={accent}\nmode={mode}\n"),
    )
    .map_err(|e| format!("{}: {e}", p.display()))
}

pub fn run_accent_assets_gtk(
    gtk_themes: &Path,
    out_root: &Path,
    accent: &str,
    mode: &str,
) -> Result<String, String> {
    let pal = palette(accent, mode)?;
    let target_hsv = rgb_to_hsv(pal.fill.0, pal.fill.1, pal.fill.2);
    gen_gtk(gtk_themes, out_root, accent, mode, &pal, target_hsv)
}

pub fn run_accent_assets(args: &AccentArgs) -> Result<(), String> {
    for p in [&args.kde_light, &args.kde_dark] {
        if !p.exists() {
            return Err(format!("Required KDE source missing: {}", p.display()));
        }
    }
    for p in [&args.fcitx_light, &args.fcitx_dark] {
        if !p.exists() {
            return Err(format!("Required fcitx source dir missing: {}", p.display()));
        }
    }
    fs::create_dir_all(&args.output).map_err(|e| format!("{}: {e}", args.output.display()))?;

    let mut accents_map: BTreeMap<String, Value> = BTreeMap::new();
    for &(accent, _) in ACCENTS {
        let mut mode_obj = Map::new();
        for &mode in MODES {
            let pal = palette(accent, mode)?;
            let target_hsv = rgb_to_hsv(pal.fill.0, pal.fill.1, pal.fill.2);
            let kde_src = if mode == "light" {
                &args.kde_light
            } else {
                &args.kde_dark
            };
            let fcitx_src = if mode == "light" {
                &args.fcitx_light
            } else {
                &args.fcitx_dark
            };

            let gtk_v = gen_gtk(&args.gtk_themes, &args.output, accent, mode, &pal, target_hsv)?;
            let kv_v = gen_kvantum(&args.kvantum, &args.output, accent, mode, &pal, target_hsv)?;
            let kde_v = gen_kde(kde_src, &args.output, accent, mode, &pal)?;
            let qt_v = gen_qtct(&args.output, accent, mode, &pal, kde_src)?;
            let fcitx_v = gen_fcitx(fcitx_src, &args.output, accent, mode, &pal)?;
            let icon = gen_icons(&args.icons, &args.output, accent, mode, &pal)?;

            let entry = json!({
                "gtk-theme": gtk_v,
                "icon-theme": icon,
                "kvantum": kv_v,
                "fcitx": fcitx_v,
                "kde-colors": kde_v,
                "kdenlive-colors": kde_v,
                "background": rgb_to_hex(pal.fill),
                "foreground": rgb_to_hex(pal.foreground),
                "gtk-source": format!("themes/{gtk_v}"),
                "icon-source": format!("icons/{icon}"),
                "kvantum-source": format!("Kvantum/{kv_v}"),
                "fcitx-source": format!("fcitx5/themes/{fcitx_v}"),
                "kde-source": format!("color-schemes/{kde_v}.colors"),
                "qt5ct-source": format!("qt5ct/{qt_v}.conf"),
                "qt6ct-source": format!("qt6ct/{qt_v}.conf"),
            });
            mode_obj.insert(mode.to_string(), entry);
            for d in [
                args.output.join("themes").join(&gtk_v),
                args.output.join("Kvantum").join(&kv_v),
                args.output.join("fcitx5/themes").join(&fcitx_v),
                args.output.join("icons").join(&icon),
            ] {
                if d.exists() {
                    write_marker(&d, accent, mode)?;
                }
            }
        }
        accents_map.insert(accent.to_string(), Value::Object(mode_obj));
    }

    let mut manifest = Map::new();
    manifest.insert("version".to_string(), json!(1));
    let mut am = Map::new();
    for (k, v) in accents_map {
        am.insert(k, v);
    }
    manifest.insert("accents".to_string(), Value::Object(am));
    let manifest_path = args.output.join("manifest.json");
    let text = serde_json::to_string_pretty(&Value::Object(manifest))
        .map_err(|e| format!("serialize manifest: {e}"))?;
    fs::write(&manifest_path, format!("{text}\n"))
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    println!("Generated 18 variants in {}", args.output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_and_recolor_match_python_contract() {
        let lp = palette("purple", "light").unwrap();
        assert_eq!(lp.foreground, (28, 28, 30));
        let dp = palette("blue", "dark").unwrap();
        assert_eq!(dp.fill, (0x35, 0x84, 0xe4));
        assert_eq!(dp.foreground, (255, 255, 255));

        let thsv = rgb_to_hsv(lp.fill.0, lp.fill.1, lp.fill.2);
        let css = "label.separator { color: #242424; } .err { color: #ed5f5d; } .d { color: rgba(36, 36, 36, 0.45); } .a { color: #0860f2; }";
        let out = recolor_text(css, thsv, "light");
        assert!(out.contains("#242424"));
        assert!(out.contains("#ed5f5d"));
        assert!(out.contains("rgba(36,36,36,0.45)"));
        assert!(!out.contains("#0860f2"));
    }

    #[test]
    fn folder_blue_replacement_matches_exact_hexes() {
        let repls = [
            ("#60c0f0", "#111111".to_string()),
            ("#83d4fb", "#222222".to_string()),
            ("#008ea2", "#333333".to_string()),
            ("#46a2d7", "#444444".to_string()),
        ];
        let (out, changed) = replace_folder_blues("fill:#60C0F0; stroke:#60c0f0a;", &repls);
        assert!(changed);
        assert_eq!(out, "fill:#111111; stroke:#60c0f0a;");
    }
}
