//! Strictly bounded frosted-wallpaper backdrop cache for macOS Liquid Glass surfaces.
//!
//! Mirrors `desktop/ringo/extensions/ringo-desktop/lib/widget-glass.js`: decodes the
//! active wallpaper once into a single downscaled (`<= 480x270`) blurred Cairo ARGB32
//! surface (~518 KiB), re-uploaded ONLY when the wallpaper URI or blur sigma changes,
//! and draws rounded-corner backdrop slices behind Menu Bar, Dock, Widgets, Control
//! Center, Notification Center, and OSD.

use gtk::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

const MAX_BLUR_W: i32 = 480;
const MAX_BLUR_H: i32 = 270;

struct CachedDownscaledWallpaper {
    path: String,
    stamp: Option<(SystemTime, u64)>,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

thread_local! {
    static BASE_WALLPAPER_CACHE: RefCell<Option<CachedDownscaledWallpaper>> =
        const { RefCell::new(None) };
}

fn compute_blur_target_dims(orig_w: i32, orig_h: i32) -> (i32, i32) {
    let w = orig_w.max(1) as f64;
    let h = orig_h.max(1) as f64;
    let scale = (MAX_BLUR_W as f64 / w).min(MAX_BLUR_H as f64 / h).min(1.0);
    let tw = ((w * scale).round() as i32).max(16).min(MAX_BLUR_W);
    let th = ((h * scale).round() as i32).max(16).min(MAX_BLUR_H);
    (tw, th)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn trim_process_heap() {
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_process_heap() {}

/// Drops the temporary downscaled raw RGBA wallpaper source buffer kept for blur rebuilds.
/// The blurred surface/texture in `GlassBackdropCache` remains intact, and a future wallpaper
/// change will transparently reload from disk.
pub(crate) fn purge_base_wallpaper_cache() {
    BASE_WALLPAPER_CACHE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

fn load_downscaled_rgba(path: &std::path::Path, path_str: &str) -> Option<(usize, usize, Vec<u8>)> {
    let stamp = std::fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))
        .and_then(|(mod_t, len)| mod_t.map(|t| (t, len)));

    if let Some(hit) = BASE_WALLPAPER_CACHE.with(|cell| {
        let guard = cell.borrow();
        let entry = guard.as_ref()?;
        if entry.path == path_str && entry.stamp == stamp {
            Some((entry.width, entry.height, entry.rgba.clone()))
        } else {
            None
        }
    }) {
        return Some(hit);
    }

    let (tw, th) = match gdk_pixbuf::Pixbuf::file_info(path) {
        Some((_, ow, oh)) => compute_blur_target_dims(ow, oh),
        None => (MAX_BLUR_W, MAX_BLUR_H),
    };
    let pb = gdk_pixbuf::Pixbuf::from_file_at_scale(path, tw, th, true).ok()?;
    let w = pb.width() as usize;
    let h = pb.height() as usize;
    let n_ch = pb.n_channels() as usize;
    let stride = pb.rowstride() as usize;
    let src = unsafe { pb.pixels() };

    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        let row = &src[y * stride..];
        for x in 0..w {
            let si = x * n_ch;
            let di = (y * w + x) * 4;
            let (r, g, b) = if n_ch >= 3 {
                (row[si], row[si + 1], row[si + 2])
            } else {
                let l = row[si];
                (l, l, l)
            };
            rgba[di] = r;
            rgba[di + 1] = g;
            rgba[di + 2] = b;
            rgba[di + 3] = 255;
        }
    }
    drop(pb);
    BASE_WALLPAPER_CACHE.with(|cell| {
        *cell.borrow_mut() = Some(CachedDownscaledWallpaper {
            path: path_str.to_string(),
            stamp,
            width: w,
            height: h,
            rgba: rgba.clone(),
        });
    });
    trim_process_heap();
    Some((w, h, rgba))
}

pub struct BlurredWallpaper {
    pub uri: String,
    pub sigma: i32,
    pub surface: cairo::ImageSurface,
    pub texture: gdk::Texture,
    pub surf_w: i32,
    pub surf_h: i32,
}

#[derive(Clone, Default)]
pub struct GlassBackdropCache {
    inner: Rc<RefCell<Option<BlurredWallpaper>>>,
}

impl GlassBackdropCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads and blurs the wallpaper URI if it changed (no-op when URI + sigma match).
    pub fn ensure_loaded(&self, uri: &str, sigma: i32) -> bool {
        let trimmed = uri.trim();
        let clamped_sigma = sigma.clamp(0, 120);
        if let Some(cur) = self.inner.borrow().as_ref() {
            if cur.uri == trimmed && cur.sigma == clamped_sigma {
                return false;
            }
        }
        if trimmed.is_empty() {
            *self.inner.borrow_mut() = None;
            return true;
        }
        let path_str = if let Some(rest) = trimmed.strip_prefix("file://") {
            percent_decode(rest)
        } else {
            trimmed.to_string()
        };
        let path = PathBuf::from(&path_str);
        if !path.is_file() {
            return false;
        }
        let Some((w, h, mut rgba)) = load_downscaled_rgba(&path, &path_str) else {
            return false;
        };

        // 3-pass separable box blur approximates Gaussian blur cleanly.
        let radius = ((clamped_sigma as f64 * 0.25).round() as usize).clamp(2, 18);
        if clamped_sigma > 0 {
            box_blur_rgba(&mut rgba, w, h, radius);
            box_blur_rgba(&mut rgba, w, h, radius);
            box_blur_rgba(&mut rgba, w, h, (radius / 2).max(1));
        }

        // Convert RGBA -> Cairo ARGB32 (little-endian BGRA).
        let Ok(mut surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, w as i32, h as i32) else {
            return false;
        };
        let cairo_stride = surface.stride() as usize;
        if let Ok(mut data) = surface.data() {
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let di = y * cairo_stride + x * 4;
                    data[di] = rgba[si + 2];     // B
                    data[di + 1] = rgba[si + 1]; // G
                    data[di + 2] = rgba[si];     // R
                    data[di + 3] = 255;          // A
                }
            }
        }

        let texture: gdk::Texture = gdk::MemoryTexture::new(
            w as i32,
            h as i32,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &glib::Bytes::from_owned(rgba),
            w * 4,
        )
        .upcast();

        *self.inner.borrow_mut() = Some(BlurredWallpaper {
            uri: trimmed.to_string(),
            sigma: clamped_sigma,
            surface,
            texture,
            surf_w: w as i32,
            surf_h: h as i32,
        });
        true
    }

    /// Returns the cached GPU-resident blurred wallpaper texture and its dimensions.
    pub fn gpu_texture(&self) -> Option<(gdk::Texture, i32, i32)> {
        self.inner
            .borrow()
            .as_ref()
            .map(|wp| (wp.texture.clone(), wp.surf_w, wp.surf_h))
    }

    /// Paints the aspect-fill ("zoom") cropped blurred wallpaper behind a widget located at
    /// `(screen_x, screen_y)` inside a monitor of `(mon_w, mon_h)` clipped to `radius`.
    pub fn paint_region(
        &self,
        cr: &cairo::Context,
        widget_w: f64,
        widget_h: f64,
        screen_x: f64,
        screen_y: f64,
        mon_w: f64,
        mon_h: f64,
        radius: f64,
    ) {
        let borrow = self.inner.borrow();
        let Some(wp) = borrow.as_ref() else {
            return;
        };
        if widget_w <= 0.5 || widget_h <= 0.5 || mon_w <= 1.0 || mon_h <= 1.0 {
            return;
        }
        let _ = cr.save();
        if radius > 0.5 {
            rounded_rect_path(cr, 0.0, 0.0, widget_w, widget_h, radius);
            cr.clip();
        }

        // Aspect-fill ("zoom") scale matching `render/scene.rs::append_wallpaper_element`.
        let scale = (mon_w / wp.surf_w as f64).max(mon_h / wp.surf_h as f64);
        let scaled_w = wp.surf_w as f64 * scale;
        let scaled_h = wp.surf_h as f64 * scale;
        let ox = (mon_w - scaled_w) * 0.5 - screen_x;
        let oy = (mon_h - scaled_h) * 0.5 - screen_y;

        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(&wp.surface, 0.0, 0.0);
        let pat = cr.source();
        pat.set_filter(cairo::Filter::Bilinear);
        let _ = cr.paint();
        let _ = cr.restore();
    }

    /// Paints the aspect-fill ("zoom") cropped wallpaper with nearest-neighbor pixel sampling
    /// inside whatever clip the caller already established.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_pixelated_region(
        &self,
        cr: &cairo::Context,
        widget_w: f64,
        widget_h: f64,
        screen_x: f64,
        screen_y: f64,
        mon_w: f64,
        mon_h: f64,
    ) {
        let borrow = self.inner.borrow();
        let Some(wp) = borrow.as_ref() else {
            return;
        };
        if widget_w <= 0.5 || widget_h <= 0.5 || mon_w <= 1.0 || mon_h <= 1.0 {
            return;
        }
        let _ = cr.save();
        let scale = (mon_w / wp.surf_w as f64).max(mon_h / wp.surf_h as f64);
        let scaled_w = wp.surf_w as f64 * scale;
        let scaled_h = wp.surf_h as f64 * scale;
        let ox = (mon_w - scaled_w) * 0.5 - screen_x;
        let oy = (mon_h - scaled_h) * 0.5 - screen_y;

        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(&wp.surface, 0.0, 0.0);
        let pat = cr.source();
        pat.set_filter(cairo::Filter::Nearest);
        let _ = cr.paint();
        let _ = cr.restore();
    }

    /// Paints the aspect-fill ("zoom") cropped blurred wallpaper behind the Notch island
    /// with a flat top edge (`y = 0`), curved bottom corners, and optional brightness lift/dim.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_notch_region(
        &self,
        cr: &cairo::Context,
        widget_w: f64,
        widget_h: f64,
        screen_x: f64,
        screen_y: f64,
        mon_w: f64,
        mon_h: f64,
        bottom_radius: f64,
        brightness: f64,
    ) {
        let borrow = self.inner.borrow();
        let Some(wp) = borrow.as_ref() else {
            return;
        };
        if widget_w <= 0.5 || widget_h <= 0.5 || mon_w <= 1.0 || mon_h <= 1.0 {
            return;
        }
        let _ = cr.save();
        bottom_rounded_rect_path(cr, 0.0, 0.0, widget_w, widget_h, bottom_radius);
        cr.clip();

        let scale = (mon_w / wp.surf_w as f64).max(mon_h / wp.surf_h as f64);
        let scaled_w = wp.surf_w as f64 * scale;
        let scaled_h = wp.surf_h as f64 * scale;
        let ox = (mon_w - scaled_w) * 0.5 - screen_x;
        let oy = (mon_h - scaled_h) * 0.5 - screen_y;

        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(&wp.surface, 0.0, 0.0);
        let pat = cr.source();
        pat.set_filter(cairo::Filter::Bilinear);
        let _ = cr.paint();
        let _ = cr.restore();

        let delta = brightness - 1.0;
        if delta.abs() > 0.005 {
            let _ = cr.save();
            bottom_rounded_rect_path(cr, 0.0, 0.0, widget_w, widget_h, bottom_radius);
            if delta > 0.0 {
                cr.set_source_rgba(1.0, 1.0, 1.0, (delta * 1.4).clamp(0.0, 0.25));
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, (-delta * 1.6).clamp(0.0, 0.35));
            }
            let _ = cr.fill();
            let _ = cr.restore();
        }
    }
}

/// Builds a non-interactive frosted backdrop `DrawingArea` anchored at fixed screen coordinates.
pub fn make_glass_backdrop(
    cache: GlassBackdropCache,
    screen_x: f64,
    screen_y: f64,
    mon_w: f64,
    mon_h: f64,
    radius: f64,
) -> gtk::DrawingArea {
    let da = gtk::DrawingArea::new();
    da.set_can_target(false);
    da.set_hexpand(true);
    da.set_vexpand(true);
    da.set_draw_func(move |_da, cr, w, h| {
        cache.paint_region(cr, w as f64, h as f64, screen_x, screen_y, mon_w, mon_h, radius);
    });
    da
}

/// Builds a non-interactive frosted backdrop `DrawingArea` whose screen origin is computed lazily
/// from its live allocated size (ideal for centered bottom Dock or top-right overlays).
pub fn make_dynamic_glass_backdrop<F>(
    cache: GlassBackdropCache,
    radius: f64,
    rect_fn: F,
) -> gtk::DrawingArea
where
    F: Fn(f64, f64) -> (f64, f64, f64, f64) + 'static,
{
    let da = gtk::DrawingArea::new();
    da.set_can_target(false);
    da.set_hexpand(true);
    da.set_vexpand(true);
    da.set_draw_func(move |_da, cr, w, h| {
        let wf = w as f64;
        let hf = h as f64;
        let (sx, sy, mw, mh) = rect_fn(wf, hf);
        cache.paint_region(cr, wf, hf, sx, sy, mw, mh, radius);
    });
    da
}

pub fn bottom_rounded_rect_path(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    bottom_radius: f64,
) {
    let r = bottom_radius.min(w * 0.5).min(h).max(0.0);
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.move_to(x, y);
    cr.line_to(x + w, y);
    cr.line_to(x + w, y + h - r);
    cr.arc(x + w - r, y + h - r, r, 0.0, pi * 0.5);
    cr.line_to(x + r, y + h);
    cr.arc(x + r, y + h - r, r, pi * 0.5, pi);
    cr.close_path();
}

pub fn rounded_rect_path(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -pi * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, pi * 0.5);
    cr.arc(x + r, y + h - r, r, pi * 0.5, pi);
    cr.arc(x + r, y + r, r, pi, pi * 1.5);
    cr.close_path();
}

/// Separable O(W*H) horizontal + vertical box blur over packed RGBA8.
fn box_blur_rgba(buf: &mut [u8], w: usize, h: usize, r: usize) {
    if r == 0 || w < 2 || h < 2 {
        return;
    }
    let mut tmp = vec![0u8; buf.len()];
    let diam = (2 * r + 1) as u32;

    // Horizontal pass.
    for y in 0..h {
        let row = y * w;
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dx in 0..=r {
            let x = dx.min(w - 1);
            let idx = (row + x) * 4;
            sr += buf[idx] as u32;
            sg += buf[idx + 1] as u32;
            sb += buf[idx + 2] as u32;
        }
        // Left clamped padding.
        let first = row * 4;
        sr += buf[first] as u32 * r as u32;
        sg += buf[first + 1] as u32 * r as u32;
        sb += buf[first + 2] as u32 * r as u32;

        for x in 0..w {
            let di = (row + x) * 4;
            tmp[di] = (sr / diam) as u8;
            tmp[di + 1] = (sg / diam) as u8;
            tmp[di + 2] = (sb / diam) as u8;
            tmp[di + 3] = 255;

            let left = x.saturating_sub(r);
            let right = (x + r + 1).min(w - 1);
            let li = (row + left) * 4;
            let ri = (row + right) * 4;
            sr = sr + buf[ri] as u32 - buf[li] as u32;
            sg = sg + buf[ri + 1] as u32 - buf[li + 1] as u32;
            sb = sb + buf[ri + 2] as u32 - buf[li + 2] as u32;
        }
    }

    // Vertical pass.
    for x in 0..w {
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dy in 0..=r {
            let y = dy.min(h - 1);
            let idx = (y * w + x) * 4;
            sr += tmp[idx] as u32;
            sg += tmp[idx + 1] as u32;
            sb += tmp[idx + 2] as u32;
        }
        let first = x * 4;
        sr += tmp[first] as u32 * r as u32;
        sg += tmp[first + 1] as u32 * r as u32;
        sb += tmp[first + 2] as u32 * r as u32;

        for y in 0..h {
            let di = (y * w + x) * 4;
            buf[di] = (sr / diam) as u8;
            buf[di + 1] = (sg / diam) as u8;
            buf[di + 2] = (sb / diam) as u8;
            buf[di + 3] = 255;

            let top = y.saturating_sub(r);
            let bot = (y + r + 1).min(h - 1);
            let ti = (top * w + x) * 4;
            let bi = (bot * w + x) * 4;
            sr = sr + tmp[bi] as u32 - tmp[ti] as u32;
            sg = sg + tmp[bi + 1] as u32 - tmp[ti + 1] as u32;
            sb = sb + tmp[bi + 2] as u32 - tmp[ti + 2] as u32;
        }
    }
}

fn percent_decode(s: &str) -> String {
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

    #[test]
    fn compute_blur_target_dims_preserves_aspect_without_upscaling() {
        assert_eq!(compute_blur_target_dims(3840, 2160), (480, 270));
        assert_eq!(compute_blur_target_dims(3440, 1440), (480, 201));
        assert_eq!(compute_blur_target_dims(1080, 1920), (152, 270));
        assert_eq!(compute_blur_target_dims(200, 100), (200, 100));
    }
}
