//! Wallpaper rotation, portrait-to-landscape orientation cache, and unsharp-mask enhancement.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use gdk_pixbuf::{Colorspace, Pixbuf, PixbufRotation};
use gio::prelude::*;

use crate::config::{
    WallpaperConfig, ENHANCE_AUTO_CONTRAST, ENHANCE_AUTO_SATURATION, ENHANCE_AUTO_SHARPEN,
};

const BG_SCHEMA: &str = "org.gnome.desktop.background";
const AUTO_SHARPEN_MIN: f64 = 0.2;
const AUTO_SHARPEN_MAX: f64 = 1.2;
const AUTO_CONTRAST_MIN: f64 = 1.0;
const AUTO_CONTRAST_MAX: f64 = 1.18;
const AUTO_SAT_MIN: f64 = 1.0;
const AUTO_SAT_MAX: f64 = 1.25;

#[derive(Debug, Clone)]
pub struct WallpaperItem {
    pub name: String,
    pub path: PathBuf,
    pub uri: String,
    pub current: bool,
}

#[derive(Debug, Clone, Copy)]
struct ImageStats {
    detail: f64,
    contrast_rms: f64,
    saturation: f64,
}

#[derive(Debug, Clone, Copy)]
struct EnhanceStrengths {
    sharpen: f64,
    contrast: f64,
    saturation: f64,
}

pub struct WallpaperHelper {
    bg: Option<gio::Settings>,
    cfg: WallpaperConfig,
    on_battery: bool,
    in_fullscreen: bool,
    timer_id: Option<glib::SourceId>,
    current_index: Option<usize>,
    current_path: Option<PathBuf>,
    landscape_dir: PathBuf,
    enhance_dir: PathBuf,
}

impl WallpaperHelper {
    pub fn new() -> Self {
        let schema_source = gio::SettingsSchemaSource::default();
        let bg = schema_source
            .and_then(|s| s.lookup(BG_SCHEMA, true))
            .map(|_| gio::Settings::new(BG_SCHEMA));
        let cache = glib::user_cache_dir().join("notchnux");
        Self {
            bg,
            cfg: WallpaperConfig::default(),
            on_battery: false,
            in_fullscreen: false,
            timer_id: None,
            current_index: None,
            current_path: None,
            landscape_dir: cache.join("landscape"),
            enhance_dir: cache.join("enhanced"),
        }
    }

    pub fn destroy(&mut self) {
        self.stop_timer();
        self.bg = None;
    }

    pub fn configure(&mut self, cfg: WallpaperConfig) {
        self.cfg = cfg.normalized();
    }

    pub fn sync_timer<F>(&mut self, on_tick: F)
    where
        F: Fn() + 'static,
    {
        self.stop_timer();
        if !self.should_run() {
            return;
        }
        let secs = (self.cfg.interval_sec.max(5)) as u32;
        let id = glib::timeout_add_seconds_local(secs, move || {
            on_tick();
            glib::ControlFlow::Continue
        });
        self.timer_id = Some(id);
    }

    pub fn set_pause_state<F>(&mut self, on_battery: Option<bool>, in_fullscreen: Option<bool>, on_tick: F)
    where
        F: Fn() + 'static,
    {
        let before = self.is_paused();
        if let Some(b) = on_battery {
            self.on_battery = b;
        }
        if let Some(f) = in_fullscreen {
            self.in_fullscreen = f;
        }
        if self.is_paused() != before {
            self.sync_timer(on_tick);
        }
    }

    fn is_paused(&self) -> bool {
        (self.cfg.pause_on_battery && self.on_battery)
            || (self.cfg.pause_on_fullscreen && self.in_fullscreen)
    }

    fn should_run(&self) -> bool {
        self.cfg.rotation_enabled && !self.cfg.folder.is_empty() && !self.is_paused()
    }

    pub fn stop_timer(&mut self) {
        if let Some(id) = self.timer_id.take() {
            crate::remove_source_if_present(id);
        }
    }

    pub fn get_current_path(&self) -> Option<PathBuf> {
        let bg = self.bg.as_ref()?;
        let uri = bg.string("picture-uri");
        if uri.is_empty() {
            return None;
        }
        gio::File::for_uri(&uri).path()
    }

    pub fn get_wallpapers(&mut self) -> Vec<WallpaperItem> {
        let mut list = Vec::new();
        if self.cfg.folder.is_empty() {
            return list;
        }
        let current_path = self.current_path.clone().or_else(|| self.get_current_path());
        let Ok(entries) = std::fs::read_dir(&self.cfg.folder) else {
            return list;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp" | "svg") {
                continue;
            }
            let uri = gio::File::for_path(&path).uri().to_string();
            let current = current_path.as_ref().is_some_and(|cp| cp == &path);
            list.push(WallpaperItem {
                name: name.to_string(),
                path,
                uri,
                current,
            });
        }
        list.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        self.current_index = list.iter().position(|w| w.current);
        list
    }

    pub fn preview_path_for(&self, src: &Path) -> PathBuf {
        self.landscape_copy_for(src)
    }

    fn file_mtime_secs(src: &Path) -> u64 {
        std::fs::metadata(src)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn landscape_copy_for(&self, src: &Path) -> PathBuf {
        if !self.cfg.auto_landscape {
            return src.to_path_buf();
        }
        if let Some((_, w, h)) = Pixbuf::file_info(src) {
            if w > 0 && h > 0 && w >= h {
                return src.to_path_buf();
            }
        }
        let mtime = Self::file_mtime_secs(src);
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("wall");
        let cache_path = self.landscape_dir.join(format!("{stem}.{mtime}.png"));
        if cache_path.exists() {
            return cache_path;
        }
        let Ok(pixbuf) = Pixbuf::from_file(src) else {
            return src.to_path_buf();
        };
        let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
        if oriented.height() <= oriented.width() {
            return src.to_path_buf();
        }
        let Some(rotated) = oriented.rotate_simple(PixbufRotation::Counterclockwise) else {
            return src.to_path_buf();
        };
        if std::fs::create_dir_all(&self.landscape_dir).is_ok()
            && rotated.savev(&cache_path, "png", &[]).is_ok()
        {
            return cache_path;
        }
        src.to_path_buf()
    }

    fn enhance_copy_for(&self, src: &Path) -> PathBuf {
        if !self.cfg.enhance {
            return src.to_path_buf();
        }
        let mtime = Self::file_mtime_secs(src);
        let Ok(pixbuf) = Pixbuf::from_file(src) else {
            return src.to_path_buf();
        };
        let oriented = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
        let strengths = if self.cfg.enhance_mode == "manual" {
            EnhanceStrengths {
                sharpen: self.cfg.enhance_sharpen,
                contrast: self.cfg.enhance_contrast,
                saturation: self.cfg.enhance_saturation,
            }
        } else {
            auto_strengths_for(&oriented)
        };
        let round3 = |v: f64| (v * 1000.0).round() / 1000.0;
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("wall");
        let mode_ch = if self.cfg.enhance_mode == "manual" { 'm' } else { 'a' };
        let tune = format!(
            "{mode_ch}{}-{}-{}",
            round3(strengths.sharpen),
            round3(strengths.contrast),
            round3(strengths.saturation)
        );
        let cache_path = self.enhance_dir.join(format!("{stem}.{mtime}.{tune}.png"));
        if cache_path.exists() {
            return cache_path;
        }
        let Some(enhanced) = sharpen_and_grade(&oriented, strengths) else {
            return src.to_path_buf();
        };
        if std::fs::create_dir_all(&self.enhance_dir).is_ok()
            && enhanced.savev(&cache_path, "png", &[]).is_ok()
        {
            return cache_path;
        }
        src.to_path_buf()
    }

    pub fn set_wallpaper(&mut self, path: &Path) -> bool {
        let Some(ref bg) = self.bg else {
            return false;
        };
        let src_path = path.to_path_buf();
        let after_landscape = self.landscape_copy_for(&src_path);
        let final_path = self.enhance_copy_for(&after_landscape);
        let uri = gio::File::for_path(&final_path).uri();

        let _ = bg.set_string("picture-uri", &uri);
        let _ = bg.set_string("picture-uri-dark", &uri);
        if bg.string("picture-options") == "none" {
            let _ = bg.set_string("picture-options", "zoom");
        }
        gio::Settings::sync();
        self.current_path = Some(src_path);
        true
    }

    pub fn step(&mut self, dir: isize) -> Option<PathBuf> {
        let list = self.get_wallpapers();
        if list.is_empty() {
            return None;
        }
        if list.len() == 1 {
            self.set_wallpaper(&list[0].path);
            return Some(list[0].path.clone());
        }
        let idx = if self.cfg.order == "random" {
            let mut pick = rand::random::<usize>() % list.len();
            if Some(pick) == self.current_index {
                pick = (pick + 1) % list.len();
            }
            pick
        } else {
            match self.current_index {
                None => {
                    if dir >= 0 {
                        0
                    } else {
                        list.len() - 1
                    }
                }
                Some(cur) => {
                    ((cur as isize + dir).rem_euclid(list.len() as isize)) as usize
                }
            }
        };
        let target = list[idx].path.clone();
        self.set_wallpaper(&target);
        Some(target)
    }
}

impl Default for WallpaperHelper {
    fn default() -> Self {
        Self::new()
    }
}

fn auto_strengths_for(pixbuf: &Pixbuf) -> EnhanceStrengths {
    let Some(stats) = image_stats(pixbuf) else {
        return EnhanceStrengths {
            sharpen: ENHANCE_AUTO_SHARPEN,
            contrast: ENHANCE_AUTO_CONTRAST,
            saturation: ENHANCE_AUTO_SATURATION,
        };
    };
    let need = |v: f64, low: f64, high: f64| -> f64 {
        if v <= low {
            1.0
        } else if v >= high {
            0.0
        } else {
            (high - v) / (high - low)
        }
    };
    let sharpen = (AUTO_SHARPEN_MIN + need(stats.detail, 3.0, 22.0) * (AUTO_SHARPEN_MAX - AUTO_SHARPEN_MIN))
        .clamp(AUTO_SHARPEN_MIN, AUTO_SHARPEN_MAX);
    let contrast = (AUTO_CONTRAST_MIN + need(stats.contrast_rms, 30.0, 70.0) * (AUTO_CONTRAST_MAX - AUTO_CONTRAST_MIN))
        .clamp(AUTO_CONTRAST_MIN, AUTO_CONTRAST_MAX);
    let saturation = (AUTO_SAT_MIN + need(stats.saturation, 0.12, 0.5) * (AUTO_SAT_MAX - AUTO_SAT_MIN))
        .clamp(AUTO_SAT_MIN, AUTO_SAT_MAX);
    EnhanceStrengths {
        sharpen,
        contrast,
        saturation,
    }
}

fn image_stats(pixbuf: &Pixbuf) -> Option<ImageStats> {
    let w = pixbuf.width() as usize;
    let h = pixbuf.height() as usize;
    let channels = pixbuf.n_channels() as usize;
    let rowstride = pixbuf.rowstride() as usize;
    if channels < 3 || pixbuf.bits_per_sample() != 8 || w < 3 || h < 3 {
        return None;
    }
    let px_bytes = pixbuf.read_pixel_bytes();
    let px = px_bytes.as_ref();
    let luma = |i: usize| -> f64 {
        0.299 * px[i] as f64 + 0.587 * px[i + 1] as f64 + 0.114 * px[i + 2] as f64
    };

    let step_x = (w / 120).max(1);
    let step_y = (h / 120).max(1);
    let mut n = 0usize;
    let mut sum_l = 0.0;
    let mut sum_l2 = 0.0;
    let mut sum_grad = 0.0;
    let mut sum_sat = 0.0;

    let mut y = 0;
    while y < h - step_y {
        let mut x = 0;
        while x < w - step_x {
            let i = y * rowstride + x * channels;
            let l = luma(i);
            sum_l += l;
            sum_l2 += l * l;
            let l_right = luma(y * rowstride + (x + step_x) * channels);
            let l_down = luma((y + step_y) * rowstride + x * channels);
            sum_grad += (l - l_right).abs() + (l - l_down).abs();
            let r = px[i] as f64;
            let g = px[i + 1] as f64;
            let b = px[i + 2] as f64;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            if max > 0.0 {
                sum_sat += (max - min) / max;
            }
            n += 1;
            x += step_x;
        }
        y += step_y;
    }
    if n == 0 {
        return None;
    }
    let mean = sum_l / n as f64;
    let variance = (sum_l2 / n as f64 - mean * mean).max(0.0);
    Some(ImageStats {
        detail: sum_grad / n as f64 / 2.0,
        contrast_rms: variance.sqrt(),
        saturation: sum_sat / n as f64,
    })
}

fn sharpen_and_grade(pixbuf: &Pixbuf, strengths: EnhanceStrengths) -> Option<Pixbuf> {
    let w = pixbuf.width();
    let h = pixbuf.height();
    let channels = pixbuf.n_channels() as usize;
    let has_alpha = pixbuf.has_alpha();
    let rowstride = pixbuf.rowstride() as usize;
    if channels < 3 || pixbuf.bits_per_sample() != 8 || w < 3 || h < 3 {
        return None;
    }
    let src_bytes = pixbuf.read_pixel_bytes();
    let src = src_bytes.as_ref();
    let mut out = src.to_vec();

    let amount = strengths.sharpen;
    let contrast = strengths.contrast;
    let sat = strengths.saturation;
    let wu = w as usize;
    let hu = h as usize;

    for y in 1..(hu - 1) {
        for x in 1..(wu - 1) {
            let i = y * rowstride + x * channels;
            let mut rgb = [0.0f64; 3];
            for c in 0..3 {
                let p = i + c;
                let blur = (src[p - rowstride - channels] as f64
                    + src[p - rowstride] as f64
                    + src[p - rowstride + channels] as f64
                    + src[p - channels] as f64
                    + src[p] as f64
                    + src[p + channels] as f64
                    + src[p + rowstride - channels] as f64
                    + src[p + rowstride] as f64
                    + src[p + rowstride + channels] as f64)
                    / 9.0;
                let sharp = (src[p] as f64 + amount * (src[p] as f64 - blur)).clamp(0.0, 255.0);
                rgb[c] = ((sharp - 128.0) * contrast + 128.0).clamp(0.0, 255.0);
            }
            let luma = 0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2];
            for c in 0..3 {
                out[i + c] = (luma + (rgb[c] - luma) * sat).clamp(0.0, 255.0).round() as u8;
            }
        }
    }

    Some(Pixbuf::from_bytes(
        &glib::Bytes::from_owned(out),
        Colorspace::Rgb,
        has_alpha,
        8,
        w,
        h,
        pixbuf.rowstride(),
    ))
}

/// Natural filename comparison (`img2.png` < `img10.png`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    loop {
        match (ia.peek(), ib.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ca), Some(&cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut nb = String::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let va: u64 = na.parse().unwrap_or(0);
                let vb: u64 = nb.parse().unwrap_or(0);
                match va.cmp(&vb) {
                    Ordering::Equal => continue,
                    ord => return ord,
                }
            }
            (Some(&ca), Some(&cb)) => {
                let la = ca.to_ascii_lowercase();
                let lb = cb.to_ascii_lowercase();
                ia.next();
                ib.next();
                match la.cmp(&lb) {
                    Ordering::Equal => continue,
                    ord => return ord,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_numbers_numerically() {
        let mut names = vec!["img10.png", "img2.png", "img1.png", "alpha.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["alpha.jpg", "img1.png", "img2.png", "img10.png"]);
    }

    #[test]
    fn sharpen_and_grade_processes_pixbuf_safely() {
        let pb = Pixbuf::new(Colorspace::Rgb, false, 8, 16, 16).unwrap();
        pb.fill(0x808080ff);
        let st = auto_strengths_for(&pb);
        assert!(st.sharpen >= AUTO_SHARPEN_MIN && st.sharpen <= AUTO_SHARPEN_MAX);
        let out = sharpen_and_grade(&pb, st).unwrap();
        assert_eq!(out.width(), 16);
        assert_eq!(out.height(), 16);
    }
}
