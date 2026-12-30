//! Strictly bounded frosted-wallpaper backdrop cache for macOS Liquid Glass surfaces.
//!
//! Mirrors `desktop/ringo/extensions/ringo-desktop/lib/widget-glass.js`: decodes the
//! active wallpaper once into a single downscaled (`<= 480x270`) blurred Cairo ARGB32
//! surface (~518 KiB), re-uploaded ONLY when the wallpaper URI or blur sigma changes,
//! and draws rounded-corner backdrop slices behind Menu Bar, Dock, Widgets, Control
//! Center, Notification Center, and OSD.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

use crate::pixel_widgets::{snapshot_pixel_widget_frame, WidgetRenderStyle};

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
    pub surface: Option<cairo::ImageSurface>,
    pub sharp_surface: Option<cairo::ImageSurface>,
    pub texture: gdk::Texture,
    pub surf_w: i32,
    pub surf_h: i32,
}

fn rgba_to_cairo_surface(rgba: &[u8], w: usize, h: usize) -> Option<cairo::ImageSurface> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w as i32, h as i32).ok()?;
    let cairo_stride = surface.stride() as usize;
    {
        let mut data = surface.data().ok()?;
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
    Some(surface)
}

#[derive(Clone, Default)]
pub struct GlassBackdropCache {
    inner: Rc<RefCell<Option<BlurredWallpaper>>>,
    generation: Rc<Cell<u64>>,
}

impl GlassBackdropCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn new_for_smoke_test() -> Self {
        let w = 32usize;
        let h = 18usize;
        let rgba = vec![140u8; w * h * 4];
        let sharp = rgba_to_cairo_surface(&rgba, w, h).expect("cairo surf");
        let surface = rgba_to_cairo_surface(&rgba, w, h).expect("cairo surf");
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            w as i32,
            h as i32,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &glib::Bytes::from_owned(rgba),
            w * 4,
        )
        .upcast();
        let cache = Self::new();
        *cache.inner.borrow_mut() = Some(BlurredWallpaper {
            uri: "mem://smoke".to_string(),
            sigma: 12,
            surface: Some(surface),
            sharp_surface: Some(sharp),
            texture,
            surf_w: w as i32,
            surf_h: h as i32,
        });
        cache.generation.set(1);
        cache
    }

    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// Loads and blurs the wallpaper URI if it changed (no-op when URI + sigma match).
    pub fn ensure_loaded(&self, uri: &str, sigma: i32) -> bool {
        self.ensure_loaded_inner(uri, sigma, true)
    }

    /// Loads and blurs the wallpaper URI keeping ONLY the GPU `gdk::Texture` (skips both CPU
    /// Cairo surfaces and 2× RGBA->ARGB32 swizzles — saves ~1 MiB per cache for GPU-only consumers).
    pub fn ensure_loaded_gpu_only(&self, uri: &str, sigma: i32) -> bool {
        self.ensure_loaded_inner(uri, sigma, false)
    }

    fn ensure_loaded_inner(&self, uri: &str, sigma: i32, with_cairo: bool) -> bool {
        let trimmed = uri.trim();
        let clamped_sigma = sigma.clamp(0, 120);
        if let Some(cur) = self.inner.borrow().as_ref() {
            if cur.uri == trimmed
                && cur.sigma == clamped_sigma
                && (!with_cairo || (cur.surface.is_some() && cur.sharp_surface.is_some()))
            {
                return false;
            }
        }
        if trimmed.is_empty() {
            *self.inner.borrow_mut() = None;
            self.generation.set(self.generation.get().wrapping_add(1));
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

        let sharp_surface = if with_cairo {
            let Some(s) = rgba_to_cairo_surface(&rgba, w, h) else {
                return false;
            };
            Some(s)
        } else {
            None
        };

        // 3-pass separable box blur reusing a single scratch buffer (eliminates 2× ~518 KiB allocs).
        let radius = ((clamped_sigma as f64 * 0.25).round() as usize).clamp(2, 18);
        if clamped_sigma > 0 {
            let mut tmp = vec![0u8; rgba.len()];
            box_blur_rgba_with_tmp(&mut rgba, &mut tmp, w, h, radius);
            box_blur_rgba_with_tmp(&mut rgba, &mut tmp, w, h, radius);
            box_blur_rgba_with_tmp(&mut rgba, &mut tmp, w, h, (radius / 2).max(1));
        }

        let surface = if with_cairo {
            let Some(s) = rgba_to_cairo_surface(&rgba, w, h) else {
                return false;
            };
            Some(s)
        } else {
            None
        };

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
            sharp_surface,
            texture,
            surf_w: w as i32,
            surf_h: h as i32,
        });
        self.generation.set(self.generation.get().wrapping_add(1));
        true
    }

    pub fn has_wallpaper(&self) -> bool {
        self.inner.borrow().is_some()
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

        let Some(surf) = wp.surface.as_ref() else {
            let _ = cr.restore();
            return;
        };
        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(surf, 0.0, 0.0);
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
        let Some(surf) = wp.surface.as_ref() else {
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
        let _ = cr.set_source_surface(surf, 0.0, 0.0);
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

        let Some(surf) = wp.surface.as_ref() else {
            let _ = cr.restore();
            return;
        };
        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let _ = cr.set_source_surface(surf, 0.0, 0.0);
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

    /// Paints the aspect-fill ("zoom") cropped wallpaper (sharp or blurred) centered into a
    /// preview stage `(0, 0, stage_w, stage_h)`. Returns `true` if a wallpaper was painted.
    pub fn paint_stage_cover(
        &self,
        cr: &cairo::Context,
        stage_w: f64,
        stage_h: f64,
        sharp: bool,
        nearest: bool,
    ) -> bool {
        let borrow = self.inner.borrow();
        let Some(wp) = borrow.as_ref() else {
            return false;
        };
        if stage_w <= 0.5 || stage_h <= 0.5 {
            return false;
        }
        let _ = cr.save();
        let scale = (stage_w / wp.surf_w as f64).max(stage_h / wp.surf_h as f64);
        let scaled_w = wp.surf_w as f64 * scale;
        let scaled_h = wp.surf_h as f64 * scale;
        let ox = (stage_w - scaled_w) * 0.5;
        let oy = (stage_h - scaled_h) * 0.5;

        cr.translate(ox, oy);
        cr.scale(scale, scale);
        let surf = if sharp {
            wp.sharp_surface.as_ref()
        } else {
            wp.surface.as_ref()
        };
        let Some(surf) = surf else {
            let _ = cr.restore();
            return false;
        };
        let _ = cr.set_source_surface(surf, 0.0, 0.0);
        let pat = cr.source();
        pat.set_filter(if nearest {
            cairo::Filter::Nearest
        } else {
            cairo::Filter::Bilinear
        });
        let _ = cr.paint();
        let _ = cr.restore();
        true
    }

    /// Paints the aligned blurred/pixelated wallpaper behind a preview card located at `(card_x, card_y)`
    /// with scale `scale` inside a preview stage of `(stage_w, stage_h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_stage_subregion(
        &self,
        cr: &cairo::Context,
        stage_w: f64,
        stage_h: f64,
        card_x: f64,
        card_y: f64,
        scale: f64,
        card_w: f64,
        card_h: f64,
        radius: f64,
        nearest: bool,
    ) -> bool {
        let borrow = self.inner.borrow();
        let Some(wp) = borrow.as_ref() else {
            return false;
        };
        if stage_w <= 1.0
            || stage_h <= 1.0
            || card_w <= 0.5
            || card_h <= 0.5
            || !scale.is_finite()
            || scale <= 0.01
        {
            return false;
        }
        let _ = cr.save();
        if radius > 0.5 {
            rounded_rect_path(cr, 0.0, 0.0, card_w, card_h, radius);
            cr.clip();
        }

        let wp_scale = (stage_w / wp.surf_w as f64).max(stage_h / wp.surf_h as f64);
        let scaled_w = wp.surf_w as f64 * wp_scale;
        let scaled_h = wp.surf_h as f64 * wp_scale;
        let ox = (stage_w - scaled_w) * 0.5;
        let oy = (stage_h - scaled_h) * 0.5;

        cr.scale(1.0 / scale, 1.0 / scale);
        cr.translate(-card_x + ox, -card_y + oy);
        let Some(surf) = wp.surface.as_ref() else {
            let _ = cr.restore();
            return false;
        };
        cr.scale(wp_scale, wp_scale);
        let _ = cr.set_source_surface(surf, 0.0, 0.0);
        let pat = cr.source();
        pat.set_filter(if nearest {
            cairo::Filter::Nearest
        } else {
            cairo::Filter::Bilinear
        });
        let _ = cr.paint();
        let _ = cr.restore();
        true
    }
}

/// Parameters describing one frame of a GPU-composited frosted wallpaper backdrop.
pub struct GlassBackdropPaint {
    pub tex: gdk::Texture,
    pub tex_w: i32,
    pub tex_h: i32,
    pub sx: f64,
    pub sy: f64,
    pub mw: f64,
    pub mh: f64,
    pub top_radius: f64,
    pub bottom_radius: f64,
    pub brightness: f64,
}

type BackdropPaintFn = Box<dyn Fn(f64, f64) -> Option<GlassBackdropPaint>>;

mod gpu_glass_imp {
    use super::*;

    #[derive(Default)]
    pub struct GpuGlassBackdropPriv {
        pub(super) paint_fn: RefCell<Option<BackdropPaintFn>>,
        pub(super) on_resize: RefCell<Option<Box<dyn Fn(&super::GpuGlassBackdrop, i32, i32)>>>,
        pub(super) last_alloc: Cell<(i32, i32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuGlassBackdropPriv {
        const NAME: &'static str = "RingoGpuGlassBackdrop";
        type Type = super::GpuGlassBackdrop;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuGlassBackdropPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for GpuGlassBackdropPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.last_alloc.replace((width, height)) != (width, height) {
                if let Some(ref f) = *self.on_resize.borrow() {
                    f(&self.obj(), width, height);
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GpuGlassBackdropPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Ok(guard) = self.paint_fn.try_borrow() else {
                return;
            };
            let Some(ref f) = *guard else {
                return;
            };
            let wf = wi as f64;
            let hf = hi as f64;
            let Some(p) = f(wf, hf) else {
                return;
            };
            if p.mw <= 1.0 || p.mh <= 1.0 || p.tex_w <= 0 || p.tex_h <= 0 {
                return;
            }
            let bounds = gtk::graphene::Rect::new(0.0, 0.0, wf as f32, hf as f32);
            let max_r = if p.top_radius <= 0.5 {
                (wf * 0.5).min(hf)
            } else {
                (wf * 0.5).min(hf * 0.5)
            };
            let top_r = p.top_radius.clamp(0.0, max_r) as f32;
            let bot_r = p.bottom_radius.clamp(0.0, max_r) as f32;
            let clipped = top_r > 0.5 || bot_r > 0.5;
            if clipped {
                let top_sz = gtk::graphene::Size::new(top_r, top_r);
                let bot_sz = gtk::graphene::Size::new(bot_r, bot_r);
                let rr = gtk::gsk::RoundedRect::new(bounds, top_sz, top_sz, bot_sz, bot_sz);
                snapshot.push_rounded_clip(&rr);
            }

            let scale = (p.mw / p.tex_w as f64).max(p.mh / p.tex_h as f64);
            let scaled_w = p.tex_w as f64 * scale;
            let scaled_h = p.tex_h as f64 * scale;
            let ox = (p.mw - scaled_w) * 0.5 - p.sx;
            let oy = (p.mh - scaled_h) * 0.5 - p.sy;
            let tex_rect = gtk::graphene::Rect::new(
                ox as f32,
                oy as f32,
                scaled_w as f32,
                scaled_h as f32,
            );
            snapshot.append_scaled_texture(&p.tex, gtk::gsk::ScalingFilter::Linear, &tex_rect);

            let delta = p.brightness - 1.0;
            if delta.abs() > 0.005 {
                let rgba = if delta > 0.0 {
                    gdk::RGBA::new(1.0, 1.0, 1.0, (delta * 1.4).clamp(0.0, 0.25) as f32)
                } else {
                    gdk::RGBA::new(0.0, 0.0, 0.0, (-delta * 1.6).clamp(0.0, 0.35) as f32)
                };
                snapshot.append_color(&rgba, &bounds);
            }

            if clipped {
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuGlassBackdrop(ObjectSubclass<gpu_glass_imp::GpuGlassBackdropPriv>)
        @extends gtk::Widget;
}

impl GpuGlassBackdrop {
    pub fn from_painter<F>(paint_fn: F) -> Self
    where
        F: Fn(f64, f64) -> Option<GlassBackdropPaint> + 'static,
    {
        let w: Self = glib::Object::new();
        *w.imp().paint_fn.borrow_mut() = Some(Box::new(paint_fn));
        w
    }

    pub fn connect_resize<F>(&self, f: F)
    where
        F: Fn(&Self, i32, i32) + 'static,
    {
        *self.imp().on_resize.borrow_mut() = Some(Box::new(f));
    }

    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }
}

/// Builds a pure-GPU frosted backdrop widget anchored at fixed screen coordinates.
pub fn make_glass_backdrop(
    cache: GlassBackdropCache,
    screen_x: f64,
    screen_y: f64,
    mon_w: f64,
    mon_h: f64,
    radius: f64,
) -> GpuGlassBackdrop {
    GpuGlassBackdrop::from_painter(move |_w, _h| {
        let (tex, tex_w, tex_h) = cache.gpu_texture()?;
        Some(GlassBackdropPaint {
            tex,
            tex_w,
            tex_h,
            sx: screen_x,
            sy: screen_y,
            mw: mon_w,
            mh: mon_h,
            top_radius: radius,
            bottom_radius: radius,
            brightness: 1.0,
        })
    })
}

/// Builds a pure-GPU frosted backdrop widget whose screen origin is computed lazily
/// from its live allocated size (ideal for centered bottom Dock or top-right overlays).
pub fn make_dynamic_glass_backdrop<F>(
    cache: GlassBackdropCache,
    radius: f64,
    rect_fn: F,
) -> GpuGlassBackdrop
where
    F: Fn(f64, f64) -> (f64, f64, f64, f64) + 'static,
{
    GpuGlassBackdrop::from_painter(move |wf, hf| {
        let (sx, sy, mw, mh) = rect_fn(wf, hf);
        let (tex, tex_w, tex_h) = cache.gpu_texture()?;
        Some(GlassBackdropPaint {
            tex,
            tex_w,
            tex_h,
            sx,
            sy,
            mw,
            mh,
            top_radius: radius,
            bottom_radius: radius,
            brightness: 1.0,
        })
    })
}

/// Builds a pure-GPU Notch frosted backdrop widget using caller-supplied per-frame paint params.
pub fn make_notch_glass_backdrop<F>(paint_fn: F) -> GpuGlassBackdrop
where
    F: Fn(f64, f64) -> Option<GlassBackdropPaint> + 'static,
{
    GpuGlassBackdrop::from_painter(paint_fn)
}

struct WidgetBackdropInner {
    cache: GlassBackdropCache,
    pos: Rc<Cell<(f64, f64)>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    radius: f64,
    kind: String,
    render_style: Rc<Cell<WidgetRenderStyle>>,
}

mod backdrop_imp {
    use super::*;

    #[derive(Default)]
    pub struct GlassBackdropWidgetPriv {
        pub(super) inner: RefCell<Option<WidgetBackdropInner>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GlassBackdropWidgetPriv {
        const NAME: &'static str = "RingoGlassBackdropWidget";
        type Type = super::GlassBackdropWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GlassBackdropWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for GlassBackdropWidgetPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GlassBackdropWidgetPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let obj = self.obj();
            let Ok(guard) = self.inner.try_borrow() else {
                return;
            };
            let Some(st) = guard.as_ref() else {
                return;
            };
            let rstyle = st.render_style.get();
            let (sx, sy) = st.pos.get();
            let (mw, mh) = st.mon_dims.get();

            if !rstyle.pixel_art {
                if let Some((tex, surf_w, surf_h)) = st.cache.gpu_texture() {
                    if mw > 1.0 && mh > 1.0 && surf_w > 0 && surf_h > 0 {
                        let wf = wi as f64;
                        let hf = hi as f64;
                        let scale = (mw / surf_w as f64).max(mh / surf_h as f64);
                        let scaled_w = surf_w as f64 * scale;
                        let scaled_h = surf_h as f64 * scale;
                        let ox = (mw - scaled_w) * 0.5 - sx;
                        let oy = (mh - scaled_h) * 0.5 - sy;
                        let bounds = gtk::graphene::Rect::new(0.0, 0.0, wf as f32, hf as f32);
                        let rr = gtk::gsk::RoundedRect::from_rect(bounds, st.radius as f32);
                        snapshot.push_rounded_clip(&rr);
                        let tex_rect = gtk::graphene::Rect::new(
                            ox as f32,
                            oy as f32,
                            scaled_w as f32,
                            scaled_h as f32,
                        );
                        snapshot.append_scaled_texture(
                            &tex,
                            gtk::gsk::ScalingFilter::Linear,
                            &tex_rect,
                        );
                        snapshot.pop();
                    }
                }
                return;
            }

            let dragging = obj
                .parent()
                .is_some_and(|p| p.has_css_class("dragging") || p.has_css_class("resizing"));
            let wp_tex = st.cache.gpu_texture();
            snapshot_pixel_widget_frame(
                snapshot,
                wi as f64,
                hi as f64,
                &st.kind,
                rstyle,
                dragging,
                wp_tex.as_ref(),
                sx,
                sy,
                mw,
                mh,
            );
        }
    }
}

glib::wrapper! {
    pub struct GlassBackdropWidget(ObjectSubclass<backdrop_imp::GlassBackdropWidgetPriv>)
        @extends gtk::Widget;
}

impl GlassBackdropWidget {
    pub fn clear_cache(&self) {
        if let Ok(mut inner) = self.imp().inner.try_borrow_mut() {
            *inner = None;
        }
    }

    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }
}

/// Builds a GPU-backed frosted / pixel-cached backdrop widget for Desktop Widget cards.
pub fn make_widget_glass_backdrop(
    cache: GlassBackdropCache,
    pos: Rc<Cell<(f64, f64)>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    radius: f64,
    kind: &str,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> GlassBackdropWidget {
    let w: GlassBackdropWidget = glib::Object::new();
    *w.imp().inner.borrow_mut() = Some(WidgetBackdropInner {
        cache,
        pos,
        mon_dims,
        radius,
        kind: kind.to_string(),
        render_style,
    });
    w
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

/// Separable O(W*H) horizontal + vertical box blur over packed RGBA8 reusing a caller-owned scratch buffer.
fn box_blur_rgba_with_tmp(buf: &mut [u8], tmp: &mut [u8], w: usize, h: usize, r: usize) {
    if r == 0 || w < 2 || h < 2 {
        return;
    }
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

    #[test]
    fn stage_cover_and_subregion_paint_from_loaded_wallpaper() {
        let cache = GlassBackdropCache::new();
        assert!(!cache.has_wallpaper());

        let rgba = vec![120u8; 32 * 18 * 4];
        let sharp = rgba_to_cairo_surface(&rgba, 32, 18).unwrap();
        let blurred = rgba_to_cairo_surface(&rgba, 32, 18).unwrap();
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            32,
            18,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &glib::Bytes::from_owned(rgba),
            32 * 4,
        )
        .upcast();
        *cache.inner.borrow_mut() = Some(BlurredWallpaper {
            uri: "mem://test".to_string(),
            sigma: 12,
            surface: Some(blurred),
            sharp_surface: Some(sharp),
            texture,
            surf_w: 32,
            surf_h: 18,
        });
        assert!(cache.has_wallpaper());

        let mut stage_surf =
            cairo::ImageSurface::create(cairo::Format::ARgb32, 240, 160).unwrap();
        {
            let cr = cairo::Context::new(&stage_surf).unwrap();
            assert!(cache.paint_stage_cover(&cr, 240.0, 160.0, true, false));
        }
        stage_surf.flush();
        assert!(stage_surf.data().unwrap().chunks_exact(4).any(|px| px[3] == 255));

        let mut card_surf =
            cairo::ImageSurface::create(cairo::Format::ARgb32, 168, 168).unwrap();
        {
            let cr = cairo::Context::new(&card_surf).unwrap();
            assert!(cache.paint_stage_subregion(
                &cr, 240.0, 160.0, 48.0, 16.0, 0.75, 168.0, 168.0, 24.0, false
            ));
        }
        card_surf.flush();
        assert!(card_surf.data().unwrap().chunks_exact(4).any(|px| px[3] == 255));
        assert_eq!(cache.generation(), 0);
        assert!(!cache.ensure_loaded("mem://test", 12));
        let prev_gen = cache.generation();
        assert!(cache.ensure_loaded("", 12));
        assert_eq!(cache.generation(), prev_gen + 1);
    }
}
