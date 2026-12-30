//! Wallpaper decoder with strictly bounded cache (metadata only once uploaded to GPU;
//! transient CPU pixels capped to the active outputs' maximum physical resolution)
//! and top-32px relative luminance calculation for adaptive menu bar text contrast.

use ringo_ipc::AppearanceMode;
use std::path::PathBuf;

pub struct LoadedWallpaperMeta {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub top_luma: f64,
    pub generation: u64,
    pub decoded_cap: (u32, u32),
}

struct StagedWallpaperPixels {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

pub struct WallpaperManager {
    meta: Option<LoadedWallpaperMeta>,
    staged: Option<StagedWallpaperPixels>,
    last_uri: String,
    generation: u64,
    target_max_size: (u32, u32),
}

impl Default for WallpaperManager {
    fn default() -> Self {
        Self::new()
    }
}

fn clamp_target_size(w: u32, h: u32) -> (u32, u32) {
    (w.clamp(1280, 3840), h.clamp(720, 2160))
}

/// Hints glibc to return freed large heap arenas back to the OS.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim_process_heap() {
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim_process_heap() {}

fn decode_wallpaper_capped(path: &std::path::Path, cap: (u32, u32)) -> Result<(u32, u32, Vec<u8>), image::ImageError> {
    let img = image::open(path)?;
    let (cap_w, cap_h) = cap;
    let img = if img.width() > cap_w || img.height() > cap_h {
        img.resize(cap_w, cap_h, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    drop(img);
    let (w, h) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    // Ensure clean alpha channel for direct upload.
    for px in raw.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Ok((w, h, raw))
}

impl WallpaperManager {
    pub fn new() -> Self {
        Self {
            meta: None,
            staged: None,
            last_uri: String::new(),
            generation: 0,
            target_max_size: (1920, 1080),
        }
    }

    pub fn has_wallpaper(&self) -> bool {
        self.meta.is_some()
    }

    pub fn has_staged_pixels(&self) -> bool {
        self.staged.is_some()
    }

    pub fn generation(&self) -> u64 {
        self.meta.as_ref().map(|m| m.generation).unwrap_or(0)
    }

    pub fn top_luma(&self, appearance: AppearanceMode) -> f64 {
        self.meta.as_ref().map(|w| w.top_luma).unwrap_or(match appearance {
            AppearanceMode::Light => 0.85,
            AppearanceMode::Dark => 0.14,
        })
    }

    pub fn target_max_size(&self) -> (u32, u32) {
        self.target_max_size
    }

    pub fn last_uri(&self) -> &str {
        &self.last_uri
    }

    pub fn install_predecoded(&mut self, wp: PredecodedWallpaper) -> bool {
        if wp.uri.trim().is_empty() || wp.uri == self.last_uri {
            return false;
        }
        self.generation += 1;
        self.last_uri = wp.uri;
        let top_luma = wp.top_luma;
        let w = wp.width;
        let h = wp.height;
        let cap = wp.decoded_cap;
        self.meta = Some(LoadedWallpaperMeta {
            path: wp.path,
            width: w,
            height: h,
            top_luma,
            generation: self.generation,
            decoded_cap: cap,
        });
        self.staged = Some(StagedWallpaperPixels {
            width: w,
            height: h,
            rgba: wp.rgba,
        });
        trim_process_heap();
        tracing::info!(
            "loaded wallpaper {} ({w}x{h}, cap={}x{}, luma={top_luma:.3})",
            self.last_uri,
            cap.0,
            cap.1
        );
        true
    }

    pub fn clear(&mut self) {
        self.meta = None;
        self.staged = None;
        self.last_uri.clear();
    }

    /// Updates the maximum target decode resolution based on connected outputs.
    /// Reloads the active wallpaper when a higher-resolution output is attached.
    pub fn set_max_output_size(&mut self, max_w: u32, max_h: u32) -> bool {
        let clamped = clamp_target_size(max_w, max_h);
        self.target_max_size = clamped;
        let needs_reload = self
            .meta
            .as_ref()
            .is_some_and(|m| clamped.0 > m.decoded_cap.0 || clamped.1 > m.decoded_cap.1);
        if needs_reload && !self.last_uri.is_empty() {
            return self.reload_current();
        }
        false
    }

    fn reload_current(&mut self) -> bool {
        let uri = self.last_uri.clone();
        self.last_uri.clear();
        self.load_uri(&uri)
    }

    /// Loads wallpaper from `file://` URI or filesystem path, replacing any previous entry immediately.
    /// Decoded pixels are staged only until uploaded to the GPU via `take_or_decode_pixels`.
    pub fn load_uri(&mut self, uri: &str) -> bool {
        let trimmed = uri.trim();
        if trimmed.is_empty() || trimmed == self.last_uri {
            return false;
        }
        let Some(wp) = decode_wallpaper_uri(trimmed, self.target_max_size) else {
            return false;
        };
        self.install_predecoded(wp)
    }

    /// Returns the staged CPU RGBA pixels (freeing them from `WallpaperManager`),
    /// or re-decodes from disk on demand (e.g. secondary GPU or GL context recreation).
    pub fn take_or_decode_pixels(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        if let Some(s) = self.staged.take() {
            return Some((s.width, s.height, s.rgba));
        }
        let meta = self.meta.as_ref()?;
        let cap = self.target_max_size;
        match decode_wallpaper_capped(&meta.path, cap) {
            Ok((w, h, raw)) => {
                if let Some(m) = self.meta.as_mut() {
                    m.width = w;
                    m.height = h;
                    m.decoded_cap = cap;
                }
                trim_process_heap();
                Some((w, h, raw))
            }
            Err(err) => {
                tracing::warn!(
                    "failed to re-decode wallpaper {}: {err}",
                    meta.path.display()
                );
                None
            }
        }
    }

    pub fn cache_entries(&self) -> u64 {
        if self.meta.is_some() { 1 } else { 0 }
    }
}

/// Computes average sRGB relative luminance of the top `band_px` rows.
/// Pre-decoded wallpaper payload produced on a worker thread.
pub struct PredecodedWallpaper {
    pub uri: String,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub top_luma: f64,
    pub decoded_cap: (u32, u32),
    pub rgba: Vec<u8>,
}

/// Decodes a wallpaper URI off the compositor main thread.
pub fn decode_wallpaper_uri(uri: &str, cap: (u32, u32)) -> Option<PredecodedWallpaper> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_str = if let Some(rest) = trimmed.strip_prefix("file://") {
        percent_decode_path(rest)
    } else {
        trimmed.to_string()
    };
    let path = PathBuf::from(&path_str);
    if !path.is_file() {
        return None;
    }
    match decode_wallpaper_capped(&path, cap) {
        Ok((width, height, rgba)) => {
            let top_luma = compute_top_band_luma(&rgba, width, height, 32);
            Some(PredecodedWallpaper {
                uri: trimmed.to_string(),
                path,
                width,
                height,
                top_luma,
                decoded_cap: cap,
                rgba,
            })
        }
        Err(err) => {
            tracing::warn!("failed to decode wallpaper {}: {err}", path.display());
            None
        }
    }
}

pub fn compute_top_band_luma(rgba: &[u8], width: u32, height: u32, band_px: u32) -> f64 {
    if width == 0 || height == 0 {
        return 0.5;
    }
    let rows = band_px.min(height) as usize;
    let stride = width as usize * 4;
    let step = (width as usize / 64).max(1);
    let mut sum = 0.0;
    let mut count = 0u64;
    for y in 0..rows {
        let row_start = y * stride;
        let mut x = 0;
        while x < width as usize {
            let i = row_start + x * 4;
            if i + 2 < rgba.len() {
                let r = srgb_to_linear(rgba[i] as f64 / 255.0);
                let g = srgb_to_linear(rgba[i + 1] as f64 / 255.0);
                let b = srgb_to_linear(rgba[i + 2] as f64 / 255.0);
                sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
                count += 1;
            }
            x += step;
        }
    }
    if count == 0 {
        0.5
    } else {
        sum / count as f64
    }
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn percent_decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_png(path: &std::path::Path, w: u32, h: u32) {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 128, 255])
        });
        img.save(path).expect("save test png");
    }

    #[test]
    fn caps_decoded_wallpaper_and_drops_staged_pixels_after_take() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wide.png");
        write_test_png(&path, 2400, 1400);

        let mut mgr = WallpaperManager::new();
        let uri = format!("file://{}", path.display());
        assert!(mgr.load_uri(&uri));
        assert!(mgr.has_wallpaper());
        assert!(mgr.has_staged_pixels());

        let (w, h, px) = mgr.take_or_decode_pixels().expect("first take");
        assert!(w <= 1920 && h <= 1080, "got {w}x{h}");
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(!mgr.has_staged_pixels());

        let (w2, h2, px2) = mgr.take_or_decode_pixels().expect("on-demand re-decode");
        assert_eq!((w, h), (w2, h2));
        assert_eq!(px2.len(), (w2 * h2 * 4) as usize);
        assert!(!mgr.has_staged_pixels());
    }

    #[test]
    fn upgrading_output_size_reloads_higher_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("qhd.png");
        write_test_png(&path, 2560, 1440);

        let mut mgr = WallpaperManager::new();
        assert!(!mgr.set_max_output_size(1280, 720));
        let uri = format!("file://{}", path.display());
        assert!(mgr.load_uri(&uri));
        let gen1 = mgr.generation();
        let (w1, h1, _) = mgr.take_or_decode_pixels().expect("take low-res");
        assert!(w1 <= 1280 && h1 <= 720, "got {w1}x{h1}");

        assert!(mgr.set_max_output_size(2560, 1440));
        assert!(mgr.generation() > gen1);
        let (w2, h2, _) = mgr.take_or_decode_pixels().expect("take qhd");
        assert!(w2 > w1 && h2 > h1, "expected upgrade from {w1}x{h1}, got {w2}x{h2}");
    }
}
