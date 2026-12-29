//! 16-bit Icons8 Color Pixels-inspired pixel-art renderer for Ringo Desktop Widgets.
//!
//! Renders stepped-corner pixel cards with hard offset shadows, nearest-neighbor wallpaper
//! mosaic peeks, accent-synced 5-tone flat cel palettes, pixel analog clock dials,
//! banded retro weather cards with 16x16 pixel weather sprites, segmented pixel battery
//! meters, and quantized pixel sparklines.

use chrono::{Local, Timelike};
use gtk::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::{AppearanceMode, RingoSettingsSnapshot};
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use crate::glass::GlassBackdropCache;

pub const PIXEL_STEP: f64 = 2.0;
pub const PIXEL_SHADOW_OFFSET: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidgetRenderStyle {
    pub pixel_art: bool,
    pub mode: AppearanceMode,
    pub accent_rgb: [u8; 3],
    pub tint: f64,
    pub high_contrast: bool,
    pub enable_animations: bool,
}

impl Default for WidgetRenderStyle {
    fn default() -> Self {
        Self {
            pixel_art: true,
            mode: AppearanceMode::Dark,
            accent_rgb: [0x35, 0x84, 0xe4],
            tint: 0.61,
            high_contrast: false,
            enable_animations: true,
        }
    }
}

impl WidgetRenderStyle {
    pub fn from_settings(s: &RingoSettingsSnapshot) -> Self {
        let accent_rgb =
            ringo_common::color::parse_hex_rgb(&s.accent_hex).unwrap_or([0x35, 0x84, 0xe4]);
        let raw_tint = s.liquid_glass.desktop_widget_tint;
        let tint = if raw_tint.is_finite() {
            raw_tint.clamp(0.0, 1.0)
        } else {
            0.61
        };
        Self {
            pixel_art: s.is_pixel_art_widgets(),
            mode: s.appearance,
            accent_rgb,
            tint,
            high_contrast: s.high_contrast,
            enable_animations: s.enable_animations,
        }
    }
}

/// Alpha values for 16-bit pixel-art desktop widget surfaces synchronized with System Settings
/// (`desktop-widget-tint-strength` / `glass-tint`) and High Contrast mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelWidgetOpacity {
    pub card_fill: f64,
    pub weather_fill: f64,
    pub calendar_header: f64,
    pub clock_face: f64,
    pub battery_track: f64,
    pub border: f64,
    pub bevel_hi_light: f64,
    pub bevel_shade_light: f64,
    pub bevel_hi_dark: f64,
    pub bevel_shade_dark: f64,
    pub shadow: f64,
    pub shadow_dragging: f64,
}

/// Computes synchronized opacity values for pixel-art widget surfaces from a 0.0..=1.0 system
/// tint strength, matching default Liquid Glass `.ringo-widget-card` alpha (`0.18..=0.92`).
pub fn pixel_widget_opacity(tint: f64, high_contrast: bool) -> PixelWidgetOpacity {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        0.61
    };
    if high_contrast {
        return PixelWidgetOpacity {
            card_fill: 1.0,
            weather_fill: 1.0,
            calendar_header: 1.0,
            clock_face: 1.0,
            battery_track: 1.0,
            border: 1.0,
            bevel_hi_light: 0.90,
            bevel_shade_light: 0.80,
            bevel_hi_dark: 0.60,
            bevel_shade_dark: 0.85,
            shadow: 0.40,
            shadow_dragging: 0.52,
        };
    }
    PixelWidgetOpacity {
        card_fill: crate::style::glass_surface_alpha(t, 0.18, 0.92),
        weather_fill: crate::style::glass_surface_alpha(t, 0.22, 0.94),
        calendar_header: crate::style::glass_surface_alpha(t, 0.28, 0.95),
        clock_face: crate::style::glass_surface_alpha(t, 0.30, 0.96),
        battery_track: crate::style::glass_surface_alpha(t, 0.26, 0.94),
        border: crate::style::glass_surface_alpha(t, 0.58, 1.0),
        bevel_hi_light: crate::style::glass_surface_alpha(t, 0.50, 0.90),
        bevel_shade_light: crate::style::glass_surface_alpha(t, 0.24, 0.74),
        bevel_hi_dark: crate::style::glass_surface_alpha(t, 0.30, 0.58),
        bevel_shade_dark: crate::style::glass_surface_alpha(t, 0.26, 0.85),
        shadow: crate::style::glass_surface_alpha(t, 0.16, 0.36),
        shadow_dragging: crate::style::glass_surface_alpha(t, 0.28, 0.50),
    }
}

#[inline]
pub(crate) fn rgb_f(c: [u8; 3]) -> (f64, f64, f64) {
    (
        f64::from(c[0]) / 255.0,
        f64::from(c[1]) / 255.0,
        f64::from(c[2]) / 255.0,
    )
}

#[inline]
pub(crate) fn mix_u8(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        (f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(a[2]) + (f64::from(b[2]) - f64::from(a[2])) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

/// 3-step orthogonal staircase-corner rectangle path (`3p / 2p / 1p` corner cutouts).
pub fn stepped_rect_path(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, p: f64) {
    let p = p.max(1.0);
    cr.new_sub_path();
    if w <= 6.0 * p || h <= 6.0 * p {
        cr.rectangle(x, y, w.max(0.0), h.max(0.0));
        return;
    }
    cr.move_to(x + 3.0 * p, y);
    cr.line_to(x + w - 3.0 * p, y);
    cr.line_to(x + w - 3.0 * p, y + p);
    cr.line_to(x + w - 2.0 * p, y + p);
    cr.line_to(x + w - 2.0 * p, y + 2.0 * p);
    cr.line_to(x + w - p, y + 2.0 * p);
    cr.line_to(x + w - p, y + 3.0 * p);
    cr.line_to(x + w, y + 3.0 * p);
    cr.line_to(x + w, y + h - 3.0 * p);
    cr.line_to(x + w - p, y + h - 3.0 * p);
    cr.line_to(x + w - p, y + h - 2.0 * p);
    cr.line_to(x + w - 2.0 * p, y + h - 2.0 * p);
    cr.line_to(x + w - 2.0 * p, y + h - p);
    cr.line_to(x + w - 3.0 * p, y + h - p);
    cr.line_to(x + w - 3.0 * p, y + h);
    cr.line_to(x + 3.0 * p, y + h);
    cr.line_to(x + 3.0 * p, y + h - p);
    cr.line_to(x + 2.0 * p, y + h - p);
    cr.line_to(x + 2.0 * p, y + h - 2.0 * p);
    cr.line_to(x + p, y + h - 2.0 * p);
    cr.line_to(x + p, y + h - 3.0 * p);
    cr.line_to(x, y + h - 3.0 * p);
    cr.line_to(x, y + 3.0 * p);
    cr.line_to(x + p, y + 3.0 * p);
    cr.line_to(x + p, y + 2.0 * p);
    cr.line_to(x + 2.0 * p, y + 2.0 * p);
    cr.line_to(x + 2.0 * p, y + p);
    cr.line_to(x + 3.0 * p, y + p);
    cr.close_path();
}

/// Exact interior path fitting seamlessly inside a `p`-thick 3-step outline around `(x, y, w, h)`.
pub(crate) fn stepped_inner_rect_path(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, p: f64) {
    let p = p.max(1.0);
    let ix = x + p;
    let iy = y + p;
    let iw = (w - 2.0 * p).max(0.0);
    let ih = (h - 2.0 * p).max(0.0);
    cr.new_sub_path();
    if iw <= 4.0 * p || ih <= 4.0 * p {
        cr.rectangle(ix, iy, iw, ih);
        return;
    }
    // 2-step chamfer (2p / 1p) matching rows 1..h-1 inside the 3-step outer border.
    cr.move_to(ix + 2.0 * p, iy);
    cr.line_to(ix + iw - 2.0 * p, iy);
    cr.line_to(ix + iw - 2.0 * p, iy + p);
    cr.line_to(ix + iw - p, iy + p);
    cr.line_to(ix + iw - p, iy + 2.0 * p);
    cr.line_to(ix + iw, iy + 2.0 * p);
    cr.line_to(ix + iw, iy + ih - 2.0 * p);
    cr.line_to(ix + iw - p, iy + ih - 2.0 * p);
    cr.line_to(ix + iw - p, iy + ih - p);
    cr.line_to(ix + iw - 2.0 * p, iy + ih - p);
    cr.line_to(ix + iw - 2.0 * p, iy + ih);
    cr.line_to(ix + 2.0 * p, iy + ih);
    cr.line_to(ix + 2.0 * p, iy + ih - p);
    cr.line_to(ix + p, iy + ih - p);
    cr.line_to(ix + p, iy + ih - 2.0 * p);
    cr.line_to(ix, iy + ih - 2.0 * p);
    cr.line_to(ix, iy + 2.0 * p);
    cr.line_to(ix + p, iy + 2.0 * p);
    cr.line_to(ix + p, iy + p);
    cr.line_to(ix + 2.0 * p, iy + p);
    cr.close_path();
}

/// Fills an exact `p`-thick orthogonal stepped pixel outline around `(x, y, w, h)`.
pub(crate) fn draw_stepped_outline(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, p: f64) {
    let p = p.max(1.0);
    if w <= 6.0 * p || h <= 6.0 * p {
        cr.rectangle(x, y, w, p);
        cr.rectangle(x, y + h - p, w, p);
        cr.rectangle(x, y + p, p, (h - 2.0 * p).max(0.0));
        cr.rectangle(x + w - p, y + p, p, (h - 2.0 * p).max(0.0));
        let _ = cr.fill();
        return;
    }
    // Straight edges
    cr.rectangle(x + 3.0 * p, y, w - 6.0 * p, p);
    cr.rectangle(x + 3.0 * p, y + h - p, w - 6.0 * p, p);
    cr.rectangle(x, y + 3.0 * p, p, h - 6.0 * p);
    cr.rectangle(x + w - p, y + 3.0 * p, p, h - 6.0 * p);
    // 4×2 stepped corner blocks
    let corners = [
        (x + 2.0 * p, y + p),
        (x + p, y + 2.0 * p),
        (x + w - 3.0 * p, y + p),
        (x + w - 2.0 * p, y + 2.0 * p),
        (x + 2.0 * p, y + h - 2.0 * p),
        (x + p, y + h - 3.0 * p),
        (x + w - 3.0 * p, y + h - 2.0 * p),
        (x + w - 2.0 * p, y + h - 3.0 * p),
    ];
    for (cx, cy) in corners {
        cr.rectangle(cx, cy, p, p);
    }
    let _ = cr.fill();
}

/// Computes integer Bresenham points from `(x0, y0)` to `(x1, y1)` inclusive.
pub fn bresenham_points(mut x0: i32, mut y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut out = Vec::with_capacity((dx.max(-dy) + 1) as usize);
    loop {
        out.push((x0, y0));
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
    out
}

pub(crate) fn draw_pixel_line(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    p: f64,
    thick: bool,
) {
    for (gx, gy) in bresenham_points(x0, y0, x1, y1) {
        let px = ox + f64::from(gx) * p;
        let py = oy + f64::from(gy) * p;
        if thick {
            cr.rectangle(px, py, p * 1.5, p * 1.5);
        } else {
            cr.rectangle(px, py, p, p);
        }
    }
    let _ = cr.fill();
}

pub(crate) fn draw_sprite_grid(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    p: f64,
    rows: &[&str],
    palette: &[(u8, [f64; 3])],
) {
    for (gy, row) in rows.iter().enumerate() {
        for (gx, b) in row.bytes().enumerate() {
            if b == b'.' {
                continue;
            }
            if let Some((_, rgb)) = palette.iter().find(|(k, _)| *k == b) {
                cr.set_source_rgb(rgb[0], rgb[1], rgb[2]);
                cr.rectangle(ox + (gx as f64) * p, oy + (gy as f64) * p, p, p);
                let _ = cr.fill();
            }
        }
    }
}

/// Draws the 16-bit pixel-art widget card backdrop, hard offset drop shadow, stepped bevel,
/// and stepped outer outline.
#[allow(clippy::too_many_arguments)]
pub fn draw_pixel_widget_frame(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    kind: &str,
    style: WidgetRenderStyle,
    dragging: bool,
    glass_cache: &GlassBackdropCache,
    screen_x: f64,
    screen_y: f64,
    mon_w: f64,
    mon_h: f64,
) {
    draw_pixel_widget_frame_with_backdrop(cr, w, h, kind, style, dragging, |ctx, cw, ch| {
        glass_cache.paint_pixelated_region(ctx, cw, ch, screen_x, screen_y, mon_w, mon_h);
    });
}

/// Draws the 16-bit pixel-art widget card frame using a caller-provided wallpaper mosaic
/// painter for translucent interiors.
pub(crate) fn draw_pixel_widget_frame_with_backdrop<F>(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    kind: &str,
    style: WidgetRenderStyle,
    dragging: bool,
    paint_backdrop: F,
) where
    F: FnOnce(&cairo::Context, f64, f64),
{
    if w <= 8.0 || h <= 8.0 {
        return;
    }
    let p = PIXEL_STEP;
    let cw = (w - PIXEL_SHADOW_OFFSET).max(16.0);
    let ch = (h - PIXEL_SHADOW_OFFSET).max(16.0);

    let pal = icons8_accent_palette(style.accent_rgb);
    let [ink, _shadow, accent, tint, paper] = pal;
    let (ink_r, ink_g, ink_b) = rgb_f(ink);
    let (acc_r, acc_g, acc_b) = rgb_f(accent);
    let (tint_r, tint_g, tint_b) = rgb_f(tint);
    let (paper_r, paper_g, paper_b) = rgb_f(paper);
    let is_light = style.mode == AppearanceMode::Light;

    let t = if style.tint.is_finite() {
        style.tint.clamp(0.0, 1.0)
    } else {
        0.61
    };
    let op = pixel_widget_opacity(t, style.high_contrast);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // 1. Hard offset pixel drop shadow clipped cleanly outside the card body `(0, 0, cw, ch)`.
    {
        let _ = cr.save();
        cr.push_group();
        stepped_rect_path(cr, PIXEL_SHADOW_OFFSET, PIXEL_SHADOW_OFFSET, cw, ch, p);
        cr.set_source_rgba(ink_r, ink_g, ink_b, if dragging { op.shadow_dragging } else { op.shadow });
        let _ = cr.fill();

        cr.set_operator(cairo::Operator::Clear);
        stepped_rect_path(cr, 0.0, 0.0, cw, ch, p);
        let _ = cr.fill();

        let _ = cr.pop_group_to_source();
        let _ = cr.paint();
        let _ = cr.restore();
    }

    // 2. Nearest-neighbor pixelated wallpaper mosaic peek underneath translucent surfaces.
    if !style.high_contrast {
        let _ = cr.save();
        stepped_inner_rect_path(cr, 0.0, 0.0, cw, ch, p);
        cr.clip();
        paint_backdrop(cr, cw, ch);
        let _ = cr.restore();
    }

    // 3. Card interior surface & 16-bit flat color styling.
    {
        let _ = cr.save();
        stepped_inner_rect_path(cr, 0.0, 0.0, cw, ch, p);
        cr.clip();

        match kind {
            "weather" => {
                // 3 flat horizontal 16-bit sky color bands with stepped brick seams.
                let bands: [[u8; 3]; 3] = if is_light {
                    [[46, 116, 198], [74, 152, 224], [112, 184, 240]]
                } else {
                    [[22, 42, 84], [32, 64, 118], [46, 88, 146]]
                };
                let y1 = ((ch * 0.36) / p).round() * p;
                let y2 = ((ch * 0.70) / p).round() * p;

                // Paint sky bands + brick teeth opaquely into a group so teeth replace band
                // edges cleanly without double-blending seam artifacts at low opacity.
                cr.push_group();
                let paint_band = |c: [u8; 3], y_top: f64, y_bot: f64| {
                    let (r, g, b) = rgb_f(c);
                    cr.set_source_rgb(r, g, b);
                    cr.rectangle(0.0, y_top, cw, (y_bot - y_top).max(0.0));
                    let _ = cr.fill();
                };
                paint_band(bands[0], 0.0, y1);
                paint_band(bands[1], y1, y2);
                paint_band(bands[2], y2, ch);

                // Stepped brick tooth transitions between sky bands
                let (b1r, b1g, b1b) = rgb_f(bands[1]);
                let (b2r, b2g, b2b) = rgb_f(bands[2]);
                let mut bx = p * 2.0;
                while bx + 4.0 < cw - p * 2.0 {
                    cr.set_source_rgb(b1r, b1g, b1b);
                    cr.rectangle(bx, y1 - p, 4.0, p);
                    let _ = cr.fill();
                    cr.set_source_rgb(b2r, b2g, b2b);
                    cr.rectangle(bx + 4.0, y2 - p, 4.0, p);
                    let _ = cr.fill();
                    bx += 12.0;
                }
                let _ = cr.pop_group_to_source();
                let _ = cr.paint_with_alpha(op.weather_fill);

                // Crisp 2x2 pixel stars in the dark night sky band
                if !is_light {
                    cr.set_source_rgba(1.0, 0.96, 0.76, 0.92);
                    for (sx, sy) in [
                        (cw - 44.0, 12.0),
                        (cw - 24.0, 20.0),
                        (cw - 62.0, 24.0),
                        (cw - 32.0, 38.0),
                    ] {
                        if sx > 52.0 && sy < ch - 12.0 {
                            cr.rectangle(sx, sy, p, p);
                        }
                    }
                    let _ = cr.fill();
                }

                // Top inner sky highlight
                let sky_hi_a = if style.high_contrast {
                    if is_light { 0.35 } else { 0.16 }
                } else if is_light {
                    0.20 + 0.18 * t
                } else {
                    0.10 + 0.08 * t
                };
                cr.set_source_rgba(1.0, 1.0, 1.0, sky_hi_a);
                cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                let _ = cr.fill();
            }
            "calendar" => {
                // Crimson 16-bit calendar header strip
                let hdr_h = 28.0;
                let (hr, hg, hb) = if is_light {
                    rgb_f([0xbe, 0x25, 0x40])
                } else {
                    rgb_f([0xa9, 0x23, 0x3d])
                };
                cr.set_source_rgba(hr, hg, hb, op.calendar_header);
                cr.rectangle(0.0, 0.0, cw, hdr_h);
                let _ = cr.fill();

                // Lighter red 2px top highlight inside header
                let hdr_hi_a = if style.high_contrast {
                    0.85
                } else {
                    0.30 + 0.55 * t
                };
                cr.set_source_rgba(0.88, 0.29, 0.39, hdr_hi_a);
                cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                let _ = cr.fill();

                // 2px ink divider below crimson header
                cr.set_source_rgba(ink_r, ink_g, ink_b, op.border);
                cr.rectangle(0.0, hdr_h, cw, p);
                let _ = cr.fill();

                // Two 4x4 pixel binding pegs on right side of header
                let peg_inner_a = if style.high_contrast {
                    1.0
                } else {
                    0.55 + 0.45 * t
                };
                for peg_x in [cw - 30.0, cw - 18.0] {
                    if peg_x > 84.0 {
                        cr.set_source_rgba(ink_r, ink_g, ink_b, op.border);
                        cr.rectangle(peg_x - p, 8.0, 6.0, 6.0);
                        let _ = cr.fill();
                        cr.set_source_rgba(paper_r, paper_g, paper_b, peg_inner_a);
                        cr.rectangle(peg_x, 10.0, 4.0, 4.0);
                        let _ = cr.fill();
                    }
                }

                // Body only below the divider so header/body alphas never double-blend
                let dark_body = mix_u8(ink, [20, 22, 32], 0.55);
                if is_light {
                    cr.set_source_rgba(paper_r, paper_g, paper_b, op.card_fill);
                } else {
                    let (dr, dg, db) = rgb_f(dark_body);
                    cr.set_source_rgba(dr, dg, db, op.card_fill);
                }
                cr.rectangle(0.0, hdr_h + p, cw, (ch - hdr_h - p).max(0.0));
                let _ = cr.fill();
            }
            "ipod" => {
                // 16-bit brushed metallic iPod Classic chassis with stepped bevel and corner rivets.
                let body_rgb = if is_light {
                    mix_u8(paper, [224, 229, 238], 0.65)
                } else {
                    mix_u8(ink, [36, 40, 52], 0.58)
                };
                let (br, bg, bb) = rgb_f(body_rgb);
                cr.set_source_rgba(br, bg, bb, op.card_fill);
                cr.rectangle(0.0, 0.0, cw, ch);
                let _ = cr.fill();

                if is_light {
                    cr.set_source_rgba(1.0, 1.0, 1.0, op.bevel_hi_light);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    let shade = mix_u8(tint, [146, 156, 174], 0.55);
                    let (sr, sg, sb) = rgb_f(shade);
                    cr.set_source_rgba(sr, sg, sb, op.bevel_shade_light);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                } else {
                    let bevel_hi = mix_u8(tint, [148, 160, 182], 0.50);
                    let (bhr, bhg, bhb) = rgb_f(bevel_hi);
                    cr.set_source_rgba(bhr, bhg, bhb, op.bevel_hi_dark);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    cr.set_source_rgba(ink_r, ink_g, ink_b, op.bevel_shade_dark);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                }

                // Subtle brushed horizontal metallic band across upper LCD bezel
                cr.set_source_rgba(1.0, 1.0, 1.0, if is_light { 0.18 } else { 0.08 });
                cr.rectangle(3.0 * p, 3.0 * p, (cw - 6.0 * p).max(0.0), p);
                let _ = cr.fill();

                let pip_a = if style.high_contrast {
                    0.58
                } else {
                    0.26 + 0.28 * t
                };
                cr.set_source_rgba(acc_r, acc_g, acc_b, pip_a);
                for (px, py) in [
                    (2.0 * p, 2.0 * p),
                    (cw - 3.0 * p, 2.0 * p),
                    (2.0 * p, ch - 3.0 * p),
                    (cw - 3.0 * p, ch - 3.0 * p),
                ] {
                    cr.rectangle(px, py, p, p);
                }
                let _ = cr.fill();
            }
            _ => {
                if is_light {
                    cr.set_source_rgba(paper_r, paper_g, paper_b, op.card_fill);
                    cr.rectangle(0.0, 0.0, cw, ch);
                    let _ = cr.fill();

                    // Pure white top & left 2px inner pixel bevel
                    cr.set_source_rgba(1.0, 1.0, 1.0, op.bevel_hi_light);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    // Tint bottom & right 2px inner pixel shade bevel
                    cr.set_source_rgba(tint_r, tint_g, tint_b, op.bevel_shade_light);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    // Subtle 2x2 accent corner pips inside corners
                    let pip_a = if style.high_contrast {
                        0.54
                    } else {
                        0.24 + 0.30 * t
                    };
                    cr.set_source_rgba(acc_r, acc_g, acc_b, pip_a);
                    for (px, py) in [
                        (2.0 * p, 2.0 * p),
                        (cw - 3.0 * p, 2.0 * p),
                        (2.0 * p, ch - 3.0 * p),
                        (cw - 3.0 * p, ch - 3.0 * p),
                    ] {
                        cr.rectangle(px, py, p, p);
                    }
                    let _ = cr.fill();
                } else {
                    let dark_body = mix_u8(ink, [20, 22, 32], 0.55);
                    let (dr, dg, db) = rgb_f(dark_body);
                    cr.set_source_rgba(dr, dg, db, op.card_fill);
                    cr.rectangle(0.0, 0.0, cw, ch);
                    let _ = cr.fill();

                    let bevel_hi = mix_u8(accent, tint, 0.35);
                    let (bhr, bhg, bhb) = rgb_f(bevel_hi);
                    cr.set_source_rgba(bhr, bhg, bhb, op.bevel_hi_dark);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    cr.set_source_rgba(ink_r, ink_g, ink_b, op.bevel_shade_dark);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();

                    let pip_a = if style.high_contrast {
                        0.60
                    } else {
                        0.28 + 0.32 * t
                    };
                    cr.set_source_rgba(tint_r, tint_g, tint_b, pip_a);
                    for (px, py) in [
                        (2.0 * p, 2.0 * p),
                        (cw - 3.0 * p, 2.0 * p),
                        (2.0 * p, ch - 3.0 * p),
                        (cw - 3.0 * p, ch - 3.0 * p),
                    ] {
                        cr.rectangle(px, py, p, p);
                    }
                    let _ = cr.fill();
                }
            }
        }

        let _ = cr.restore();
    }

    // 4. Crisp 2px stepped outer border.
    if dragging {
        cr.set_source_rgb(acc_r, acc_g, acc_b);
        draw_stepped_outline(cr, 0.0, 0.0, cw, ch, p);
    } else if is_light {
        cr.set_source_rgba(ink_r, ink_g, ink_b, op.border);
        draw_stepped_outline(cr, 0.0, 0.0, cw, ch, p);
    } else {
        cr.set_source_rgba(ink_r, ink_g, ink_b, op.border);
        draw_stepped_outline(cr, 0.0, 0.0, cw, ch, p);
        let top_hl_a = if style.high_contrast {
            0.28
        } else {
            0.24 + 0.12 * (1.0 - t)
        };
        cr.set_source_rgba(tint_r, tint_g, tint_b, top_hl_a);
        cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
        let _ = cr.fill();
    }

    let _ = cr.restore();
}

/// Draws a stepped 16-bit pixel snap preview frame during grid-snapped drag.
pub fn draw_pixel_snap_rect(
    cr: &cairo::Context,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    accent_rgb: [u8; 3],
) {
    let p = PIXEL_STEP;
    let cw = (sw - PIXEL_SHADOW_OFFSET).max(16.0);
    let ch = (sh - PIXEL_SHADOW_OFFSET).max(16.0);
    let [_, _, accent, _, _] = icons8_accent_palette(accent_rgb);
    let (r, g, b) = rgb_f(accent);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);
    stepped_rect_path(cr, sx, sy, cw, ch, p);
    cr.set_source_rgba(r, g, b, 0.18);
    let _ = cr.fill();
    cr.set_source_rgba(r, g, b, 0.92);
    draw_stepped_outline(cr, sx, sy, cw, ch, p);
    let _ = cr.restore();
}

/// Draws a 16-bit pixel-art analog clock dial directly onto a Cairo context.
pub(crate) fn draw_pixel_analog_clock_dial(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: WidgetRenderStyle,
) {
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let [ink, shadow, accent, tint, paper] = icons8_accent_palette(st.accent_rgb);
    let is_light = st.mode == AppearanceMode::Light;
    let p = PIXEL_STEP;
    let cols = (w / p).floor() as i32;
    let rows = (h / p).floor() as i32;
    if cols < 8 || rows < 8 {
        return;
    }
    let cx = cols / 2;
    let cy = rows / 2;
    let rad = (cx.min(cy) - 1) as f64;
    let ox = (w - (cols as f64) * p) * 0.5;
    let oy = (h - (rows as f64) * p) * 0.5;

    let face_c = if is_light {
        [250u8, 250, 253]
    } else {
        mix_u8(ink, [26, 28, 40], 0.50)
    };
    let bevel_c = if is_light { tint } else { shadow };
    let hand_c = if is_light { ink } else { paper };

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // Rasterize pixel bezel, bevel ring, and dial face on integer grid.
    for gy in 0..rows {
        for gx in 0..cols {
            let dx = (gx - cx) as f64 + 0.5;
            let dy = (gy - cy) as f64 + 0.5;
            let dist = dx.hypot(dy);
            if dist <= rad {
                let (c, alpha) = if dist >= rad - 1.15 {
                    (ink, op.border)
                } else if dist >= rad - 2.15 {
                    (bevel_c, op.clock_face)
                } else {
                    (face_c, op.clock_face)
                };
                let (r, g, b) = rgb_f(c);
                cr.set_source_rgba(r, g, b, alpha);
                cr.rectangle(ox + (gx as f64) * p, oy + (gy as f64) * p, p, p);
                let _ = cr.fill();
            }
        }
    }

    // 12 hour markers
    for hour in 0..12 {
        let ang = (hour as f64) * PI / 6.0;
        let dist = rad - 4.0;
        let mx = cx + (ang.sin() * dist).round() as i32;
        let my = cy - (ang.cos() * dist).round() as i32;
        if hour == 0 {
            let (r, g, b) = rgb_f(accent);
            cr.set_source_rgb(r, g, b);
            cr.rectangle(ox + ((mx - 1) as f64) * p, oy + (my as f64) * p, 2.0 * p, 2.0 * p);
        } else if hour % 3 == 0 {
            let (r, g, b) = rgb_f(hand_c);
            cr.set_source_rgb(r, g, b);
            cr.rectangle(ox + (mx as f64) * p, oy + (my as f64) * p, 1.5 * p, 1.5 * p);
        } else {
            let (r, g, b) = rgb_f(hand_c);
            cr.set_source_rgba(r, g, b, 0.65);
            cr.rectangle(ox + (mx as f64) * p, oy + (my as f64) * p, p, p);
        }
        let _ = cr.fill();
    }

    let now = Local::now();
    let hour_ang = (((now.hour() % 12) as f64) + (now.minute() as f64) / 60.0) * PI / 6.0;
    let min_ang = ((now.minute() as f64) + (now.second() as f64) / 60.0) * PI / 30.0;
    let sec_ang = (now.second() as f64) * PI / 30.0;

    let hand_tip = |ang: f64, frac: f64| -> (i32, i32) {
        (
            cx + (ang.sin() * rad * frac).round() as i32,
            cy - (ang.cos() * rad * frac).round() as i32,
        )
    };

    let (hr, hg, hb) = rgb_f(hand_c);
    cr.set_source_rgb(hr, hg, hb);
    let (hx, hy) = hand_tip(hour_ang, 0.48);
    draw_pixel_line(cr, ox, oy, cx, cy, hx, hy, p, true);

    let (mx, my) = hand_tip(min_ang, 0.68);
    draw_pixel_line(cr, ox, oy, cx, cy, mx, my, p, false);

    let sec_c = if is_light { [0xd9u8, 0x38, 0x29] } else { accent };
    let (sr, sg, sb) = rgb_f(sec_c);
    cr.set_source_rgb(sr, sg, sb);
    let (sx, sy) = hand_tip(sec_ang, 0.74);
    draw_pixel_line(cr, ox, oy, cx, cy, sx, sy, p, false);

    // 2x2 center hub
    cr.set_source_rgb(hr, hg, hb);
    cr.rectangle(ox + ((cx - 1) as f64) * p, oy + ((cy - 1) as f64) * p, 2.0 * p, 2.0 * p);
    let _ = cr.fill();

    let _ = cr.restore();
}

/// Draws a 92x92 (`46x46` grid at `p=2`) 16-bit pixel-art analog clock dial.
pub fn build_pixel_analog_clock_dial(style: Rc<Cell<WidgetRenderStyle>>) -> gtk::DrawingArea {
    let dial = gtk::DrawingArea::new();
    dial.set_content_width(92);
    dial.set_content_height(92);
    dial.set_halign(gtk::Align::Center);
    dial.set_valign(gtk::Align::Center);

    dial.set_draw_func(move |_da, cr, w, h| {
        draw_pixel_analog_clock_dial(cr, w as f64, h as f64, style.get());
    });

    let weak = dial.downgrade();
    glib::timeout_add_seconds_local(1, move || {
        let Some(d) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if d.is_mapped() {
            d.queue_draw();
        }
        glib::ControlFlow::Continue
    });

    dial
}

/// Maps weather icon names from `weather_code_to_ja` to 7 hand-crafted 16x16 sprite families.
pub fn pixel_weather_sprite_kind(icon_name: &str) -> &'static str {
    if icon_name.contains("clear") {
        "clear"
    } else if icon_name.contains("few-clouds") {
        "few-clouds"
    } else if icon_name.contains("overcast") {
        "overcast"
    } else if icon_name.contains("fog") {
        "fog"
    } else if icon_name.contains("snow") {
        "snow"
    } else if icon_name.contains("storm") {
        "storm"
    } else if icon_name.contains("showers") || icon_name.contains("rain") {
        "rain"
    } else {
        "few-clouds"
    }
}

/// Draws a 16x16 16-bit pixel weather sprite at `(ox, oy)` with pixel scale `step`.
pub(crate) fn draw_pixel_weather_sprite(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    step: f64,
    icon_name: &str,
    st: WidgetRenderStyle,
) {
    let [ink, _, _, _, _] = icons8_accent_palette(st.accent_rgb);
    let (ir, ig, ib) = rgb_f(ink);
    let outline = [ir, ig, ib];

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    let palette: &[(u8, [f64; 3])] = &[
        (b'0', outline),
        (b'Y', [1.00, 0.82, 0.22]), // sun yellow
        (b'O', [0.95, 0.56, 0.14]), // sun amber
        (b'W', [0.98, 0.99, 1.00]), // bright cloud white
        (b'S', [0.76, 0.85, 0.95]), // cloud shade
        (b'D', [0.42, 0.50, 0.62]), // storm cloud dark
        (b'C', [0.46, 0.86, 1.00]), // rain cyan
        (b'B', [0.22, 0.62, 0.95]), // rain blue
        (b'M', [0.85, 0.91, 0.98]), // mist / snow highlight
    ];

    let rows: [&str; 16] = match pixel_weather_sprite_kind(icon_name) {
        "clear" => [
            ".......00.......",
            "..0....YY....0..",
            "...0..0YY0..0...",
            ".....0OOOO0.....",
            "....0OYYYYO0....",
            "...0OYYYYYYO0...",
            ".0.0OYYYYYYO0.0.",
            "0Y0OYYYYYYYYO0Y0",
            "0Y0OYYYYYYYYO0Y0",
            ".0.0OYYYYYYO0.0.",
            "...0OYYYYYYO0...",
            "....0OYYYYO0....",
            ".....0OOOO0.....",
            "...0..0YY0..0...",
            "..0....YY....0..",
            ".......00.......",
        ],
        "overcast" => [
            "................",
            ".....0000.......",
            "....0WWWW000....",
            "...0WWWWWWWW0...",
            "..0WWWWWWWWWW0..",
            ".0WWWWWWWWSSSS0.",
            ".0SSSSWW0000SS0.",
            "..000000WWWW00..",
            "...0000WWWWWW0..",
            "..0WWWWWWWWWWW0.",
            ".0WWWWWWWWWWWW0.",
            "0WWWWWWWWWWSSSS0",
            "0SSSSSSSSSSSSSS0",
            ".00000000000000.",
            "................",
            "................",
        ],
        "fog" => [
            "................",
            "....0000........",
            "...0WWWW000.....",
            "..0WWWWWWWW00...",
            ".0WWWWWWWWWWW0..",
            "0WWWWWWWWSSSSS0.",
            "0SSSSSSSSSSSSS0.",
            ".0000000000000..",
            "................",
            ".0MMMMM0.0MMMM0.",
            "................",
            "..0MMMMMM0.0MM0.",
            "................",
            ".0MMM0.0MMMMMM0.",
            "................",
            "................",
        ],
        "rain" => [
            ".....0000.......",
            "....0WWWW000....",
            "...0WWWWWWWW0...",
            "..0WWWWWWWWWW0..",
            ".0WWWWWWWWWWW00.",
            "0WWWWWWWWWWWWWW0",
            "0SSSSSSSSSSSSSS0",
            ".00000000000000.",
            "................",
            "..0C0...0C0..0C0",
            "..0B0...0B0..0B0",
            "....0C0...0C0...",
            "....0B0...0B0...",
            "..0C0...0C0.....",
            "..0B0...0B0.....",
            "................",
        ],
        "snow" => [
            ".....0000.......",
            "....0WWWW000....",
            "...0WWWWWWWW0...",
            "..0WWWWWWWWWW0..",
            ".0WWWWWWWWWWW00.",
            "0WWWWWWWWWWWWWW0",
            "0SSSSSSSSSSSSSS0",
            ".00000000000000.",
            "................",
            "..M.M.....M.M...",
            "...W.......W....",
            "..M.M..M..M.M...",
            "......M.M.......",
            ".......W........",
            "......M.M.......",
            "................",
        ],
        "storm" => [
            ".....0000.......",
            "....0SSSS000....",
            "...0SSSSSSSS0...",
            "..0SSSDDDDDSS0..",
            ".0SSDDDDDDDDDD0.",
            "0DDDDDDDDDDDDDD0",
            ".00000000000000.",
            ".......0YY0.....",
            "......0YY0......",
            ".....0YYY0......",
            "....0YYYYY0.....",
            "......0YY0......",
            ".....0YY0.......",
            "....0YO0........",
            "...000..........",
            "................",
        ],
        _ => [
            "....00..........",
            ".0..YY..0.......",
            "..00OO00........",
            "..0YYYY0........",
            ".0OYYYYO0000....",
            "..0OYY0WWWWWW0..",
            "..0000WWWWWWWW0.",
            "....0WWWWWWWWWW0",
            "...0WWWWWWWWWWW0",
            "..0WWWWWWWWSSSS0",
            "..0SSSSSSSSSSSS0",
            "...000000000000.",
            "................",
            "................",
            "................",
            "................",
        ],
    };

    draw_sprite_grid(cr, ox, oy, step, &rows, palette);
    let _ = cr.restore();
}

/// Builds a 32x32 (`16x16` sprite at `p=2`) 16-bit pixel weather icon.
pub fn build_pixel_weather_icon(
    icon_name: Rc<RefCell<String>>,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(32);
    area.set_content_height(32);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, w, h| {
        let ox = ((w as f64 - 32.0) * 0.5).floor();
        let oy = ((h as f64 - 32.0) * 0.5).floor();
        let cur = icon_name.borrow();
        draw_pixel_weather_sprite(cr, ox, oy, PIXEL_STEP, &cur, style.get());
    });

    area
}

/// Draws a 10-cell discrete segmented 16-bit battery meter directly onto a Cairo context.
pub(crate) fn draw_pixel_battery_bar(
    cr: &cairo::Context,
    wf: f64,
    hf: f64,
    percentage: f64,
    charging: bool,
    st: WidgetRenderStyle,
) {
    if wf < 28.0 || hf < 10.0 {
        return;
    }
    let pct = percentage.clamp(0.0, 100.0);
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let [ink, shadow, accent, _tint, _paper] = icons8_accent_palette(st.accent_rgb);
    let is_light = st.mode == AppearanceMode::Light;
    let (ir, ig, ib) = rgb_f(ink);
    let p = PIXEL_STEP;
    let body_w = (wf - p * 2.0).floor();
    let body_h = 12.0_f64.min(hf);
    let y0 = ((hf - body_h) * 0.5).floor();

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // Shell interior background + non-overlapping 2px pixel outline + right nub
    let bg = if is_light {
        [0xe2u8, 0xe5, 0xec]
    } else {
        mix_u8(ink, [20, 22, 32], 0.45)
    };
    let (br, bgc, bb) = rgb_f(bg);
    cr.set_source_rgba(br, bgc, bb, op.battery_track);
    cr.rectangle(p, y0 + p, (body_w - 2.0 * p).max(0.0), (body_h - 2.0 * p).max(0.0));
    let _ = cr.fill();

    cr.set_source_rgba(ir, ig, ib, op.border);
    cr.rectangle(0.0, y0, body_w, p);
    cr.rectangle(0.0, y0 + body_h - p, body_w, p);
    cr.rectangle(0.0, y0 + p, p, (body_h - 2.0 * p).max(0.0));
    cr.rectangle(body_w - p, y0 + p, p, (body_h - 2.0 * p).max(0.0));
    // Terminal nub
    cr.rectangle(body_w, y0 + p, p, (body_h - 2.0 * p).max(p));
    let _ = cr.fill();

    // 10 discrete cells inside the shell
    let cells = 10usize;
    let inner_x = p * 2.0;
    let inner_w = (body_w - p * 4.0).max(10.0);
    let gap = p;
    let cell_w = ((inner_w - gap * (cells as f64 - 1.0)) / (cells as f64)).max(2.0);
    let cell_y = y0 + p * 2.0;
    let cell_h = (body_h - p * 4.0).max(2.0);
    let lit = ((pct / 100.0) * cells as f64).round() as usize;

    let fill_c = if charging {
        accent
    } else if pct >= 40.0 {
        [0x2eu8, 0xcc, 0x5c]
    } else if pct >= 20.0 {
        [0xf5u8, 0xa6, 0x23]
    } else {
        [0xf0u8, 0x44, 0x38]
    };
    let hi_c = mix_u8(fill_c, [255, 255, 255], 0.35);
    let dim_c = if is_light { [0xc8u8, 0xce, 0xd8] } else { shadow };

    let (fr, fg, fb) = rgb_f(fill_c);
    let (hr, hg, hb) = rgb_f(hi_c);
    let (dr, dg, db) = rgb_f(dim_c);

    for i in 0..cells {
        let cx = inner_x + (i as f64) * (cell_w + gap);
        if i < lit {
            cr.set_source_rgb(fr, fg, fb);
            cr.rectangle(cx, cell_y, cell_w, cell_h);
            let _ = cr.fill();
            cr.set_source_rgb(hr, hg, hb);
            cr.rectangle(cx, cell_y, cell_w, p.min(cell_h));
            let _ = cr.fill();
        } else {
            cr.set_source_rgba(dr, dg, db, 0.45);
            cr.rectangle(cx, cell_y, cell_w, cell_h);
            let _ = cr.fill();
        }
    }

    let _ = cr.restore();
}

/// Builds a 10-cell discrete segmented 16-bit battery meter (`height = 14px`).
pub fn build_pixel_battery_bar(
    percentage: f64,
    charging: bool,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_height(14);
    area.set_hexpand(true);

    let pct = percentage.clamp(0.0, 100.0);
    area.set_draw_func(move |_da, cr, w, h| {
        draw_pixel_battery_bar(cr, w as f64, h as f64, pct, charging, style.get());
    });

    area
}

/// Builds a 16x16 (`8x8` grid at `p=2`) 16-bit battery/lightning mini icon.
pub fn build_pixel_battery_mini_icon(
    charging: bool,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(16);
    area.set_content_height(16);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, _w, _h| {
        let st = style.get();
        let [ink, _shadow, accent, tint, paper] = icons8_accent_palette(st.accent_rgb);
        let outline = if st.mode == AppearanceMode::Light {
            rgb_f(ink)
        } else {
            rgb_f(paper)
        };
        let fill = if charging {
            rgb_f([0xf5, 0xc2, 0x22])
        } else {
            rgb_f(accent)
        };
        let hi = rgb_f(tint);
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [outline.0, outline.1, outline.2]),
            (b'F', [fill.0, fill.1, fill.2]),
            (b'T', [hi.0, hi.1, hi.2]),
        ];
        let rows: [&str; 8] = if charging {
            [
                "....00..",
                "...0FF0.",
                "..0FT0..",
                ".0FFFF0.",
                ".00FF0..",
                "..0FF0..",
                "..0F0...",
                "..00....",
            ]
        } else {
            [
                "..0000..",
                ".00FF00.",
                ".0TTTT0.",
                ".0FFFF0.",
                ".0FFFF0.",
                ".0FFFF0.",
                ".0FFFF0.",
                ".000000.",
            ]
        };
        draw_sprite_grid(cr, 0.0, 0.0, PIXEL_STEP, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Builds a 24x24 (`12x12` grid at `p=2`) 16-bit AC power plug icon for desktop fallback.
pub fn build_pixel_ac_icon(style: Rc<Cell<WidgetRenderStyle>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(24);
    area.set_content_height(24);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, _w, _h| {
        let st = style.get();
        let [ink, shadow, accent, tint, _paper] = icons8_accent_palette(st.accent_rgb);
        let (ir, ig, ib) = rgb_f(ink);
        let (sr, sg, sb) = rgb_f(shadow);
        let (ar, ag, ab) = rgb_f(accent);
        let (tr, tg, tb) = rgb_f(tint);
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [ir, ig, ib]),
            (b'S', [sr, sg, sb]),
            (b'A', [ar, ag, ab]),
            (b'T', [tr, tg, tb]),
            (b'Y', [0.96, 0.78, 0.22]),
        ];
        let rows: [&str; 12] = [
            "...00..00...",
            "...0Y..Y0...",
            "...0Y..Y0...",
            "..00000000..",
            ".0TTTTTTTT0.",
            ".0AAAAAAAA0.",
            ".0AAAAAAAA0.",
            "..0SSSSSS0..",
            "...00SS00...",
            ".....00.....",
            ".....00.....",
            "....00......",
        ];
        draw_sprite_grid(cr, 0.0, 0.0, PIXEL_STEP, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Builds a 36x36 (`18x18` grid at `p=2`) 16-bit retro camera/picture placeholder icon.
pub fn build_pixel_photo_icon(style: Rc<Cell<WidgetRenderStyle>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(36);
    area.set_content_height(36);
    area.set_vexpand(true);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, w, h| {
        let st = style.get();
        let [ink, shadow, accent, tint, paper] = icons8_accent_palette(st.accent_rgb);
        let (ir, ig, ib) = rgb_f(ink);
        let (sr, sg, sb) = rgb_f(shadow);
        let (ar, ag, ab) = rgb_f(accent);
        let (tr, tg, tb) = rgb_f(tint);
        let (pr, pg, pb) = rgb_f(paper);
        let ox = ((w as f64 - 36.0) * 0.5).floor();
        let oy = ((h as f64 - 36.0) * 0.5).floor();
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [ir, ig, ib]),
            (b'S', [sr, sg, sb]),
            (b'A', [ar, ag, ab]),
            (b'T', [tr, tg, tb]),
            (b'P', [pr, pg, pb]),
            (b'Y', [1.00, 0.84, 0.28]),
        ];
        let rows: [&str; 18] = [
            "..................",
            "..00000000000000..",
            ".0PPPPPPPPPPPPPP0.",
            ".0P000000000000P0.",
            ".0P0TTTTTTTTTT0P0.",
            ".0P0TTTYYTTTTT0P0.",
            ".0P0TTTYYTTTTT0P0.",
            ".0P0TTTTTTAA0T0P0.",
            ".0P0TTTTTAAAA00P0.",
            ".0P00AA0AAAAAA0P0.",
            ".0P0AAAAAAAAAA0P0.",
            ".0P0SSSSSSSSSS0P0.",
            ".0P000000000000P0.",
            ".0PPPPPPPPPPPPPP0.",
            "..00000000000000..",
            "..................",
            "..................",
            "..................",
        ];
        draw_sprite_grid(cr, ox, oy, PIXEL_STEP, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Draws a stepped 16-bit pixel sparkline quantized on a 2px grid directly onto Cairo.
pub(crate) fn draw_pixel_sparkline(
    cr: &cairo::Context,
    wf: f64,
    hf: f64,
    series: &[f64],
    up: bool,
    st: WidgetRenderStyle,
) {
    if series.len() < 2 || wf < 8.0 || hf < 8.0 {
        return;
    }
    let [ink, _shadow, _accent, _tint, paper] = icons8_accent_palette(st.accent_rgb);
    let p = PIXEL_STEP;
    let min_v = series.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = series.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-6);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // Faint dotted pixel baseline
    let base_c = if st.mode == AppearanceMode::Light {
        rgb_f(ink)
    } else {
        rgb_f(paper)
    };
    cr.set_source_rgba(base_c.0, base_c.1, base_c.2, 0.25);
    let mid_y = ((hf * 0.5) / p).floor() * p;
    let mut dx = 2.0;
    while dx < wf - 2.0 {
        cr.rectangle(dx, mid_y, p, p);
        dx += 6.0;
    }
    let _ = cr.fill();

    let color = if up {
        [0.19, 0.82, 0.35]
    } else {
        [1.00, 0.27, 0.23]
    };
    cr.set_source_rgba(color[0], color[1], color[2], 0.96);

    let cols = ((wf - 4.0) / p).floor().max(2.0) as i32;
    let rows = ((hf - 4.0) / p).floor().max(2.0) as i32;
    let n = (series.len() - 1).max(1) as f64;
    let mut prev: Option<(i32, i32)> = None;
    let mut last = (0, 0);

    for (i, &v) in series.iter().enumerate() {
        let gx = ((i as f64 / n) * (cols as f64)).round() as i32;
        let gy = ((1.0 - (v - min_v) / span) * (rows as f64)).round() as i32;
        if let Some((px, py)) = prev {
            // Horizontal-then-vertical staircase connector on pixel grid
            draw_pixel_line(cr, 2.0, 2.0, px, py, gx, py, p, false);
            draw_pixel_line(cr, 2.0, 2.0, gx, py, gx, gy, p, false);
        }
        prev = Some((gx, gy));
        last = (gx, gy);
    }

    // 4x4 bright endpoint dot
    cr.rectangle(
        2.0 + f64::from(last.0) * p - 1.0,
        2.0 + f64::from(last.1) * p - 1.0,
        4.0,
        4.0,
    );
    let _ = cr.fill();

    let _ = cr.restore();
}

/// Builds a 72x22 stepped 16-bit pixel sparkline quantized on a 2px grid.
pub fn build_pixel_sparkline(
    series: Vec<f64>,
    up: bool,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let spark = gtk::DrawingArea::new();
    spark.set_content_width(72);
    spark.set_content_height(22);

    spark.set_draw_func(move |_, cr, w, h| {
        draw_pixel_sparkline(cr, w as f64, h as f64, &series, up, style.get());
    });

    spark
}

/// Maps remaining quota percentage (or unlimited local mode) to a 16-bit RGB gauge color.
pub fn quota_color_rgb(remaining_pct: f64, unlimited: bool, accent_rgb: [u8; 3]) -> [u8; 3] {
    if unlimited {
        accent_rgb
    } else if remaining_pct >= 50.0 {
        [0x2e, 0xcc, 0x5c]
    } else if remaining_pct >= 20.0 {
        [0xf5, 0xa6, 0x23]
    } else {
        [0xf0, 0x44, 0x38]
    }
}

/// Draws a 10-cell discrete segmented 16-bit quota meter directly onto Cairo.
pub(crate) fn draw_pixel_quota_bar(
    cr: &cairo::Context,
    wf: f64,
    hf: f64,
    remaining_pct: f64,
    unlimited: bool,
    compact: bool,
    st: WidgetRenderStyle,
) {
    let bar_h = if compact { 10 } else { 12 };
    let pct = if unlimited {
        100.0
    } else if remaining_pct.is_finite() {
        remaining_pct.clamp(0.0, 100.0)
    } else {
        0.0
    };
    if wf < 26.0 || hf < 8.0 {
        return;
    }
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let [ink, shadow, accent, _tint, _paper] = icons8_accent_palette(st.accent_rgb);
    let is_light = st.mode == AppearanceMode::Light;
    let (ir, ig, ib) = rgb_f(ink);
    let p = PIXEL_STEP;
    let body_w = wf.floor();
    let body_h = (bar_h as f64).min(hf);
    let y0 = ((hf - body_h) * 0.5).floor();

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    let bg = if is_light {
        [0xe2u8, 0xe5, 0xec]
    } else {
        mix_u8(ink, [20, 22, 32], 0.45)
    };
    let (br, bgc, bb) = rgb_f(bg);
    cr.set_source_rgba(br, bgc, bb, op.battery_track);
    cr.rectangle(p, y0 + p, (body_w - 2.0 * p).max(0.0), (body_h - 2.0 * p).max(0.0));
    let _ = cr.fill();

    cr.set_source_rgba(ir, ig, ib, op.border);
    cr.rectangle(0.0, y0, body_w, p);
    cr.rectangle(0.0, y0 + body_h - p, body_w, p);
    cr.rectangle(0.0, y0 + p, p, (body_h - 2.0 * p).max(0.0));
    cr.rectangle(body_w - p, y0 + p, p, (body_h - 2.0 * p).max(0.0));
    let _ = cr.fill();

    let cells = 10usize;
    let inner_x = p * 2.0;
    let inner_w = (body_w - p * 4.0).max(10.0);
    let gap = p;
    let cell_w = ((inner_w - gap * (cells as f64 - 1.0)) / (cells as f64)).max(2.0);
    let cell_y = y0 + p * 2.0;
    let cell_h = (body_h - p * 4.0).max(2.0);
    let lit = if pct > 0.0 && pct < 5.0 {
        1
    } else {
        ((pct / 100.0) * cells as f64).round() as usize
    };

    let fill_c = quota_color_rgb(pct, unlimited, accent);
    let hi_c = mix_u8(fill_c, [255, 255, 255], 0.35);
    let dim_c = if is_light { [0xc8u8, 0xce, 0xd8] } else { shadow };

    let (fr, fg, fb) = rgb_f(fill_c);
    let (hr, hg, hb) = rgb_f(hi_c);
    let (dr, dg, db) = rgb_f(dim_c);

    for i in 0..cells {
        let cx = inner_x + (i as f64) * (cell_w + gap);
        if i < lit {
            cr.set_source_rgb(fr, fg, fb);
            cr.rectangle(cx, cell_y, cell_w, cell_h);
            let _ = cr.fill();
            cr.set_source_rgb(hr, hg, hb);
            cr.rectangle(cx, cell_y, cell_w, p.min(cell_h));
            let _ = cr.fill();
        } else {
            cr.set_source_rgba(dr, dg, db, 0.45);
            cr.rectangle(cx, cell_y, cell_w, cell_h);
            let _ = cr.fill();
        }
    }

    let _ = cr.restore();
}

/// Builds a 10-cell discrete segmented 16-bit quota meter (`10px` compact or `12px` standard, no battery nub).
pub fn build_pixel_quota_bar(
    remaining_pct: f64,
    unlimited: bool,
    compact: bool,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    let bar_h = if compact { 10 } else { 12 };
    area.set_content_height(bar_h);
    area.set_hexpand(true);

    area.set_draw_func(move |_da, cr, w, h| {
        draw_pixel_quota_bar(
            cr,
            w as f64,
            h as f64,
            remaining_pct,
            unlimited,
            compact,
            style.get(),
        );
    });

    area
}

/// Draws a 6x6 16-bit pixel agent badge at `(ox, oy)` with pixel scale `step`.
pub(crate) fn draw_pixel_agent_badge(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    step: f64,
    agent_id: &str,
    st: WidgetRenderStyle,
) {
    let [ink, _shadow, accent, tint, paper] = icons8_accent_palette(st.accent_rgb);
    let outline = if st.mode == AppearanceMode::Light {
        rgb_f(ink)
    } else {
        rgb_f(paper)
    };
    let fill = match agent_id {
        "antigravity-gemini" => rgb_f([0x4c, 0x8d, 0xf6]),
        "antigravity-3p" => rgb_f([0xa3, 0x71, 0xf7]),
        "codex" => rgb_f([0x2e, 0xcc, 0x5c]),
        "claude-code" => rgb_f([0xe6, 0x7e, 0x3b]),
        "opencode" => rgb_f(accent),
        _ => rgb_f(accent),
    };
    let hi = rgb_f(tint);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);
    let palette = [
        (b'0', [outline.0, outline.1, outline.2]),
        (b'F', [fill.0, fill.1, fill.2]),
        (b'T', [hi.0, hi.1, hi.2]),
    ];
    let rows: [&str; 6] = match agent_id {
        "antigravity-gemini" | "antigravity-3p" => [
            "..00..",
            ".0TT0.",
            "0TFF00",
            "0FFF00",
            ".0FF0.",
            "..00..",
        ],
        "codex" => [
            "000000",
            "0FFFF0",
            "0F0T00",
            "0FF0F0",
            "0FFFF0",
            "000000",
        ],
        "claude-code" => [
            "0.00.0",
            ".0TT0.",
            "0FFFF0",
            "0FFFF0",
            ".0FF0.",
            "0.00.0",
        ],
        _ => [
            ".0000.",
            "0TTTT0",
            "0F00F0",
            "0F00F0",
            "0FFFF0",
            ".0000.",
        ],
    };
    draw_sprite_grid(cr, ox, oy, step, &rows, &palette);
    let _ = cr.restore();
}

/// Builds a 12x12 (`6x6` grid at `p=2`) 16-bit pixel agent badge.
pub fn build_pixel_agent_badge(
    agent_id: &str,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(12);
    area.set_content_height(12);
    area.set_valign(gtk::Align::Center);
    let aid = agent_id.to_string();

    area.set_draw_func(move |_da, cr, _w, _h| {
        draw_pixel_agent_badge(cr, 0.0, 0.0, PIXEL_STEP, &aid, style.get());
    });

    area
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_render_style_reads_settings_snapshot() {
        let mut s = RingoSettingsSnapshot::default();
        s.widget_style = "default".to_string();
        s.accent_hex = "#e62d42".to_string();
        s.enable_animations = true;
        s.liquid_glass.desktop_widget_tint = 0.25;
        let st = WidgetRenderStyle::from_settings(&s);
        assert!(!st.pixel_art);
        assert_eq!(st.accent_rgb, [0xe6, 0x2d, 0x42]);
        assert!((st.tint - 0.25).abs() < 1e-9);
        assert_eq!(st.enable_animations, s.enable_animations);

        s.widget_style = "pixel-art".to_string();
        s.enable_animations = false;
        s.liquid_glass.desktop_widget_tint = -0.5;
        let st_px = WidgetRenderStyle::from_settings(&s);
        assert!(st_px.pixel_art);
        assert!((st_px.tint - 0.0).abs() < 1e-9);
        assert_eq!(st_px.enable_animations, s.enable_animations);
        assert_ne!(st, st_px);

        s.liquid_glass.desktop_widget_tint = 1.8;
        assert!((WidgetRenderStyle::from_settings(&s).tint - 1.0).abs() < 1e-9);

        s.liquid_glass.desktop_widget_tint = f64::NAN;
        assert!((WidgetRenderStyle::from_settings(&s).tint - 0.61).abs() < 1e-9);
    }

    #[test]
    fn pixel_widget_opacity_syncs_with_system_tint_range() {
        let o0 = pixel_widget_opacity(0.0, false);
        let o_def = pixel_widget_opacity(0.61, false);
        let o1 = pixel_widget_opacity(1.0, false);

        assert!((o0.card_fill - crate::style::glass_surface_alpha(0.0, 0.18, 0.92)).abs() < 1e-9);
        assert!((o0.card_fill - 0.18).abs() < 1e-9);
        assert!((o0.weather_fill - 0.22).abs() < 1e-9);
        assert!((o0.calendar_header - 0.28).abs() < 1e-9);
        assert!((o0.clock_face - 0.30).abs() < 1e-9);
        assert!((o0.battery_track - 0.26).abs() < 1e-9);
        assert!((o0.border - 0.58).abs() < 1e-9);

        assert!(
            (o_def.card_fill - crate::style::glass_surface_alpha(0.61, 0.18, 0.92)).abs() < 1e-9
        );
        assert!((o1.card_fill - 0.92).abs() < 1e-9);
        assert!((o1.weather_fill - 0.94).abs() < 1e-9);
        assert!((o1.calendar_header - 0.95).abs() < 1e-9);
        assert!((o1.clock_face - 0.96).abs() < 1e-9);
        assert!((o1.battery_track - 0.94).abs() < 1e-9);
        assert!((o1.border - 1.0).abs() < 1e-9);

        let steps = [0.0, 0.25, 0.5, 0.61, 1.0];
        for pair in steps.windows(2) {
            let a = pixel_widget_opacity(pair[0], false);
            let b = pixel_widget_opacity(pair[1], false);
            assert!(a.card_fill < b.card_fill);
            assert!(a.weather_fill < b.weather_fill);
            assert!(a.calendar_header < b.calendar_header);
            assert!(a.clock_face < b.clock_face);
            assert!(a.battery_track < b.battery_track);
            assert!(a.border < b.border);
            assert!(a.bevel_hi_light < b.bevel_hi_light);
            assert!(a.bevel_shade_light < b.bevel_shade_light);
            assert!(a.bevel_hi_dark < b.bevel_hi_dark);
            assert!(a.bevel_shade_dark < b.bevel_shade_dark);
            assert!(a.shadow < b.shadow);
            assert!(a.shadow_dragging < b.shadow_dragging);
        }

        let hc = pixel_widget_opacity(0.0, true);
        assert!((hc.card_fill - 1.0).abs() < 1e-9);
        assert!((hc.weather_fill - 1.0).abs() < 1e-9);
        assert!((hc.calendar_header - 1.0).abs() < 1e-9);
        assert!((hc.clock_face - 1.0).abs() < 1e-9);
        assert!((hc.battery_track - 1.0).abs() < 1e-9);
        assert!((hc.border - 1.0).abs() < 1e-9);

        assert_eq!(pixel_widget_opacity(-0.5, false), o0);
        assert_eq!(pixel_widget_opacity(1.5, false), o1);
        assert_eq!(pixel_widget_opacity(f64::NAN, false), o_def);
    }

    #[test]
    fn draw_pixel_widget_frame_reflects_tint_alpha_on_surface() {
        let cache = GlassBackdropCache::new();
        let render_alpha = |kind: &str, mode: AppearanceMode, tint: f64, high_contrast: bool| {
            let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 180, 180).unwrap();
            {
                let cr = cairo::Context::new(&surf).unwrap();
                let st = WidgetRenderStyle {
                    pixel_art: true,
                    mode,
                    accent_rgb: [0x35, 0x84, 0xe4],
                    tint,
                    high_contrast,
                    enable_animations: true,
                };
                draw_pixel_widget_frame(
                    &cr,
                    180.0,
                    180.0,
                    kind,
                    st,
                    false,
                    &cache,
                    0.0,
                    0.0,
                    1920.0,
                    1080.0,
                );
            }
            surf.flush();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let alpha_at = |x: usize, y: usize| -> u8 {
                let idx = y * stride + x * 4;
                let px = u32::from_ne_bytes([
                    data[idx],
                    data[idx + 1],
                    data[idx + 2],
                    data[idx + 3],
                ]);
                (px >> 24) as u8
            };
            (
                alpha_at(60, 14),
                alpha_at(60, 80),
                alpha_at(60, 100),
                alpha_at(5, 20),
                alpha_at(5, 63),
            )
        };

        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let (_, clock_low, _, _, _) = render_alpha("clock", mode, 0.0, false);
            let (_, clock_high, _, _, _) = render_alpha("clock", mode, 1.0, false);
            let (_, clock_hc, _, _, _) = render_alpha("clock", mode, 0.0, true);
            assert!(clock_low < 90, "expected translucent clock body at tint=0.0, got {clock_low}");
            assert!(clock_high > 220, "expected solid clock body at tint=1.0, got {clock_high}");
            assert_eq!(clock_hc, 255, "high contrast must force opaque clock body");

            let (cal_hdr_low, _, cal_body_low, _, _) = render_alpha("calendar", mode, 0.0, false);
            let (cal_hdr_high, _, cal_body_high, _, _) = render_alpha("calendar", mode, 1.0, false);
            assert!(
                cal_hdr_low < 90,
                "expected translucent calendar header at tint=0.0, got {cal_hdr_low}"
            );
            assert!(
                cal_hdr_high > 220,
                "expected solid calendar header at tint=1.0, got {cal_hdr_high}"
            );
            assert!(
                cal_body_low < 90,
                "expected translucent calendar body at tint=0.0, got {cal_body_low}"
            );
            assert!(
                cal_body_high > 220,
                "expected solid calendar body at tint=1.0, got {cal_body_high}"
            );

            let (_, _, _, weather_band_low, weather_seam_low) =
                render_alpha("weather", mode, 0.0, false);
            let (_, _, _, weather_band_high, weather_seam_high) =
                render_alpha("weather", mode, 1.0, false);
            assert!(
                weather_band_low < 90,
                "expected translucent weather sky at tint=0.0, got {weather_band_low}"
            );
            assert!(
                weather_band_high > 220,
                "expected solid weather sky at tint=1.0, got {weather_band_high}"
            );
            assert_eq!(
                weather_seam_low, weather_band_low,
                "brick seam must not double-blend at low opacity"
            );
            assert_eq!(weather_seam_high, weather_band_high);
        }
    }

    #[test]
    fn pixel_weather_sprite_kind_covers_all_open_meteo_icons() {
        assert_eq!(pixel_weather_sprite_kind("weather-clear-symbolic"), "clear");
        assert_eq!(
            pixel_weather_sprite_kind("weather-few-clouds-symbolic"),
            "few-clouds"
        );
        assert_eq!(
            pixel_weather_sprite_kind("weather-overcast-symbolic"),
            "overcast"
        );
        assert_eq!(pixel_weather_sprite_kind("weather-fog-symbolic"), "fog");
        assert_eq!(
            pixel_weather_sprite_kind("weather-showers-scattered-symbolic"),
            "rain"
        );
        assert_eq!(
            pixel_weather_sprite_kind("weather-showers-symbolic"),
            "rain"
        );
        assert_eq!(pixel_weather_sprite_kind("weather-snow-symbolic"), "snow");
        assert_eq!(pixel_weather_sprite_kind("weather-storm-symbolic"), "storm");
    }

    #[test]
    fn bresenham_points_includes_endpoints_and_is_contiguous() {
        let pts = bresenham_points(2, 3, 9, -4);
        assert_eq!(pts.first(), Some(&(2, 3)));
        assert_eq!(pts.last(), Some(&(9, -4)));
        for pair in pts.windows(2) {
            let dx = (pair[1].0 - pair[0].0).abs();
            let dy = (pair[1].1 - pair[0].1).abs();
            assert!(dx <= 1 && dy <= 1, "non-contiguous step: {:?}", pair);
        }
    }

    #[test]
    fn quota_color_rgb_respects_thresholds_and_unlimited_mode() {
        let accent = [0x35, 0x84, 0xe4];
        assert_eq!(quota_color_rgb(100.0, false, accent), [0x2e, 0xcc, 0x5c]);
        assert_eq!(quota_color_rgb(50.0, false, accent), [0x2e, 0xcc, 0x5c]);
        assert_eq!(quota_color_rgb(49.9, false, accent), [0xf5, 0xa6, 0x23]);
        assert_eq!(quota_color_rgb(20.0, false, accent), [0xf5, 0xa6, 0x23]);
        assert_eq!(quota_color_rgb(19.9, false, accent), [0xf0, 0x44, 0x38]);
        assert_eq!(quota_color_rgb(0.0, false, accent), [0xf0, 0x44, 0x38]);
        assert_eq!(quota_color_rgb(5.0, true, accent), accent);
    }
}
