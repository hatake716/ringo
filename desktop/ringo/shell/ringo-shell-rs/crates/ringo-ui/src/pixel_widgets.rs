//! Mac OS 9 Platinum & Classic Mac Icons pixel-art renderer for Ringo Desktop Widgets.
//!
//! Renders authentic Mac OS 9 Platinum window frames (sharp 90° orthogonal borders,
//! hard pixel drop shadows, 1px alternating titlebar pinstripes, Close & WindowShade
//! collapse boxes, 3D raised chrome bevels, and sunken 3D content wells) across 6 distinct
//! Mac OS 9 archetypes:
//! - Classic Titled Platinum Windows (`clock`, `world-clock`, `weather`, `battery`, `photos`)
//! - Mac OS 9 Date Book Calendar Window (`calendar`)
//! - Mac OS 9 Stickies Note (`reminders`)
//! - Mac OS 9 Floating Utility Palettes / Windoids (`stocks`, `ai-quota`, `screen-time`, `memory-graph`)
//! - Mac OS 9 Launcher Window (`app-launcher`)
//! - Mac OS 9 AppleCD Audio Player Deck (`ipod`)

use chrono::{Local, Timelike};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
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
            pixel_art: false,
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

/// Alpha values for Mac OS 9 pixel-art desktop widget surfaces synchronized with System Settings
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

/// Computes synchronized opacity values for Mac OS 9 pixel-art widget surfaces from a 0.0..=1.0
/// system tint strength, matching default Liquid Glass `.ringo-widget-card` alpha (`0.18..=0.92`).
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

/// Complete Mac OS 9 Platinum & Classic Appearance palette synchronized to Light/Dark mode
/// and the active system accent color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacOs9Palette {
    pub ink: [u8; 3],
    pub chrome_bg: [u8; 3],
    pub chrome_hi: [u8; 3],
    pub chrome_mid_hi: [u8; 3],
    pub chrome_stripe: [u8; 3],
    pub chrome_shade: [u8; 3],
    pub chrome_dark: [u8; 3],
    pub well_bg: [u8; 3],
    pub accent: [u8; 3],
    pub accent_dark: [u8; 3],
    pub accent_light: [u8; 3],
    pub stickies_hdr: [u8; 3],
    pub stickies_bg: [u8; 3],
    pub stickies_rule: [u8; 3],
    pub cal_hdr: [u8; 3],
    pub cal_stripe: [u8; 3],
    pub fg: [u8; 3],
    pub fg_muted: [u8; 3],
    pub shadow: [u8; 3],
}

impl MacOs9Palette {
    pub fn from_style(style: WidgetRenderStyle) -> Self {
        let [pal_ink, pal_shadow, pal_acc, pal_tint, pal_paper] =
            icons8_accent_palette(style.accent_rgb);
        let is_light = style.mode == AppearanceMode::Light;
        if is_light {
            Self {
                ink: mix_u8(pal_ink, [16, 17, 22], 0.68),
                chrome_bg: mix_u8([222, 222, 227], pal_paper, 0.16),
                chrome_hi: [255, 255, 255],
                chrome_mid_hi: [242, 242, 246],
                chrome_stripe: mix_u8([154, 154, 166], pal_tint, 0.14),
                chrome_shade: mix_u8([164, 164, 176], pal_tint, 0.16),
                chrome_dark: mix_u8([118, 118, 130], pal_shadow, 0.18),
                well_bg: mix_u8([249, 249, 252], pal_paper, 0.18),
                accent: pal_acc,
                accent_dark: pal_shadow,
                accent_light: pal_tint,
                stickies_hdr: [232, 212, 98],
                stickies_bg: [255, 244, 164],
                stickies_rule: [224, 206, 116],
                cal_hdr: [190, 37, 64],
                cal_stripe: [142, 22, 46],
                fg: [17, 17, 20],
                fg_muted: [82, 84, 94],
                shadow: pal_shadow,
            }
        } else {
            Self {
                ink: [8, 9, 13],
                chrome_bg: mix_u8([52, 55, 66], pal_shadow, 0.22),
                chrome_hi: mix_u8([106, 112, 132], pal_tint, 0.22),
                chrome_mid_hi: mix_u8([78, 82, 98], pal_tint, 0.18),
                chrome_stripe: mix_u8([30, 32, 40], pal_ink, 0.40),
                chrome_shade: mix_u8([28, 30, 38], pal_ink, 0.48),
                chrome_dark: [16, 18, 24],
                well_bg: mix_u8([28, 31, 41], pal_ink, 0.35),
                accent: pal_acc,
                accent_dark: pal_shadow,
                accent_light: pal_tint,
                stickies_hdr: [88, 76, 36],
                stickies_bg: [54, 48, 26],
                stickies_rule: [76, 67, 36],
                cal_hdr: [169, 35, 61],
                cal_stripe: [120, 20, 40],
                fg: [242, 243, 247],
                fg_muted: [176, 182, 196],
                shadow: pal_shadow,
            }
        }
    }
}

pub(crate) fn macos9_palette(style: WidgetRenderStyle) -> MacOs9Palette {
    MacOs9Palette::from_style(style)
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

#[inline]
pub(crate) fn rgba_u8(c: [u8; 3], a: f32) -> gdk::RGBA {
    gdk::RGBA::new(
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        a.clamp(0.0, 1.0),
    )
}

#[inline]
pub(crate) fn rect_f(x: f64, y: f64, w: f64, h: f64) -> gtk::graphene::Rect {
    gtk::graphene::Rect::new(x as f32, y as f32, w.max(0.0) as f32, h.max(0.0) as f32)
}

#[inline]
fn set_cairo_u8(cr: &cairo::Context, c: [u8; 3], a: f64) {
    let (r, g, b) = rgb_f(c);
    cr.set_source_rgba(r, g, b, a.clamp(0.0, 1.0));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mac9Archetype {
    TitledWindow,
    Calendar,
    Stickies,
    Windoid,
    Launcher,
    AudioDeck,
}

fn archetype_for_kind(kind: &str) -> Mac9Archetype {
    match kind {
        "calendar" => Mac9Archetype::Calendar,
        "reminders" => Mac9Archetype::Stickies,
        "stocks" | "ai-quota" | "screen-time" | "memory-graph" => Mac9Archetype::Windoid,
        "app-launcher" => Mac9Archetype::Launcher,
        "ipod" => Mac9Archetype::AudioDeck,
        _ => Mac9Archetype::TitledWindow,
    }
}

/// Draws a crisp `t`-thick orthogonal Mac OS 9 rectangular outline around `(x, y, w, h)`.
pub(crate) fn draw_mac9_outline(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    t: f64,
) {
    let t = t.max(1.0);
    if w <= 2.0 * t || h <= 2.0 * t {
        cr.rectangle(x, y, w.max(0.0), h.max(0.0));
        let _ = cr.fill();
        return;
    }
    cr.rectangle(x, y, w, t);
    cr.rectangle(x, y + h - t, w, t);
    cr.rectangle(x, y + t, t, h - 2.0 * t);
    cr.rectangle(x + w - t, y + t, t, h - 2.0 * t);
    let _ = cr.fill();
}

/// Emits a `t`-thick orthogonal Mac OS 9 rectangular outline via GPU `append_color` nodes.
pub(crate) fn snapshot_mac9_outline(
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    t: f64,
    color: &gdk::RGBA,
) {
    let t = t.max(1.0);
    if w <= 2.0 * t || h <= 2.0 * t {
        snapshot.append_color(color, &rect_f(x, y, w, h));
        return;
    }
    snapshot.append_color(color, &rect_f(x, y, w, t));
    snapshot.append_color(color, &rect_f(x, y + h - t, w, t));
    snapshot.append_color(color, &rect_f(x, y + t, t, h - 2.0 * t));
    snapshot.append_color(color, &rect_f(x + w - t, y + t, t, h - 2.0 * t));
}

/// Draws a non-overlapping `t`-thick 3D Mac OS 9 bevel around `(x, y, w, h)`.
pub(crate) fn draw_mac9_bevel_rect(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    t: f64,
    top_left: [u8; 3],
    top_left_a: f64,
    bot_right: [u8; 3],
    bot_right_a: f64,
) {
    let t = t.max(1.0);
    if w <= 2.0 * t || h <= 2.0 * t {
        return;
    }
    set_cairo_u8(cr, top_left, top_left_a);
    cr.rectangle(x, y, w - t, t);
    cr.rectangle(x, y + t, t, h - 2.0 * t);
    let _ = cr.fill();

    set_cairo_u8(cr, bot_right, bot_right_a);
    cr.rectangle(x + t, y + h - t, w - t, t);
    cr.rectangle(x + w - t, y, t, h - t);
    let _ = cr.fill();
}

/// Emits a non-overlapping `t`-thick 3D Mac OS 9 bevel via GPU `append_color` nodes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snapshot_mac9_bevel_rect(
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    t: f64,
    top_left: &gdk::RGBA,
    bot_right: &gdk::RGBA,
) {
    let t = t.max(1.0);
    if w <= 2.0 * t || h <= 2.0 * t {
        return;
    }
    snapshot.append_color(top_left, &rect_f(x, y, w - t, t));
    snapshot.append_color(top_left, &rect_f(x, y + t, t, h - 2.0 * t));
    snapshot.append_color(bot_right, &rect_f(x + t, y + h - t, w - t, t));
    snapshot.append_color(bot_right, &rect_f(x + w - t, y, t, h - t));
}

/// Draws alternating 1px horizontal Mac OS 9 Platinum titlebar pinstripes.
pub(crate) fn draw_mac9_pinstripes(
    cr: &cairo::Context,
    x: f64,
    y_start: f64,
    w: f64,
    pairs: usize,
    hi: [u8; 3],
    hi_a: f64,
    stripe: [u8; 3],
    stripe_a: f64,
) {
    if w <= 4.0 || pairs == 0 {
        return;
    }
    set_cairo_u8(cr, hi, hi_a);
    for i in 0..pairs {
        cr.rectangle(x, y_start + (i as f64) * 2.0, w, 1.0);
    }
    let _ = cr.fill();

    set_cairo_u8(cr, stripe, stripe_a);
    for i in 0..pairs {
        cr.rectangle(x, y_start + (i as f64) * 2.0 + 1.0, w, 1.0);
    }
    let _ = cr.fill();
}

/// Emits alternating 1px horizontal Mac OS 9 Platinum pinstripes via GPU `append_color` nodes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snapshot_mac9_pinstripes(
    snapshot: &gtk::Snapshot,
    x: f64,
    y_start: f64,
    w: f64,
    pairs: usize,
    hi: &gdk::RGBA,
    stripe: &gdk::RGBA,
) {
    if w <= 4.0 || pairs == 0 {
        return;
    }
    for i in 0..pairs {
        let yy = y_start + (i as f64) * 2.0;
        snapshot.append_color(hi, &rect_f(x, yy, w, 1.0));
        snapshot.append_color(stripe, &rect_f(x, yy + 1.0, w, 1.0));
    }
}

/// Draws a classic Mac OS 9 Close Box (`collapse = false`) or WindowShade Box (`collapse = true`).
#[allow(clippy::too_many_arguments)]
fn draw_mac9_window_box(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    sz: f64,
    collapse: bool,
    pal: &MacOs9Palette,
    border_a: f64,
    fill_a: f64,
    bg_color: [u8; 3],
    hi_color: [u8; 3],
    shade_color: [u8; 3],
) {
    if sz < 6.0 {
        return;
    }
    // Outer frame
    set_cairo_u8(cr, pal.chrome_dark, border_a);
    draw_mac9_outline(cr, x, y, sz, sz, 1.0);

    // Inner beveled face
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = sz - 2.0;
    set_cairo_u8(cr, bg_color, fill_a.max(0.42));
    cr.rectangle(ix, iy, iw, iw);
    let _ = cr.fill();

    draw_mac9_bevel_rect(
        cr,
        ix,
        iy,
        iw,
        iw,
        1.0,
        hi_color,
        0.92,
        shade_color,
        0.82,
    );

    if collapse && sz >= 8.0 {
        let mid_y = (y + sz * 0.5 - 1.0).floor();
        set_cairo_u8(cr, pal.ink, border_a);
        cr.rectangle(x + 2.0, mid_y, sz - 4.0, 1.0);
        cr.rectangle(x + 2.0, mid_y + 2.0, sz - 4.0, 1.0);
        let _ = cr.fill();
    }
}

/// Emits a classic Mac OS 9 Close Box (`collapse = false`) or WindowShade Box (`collapse = true`).
#[allow(clippy::too_many_arguments)]
fn snapshot_mac9_window_box(
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    sz: f64,
    collapse: bool,
    pal: &MacOs9Palette,
    border_a: f64,
    fill_a: f64,
    bg_color: [u8; 3],
    hi_color: [u8; 3],
    shade_color: [u8; 3],
) {
    if sz < 6.0 {
        return;
    }
    let frame_c = rgba_u8(pal.chrome_dark, border_a as f32);
    snapshot_mac9_outline(snapshot, x, y, sz, sz, 1.0, &frame_c);

    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = sz - 2.0;
    snapshot.append_color(&rgba_u8(bg_color, fill_a.max(0.42) as f32), &rect_f(ix, iy, iw, iw));
    snapshot_mac9_bevel_rect(
        snapshot,
        ix,
        iy,
        iw,
        iw,
        1.0,
        &rgba_u8(hi_color, 0.92),
        &rgba_u8(shade_color, 0.82),
    );

    if collapse && sz >= 8.0 {
        let mid_y = (y + sz * 0.5 - 1.0).floor();
        let line_c = rgba_u8(pal.ink, border_a as f32);
        snapshot.append_color(&line_c, &rect_f(x + 2.0, mid_y, sz - 4.0, 1.0));
        snapshot.append_color(&line_c, &rect_f(x + 2.0, mid_y + 2.0, sz - 4.0, 1.0));
    }
}

/// Draws a Mac OS 9 fluted Platinum progress bar onto Cairo (used for battery & AI quota meters).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_mac9_fluted_bar(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    frac: f64,
    fill_rgb: [u8; 3],
    st: WidgetRenderStyle,
    with_nub: bool,
) {
    if w < 16.0 || h < 8.0 {
        return;
    }
    let pal = MacOs9Palette::from_style(st);
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let is_light = st.mode == AppearanceMode::Light;
    let p = PIXEL_STEP;
    let body_w = if with_nub { (w - p * 2.0).floor() } else { w.floor() };
    let body_h = h.floor();

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // Sunken beveled trough interior
    let track_bg = if is_light {
        mix_u8(pal.chrome_bg, [202, 206, 214], 0.55)
    } else {
        mix_u8(pal.ink, [24, 27, 38], 0.50)
    };
    set_cairo_u8(cr, track_bg, op.battery_track);
    cr.rectangle(x + p, y + p, (body_w - 2.0 * p).max(0.0), (body_h - 2.0 * p).max(0.0));
    let _ = cr.fill();

    // Sunken inner top/left groove
    if body_w > 6.0 && body_h > 6.0 {
        draw_mac9_bevel_rect(
            cr,
            x + p,
            y + p,
            body_w - 2.0 * p,
            body_h - 2.0 * p,
            1.0,
            pal.chrome_dark,
            0.55,
            pal.chrome_hi,
            if is_light { 0.72 } else { 0.30 },
        );
    }

    // Crisp outer border (+ terminal nub for batteries)
    set_cairo_u8(cr, pal.ink, op.border);
    draw_mac9_outline(cr, x, y, body_w, body_h, p);
    if with_nub {
        cr.rectangle(x + body_w, y + p, p, (body_h - 2.0 * p).max(p));
        let _ = cr.fill();
        set_cairo_u8(cr, pal.chrome_hi, 0.75);
        cr.rectangle(x + body_w, y + p, 1.0, 1.0);
        let _ = cr.fill();
    }

    // Fluted 3D Platinum progress fill inside `(x + p, y + p, body_w - 2*p, body_h - 2*p)`
    let inner_x = x + p;
    let inner_y = y + p;
    let inner_w = (body_w - 2.0 * p).max(0.0);
    let inner_h = (body_h - 2.0 * p).max(0.0);
    let f = frac.clamp(0.0, 1.0);
    let fill_w = if f <= 0.0 {
        0.0
    } else {
        (((inner_w * f) / p).round() * p).clamp(p.min(inner_w), inner_w)
    };
    if fill_w >= 2.0 && inner_h >= 2.0 {
        let hi_c = mix_u8(fill_rgb, [255, 255, 255], 0.48);
        let sh_c = mix_u8(fill_rgb, [0, 0, 0], 0.34);

        set_cairo_u8(cr, fill_rgb, 1.0);
        cr.rectangle(inner_x, inner_y, fill_w, inner_h);
        let _ = cr.fill();

        // Top specular highlight band + bottom shade edge
        set_cairo_u8(cr, hi_c, 1.0);
        cr.rectangle(inner_x, inner_y, fill_w, p.min(inner_h));
        let _ = cr.fill();

        if inner_h >= 4.0 {
            set_cairo_u8(cr, sh_c, 1.0);
            cr.rectangle(inner_x, inner_y + inner_h - 1.5, fill_w, 1.5);
            let _ = cr.fill();
        }

        // Classic Mac OS 9 vertical/diagonal flute notches every 6px
        let mut fx = inner_x + 4.0;
        while fx + 2.0 < inner_x + fill_w {
            set_cairo_u8(cr, hi_c, 0.72);
            cr.rectangle(fx, inner_y, 2.0, (inner_h - 1.5).max(1.0));
            let _ = cr.fill();
            set_cairo_u8(cr, sh_c, 0.48);
            cr.rectangle(fx + 2.0, inner_y + 1.0, 1.0, (inner_h - 1.5).max(1.0));
            let _ = cr.fill();
            fx += 8.0;
        }

        // Crisp dark separator at right fill tip
        if fill_w + p <= inner_w {
            set_cairo_u8(cr, pal.ink, 0.65);
            cr.rectangle(inner_x + fill_w - 1.0, inner_y, 1.0, inner_h);
            let _ = cr.fill();
        }
    }

    let _ = cr.restore();
}

/// Pure-GPU GSK equivalent of `draw_mac9_fluted_bar`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snapshot_mac9_fluted_bar(
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    frac: f64,
    fill_rgb: [u8; 3],
    st: WidgetRenderStyle,
) {
    if w < 12.0 || h < 6.0 {
        return;
    }
    let pal = MacOs9Palette::from_style(st);
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let is_light = st.mode == AppearanceMode::Light;
    let p = PIXEL_STEP;
    let bw = w.floor();
    let bh = h.floor();

    let track_bg = if is_light {
        mix_u8(pal.chrome_bg, [202, 206, 214], 0.55)
    } else {
        mix_u8(pal.ink, [24, 27, 38], 0.50)
    };
    snapshot.append_color(
        &rgba_u8(track_bg, op.battery_track as f32),
        &rect_f(x + 1.0, y + 1.0, (bw - 2.0).max(0.0), (bh - 2.0).max(0.0)),
    );
    snapshot_mac9_outline(snapshot, x, y, bw, bh, 1.0, &rgba_u8(pal.ink, op.border as f32));

    let inner_x = x + 1.0;
    let inner_y = y + 1.0;
    let inner_w = (bw - 2.0).max(0.0);
    let inner_h = (bh - 2.0).max(0.0);
    let f = frac.clamp(0.0, 1.0);
    let fill_w = if f <= 0.0 {
        0.0
    } else {
        (((inner_w * f) / p).round() * p).clamp(p.min(inner_w), inner_w)
    };
    if fill_w >= 2.0 && inner_h >= 2.0 {
        let hi_c = mix_u8(fill_rgb, [255, 255, 255], 0.48);
        let sh_c = mix_u8(fill_rgb, [0, 0, 0], 0.34);
        snapshot.append_color(&rgba_u8(fill_rgb, 1.0), &rect_f(inner_x, inner_y, fill_w, inner_h));
        snapshot.append_color(&rgba_u8(hi_c, 1.0), &rect_f(inner_x, inner_y, fill_w, 1.5_f64.min(inner_h)));
        if inner_h >= 4.0 {
            snapshot.append_color(&rgba_u8(sh_c, 1.0), &rect_f(inner_x, inner_y + inner_h - 1.5, fill_w, 1.5));
        }
        let mut fx = inner_x + 4.0;
        while fx + 2.0 < inner_x + fill_w {
            snapshot.append_color(&rgba_u8(hi_c, 0.70), &rect_f(fx, inner_y, 2.0, (inner_h - 1.5).max(1.0)));
            snapshot.append_color(&rgba_u8(sh_c, 0.46), &rect_f(fx + 2.0, inner_y + 1.0, 1.0, (inner_h - 1.5).max(1.0)));
            fx += 8.0;
        }
    }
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

/// Paints the 256-color Mac OS 9 sky bands with non-overlapping 2x2 Bayer checkerboard dither
/// seams inside `(x, y, w, h)` onto Cairo (caller wraps in a single opacity group if translucent).
fn draw_mac9_weather_sky_opaque(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    p: f64,
    is_light: bool,
) {
    if w <= 2.0 || h <= 4.0 {
        return;
    }
    let bands: [[u8; 3]; 3] = if is_light {
        [[46, 114, 198], [76, 152, 224], [120, 190, 242]]
    } else {
        [[18, 36, 78], [28, 56, 108], [44, 82, 140]]
    };
    let y1 = y + ((h * 0.36) / p).round() * p;
    let y2 = y + ((h * 0.72) / p).round() * p;
    let seam_h = (3.0 * p).min((y1 - y).max(0.0)).min((y2 - y1).max(0.0));
    let s1_top = (y1 - seam_h).max(y);
    let s2_top = (y2 - seam_h).max(y1);

    // Band 0
    set_cairo_u8(cr, bands[0], 1.0);
    cr.rectangle(x, y, w, (s1_top - y).max(0.0));
    let _ = cr.fill();

    // Checkerboard dither seam 0 -> 1 (non-overlapping cells)
    let mut dy = s1_top;
    let mut row_i = 0usize;
    while dy < y1 - 0.5 {
        let ch_r = (y1 - dy).min(p);
        let mut dx = x;
        let mut col_i = 0usize;
        while dx < x + w - 0.5 {
            let cw_r = (x + w - dx).min(p);
            let pick_lower = match row_i % 3 {
                0 => (col_i + row_i) % 4 == 0,
                1 => (col_i + row_i) % 2 == 0,
                _ => (col_i + row_i) % 4 != 0,
            };
            set_cairo_u8(cr, if pick_lower { bands[1] } else { bands[0] }, 1.0);
            cr.rectangle(dx, dy, cw_r, ch_r);
            let _ = cr.fill();
            dx += p;
            col_i += 1;
        }
        dy += p;
        row_i += 1;
    }

    // Band 1
    set_cairo_u8(cr, bands[1], 1.0);
    cr.rectangle(x, y1, w, (s2_top - y1).max(0.0));
    let _ = cr.fill();

    // Checkerboard dither seam 1 -> 2 (non-overlapping cells)
    let mut dy = s2_top;
    let mut row_i = 0usize;
    while dy < y2 - 0.5 {
        let ch_r = (y2 - dy).min(p);
        let mut dx = x;
        let mut col_i = 0usize;
        while dx < x + w - 0.5 {
            let cw_r = (x + w - dx).min(p);
            let pick_lower = match row_i % 3 {
                0 => (col_i + row_i) % 4 == 0,
                1 => (col_i + row_i) % 2 == 0,
                _ => (col_i + row_i) % 4 != 0,
            };
            set_cairo_u8(cr, if pick_lower { bands[2] } else { bands[1] }, 1.0);
            cr.rectangle(dx, dy, cw_r, ch_r);
            let _ = cr.fill();
            dx += p;
            col_i += 1;
        }
        dy += p;
        row_i += 1;
    }

    // Band 2
    set_cairo_u8(cr, bands[2], 1.0);
    cr.rectangle(x, y2, w, (y + h - y2).max(0.0));
    let _ = cr.fill();
}

/// Pure-GPU GSK equivalent of `draw_mac9_weather_sky_opaque`.
fn snapshot_mac9_weather_sky_opaque(
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    p: f64,
    is_light: bool,
) {
    if w <= 2.0 || h <= 4.0 {
        return;
    }
    let bands: [[u8; 3]; 3] = if is_light {
        [[46, 114, 198], [76, 152, 224], [120, 190, 242]]
    } else {
        [[18, 36, 78], [28, 56, 108], [44, 82, 140]]
    };
    let b0 = rgba_u8(bands[0], 1.0);
    let b1 = rgba_u8(bands[1], 1.0);
    let b2 = rgba_u8(bands[2], 1.0);
    let y1 = y + ((h * 0.36) / p).round() * p;
    let y2 = y + ((h * 0.72) / p).round() * p;
    let seam_h = (3.0 * p).min((y1 - y).max(0.0)).min((y2 - y1).max(0.0));
    let s1_top = (y1 - seam_h).max(y);
    let s2_top = (y2 - seam_h).max(y1);

    snapshot.append_color(&b0, &rect_f(x, y, w, (s1_top - y).max(0.0)));
    let mut dy = s1_top;
    let mut row_i = 0usize;
    while dy < y1 - 0.5 {
        let ch_r = (y1 - dy).min(p);
        let mut dx = x;
        let mut col_i = 0usize;
        while dx < x + w - 0.5 {
            let cw_r = (x + w - dx).min(p);
            let pick_lower = match row_i % 3 {
                0 => (col_i + row_i) % 4 == 0,
                1 => (col_i + row_i) % 2 == 0,
                _ => (col_i + row_i) % 4 != 0,
            };
            snapshot.append_color(if pick_lower { &b1 } else { &b0 }, &rect_f(dx, dy, cw_r, ch_r));
            dx += p;
            col_i += 1;
        }
        dy += p;
        row_i += 1;
    }

    snapshot.append_color(&b1, &rect_f(x, y1, w, (s2_top - y1).max(0.0)));
    let mut dy = s2_top;
    let mut row_i = 0usize;
    while dy < y2 - 0.5 {
        let ch_r = (y2 - dy).min(p);
        let mut dx = x;
        let mut col_i = 0usize;
        while dx < x + w - 0.5 {
            let cw_r = (x + w - dx).min(p);
            let pick_lower = match row_i % 3 {
                0 => (col_i + row_i) % 4 == 0,
                1 => (col_i + row_i) % 2 == 0,
                _ => (col_i + row_i) % 4 != 0,
            };
            snapshot.append_color(if pick_lower { &b2 } else { &b1 }, &rect_f(dx, dy, cw_r, ch_r));
            dx += p;
            col_i += 1;
        }
        dy += p;
        row_i += 1;
    }

    snapshot.append_color(&b2, &rect_f(x, y2, w, (y + h - y2).max(0.0)));
}

/// Paints the Mac OS 9 Map Control Panel latitude/longitude grid and continent dots inside `(wx, wy, ww, wh)`.
fn draw_mac9_world_map_overlay(
    cr: &cairo::Context,
    wx: f64,
    wy: f64,
    ww: f64,
    wh: f64,
    pal: &MacOs9Palette,
    is_light: bool,
) {
    if ww < 64.0 || wh < 48.0 {
        return;
    }
    let grid_a = if is_light { 0.14 } else { 0.18 };
    set_cairo_u8(cr, pal.accent_dark, grid_a);
    let mut gy = wy + 12.0;
    while gy < wy + wh - 8.0 {
        let mut gx = wx + 8.0;
        while gx < wx + ww - 8.0 {
            cr.rectangle(gx, gy, 2.0, 2.0);
            gx += 16.0;
        }
        gy += 16.0;
    }
    let _ = cr.fill();

    // Subtle pixelated world continent blocks (Americas, Eurasia/Africa, Australia)
    let land_a = if is_light { 0.10 } else { 0.14 };
    set_cairo_u8(cr, pal.accent, land_a);
    for (fx, fy, fw, fh) in [
        (0.14, 0.24, 0.14, 0.20),
        (0.22, 0.50, 0.10, 0.24),
        (0.46, 0.22, 0.30, 0.22),
        (0.48, 0.44, 0.12, 0.26),
        (0.72, 0.58, 0.12, 0.14),
    ] {
        let bx = (wx + ww * fx / 2.0).round() * 2.0;
        let by = (wy + wh * fy / 2.0).round() * 2.0;
        let bw = ((ww * fw) / 2.0).round().max(2.0) * 2.0;
        let bh = ((wh * fh) / 2.0).round().max(2.0) * 2.0;
        cr.rectangle(bx, by, bw, bh);
    }
    let _ = cr.fill();
}

/// Pure-GPU GSK equivalent of `draw_mac9_world_map_overlay`.
fn snapshot_mac9_world_map_overlay(
    snapshot: &gtk::Snapshot,
    wx: f64,
    wy: f64,
    ww: f64,
    wh: f64,
    pal: &MacOs9Palette,
    is_light: bool,
) {
    if ww < 64.0 || wh < 48.0 {
        return;
    }
    let grid_rgba = rgba_u8(pal.accent_dark, if is_light { 0.14 } else { 0.18 });
    let mut gy = wy + 12.0;
    while gy < wy + wh - 8.0 {
        let mut gx = wx + 8.0;
        while gx < wx + ww - 8.0 {
            snapshot.append_color(&grid_rgba, &rect_f(gx, gy, 2.0, 2.0));
            gx += 16.0;
        }
        gy += 16.0;
    }

    let land_rgba = rgba_u8(pal.accent, if is_light { 0.10 } else { 0.14 });
    for (fx, fy, fw, fh) in [
        (0.14, 0.24, 0.14, 0.20),
        (0.22, 0.50, 0.10, 0.24),
        (0.46, 0.22, 0.30, 0.22),
        (0.48, 0.44, 0.12, 0.26),
        (0.72, 0.58, 0.12, 0.14),
    ] {
        let bx = (wx + ww * fx / 2.0).round() * 2.0;
        let by = (wy + wh * fy / 2.0).round() * 2.0;
        let bw = ((ww * fw) / 2.0).round().max(2.0) * 2.0;
        let bh = ((wh * fh) / 2.0).round().max(2.0) * 2.0;
        snapshot.append_color(&land_rgba, &rect_f(bx, by, bw, bh));
    }
}

/// Draws a Mac OS 9 Platinum widget card frame onto Cairo with hard offset shadow,
/// nearest-neighbor wallpaper mosaic peek, and classic window chrome.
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

/// Draws a Mac OS 9 Platinum widget card frame using a caller-provided wallpaper mosaic painter.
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
    let off = PIXEL_SHADOW_OFFSET;
    let cw = (w - off).max(16.0);
    let ch = (h - off).max(16.0);
    let pal = MacOs9Palette::from_style(style);
    let is_light = style.mode == AppearanceMode::Light;
    let t = if style.tint.is_finite() {
        style.tint.clamp(0.0, 1.0)
    } else {
        0.61
    };
    let op = pixel_widget_opacity(t, style.high_contrast);
    let arch = archetype_for_kind(kind);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // 1. Hard orthogonal offset pixel drop shadow strictly outside `(0, 0, cw, ch)`.
    set_cairo_u8(cr, pal.ink, if dragging { op.shadow_dragging } else { op.shadow });
    cr.rectangle(cw, off, off, (ch - off).max(0.0));
    cr.rectangle(off, ch, cw, off);
    let _ = cr.fill();

    // 2. Nearest-neighbor pixelated wallpaper mosaic peek underneath translucent surfaces.
    if !style.high_contrast {
        let _ = cr.save();
        cr.rectangle(p, p, (cw - 2.0 * p).max(0.0), (ch - 2.0 * p).max(0.0));
        cr.clip();
        paint_backdrop(cr, cw, ch);
        let _ = cr.restore();
    }

    // 3. Card interior clipped strictly inside `(p, p, cw - 2*p, ch - 2*p)`.
    {
        let _ = cr.save();
        let ix = p;
        let iy = p;
        let iw = (cw - 2.0 * p).max(0.0);
        let ih = (ch - 2.0 * p).max(0.0);
        cr.rectangle(ix, iy, iw, ih);
        cr.clip();

        match arch {
            Mac9Archetype::TitledWindow | Mac9Archetype::Calendar => {
                let is_cal = arch == Mac9Archetype::Calendar;
                let hdr_bot = 24.0_f64.min(ch - p);
                let hdr_h = (hdr_bot - iy).max(0.0);

                // Titlebar fill
                if is_cal {
                    set_cairo_u8(cr, pal.cal_hdr, op.calendar_header);
                } else {
                    set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                }
                cr.rectangle(ix, iy, iw, hdr_h);
                let _ = cr.fill();

                // Titlebar 3D highlight & shade
                if hdr_h >= 6.0 {
                    let top_hi = if is_cal { [228, 86, 108] } else { pal.chrome_hi };
                    let bot_sh = if is_cal { pal.cal_stripe } else { pal.chrome_shade };
                    draw_mac9_bevel_rect(
                        cr,
                        ix,
                        iy,
                        iw,
                        hdr_h,
                        1.0,
                        top_hi,
                        if is_cal { 0.85 } else { 0.90 },
                        bot_sh,
                        0.72,
                    );
                }

                // Close & WindowShade boxes + horizontal Platinum pinstripes
                if cw >= 72.0 && hdr_h >= 14.0 {
                    let b_sz = if is_cal { 10.0 } else { 12.0 };
                    let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                    let box_bg = if is_cal { pal.cal_hdr } else { pal.chrome_bg };
                    let box_hi = if is_cal { [232, 108, 126] } else { pal.chrome_hi };
                    let box_sh = if is_cal { pal.cal_stripe } else { pal.chrome_shade };
                    draw_mac9_window_box(
                        cr,
                        ix + 5.0,
                        by,
                        b_sz,
                        false,
                        &pal,
                        op.border,
                        if is_cal { op.calendar_header } else { op.card_fill },
                        box_bg,
                        box_hi,
                        box_sh,
                    );
                    draw_mac9_window_box(
                        cr,
                        cw - p - 5.0 - b_sz,
                        by,
                        b_sz,
                        true,
                        &pal,
                        op.border,
                        if is_cal { op.calendar_header } else { op.card_fill },
                        box_bg,
                        box_hi,
                        box_sh,
                    );
                    let stripe_x = ix + 5.0 + b_sz + 4.0;
                    let stripe_w = (cw - p - 5.0 - b_sz - 4.0 - stripe_x).max(0.0);
                    let pairs = if is_cal { 5 } else { 6 };
                    let stripe_y = iy + ((hdr_h - (pairs as f64) * 2.0) * 0.5).floor();
                    if is_cal {
                        draw_mac9_pinstripes(
                            cr,
                            stripe_x,
                            stripe_y,
                            stripe_w,
                            pairs,
                            [226, 92, 114],
                            0.42,
                            pal.cal_stripe,
                            0.55,
                        );
                    } else {
                        draw_mac9_pinstripes(
                            cr,
                            stripe_x,
                            stripe_y,
                            stripe_w,
                            pairs,
                            pal.chrome_hi,
                            0.72,
                            pal.chrome_stripe,
                            0.68,
                        );
                    }
                }

                // Miniature PICT badge centered in titlebar for Photos (covered by label plate when empty)
                if kind == "photos" && cw >= 96.0 && hdr_h >= 16.0 {
                    let px = (cw * 0.5 - 6.0).floor();
                    let py = (iy + (hdr_h - 10.0) * 0.5).floor();
                    set_cairo_u8(cr, pal.chrome_bg, op.card_fill.max(0.70));
                    cr.rectangle(px - 2.0, py - 1.0, 16.0, 12.0);
                    let _ = cr.fill();
                    set_cairo_u8(cr, pal.ink, op.border);
                    draw_mac9_outline(cr, px, py, 12.0, 10.0, 1.0);
                    set_cairo_u8(cr, [74, 152, 224], 0.92);
                    cr.rectangle(px + 1.0, py + 1.0, 10.0, 5.0);
                    let _ = cr.fill();
                    set_cairo_u8(cr, [58, 164, 84], 0.92);
                    cr.rectangle(px + 1.0, py + 6.0, 10.0, 3.0);
                    let _ = cr.fill();
                    set_cairo_u8(cr, [255, 214, 62], 0.95);
                    cr.rectangle(px + 8.0, py + 2.0, 2.0, 2.0);
                    let _ = cr.fill();
                }

                // Titlebar bottom separator
                let div_y = hdr_bot;
                if div_y + p <= ch - p {
                    set_cairo_u8(cr, pal.ink, op.border);
                    cr.rectangle(ix, div_y, iw, p);
                    let _ = cr.fill();
                }

                // Lower body: Platinum frame margins around sunken 3D well
                let body_y = (div_y + p).min(ch - p);
                let body_h = (ch - p - body_y).max(0.0);
                if body_h > 0.0 {
                    let well_x = ix + 4.0;
                    let well_y = body_y + 2.0;
                    let well_w = (iw - 8.0).max(0.0);
                    let well_h = (body_h - 6.0).max(0.0);

                    if well_w >= 12.0 && well_h >= 12.0 {
                        // Non-overlapping Platinum perimeter strips
                        set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                        cr.rectangle(ix, body_y, 4.0, body_h);
                        cr.rectangle(cw - p - 4.0, body_y, 4.0, body_h);
                        cr.rectangle(well_x, body_y, well_w, 2.0);
                        cr.rectangle(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0));
                        let _ = cr.fill();

                        // Outer raised chrome bevel (non-overlapping)
                        set_cairo_u8(cr, pal.chrome_hi, if is_light { op.bevel_hi_light } else { op.bevel_hi_dark });
                        cr.rectangle(ix, body_y, p, (body_h - p).max(0.0));
                        let _ = cr.fill();
                        set_cairo_u8(cr, pal.chrome_shade, if is_light { op.bevel_shade_light } else { op.bevel_shade_dark });
                        cr.rectangle(ix + p, ch - 2.0 * p, (iw - p).max(0.0), p);
                        cr.rectangle(cw - 2.0 * p, body_y, p, (body_h - p).max(0.0));
                        let _ = cr.fill();

                        // Sunken well interior
                        let wx = well_x + p;
                        let wy = well_y + p;
                        let ww = (well_w - 2.0 * p).max(0.0);
                        let wh = (well_h - 2.0 * p).max(0.0);

                        if kind == "weather" {
                            cr.push_group();
                            draw_mac9_weather_sky_opaque(cr, well_x, well_y, well_w, well_h, p, is_light);
                            let _ = cr.pop_group_to_source();
                            let _ = cr.paint_with_alpha(op.weather_fill);

                            if !is_light {
                                cr.set_source_rgba(1.0, 0.96, 0.76, 0.92);
                                for (sx, sy) in [
                                    (well_x + well_w - 38.0, well_y + 10.0),
                                    (well_x + well_w - 18.0, well_y + 18.0),
                                    (well_x + well_w - 56.0, well_y + 22.0),
                                    (well_x + well_w - 26.0, well_y + 34.0),
                                ] {
                                    if sx > well_x + 42.0 && sy < well_y + well_h - 10.0 {
                                        cr.rectangle(sx, sy, p, p);
                                    }
                                }
                                let _ = cr.fill();
                            }
                        } else {
                            set_cairo_u8(cr, pal.well_bg, op.card_fill);
                            cr.rectangle(well_x, well_y, well_w, well_h);
                            let _ = cr.fill();

                            if kind == "world-clock" {
                                draw_mac9_world_map_overlay(cr, wx, wy, ww, wh, &pal, is_light);
                            }
                        }

                        // Sunken 3D well rim
                        draw_mac9_bevel_rect(
                            cr,
                            well_x,
                            well_y,
                            well_w,
                            well_h,
                            1.0,
                            pal.chrome_dark,
                            if is_light { 0.72 } else { 0.84 },
                            pal.chrome_hi,
                            if is_light { 0.82 } else { 0.34 },
                        );
                    } else {
                        set_cairo_u8(cr, pal.well_bg, op.card_fill);
                        cr.rectangle(ix, body_y, iw, body_h);
                        let _ = cr.fill();
                    }
                }
            }
            Mac9Archetype::Stickies => {
                let hdr_bot = 20.0_f64.min(ch - p);
                let hdr_h = (hdr_bot - iy).max(0.0);

                // Canary Stickies drag bar
                set_cairo_u8(cr, pal.stickies_hdr, op.calendar_header);
                cr.rectangle(ix, iy, iw, hdr_h);
                let _ = cr.fill();
                if hdr_h >= 6.0 {
                    draw_mac9_bevel_rect(
                        cr,
                        ix,
                        iy,
                        iw,
                        hdr_h,
                        1.0,
                        mix_u8(pal.stickies_hdr, [255, 255, 255], 0.45),
                        0.80,
                        pal.stickies_rule,
                        0.72,
                    );
                }

                if cw >= 72.0 && hdr_h >= 12.0 {
                    let b_sz = 10.0;
                    let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                    let hi = mix_u8(pal.stickies_hdr, [255, 255, 255], 0.50);
                    draw_mac9_window_box(
                        cr,
                        ix + 5.0,
                        by,
                        b_sz,
                        false,
                        &pal,
                        op.border,
                        op.calendar_header,
                        pal.stickies_hdr,
                        hi,
                        pal.stickies_rule,
                    );
                    draw_mac9_window_box(
                        cr,
                        cw - p - 5.0 - b_sz,
                        by,
                        b_sz,
                        true,
                        &pal,
                        op.border,
                        op.calendar_header,
                        pal.stickies_hdr,
                        hi,
                        pal.stickies_rule,
                    );
                }

                let div_y = hdr_bot;
                if div_y + p <= ch - p {
                    set_cairo_u8(cr, pal.ink, op.border);
                    cr.rectangle(ix, div_y, iw, p);
                    let _ = cr.fill();
                }

                let body_y = (div_y + p).min(ch - p);
                let body_h = (ch - p - body_y).max(0.0);
                if body_h > 0.0 {
                    cr.push_group();
                    set_cairo_u8(cr, pal.stickies_bg, 1.0);
                    cr.rectangle(ix, body_y, iw, body_h);
                    let _ = cr.fill();

                    // Faint horizontal notepad rules
                    set_cairo_u8(cr, pal.stickies_rule, 0.55);
                    let mut ry = body_y + 20.0;
                    while ry < ch - p - 6.0 {
                        cr.rectangle(ix + 6.0, ry, (iw - 12.0).max(0.0), 1.0);
                        ry += 22.0;
                    }
                    let _ = cr.fill();

                    draw_mac9_bevel_rect(
                        cr,
                        ix,
                        body_y,
                        iw,
                        body_h,
                        1.0,
                        mix_u8(pal.stickies_bg, [255, 255, 255], 0.40),
                        0.72,
                        pal.stickies_rule,
                        0.68,
                    );
                    let _ = cr.pop_group_to_source();
                    let _ = cr.paint_with_alpha(op.card_fill);
                }
            }
            Mac9Archetype::Windoid => {
                let hdr_bot = 16.0_f64.min(ch - p);
                let hdr_h = (hdr_bot - iy).max(0.0);

                set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                cr.rectangle(ix, iy, iw, hdr_h);
                let _ = cr.fill();

                if hdr_h >= 6.0 {
                    draw_mac9_bevel_rect(cr, ix, iy, iw, hdr_h, 1.0, pal.chrome_hi, 0.85, pal.chrome_shade, 0.70);
                }
                if cw >= 64.0 && hdr_h >= 10.0 {
                    let b_sz = 8.0;
                    let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                    draw_mac9_window_box(
                        cr,
                        ix + 4.0,
                        by,
                        b_sz,
                        false,
                        &pal,
                        op.border,
                        op.card_fill,
                        pal.chrome_bg,
                        pal.chrome_hi,
                        pal.chrome_shade,
                    );
                    draw_mac9_window_box(
                        cr,
                        cw - p - 4.0 - b_sz,
                        by,
                        b_sz,
                        true,
                        &pal,
                        op.border,
                        op.card_fill,
                        pal.chrome_bg,
                        pal.chrome_hi,
                        pal.chrome_shade,
                    );
                    let stripe_x = ix + 4.0 + b_sz + 4.0;
                    let stripe_w = (cw - p - 4.0 - b_sz - 4.0 - stripe_x).max(0.0);
                    let stripe_y = iy + ((hdr_h - 8.0) * 0.5).floor();
                    draw_mac9_pinstripes(
                        cr,
                        stripe_x,
                        stripe_y,
                        stripe_w,
                        4,
                        pal.chrome_hi,
                        0.72,
                        pal.chrome_stripe,
                        0.68,
                    );
                }

                let div_y = hdr_bot;
                if div_y + p <= ch - p {
                    set_cairo_u8(cr, pal.ink, op.border);
                    cr.rectangle(ix, div_y, iw, p);
                    let _ = cr.fill();
                }

                let body_y = (div_y + p).min(ch - p);
                let body_h = (ch - p - body_y).max(0.0);
                if body_h > 0.0 {
                    let well_x = ix + 4.0;
                    let well_y = body_y + 2.0;
                    let well_w = (iw - 8.0).max(0.0);
                    let well_h = (body_h - 6.0).max(0.0);
                    if well_w >= 12.0 && well_h >= 12.0 {
                        set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                        cr.rectangle(ix, body_y, 4.0, body_h);
                        cr.rectangle(cw - p - 4.0, body_y, 4.0, body_h);
                        cr.rectangle(well_x, body_y, well_w, 2.0);
                        cr.rectangle(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0));
                        let _ = cr.fill();

                        set_cairo_u8(cr, pal.chrome_hi, if is_light { op.bevel_hi_light } else { op.bevel_hi_dark });
                        cr.rectangle(ix, body_y, p, (body_h - p).max(0.0));
                        let _ = cr.fill();
                        set_cairo_u8(cr, pal.chrome_shade, if is_light { op.bevel_shade_light } else { op.bevel_shade_dark });
                        cr.rectangle(ix + p, ch - 2.0 * p, (iw - p).max(0.0), p);
                        cr.rectangle(cw - 2.0 * p, body_y, p, (body_h - p).max(0.0));
                        let _ = cr.fill();

                        set_cairo_u8(cr, pal.well_bg, op.card_fill);
                        cr.rectangle(well_x, well_y, well_w, well_h);
                        let _ = cr.fill();

                        draw_mac9_bevel_rect(
                            cr,
                            well_x,
                            well_y,
                            well_w,
                            well_h,
                            1.0,
                            pal.chrome_dark,
                            if is_light { 0.70 } else { 0.82 },
                            pal.chrome_hi,
                            if is_light { 0.82 } else { 0.34 },
                        );
                    } else {
                        set_cairo_u8(cr, pal.well_bg, op.card_fill);
                        cr.rectangle(ix, body_y, iw, body_h);
                        let _ = cr.fill();
                    }
                }
            }
            Mac9Archetype::Launcher => {
                let toolbar_y = (if ch < 220.0 { 30.0_f64 } else { 34.0_f64 }).min(ch - p);
                let hdr_h = (toolbar_y - iy).max(0.0);

                set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                cr.rectangle(ix, iy, iw, hdr_h);
                let _ = cr.fill();

                if hdr_h >= 8.0 {
                    draw_mac9_bevel_rect(cr, ix, iy, iw, hdr_h, 1.0, pal.chrome_hi, 0.85, pal.chrome_shade, 0.72);
                    draw_mac9_pinstripes(
                        cr,
                        ix + 4.0,
                        iy + 2.0,
                        (iw - 8.0).max(0.0),
                        2,
                        pal.chrome_hi,
                        0.68,
                        pal.chrome_stripe,
                        0.52,
                    );
                }

                let div_y = toolbar_y;
                if div_y + p <= ch - p {
                    set_cairo_u8(cr, pal.ink, op.border);
                    cr.rectangle(ix, div_y, iw, p);
                    let _ = cr.fill();
                }

                let body_y = (div_y + p).min(ch - p);
                let body_h = (ch - p - body_y).max(0.0);
                if body_h > 0.0 {
                    let well_x = ix + 4.0;
                    let well_y = body_y + 2.0;
                    let well_w = (iw - 8.0).max(0.0);
                    let well_h = (body_h - 6.0).max(0.0);
                    if well_w >= 12.0 && well_h >= 12.0 {
                        set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                        cr.rectangle(ix, body_y, 4.0, body_h);
                        cr.rectangle(cw - p - 4.0, body_y, 4.0, body_h);
                        cr.rectangle(well_x, body_y, well_w, 2.0);
                        cr.rectangle(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0));
                        let _ = cr.fill();

                        set_cairo_u8(cr, pal.well_bg, op.card_fill);
                        cr.rectangle(well_x, well_y, well_w, well_h);
                        let _ = cr.fill();

                        draw_mac9_bevel_rect(
                            cr,
                            well_x,
                            well_y,
                            well_w,
                            well_h,
                            1.0,
                            pal.chrome_dark,
                            if is_light { 0.72 } else { 0.84 },
                            pal.chrome_hi,
                            if is_light { 0.82 } else { 0.34 },
                        );
                    } else {
                        set_cairo_u8(cr, pal.well_bg, op.card_fill);
                        cr.rectangle(ix, body_y, iw, body_h);
                        let _ = cr.fill();
                    }
                }
            }
            Mac9Archetype::AudioDeck => {
                // Mac OS 9 AppleCD Audio Player Platinum metallic chassis
                set_cairo_u8(cr, pal.chrome_bg, op.card_fill);
                cr.rectangle(ix, iy, iw, ih);
                let _ = cr.fill();

                draw_mac9_bevel_rect(
                    cr,
                    ix,
                    iy,
                    iw,
                    ih,
                    p,
                    pal.chrome_hi,
                    if is_light { op.bevel_hi_light } else { op.bevel_hi_dark },
                    pal.chrome_shade,
                    if is_light { op.bevel_shade_light } else { op.bevel_shade_dark },
                );

                // Top micro-pinstripe grip + corner vent grill pips
                if iw > 24.0 && ih > 24.0 {
                    draw_mac9_pinstripes(
                        cr,
                        ix + 6.0,
                        iy + 3.0,
                        (iw - 12.0).max(0.0),
                        2,
                        pal.chrome_hi,
                        0.68,
                        pal.chrome_stripe,
                        0.55,
                    );
                    set_cairo_u8(cr, pal.chrome_dark, 0.55);
                    for (vx, vy) in [
                        (ix + 6.0, ch - p - 8.0),
                        (ix + 10.0, ch - p - 8.0),
                        (cw - p - 12.0, ch - p - 8.0),
                        (cw - p - 8.0, ch - p - 8.0),
                    ] {
                        cr.rectangle(vx, vy, p, p);
                    }
                    let _ = cr.fill();
                }
            }
        }

        let _ = cr.restore();
    }

    // 4. Crisp 2px orthogonal Mac OS 9 outer border.
    if dragging {
        set_cairo_u8(cr, pal.accent, 1.0);
    } else {
        set_cairo_u8(cr, pal.ink, op.border);
    }
    draw_mac9_outline(cr, 0.0, 0.0, cw, ch, p);

    let _ = cr.restore();
}

/// Pure-GPU GSK equivalent of `draw_pixel_widget_frame`: emits only GPU `RenderNode`s (zero Cairo).
#[allow(clippy::too_many_arguments)]
pub fn snapshot_pixel_widget_frame(
    snapshot: &gtk::Snapshot,
    w: f64,
    h: f64,
    kind: &str,
    style: WidgetRenderStyle,
    dragging: bool,
    wallpaper_tex: Option<&(gdk::Texture, i32, i32)>,
    screen_x: f64,
    screen_y: f64,
    mon_w: f64,
    mon_h: f64,
) {
    if w <= 8.0 || h <= 8.0 {
        return;
    }
    let p = PIXEL_STEP;
    let off = PIXEL_SHADOW_OFFSET;
    let cw = (w - off).max(16.0);
    let ch = (h - off).max(16.0);
    let pal = MacOs9Palette::from_style(style);
    let is_light = style.mode == AppearanceMode::Light;
    let op = pixel_widget_opacity(style.tint, style.high_contrast);
    let arch = archetype_for_kind(kind);

    // 1. Hard orthogonal offset pixel drop shadow strictly outside `(0, 0, cw, ch)`.
    let shadow_rgba = rgba_u8(pal.ink, if dragging { op.shadow_dragging } else { op.shadow } as f32);
    snapshot.append_color(&shadow_rgba, &rect_f(cw, off, off, (ch - off).max(0.0)));
    snapshot.append_color(&shadow_rgba, &rect_f(off, ch, cw, off));

    let ix = p;
    let iy = p;
    let iw = (cw - 2.0 * p).max(0.0);
    let ih = (ch - 2.0 * p).max(0.0);

    // 2. Nearest-neighbor pixelated wallpaper mosaic peek underneath translucent surfaces.
    if !style.high_contrast && mon_w > 1.0 && mon_h > 1.0 {
        if let Some((tex, surf_w, surf_h)) = wallpaper_tex {
            if *surf_w > 0 && *surf_h > 0 {
                let scale = (mon_w / *surf_w as f64).max(mon_h / *surf_h as f64);
                let scaled_w = *surf_w as f64 * scale;
                let scaled_h = *surf_h as f64 * scale;
                let ox = (mon_w - scaled_w) * 0.5 - screen_x;
                let oy = (mon_h - scaled_h) * 0.5 - screen_y;
                snapshot.push_clip(&rect_f(ix, iy, iw, ih));
                snapshot.append_scaled_texture(
                    tex,
                    gtk::gsk::ScalingFilter::Nearest,
                    &rect_f(ox, oy, scaled_w, scaled_h),
                );
                snapshot.pop();
            }
        }
    }

    // 3. Card interior per Mac OS 9 archetype (non-overlapping translucent bands).
    let border_rgba = rgba_u8(pal.ink, op.border as f32);
    let chrome_rgba = rgba_u8(pal.chrome_bg, op.card_fill as f32);
    let well_rgba = rgba_u8(pal.well_bg, op.card_fill as f32);
    let bevel_hi_rgba = rgba_u8(
        pal.chrome_hi,
        (if is_light { op.bevel_hi_light } else { op.bevel_hi_dark }) as f32,
    );
    let bevel_sh_rgba = rgba_u8(
        pal.chrome_shade,
        (if is_light { op.bevel_shade_light } else { op.bevel_shade_dark }) as f32,
    );
    let well_dark_rgba = rgba_u8(pal.chrome_dark, if is_light { 0.72 } else { 0.84 });
    let well_hi_rgba = rgba_u8(pal.chrome_hi, if is_light { 0.82 } else { 0.34 });

    snapshot.push_clip(&rect_f(ix, iy, iw, ih));
    match arch {
        Mac9Archetype::TitledWindow | Mac9Archetype::Calendar => {
            let is_cal = arch == Mac9Archetype::Calendar;
            let hdr_bot = 24.0_f64.min(ch - p);
            let hdr_h = (hdr_bot - iy).max(0.0);

            let hdr_fill = if is_cal {
                rgba_u8(pal.cal_hdr, op.calendar_header as f32)
            } else {
                chrome_rgba
            };
            snapshot.append_color(&hdr_fill, &rect_f(ix, iy, iw, hdr_h));

            if hdr_h >= 6.0 {
                let top_hi = if is_cal {
                    rgba_u8([228, 86, 108], 0.85)
                } else {
                    rgba_u8(pal.chrome_hi, 0.90)
                };
                let bot_sh = if is_cal {
                    rgba_u8(pal.cal_stripe, 0.72)
                } else {
                    rgba_u8(pal.chrome_shade, 0.72)
                };
                snapshot_mac9_bevel_rect(snapshot, ix, iy, iw, hdr_h, 1.0, &top_hi, &bot_sh);
            }

            if cw >= 72.0 && hdr_h >= 14.0 {
                let b_sz = if is_cal { 10.0 } else { 12.0 };
                let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                let box_bg = if is_cal { pal.cal_hdr } else { pal.chrome_bg };
                let box_hi = if is_cal { [232, 108, 126] } else { pal.chrome_hi };
                let box_sh = if is_cal { pal.cal_stripe } else { pal.chrome_shade };
                let box_a = if is_cal { op.calendar_header } else { op.card_fill };
                snapshot_mac9_window_box(
                    snapshot,
                    ix + 5.0,
                    by,
                    b_sz,
                    false,
                    &pal,
                    op.border,
                    box_a,
                    box_bg,
                    box_hi,
                    box_sh,
                );
                snapshot_mac9_window_box(
                    snapshot,
                    cw - p - 5.0 - b_sz,
                    by,
                    b_sz,
                    true,
                    &pal,
                    op.border,
                    box_a,
                    box_bg,
                    box_hi,
                    box_sh,
                );
                let stripe_x = ix + 5.0 + b_sz + 4.0;
                let stripe_w = (cw - p - 5.0 - b_sz - 4.0 - stripe_x).max(0.0);
                let pairs = if is_cal { 5 } else { 6 };
                let stripe_y = iy + ((hdr_h - (pairs as f64) * 2.0) * 0.5).floor();
                if is_cal {
                    snapshot_mac9_pinstripes(
                        snapshot,
                        stripe_x,
                        stripe_y,
                        stripe_w,
                        pairs,
                        &rgba_u8([226, 92, 114], 0.42),
                        &rgba_u8(pal.cal_stripe, 0.55),
                    );
                } else {
                    snapshot_mac9_pinstripes(
                        snapshot,
                        stripe_x,
                        stripe_y,
                        stripe_w,
                        pairs,
                        &rgba_u8(pal.chrome_hi, 0.72),
                        &rgba_u8(pal.chrome_stripe, 0.68),
                    );
                }
            }

            if kind == "photos" && cw >= 96.0 && hdr_h >= 16.0 {
                let px = (cw * 0.5 - 6.0).floor();
                let py = (iy + (hdr_h - 10.0) * 0.5).floor();
                snapshot.append_color(
                    &rgba_u8(pal.chrome_bg, op.card_fill.max(0.70) as f32),
                    &rect_f(px - 2.0, py - 1.0, 16.0, 12.0),
                );
                snapshot_mac9_outline(snapshot, px, py, 12.0, 10.0, 1.0, &border_rgba);
                snapshot.append_color(&rgba_u8([74, 152, 224], 0.92), &rect_f(px + 1.0, py + 1.0, 10.0, 5.0));
                snapshot.append_color(&rgba_u8([58, 164, 84], 0.92), &rect_f(px + 1.0, py + 6.0, 10.0, 3.0));
                snapshot.append_color(&rgba_u8([255, 214, 62], 0.95), &rect_f(px + 8.0, py + 2.0, 2.0, 2.0));
            }

            let div_y = hdr_bot;
            if div_y + p <= ch - p {
                snapshot.append_color(&border_rgba, &rect_f(ix, div_y, iw, p));
            }

            let body_y = (div_y + p).min(ch - p);
            let body_h = (ch - p - body_y).max(0.0);
            if body_h > 0.0 {
                let well_x = ix + 4.0;
                let well_y = body_y + 2.0;
                let well_w = (iw - 8.0).max(0.0);
                let well_h = (body_h - 6.0).max(0.0);
                if well_w >= 12.0 && well_h >= 12.0 {
                    snapshot.append_color(&chrome_rgba, &rect_f(ix, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(cw - p - 4.0, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(well_x, body_y, well_w, 2.0));
                    snapshot.append_color(
                        &chrome_rgba,
                        &rect_f(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0)),
                    );

                    snapshot.append_color(&bevel_hi_rgba, &rect_f(ix, body_y, p, (body_h - p).max(0.0)));
                    snapshot.append_color(&bevel_sh_rgba, &rect_f(ix + p, ch - 2.0 * p, (iw - p).max(0.0), p));
                    snapshot.append_color(&bevel_sh_rgba, &rect_f(cw - 2.0 * p, body_y, p, (body_h - p).max(0.0)));

                    if kind == "weather" {
                        snapshot.push_opacity(op.weather_fill);
                        snapshot_mac9_weather_sky_opaque(snapshot, well_x, well_y, well_w, well_h, p, is_light);
                        snapshot.pop();

                        if !is_light {
                            let star_rgba = gdk::RGBA::new(1.0, 0.96, 0.76, 0.92);
                            for (sx, sy) in [
                                (well_x + well_w - 38.0, well_y + 10.0),
                                (well_x + well_w - 18.0, well_y + 18.0),
                                (well_x + well_w - 56.0, well_y + 22.0),
                                (well_x + well_w - 26.0, well_y + 34.0),
                            ] {
                                if sx > well_x + 42.0 && sy < well_y + well_h - 10.0 {
                                    snapshot.append_color(&star_rgba, &rect_f(sx, sy, p, p));
                                }
                            }
                        }
                    } else {
                        snapshot.append_color(&well_rgba, &rect_f(well_x, well_y, well_w, well_h));
                        if kind == "world-clock" {
                            snapshot_mac9_world_map_overlay(
                                snapshot,
                                well_x + p,
                                well_y + p,
                                (well_w - 2.0 * p).max(0.0),
                                (well_h - 2.0 * p).max(0.0),
                                &pal,
                                is_light,
                            );
                        }
                    }

                    snapshot_mac9_bevel_rect(
                        snapshot,
                        well_x,
                        well_y,
                        well_w,
                        well_h,
                        1.0,
                        &well_dark_rgba,
                        &well_hi_rgba,
                    );
                } else {
                    snapshot.append_color(&well_rgba, &rect_f(ix, body_y, iw, body_h));
                }
            }
        }
        Mac9Archetype::Stickies => {
            let hdr_bot = 20.0_f64.min(ch - p);
            let hdr_h = (hdr_bot - iy).max(0.0);
            snapshot.append_color(&rgba_u8(pal.stickies_hdr, op.calendar_header as f32), &rect_f(ix, iy, iw, hdr_h));
            if hdr_h >= 6.0 {
                let hi = mix_u8(pal.stickies_hdr, [255, 255, 255], 0.45);
                snapshot_mac9_bevel_rect(
                    snapshot,
                    ix,
                    iy,
                    iw,
                    hdr_h,
                    1.0,
                    &rgba_u8(hi, 0.80),
                    &rgba_u8(pal.stickies_rule, 0.72),
                );
            }
            if cw >= 72.0 && hdr_h >= 12.0 {
                let b_sz = 10.0;
                let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                let hi = mix_u8(pal.stickies_hdr, [255, 255, 255], 0.50);
                snapshot_mac9_window_box(
                    snapshot,
                    ix + 5.0,
                    by,
                    b_sz,
                    false,
                    &pal,
                    op.border,
                    op.calendar_header,
                    pal.stickies_hdr,
                    hi,
                    pal.stickies_rule,
                );
                snapshot_mac9_window_box(
                    snapshot,
                    cw - p - 5.0 - b_sz,
                    by,
                    b_sz,
                    true,
                    &pal,
                    op.border,
                    op.calendar_header,
                    pal.stickies_hdr,
                    hi,
                    pal.stickies_rule,
                );
            }

            let div_y = hdr_bot;
            if div_y + p <= ch - p {
                snapshot.append_color(&border_rgba, &rect_f(ix, div_y, iw, p));
            }
            let body_y = (div_y + p).min(ch - p);
            let body_h = (ch - p - body_y).max(0.0);
            if body_h > 0.0 {
                snapshot.push_opacity(op.card_fill);
                snapshot.append_color(&rgba_u8(pal.stickies_bg, 1.0), &rect_f(ix, body_y, iw, body_h));
                let rule_rgba = rgba_u8(pal.stickies_rule, 0.55);
                let mut ry = body_y + 20.0;
                while ry < ch - p - 6.0 {
                    snapshot.append_color(&rule_rgba, &rect_f(ix + 6.0, ry, (iw - 12.0).max(0.0), 1.0));
                    ry += 22.0;
                }
                let hi = mix_u8(pal.stickies_bg, [255, 255, 255], 0.40);
                snapshot_mac9_bevel_rect(
                    snapshot,
                    ix,
                    body_y,
                    iw,
                    body_h,
                    1.0,
                    &rgba_u8(hi, 0.72),
                    &rgba_u8(pal.stickies_rule, 0.68),
                );
                snapshot.pop();
            }
        }
        Mac9Archetype::Windoid => {
            let hdr_bot = 16.0_f64.min(ch - p);
            let hdr_h = (hdr_bot - iy).max(0.0);
            snapshot.append_color(&chrome_rgba, &rect_f(ix, iy, iw, hdr_h));
            if hdr_h >= 6.0 {
                snapshot_mac9_bevel_rect(
                    snapshot,
                    ix,
                    iy,
                    iw,
                    hdr_h,
                    1.0,
                    &rgba_u8(pal.chrome_hi, 0.85),
                    &rgba_u8(pal.chrome_shade, 0.70),
                );
            }
            if cw >= 64.0 && hdr_h >= 10.0 {
                let b_sz = 8.0;
                let by = iy + ((hdr_h - b_sz) * 0.5).floor();
                snapshot_mac9_window_box(
                    snapshot,
                    ix + 4.0,
                    by,
                    b_sz,
                    false,
                    &pal,
                    op.border,
                    op.card_fill,
                    pal.chrome_bg,
                    pal.chrome_hi,
                    pal.chrome_shade,
                );
                snapshot_mac9_window_box(
                    snapshot,
                    cw - p - 4.0 - b_sz,
                    by,
                    b_sz,
                    true,
                    &pal,
                    op.border,
                    op.card_fill,
                    pal.chrome_bg,
                    pal.chrome_hi,
                    pal.chrome_shade,
                );
                let stripe_x = ix + 4.0 + b_sz + 4.0;
                let stripe_w = (cw - p - 4.0 - b_sz - 4.0 - stripe_x).max(0.0);
                let stripe_y = iy + ((hdr_h - 8.0) * 0.5).floor();
                snapshot_mac9_pinstripes(
                    snapshot,
                    stripe_x,
                    stripe_y,
                    stripe_w,
                    4,
                    &rgba_u8(pal.chrome_hi, 0.72),
                    &rgba_u8(pal.chrome_stripe, 0.68),
                );
            }

            let div_y = hdr_bot;
            if div_y + p <= ch - p {
                snapshot.append_color(&border_rgba, &rect_f(ix, div_y, iw, p));
            }
            let body_y = (div_y + p).min(ch - p);
            let body_h = (ch - p - body_y).max(0.0);
            if body_h > 0.0 {
                let well_x = ix + 4.0;
                let well_y = body_y + 2.0;
                let well_w = (iw - 8.0).max(0.0);
                let well_h = (body_h - 6.0).max(0.0);
                if well_w >= 12.0 && well_h >= 12.0 {
                    snapshot.append_color(&chrome_rgba, &rect_f(ix, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(cw - p - 4.0, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(well_x, body_y, well_w, 2.0));
                    snapshot.append_color(
                        &chrome_rgba,
                        &rect_f(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0)),
                    );

                    snapshot.append_color(&bevel_hi_rgba, &rect_f(ix, body_y, p, (body_h - p).max(0.0)));
                    snapshot.append_color(&bevel_sh_rgba, &rect_f(ix + p, ch - 2.0 * p, (iw - p).max(0.0), p));
                    snapshot.append_color(&bevel_sh_rgba, &rect_f(cw - 2.0 * p, body_y, p, (body_h - p).max(0.0)));

                    snapshot.append_color(&well_rgba, &rect_f(well_x, well_y, well_w, well_h));
                    snapshot_mac9_bevel_rect(
                        snapshot,
                        well_x,
                        well_y,
                        well_w,
                        well_h,
                        1.0,
                        &well_dark_rgba,
                        &well_hi_rgba,
                    );
                } else {
                    snapshot.append_color(&well_rgba, &rect_f(ix, body_y, iw, body_h));
                }
            }
        }
        Mac9Archetype::Launcher => {
            let toolbar_y = (if ch < 220.0 { 30.0_f64 } else { 34.0_f64 }).min(ch - p);
            let hdr_h = (toolbar_y - iy).max(0.0);
            snapshot.append_color(&chrome_rgba, &rect_f(ix, iy, iw, hdr_h));
            if hdr_h >= 8.0 {
                snapshot_mac9_bevel_rect(
                    snapshot,
                    ix,
                    iy,
                    iw,
                    hdr_h,
                    1.0,
                    &rgba_u8(pal.chrome_hi, 0.85),
                    &rgba_u8(pal.chrome_shade, 0.72),
                );
                snapshot_mac9_pinstripes(
                    snapshot,
                    ix + 4.0,
                    iy + 2.0,
                    (iw - 8.0).max(0.0),
                    2,
                    &rgba_u8(pal.chrome_hi, 0.68),
                    &rgba_u8(pal.chrome_stripe, 0.52),
                );
            }

            let div_y = toolbar_y;
            if div_y + p <= ch - p {
                snapshot.append_color(&border_rgba, &rect_f(ix, div_y, iw, p));
            }
            let body_y = (div_y + p).min(ch - p);
            let body_h = (ch - p - body_y).max(0.0);
            if body_h > 0.0 {
                let well_x = ix + 4.0;
                let well_y = body_y + 2.0;
                let well_w = (iw - 8.0).max(0.0);
                let well_h = (body_h - 6.0).max(0.0);
                if well_w >= 12.0 && well_h >= 12.0 {
                    snapshot.append_color(&chrome_rgba, &rect_f(ix, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(cw - p - 4.0, body_y, 4.0, body_h));
                    snapshot.append_color(&chrome_rgba, &rect_f(well_x, body_y, well_w, 2.0));
                    snapshot.append_color(
                        &chrome_rgba,
                        &rect_f(well_x, well_y + well_h, well_w, (ch - p - (well_y + well_h)).max(0.0)),
                    );
                    snapshot.append_color(&well_rgba, &rect_f(well_x, well_y, well_w, well_h));
                    snapshot_mac9_bevel_rect(
                        snapshot,
                        well_x,
                        well_y,
                        well_w,
                        well_h,
                        1.0,
                        &well_dark_rgba,
                        &well_hi_rgba,
                    );
                } else {
                    snapshot.append_color(&well_rgba, &rect_f(ix, body_y, iw, body_h));
                }
            }
        }
        Mac9Archetype::AudioDeck => {
            snapshot.append_color(&chrome_rgba, &rect_f(ix, iy, iw, ih));
            snapshot_mac9_bevel_rect(snapshot, ix, iy, iw, ih, p, &bevel_hi_rgba, &bevel_sh_rgba);
            if iw > 24.0 && ih > 24.0 {
                snapshot_mac9_pinstripes(
                    snapshot,
                    ix + 6.0,
                    iy + 3.0,
                    (iw - 12.0).max(0.0),
                    2,
                    &rgba_u8(pal.chrome_hi, 0.68),
                    &rgba_u8(pal.chrome_stripe, 0.55),
                );
                let pip = rgba_u8(pal.chrome_dark, 0.55);
                for (vx, vy) in [
                    (ix + 6.0, ch - p - 8.0),
                    (ix + 10.0, ch - p - 8.0),
                    (cw - p - 12.0, ch - p - 8.0),
                    (cw - p - 8.0, ch - p - 8.0),
                ] {
                    snapshot.append_color(&pip, &rect_f(vx, vy, p, p));
                }
            }
        }
    }
    snapshot.pop();

    // 4. Crisp 2px orthogonal Mac OS 9 outer border.
    let outer_c = if dragging {
        rgba_u8(pal.accent, 1.0)
    } else {
        border_rgba
    };
    snapshot_mac9_outline(snapshot, 0.0, 0.0, cw, ch, p, &outer_c);
}

/// Pure-GPU Mac OS 9 Finder marquee snap preview frame during grid-snapped drag.
pub fn snapshot_pixel_snap_rect(
    snapshot: &gtk::Snapshot,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    accent_rgb: [u8; 3],
) {
    let p = PIXEL_STEP;
    let cw = (sw - PIXEL_SHADOW_OFFSET).max(16.0);
    let ch = (sh - PIXEL_SHADOW_OFFSET).max(16.0);
    let [_, _, accent, _, paper] = icons8_accent_palette(accent_rgb);
    snapshot.append_color(&rgba_u8(accent, 0.16), &rect_f(sx, sy, cw, ch));
    snapshot_mac9_outline(snapshot, sx, sy, cw, ch, p, &rgba_u8(accent, 0.94));
    // Crisp white inner marching-ants corner ticks
    let tick = rgba_u8(paper, 0.92);
    for (tx, ty) in [
        (sx + p, sy + p),
        (sx + cw - 2.0 * p, sy + p),
        (sx + p, sy + ch - 2.0 * p),
        (sx + cw - 2.0 * p, sy + ch - 2.0 * p),
    ] {
        snapshot.append_color(&tick, &rect_f(tx, ty, p, p));
    }
}

/// Draws a Mac OS 9 Finder marquee snap preview frame during grid-snapped drag.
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

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);
    set_cairo_u8(cr, accent, 0.16);
    cr.rectangle(sx, sy, cw, ch);
    let _ = cr.fill();
    set_cairo_u8(cr, accent, 0.94);
    draw_mac9_outline(cr, sx, sy, cw, ch, p);
    let _ = cr.restore();
}

/// Draws a Mac OS 9 Alarm Clock / Date & Time pixel analog clock dial onto Cairo.
pub(crate) fn draw_pixel_analog_clock_dial(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: WidgetRenderStyle,
) {
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let pal = MacOs9Palette::from_style(st);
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
        [252u8, 251, 246]
    } else {
        mix_u8(pal.ink, [26, 29, 38], 0.55)
    };
    let hand_c = if is_light { pal.ink } else { pal.fg };

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    for gy in 0..rows {
        for gx in 0..cols {
            let dx = (gx - cx) as f64 + 0.5;
            let dy = (gy - cy) as f64 + 0.5;
            let dist = dx.hypot(dy);
            if dist <= rad {
                let (c, alpha) = if dist >= rad - 1.15 {
                    (pal.ink, op.border)
                } else if dist >= rad - 2.35 {
                    let bezel = if dx + dy < 0.0 { pal.chrome_hi } else { pal.chrome_shade };
                    (bezel, op.clock_face)
                } else if dist >= rad - 3.35 {
                    let inner_rim = if dx + dy < 0.0 { pal.chrome_dark } else { pal.chrome_mid_hi };
                    (inner_rim, op.clock_face)
                } else {
                    (face_c, op.clock_face)
                };
                set_cairo_u8(cr, c, alpha);
                cr.rectangle(ox + (gx as f64) * p, oy + (gy as f64) * p, p, p);
                let _ = cr.fill();
            }
        }
    }

    // Classic Mac OS 9 watch dial markers (12 o'clock accent diamond, 3/6/9 bars, minor dots)
    for hour in 0..12 {
        let ang = (hour as f64) * PI / 6.0;
        let dist = rad - 5.0;
        let mx = cx + (ang.sin() * dist).round() as i32;
        let my = cy - (ang.cos() * dist).round() as i32;
        if hour == 0 {
            set_cairo_u8(cr, pal.accent, 1.0);
            cr.rectangle(ox + ((mx - 1) as f64) * p, oy + (my as f64) * p, 2.0 * p, 2.0 * p);
        } else if hour % 3 == 0 {
            set_cairo_u8(cr, hand_c, 0.96);
            cr.rectangle(ox + (mx as f64) * p, oy + (my as f64) * p, 1.5 * p, 1.5 * p);
        } else {
            set_cairo_u8(cr, hand_c, 0.62);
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

    set_cairo_u8(cr, hand_c, 1.0);
    let (hx, hy) = hand_tip(hour_ang, 0.46);
    draw_pixel_line(cr, ox, oy, cx, cy, hx, hy, p, true);

    let (mx, my) = hand_tip(min_ang, 0.68);
    draw_pixel_line(cr, ox, oy, cx, cy, mx, my, p, false);

    let sec_c = if is_light { [0xccu8, 0x22, 0x22] } else { [0xffu8, 0x55, 0x44] };
    set_cairo_u8(cr, sec_c, 1.0);
    let (sx, sy) = hand_tip(sec_ang, 0.72);
    let (tx, ty) = hand_tip(sec_ang + PI, 0.16);
    draw_pixel_line(cr, ox, oy, tx, ty, sx, sy, p, false);

    // Mac OS 9 watch center hub with accent/bright pin
    set_cairo_u8(cr, hand_c, 1.0);
    cr.rectangle(ox + ((cx - 1) as f64) * p, oy + ((cy - 1) as f64) * p, 3.0 * p, 3.0 * p);
    let _ = cr.fill();
    set_cairo_u8(cr, pal.accent, 1.0);
    cr.rectangle(ox + (cx as f64) * p, oy + (cy as f64) * p, p, p);
    let _ = cr.fill();

    let _ = cr.restore();
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PixelDialFaceCacheKey {
    w: i32,
    h: i32,
    light: bool,
    high_contrast: bool,
    accent_rgb: [u8; 3],
    tint_milli: i32,
}

fn build_pixel_dial_static_face_texture(
    wi: i32,
    hi: i32,
    st: WidgetRenderStyle,
) -> Option<gdk::Texture> {
    let w = wi as f64;
    let h = hi as f64;
    let p = PIXEL_STEP;
    let cols = (w / p).floor() as i32;
    let rows = (h / p).floor() as i32;
    if cols < 8 || rows < 8 || wi <= 0 || hi <= 0 {
        return None;
    }
    let op = pixel_widget_opacity(st.tint, st.high_contrast);
    let pal = MacOs9Palette::from_style(st);
    let is_light = st.mode == AppearanceMode::Light;
    let cx = cols / 2;
    let cy = rows / 2;
    let rad = (cx.min(cy) - 1) as f64;
    let face_c = if is_light {
        [252u8, 251, 246]
    } else {
        mix_u8(pal.ink, [26, 29, 38], 0.55)
    };
    let hand_c = if is_light { pal.ink } else { pal.fg };

    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, wi, hi).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        let ox = (w - (cols as f64) * p) * 0.5;
        let oy = (h - (rows as f64) * p) * 0.5;
        cr.set_antialias(cairo::Antialias::None);
        for gy in 0..rows {
            for gx in 0..cols {
                let dx = (gx - cx) as f64 + 0.5;
                let dy = (gy - cy) as f64 + 0.5;
                let dist = dx.hypot(dy);
                if dist <= rad {
                    let (c, alpha) = if dist >= rad - 1.15 {
                        (pal.ink, op.border)
                    } else if dist >= rad - 2.35 {
                        let bezel = if dx + dy < 0.0 { pal.chrome_hi } else { pal.chrome_shade };
                        (bezel, op.clock_face)
                    } else if dist >= rad - 3.35 {
                        let inner_rim = if dx + dy < 0.0 { pal.chrome_dark } else { pal.chrome_mid_hi };
                        (inner_rim, op.clock_face)
                    } else {
                        (face_c, op.clock_face)
                    };
                    set_cairo_u8(&cr, c, alpha);
                    cr.rectangle(ox + (gx as f64) * p, oy + (gy as f64) * p, p, p);
                    let _ = cr.fill();
                }
            }
        }
        for hour in 0..12 {
            let ang = (hour as f64) * PI / 6.0;
            let dist = rad - 5.0;
            let mx = cx + (ang.sin() * dist).round() as i32;
            let my = cy - (ang.cos() * dist).round() as i32;
            if hour == 0 {
                set_cairo_u8(&cr, pal.accent, 1.0);
                cr.rectangle(ox + ((mx - 1) as f64) * p, oy + (my as f64) * p, 2.0 * p, 2.0 * p);
            } else if hour % 3 == 0 {
                set_cairo_u8(&cr, hand_c, 0.96);
                cr.rectangle(ox + (mx as f64) * p, oy + (my as f64) * p, 1.5 * p, 1.5 * p);
            } else {
                set_cairo_u8(&cr, hand_c, 0.62);
                cr.rectangle(ox + (mx as f64) * p, oy + (my as f64) * p, p, p);
            }
            let _ = cr.fill();
        }
    }
    surf.flush();
    let stride = surf.stride() as usize;
    let data = surf.data().ok()?;
    let bytes = glib::Bytes::from(&*data);
    let tex: gdk::Texture = gdk::MemoryTexture::new(
        wi,
        hi,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    )
    .upcast();
    drop(data);
    Some(tex)
}

fn snapshot_gpu_pixel_line(
    snapshot: &gtk::Snapshot,
    ox: f64,
    oy: f64,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    p: f64,
    thick: bool,
    rgba: &gdk::RGBA,
) {
    let sz = if thick { p * 1.5 } else { p };
    for (gx, gy) in bresenham_points(x0, y0, x1, y1) {
        snapshot.append_color(rgba, &rect_f(ox + f64::from(gx) * p, oy + f64::from(gy) * p, sz, sz));
    }
}

mod clock_imp {
    use super::*;

    pub struct GpuAnalogClockWidgetPriv {
        pub(super) pixel_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
        pub(super) face_cache: RefCell<Option<(PixelDialFaceCacheKey, gdk::Texture)>>,
    }

    impl Default for GpuAnalogClockWidgetPriv {
        fn default() -> Self {
            Self {
                pixel_style: RefCell::new(None),
                face_cache: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuAnalogClockWidgetPriv {
        const NAME: &'static str = "RingoGpuAnalogClockWidget";
        type Type = super::GpuAnalogClockWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuAnalogClockWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_halign(gtk::Align::Center);
            obj.set_valign(gtk::Align::Center);
        }
    }

    impl WidgetImpl for GpuAnalogClockWidgetPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let is_pixel = self.pixel_style.borrow().is_some();
            let sz = if is_pixel { 92 } else { 94 };
            match orientation {
                gtk::Orientation::Horizontal | gtk::Orientation::Vertical => (sz, sz, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GpuAnalogClockWidgetPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let style_opt = self.pixel_style.borrow().as_ref().map(|c| c.get());
            if let Some(st) = style_opt {
                let p = PIXEL_STEP;
                let cols = (wi as f64 / p).floor() as i32;
                let rows = (hi as f64 / p).floor() as i32;
                if cols < 8 || rows < 8 {
                    return;
                }
                let is_light = st.mode == AppearanceMode::Light;
                let key = PixelDialFaceCacheKey {
                    w: wi,
                    h: hi,
                    light: is_light,
                    high_contrast: st.high_contrast,
                    accent_rgb: st.accent_rgb,
                    tint_milli: (st.tint * 1000.0).round() as i32,
                };
                let cached_tex = {
                    let mut guard = self.face_cache.borrow_mut();
                    let hit = guard
                        .as_ref()
                        .and_then(|(k, t)| if *k == key { Some(t.clone()) } else { None });
                    if let Some(t) = hit {
                        Some(t)
                    } else if let Some(t) = build_pixel_dial_static_face_texture(wi, hi, st) {
                        *guard = Some((key, t.clone()));
                        Some(t)
                    } else {
                        None
                    }
                };
                if let Some(tex) = cached_tex {
                    snapshot.append_scaled_texture(
                        &tex,
                        gtk::gsk::ScalingFilter::Nearest,
                        &rect_f(0.0, 0.0, wi as f64, hi as f64),
                    );
                }

                let pal = MacOs9Palette::from_style(st);
                let hand_c = if is_light { pal.ink } else { pal.fg };
                let sec_c = if is_light { [0xccu8, 0x22, 0x22] } else { [0xffu8, 0x55, 0x44] };
                let cx = cols / 2;
                let cy = rows / 2;
                let rad = (cx.min(cy) - 1) as f64;
                let ox = (wi as f64 - (cols as f64) * p) * 0.5;
                let oy = (hi as f64 - (rows as f64) * p) * 0.5;

                let now = Local::now();
                let hour_ang =
                    (((now.hour() % 12) as f64) + (now.minute() as f64) / 60.0) * PI / 6.0;
                let min_ang = ((now.minute() as f64) + (now.second() as f64) / 60.0) * PI / 30.0;
                let sec_ang = (now.second() as f64) * PI / 30.0;
                let hand_tip = |ang: f64, frac: f64| -> (i32, i32) {
                    (
                        cx + (ang.sin() * rad * frac).round() as i32,
                        cy - (ang.cos() * rad * frac).round() as i32,
                    )
                };
                let hand_rgba = rgba_u8(hand_c, 1.0);
                let sec_rgba = rgba_u8(sec_c, 1.0);
                let (hx, hy) = hand_tip(hour_ang, 0.46);
                snapshot_gpu_pixel_line(snapshot, ox, oy, cx, cy, hx, hy, p, true, &hand_rgba);
                let (mx, my) = hand_tip(min_ang, 0.68);
                snapshot_gpu_pixel_line(snapshot, ox, oy, cx, cy, mx, my, p, false, &hand_rgba);
                let (sx, sy) = hand_tip(sec_ang, 0.72);
                let (tx, ty) = hand_tip(sec_ang + PI, 0.16);
                snapshot_gpu_pixel_line(snapshot, ox, oy, tx, ty, sx, sy, p, false, &sec_rgba);
                snapshot.append_color(
                    &hand_rgba,
                    &rect_f(
                        ox + ((cx - 1) as f64) * p,
                        oy + ((cy - 1) as f64) * p,
                        3.0 * p,
                        3.0 * p,
                    ),
                );
                snapshot.append_color(
                    &rgba_u8(pal.accent, 1.0),
                    &rect_f(ox + (cx as f64) * p, oy + (cy as f64) * p, p, p),
                );
                return;
            }

            // Liquid Glass pure GPU vector clock dial.
            let wf = wi as f32;
            let hf = hi as f32;
            let radius = wf.min(hf) * 0.5 - 2.0;
            if radius <= 4.0 {
                return;
            }
            let cx = wf * 0.5;
            let cy = hf * 0.5;
            let center = gtk::graphene::Point::new(cx, cy);

            let dial_pb = gtk::gsk::PathBuilder::new();
            dial_pb.add_circle(&center, radius);
            snapshot.append_fill(
                &dial_pb.to_path(),
                gtk::gsk::FillRule::Winding,
                &gdk::RGBA::new(0.98, 0.98, 0.99, 1.0),
            );

            let major_pb = gtk::gsk::PathBuilder::new();
            let minor_pb = gtk::gsk::PathBuilder::new();
            for tick in 0..60 {
                let angle = (tick as f32) * (PI as f32) / 30.0;
                let (s, c) = angle.sin_cos();
                let major = tick % 5 == 0;
                let inner = if major { 0.77 } else { 0.87 };
                let target = if major { &major_pb } else { &minor_pb };
                target.move_to(cx + s * radius * inner, cy - c * radius * inner);
                target.line_to(cx + s * radius * 0.93, cy - c * radius * 0.93);
            }
            let major_stroke = gtk::gsk::Stroke::new(2.0);
            major_stroke.set_line_cap(gtk::gsk::LineCap::Round);
            snapshot.append_stroke(
                &major_pb.to_path(),
                &major_stroke,
                &gdk::RGBA::new(0.08, 0.09, 0.12, 0.92),
            );
            let minor_stroke = gtk::gsk::Stroke::new(0.7);
            minor_stroke.set_line_cap(gtk::gsk::LineCap::Round);
            snapshot.append_stroke(
                &minor_pb.to_path(),
                &minor_stroke,
                &gdk::RGBA::new(0.08, 0.09, 0.12, 0.32),
            );

            let now = Local::now();
            let hour_angle =
                ((now.hour() % 12) as f32 + (now.minute() as f32) / 60.0) * (PI as f32) / 6.0;
            let min_angle = ((now.minute() as f32) + (now.second() as f32) / 60.0) * (PI as f32) / 30.0;
            let sec_angle = (now.second() as f32) * (PI as f32) / 30.0;

            let draw_hand = |angle: f32, length: f32, width: f32, color: gdk::RGBA| {
                let (s, c) = angle.sin_cos();
                let pb = gtk::gsk::PathBuilder::new();
                pb.move_to(cx - s * radius * 0.12, cy + c * radius * 0.12);
                pb.line_to(cx + s * radius * length, cy - c * radius * length);
                let stroke = gtk::gsk::Stroke::new(width);
                stroke.set_line_cap(gtk::gsk::LineCap::Round);
                snapshot.append_stroke(&pb.to_path(), &stroke, &color);
            };
            let hand_color = gdk::RGBA::new(0.06, 0.07, 0.10, 1.0);
            draw_hand(hour_angle, 0.50, 3.4, hand_color);
            draw_hand(min_angle, 0.72, 2.2, hand_color);
            draw_hand(sec_angle, 0.78, 1.0, gdk::RGBA::new(0.92, 0.32, 0.18, 1.0));

            let hub_pb = gtk::gsk::PathBuilder::new();
            hub_pb.add_circle(&center, 3.0);
            snapshot.append_fill(&hub_pb.to_path(), gtk::gsk::FillRule::Winding, &hand_color);
        }
    }
}

glib::wrapper! {
    pub struct GpuAnalogClockWidget(ObjectSubclass<clock_imp::GpuAnalogClockWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuAnalogClockWidget {
    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }
}

fn spawn_clock_tick(dial: &GpuAnalogClockWidget) {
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
}

/// Builds a pure-GPU macOS Liquid Glass analog clock dial (`94x94`).
pub fn build_glass_analog_clock_dial() -> GpuAnalogClockWidget {
    let dial: GpuAnalogClockWidget = glib::Object::new();
    dial.set_size_request(94, 94);
    spawn_clock_tick(&dial);
    dial
}

/// Draws a 92x92 (`46x46` grid at `p=2`) Mac OS 9 pixel-art analog clock dial using GPU GSK.
pub fn build_pixel_analog_clock_dial(style: Rc<Cell<WidgetRenderStyle>>) -> GpuAnalogClockWidget {
    let dial: GpuAnalogClockWidget = glib::Object::new();
    *dial.imp().pixel_style.borrow_mut() = Some(style);
    dial.set_size_request(92, 92);
    spawn_clock_tick(&dial);
    dial
}

/// Maps weather icon names from `weather_code_to_ja` to 7 hand-crafted 16x16 Mac OS 9 sprite families.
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

pub(crate) fn mac9_weather_sprite_rows(kind: &str) -> [&'static str; 16] {
    match kind {
        "clear" => [
            ".......00.......",
            "..0...0HH0...0..",
            "...0..0YY0..0...",
            ".....0HYYO0.....",
            "....0HYYYYO0....",
            "...0HYYYYYYO0...",
            ".0.0HYYYYYYO0.0.",
            "0H0HYYYYYYYYO0O0",
            "0Y0YYYYYYYYOO0O0",
            ".0.0YYYYYYOO0.0.",
            "...0YYYYYYOO0...",
            "....0OOOOOO0....",
            ".....0OOOO0.....",
            "...0..0OO0..0...",
            "..0...0OO0...0..",
            ".......00.......",
        ],
        "overcast" => [
            "................",
            ".....00000......",
            "....0LLLLL000...",
            "...0LLLLLLLLS0..",
            "..0LLLLLLLLLLS0.",
            ".0LLLLSS0000SS0.",
            ".0SSSS0WWWW000..",
            "..0000WWWWWWW0..",
            "....0WWWWWWWW0..",
            "...0WWWWWWWWWW0.",
            "..0WWWWWWWWWWWS0",
            ".0WWWWWWLLLLSSS0",
            ".0SSSSSSSSSSSSS0",
            "..0000000000000.",
            "................",
            "................",
        ],
        "fog" => [
            "................",
            "....00000.......",
            "...0WWWWL000....",
            "..0WWWWWWWWL00..",
            ".0WWWWWWWWWWWS0.",
            "0WWWWLLLLLSSSS0.",
            "0SSSSSSSSSSSSS0.",
            ".0000000000000..",
            "................",
            ".0MMMMM0.0MMMM0.",
            "................",
            "..0SSSSMM0.0MM0.",
            "................",
            ".0MMM0.0SSSSSS0.",
            "................",
            "................",
        ],
        "rain" => [
            ".....00000......",
            "....0WWWWL000...",
            "...0WWWWWWWWL0..",
            "..0WWWWWWWWWWL0.",
            ".0WWWWWWWWWWWS00",
            "0WWWWLLLLLSSSSS0",
            "0SSSSSSSSSSSSSS0",
            ".00000000000000.",
            "................",
            "..0C0...0C0..0C0",
            ".0CB0..0CB0.0CB0",
            ".0B0...0B0..0B0.",
            "....0C0...0C0...",
            "...0CB0..0CB0...",
            "...0B0...0B0....",
            "................",
        ],
        "snow" => [
            ".....00000......",
            "....0WWWWL000...",
            "...0WWWWWWWWL0..",
            "..0WWWWWWWWWWL0.",
            ".0WWWWWWWWWWWS00",
            "0WWWWLLLLLSSSSS0",
            "0SSSSSSSSSSSSSS0",
            ".00000000000000.",
            "................",
            "..0M0.....0M0...",
            ".0MWM0...0MWM0..",
            "..0M0..0..0M0...",
            "......0W0.......",
            ".....0WCW0......",
            "......0W0.......",
            "................",
        ],
        "storm" => [
            ".....00000......",
            "....0SSSSL000...",
            "...0SSSSSSSSD0..",
            "..0SSSDDDDDDD0..",
            ".0SSDDDDDDDDDD0.",
            "0SDDDKKKKKKKKKK0",
            ".00000000000000.",
            ".......0HY0.....",
            "......0HY0......",
            ".....0HYY0......",
            "....0HYYYY0.....",
            "......0YY0......",
            ".....0YO0.......",
            "....0YO0........",
            "...000..........",
            "................",
        ],
        _ => [
            "................",
            "....00..........",
            ".0.0HH0.0.......",
            "..0HYYO0........",
            "..0HYY00000.....",
            ".0HYY0WWWWL0....",
            "0HYO0WWWWWWL0...",
            ".00.0WWWWWWWL0..",
            "...0WWWWWWWWWW0.",
            "..0WWWWWWWWWWWS0",
            ".0WWWWWWWWWWWWS0",
            ".0WWLLLLLLLLSSS0",
            "..0SSSSSSSSSSS0.",
            "...00000000000..",
            "................",
            "................",
        ],
    }
}

/// Draws a 16x16 Mac OS 9 shaded pixel weather sprite at `(ox, oy)` with pixel scale `step`.
pub(crate) fn draw_pixel_weather_sprite(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    step: f64,
    icon_name: &str,
    st: WidgetRenderStyle,
) {
    let pal = MacOs9Palette::from_style(st);
    let (ir, ig, ib) = rgb_f(pal.ink);
    let outline = [ir, ig, ib];

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    let palette: &[(u8, [f64; 3])] = &[
        (b'0', outline),
        (b'H', [1.00, 0.96, 0.62]), // sun specular highlight
        (b'Y', [1.00, 0.82, 0.16]), // sun gold
        (b'O', [0.93, 0.52, 0.10]), // sun amber shadow
        (b'W', [0.99, 0.99, 1.00]), // crisp white cloud
        (b'L', [0.86, 0.92, 0.98]), // soft sky cloud highlight
        (b'S', [0.66, 0.77, 0.92]), // Mac OS 9 periwinkle cloud shade
        (b'D', [0.42, 0.50, 0.64]), // storm cloud slate
        (b'K', [0.28, 0.34, 0.46]), // deep storm cloud shadow
        (b'C', [0.48, 0.88, 1.00]), // rain/ice highlight cyan
        (b'B', [0.18, 0.55, 0.94]), // raindrop blue
        (b'M', [0.82, 0.92, 1.00]), // mist / snow ice
    ];

    let rows = mac9_weather_sprite_rows(pixel_weather_sprite_kind(icon_name));
    draw_sprite_grid(cr, ox, oy, step, &rows, palette);
    let _ = cr.restore();
}

/// Builds a 32x32 (`16x16` sprite at `p=2`) Mac OS 9 shaded pixel weather icon.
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

/// Draws a Mac OS 9 fluted Platinum battery meter directly onto a Cairo context.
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
    let pal = MacOs9Palette::from_style(st);
    let body_h = 12.0_f64.min(hf);
    let y0 = ((hf - body_h) * 0.5).floor();
    let fill_c = if charging {
        pal.accent
    } else if pct >= 40.0 {
        [0x2eu8, 0xc8, 0x56]
    } else if pct >= 20.0 {
        [0xf2u8, 0x9d, 0x20]
    } else {
        [0xe6u8, 0x38, 0x2e]
    };
    draw_mac9_fluted_bar(cr, 0.0, y0, wf, body_h, pct / 100.0, fill_c, st, true);
}

/// Builds a Mac OS 9 fluted Platinum battery meter (`height = 14px`).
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

/// Builds a 16x16 (`16x16` grid at `p=1`) Mac OS 9 Control Strip PowerBook battery / lightning icon.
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
        let pal = MacOs9Palette::from_style(st);
        let outline = if st.mode == AppearanceMode::Light {
            rgb_f(pal.ink)
        } else {
            rgb_f(pal.fg)
        };
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [outline.0, outline.1, outline.2]),
            (b'H', [0.99, 0.99, 1.00]),
            (b'S', [0.78, 0.80, 0.86]),
            (b'D', [0.46, 0.49, 0.56]),
            (b'G', [0.18, 0.78, 0.34]),
            (b'L', [0.56, 0.94, 0.64]),
            (b'Y', [1.00, 0.84, 0.22]),
            (b'O', [0.92, 0.52, 0.12]),
        ];
        let rows: [&str; 16] = if charging {
            [
                "........0000....",
                ".......0HHY0....",
                "......0HYY0.....",
                ".....0HYY0......",
                "....0HYYY0000...",
                "...0HYYYYYYYO0..",
                "..00000YYYYO0...",
                "......0YYYO0....",
                ".....0YYYO0.....",
                "....0YYOO0......",
                "....0YOO0.......",
                "...0OO0.........",
                "...000..........",
                "................",
                "................",
                "................",
            ]
        } else {
            [
                "......0000......",
                "......0HS0......",
                "...0000000000...",
                "..0HHHHHHHHHH0..",
                "..0HSSLLLLSSD0..",
                "..0HSLGGGGLSD0..",
                "..0HSLGGGGLSD0..",
                "..0HSLGGGGLSD0..",
                "..0HSLGGGGLSD0..",
                "..0HSLGGGGLSD0..",
                "..0HSSDDDDSSD0..",
                "..0HSSSSSSSSD0..",
                "..0DDDDDDDDDD0..",
                "...0000000000...",
                "................",
                "................",
            ]
        };
        draw_sprite_grid(cr, 0.0, 0.0, 1.0, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Builds a 32x32 (`16x16` grid at `p=2`) Mac OS 9 Energy Saver 3D AC power plug icon.
pub fn build_pixel_ac_icon(style: Rc<Cell<WidgetRenderStyle>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(32);
    area.set_content_height(32);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, _w, _h| {
        let st = style.get();
        let pal = MacOs9Palette::from_style(st);
        let (ir, ig, ib) = rgb_f(pal.ink);
        let (hr, hg, hb) = rgb_f(pal.chrome_hi);
        let (sr, sg, sb) = rgb_f(pal.chrome_bg);
        let (dr, dg, db) = rgb_f(pal.chrome_dark);
        let (ar, ag, ab) = rgb_f(pal.accent);
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [ir, ig, ib]),
            (b'H', [hr, hg, hb]),
            (b'S', [sr, sg, sb]),
            (b'D', [dr, dg, db]),
            (b'A', [ar, ag, ab]),
            (b'T', [0.85, 0.92, 1.00]),
            (b'Y', [1.00, 0.84, 0.24]),
            (b'O', [0.86, 0.56, 0.14]),
        ];
        let rows: [&str; 16] = [
            "....00....00....",
            "....0Y0...0Y0...",
            "....0O0...0O0...",
            "....0O0...0O0...",
            "..000000000000..",
            ".0HHHHHHHHHHH0..",
            ".0HSSSSSSSSSD0..",
            ".0HSSSAATSSSD0..",
            ".0HSSDDDDSSSD0..",
            "..00DDDDDDDD0...",
            "....00DDDD00....",
            "......0DD0......",
            "......0DD0......",
            "......0D0.......",
            ".......00.......",
            "................",
        ];
        draw_sprite_grid(cr, 0.0, 0.0, PIXEL_STEP, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Builds a 36x36 (`18x18` grid at `p=2`) Mac OS 9 PICT Document / Scrapbook placeholder icon.
pub fn build_pixel_photo_icon(style: Rc<Cell<WidgetRenderStyle>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(36);
    area.set_content_height(36);
    area.set_vexpand(true);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);

    area.set_draw_func(move |_da, cr, w, h| {
        let st = style.get();
        let pal = MacOs9Palette::from_style(st);
        let (ir, ig, ib) = rgb_f(pal.ink);
        let (sr, sg, sb) = rgb_f(pal.chrome_shade);
        let (lr, lg, lb) = rgb_f(pal.chrome_bg);
        let (ar, ag, ab) = rgb_f(pal.accent);
        let ox = ((w as f64 - 36.0) * 0.5).floor();
        let oy = ((h as f64 - 36.0) * 0.5).floor();
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let palette = [
            (b'0', [ir, ig, ib]),
            (b'W', [0.99, 0.99, 1.00]),
            (b'L', [lr, lg, lb]),
            (b'S', [sr, sg, sb]),
            (b'T', [0.48, 0.78, 0.98]),
            (b'A', [ar, ag, ab]),
            (b'Y', [1.00, 0.84, 0.24]),
            (b'G', [0.26, 0.76, 0.38]),
            (b'E', [0.14, 0.54, 0.24]),
        ];
        let rows: [&str; 18] = [
            "..00000000000.....",
            ".0WWWWWWWWWW00....",
            ".0WWWWWWWWWW0L0...",
            ".0WWWWWWWWWW0LL0..",
            ".0WWWWWWWWWW00000.",
            ".0WW00000000000W0.",
            ".0WW0TTTTTTTTT0W0.",
            ".0WW0TTYYTTTTT0W0.",
            ".0WW0TTYYTTTGG0W0.",
            ".0WW0TGGTTTGGG0W0.",
            ".0WW0GGGGGGEEE0W0.",
            ".0WW0EEEEEEEEE0W0.",
            ".0WW00000000000W0.",
            ".0WWWWWWWWWWWWWW0.",
            ".0SSSSSSSSSSSSSS0.",
            ".0000000000000000.",
            "..SSSSSSSSSSSSSSS.",
            "..................",
        ];
        draw_sprite_grid(cr, ox, oy, PIXEL_STEP, &rows, &palette);
        let _ = cr.restore();
    });

    area
}

/// Draws a stepped Mac OS 9 ticker sparkline quantized on a 2px grid directly onto Cairo.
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
    let pal = MacOs9Palette::from_style(st);
    let p = PIXEL_STEP;
    let min_v = series.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = series.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-6);

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);

    // Subtle sunken chart border + dotted baseline
    set_cairo_u8(cr, pal.chrome_dark, 0.28);
    draw_mac9_outline(cr, 0.0, 0.0, wf, hf, 1.0);

    let base_c = if st.mode == AppearanceMode::Light {
        pal.ink
    } else {
        pal.fg
    };
    set_cairo_u8(cr, base_c, 0.24);
    let mid_y = ((hf * 0.5) / p).floor() * p;
    let mut dx = 2.0;
    while dx < wf - 2.0 {
        cr.rectangle(dx, mid_y, p, p);
        dx += 6.0;
    }
    let _ = cr.fill();

    let color = if up {
        [0.14, 0.72, 0.30]
    } else {
        [0.88, 0.22, 0.18]
    };
    let cols = ((wf - 6.0) / p).floor().max(2.0) as i32;
    let rows = ((hf - 6.0) / p).floor().max(2.0) as i32;
    let n = (series.len() - 1).max(1) as f64;
    let mut prev: Option<(i32, i32)> = None;
    let mut last = (0, 0);

    // Faint vertical pixel histogram shadow underneath stepped graph
    cr.set_source_rgba(color[0], color[1], color[2], 0.22);
    for (i, &v) in series.iter().enumerate() {
        let gx = ((i as f64 / n) * (cols as f64)).round() as i32;
        let gy = ((1.0 - (v - min_v) / span) * (rows as f64)).round() as i32;
        let py = 3.0 + f64::from(gy) * p;
        let fh = (hf - 3.0 - py).max(0.0);
        if fh > 0.0 {
            cr.rectangle(3.0 + f64::from(gx) * p, py, p, fh);
        }
    }
    let _ = cr.fill();

    cr.set_source_rgba(color[0], color[1], color[2], 0.96);
    for (i, &v) in series.iter().enumerate() {
        let gx = ((i as f64 / n) * (cols as f64)).round() as i32;
        let gy = ((1.0 - (v - min_v) / span) * (rows as f64)).round() as i32;
        if let Some((px, py)) = prev {
            draw_pixel_line(cr, 3.0, 3.0, px, py, gx, py, p, false);
            draw_pixel_line(cr, 3.0, 3.0, gx, py, gx, gy, p, false);
        }
        prev = Some((gx, gy));
        last = (gx, gy);
    }

    // Outlined 4x4 endpoint marker
    let ex = 3.0 + f64::from(last.0) * p - 1.0;
    let ey = 3.0 + f64::from(last.1) * p - 1.0;
    set_cairo_u8(cr, pal.ink, 0.92);
    cr.rectangle(ex - 1.0, ey - 1.0, 6.0, 6.0);
    let _ = cr.fill();
    cr.set_source_rgba(color[0], color[1], color[2], 1.0);
    cr.rectangle(ex, ey, 4.0, 4.0);
    let _ = cr.fill();

    let _ = cr.restore();
}

/// Builds a 72x22 stepped Mac OS 9 pixel sparkline quantized on a 2px grid.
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

/// Draws a Mac OS 9 fluted Platinum quota meter directly onto Cairo (no battery terminal nub).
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
    let pal = MacOs9Palette::from_style(st);
    let body_h = (bar_h as f64).min(hf);
    let y0 = ((hf - body_h) * 0.5).floor();
    let fill_c = quota_color_rgb(pct, unlimited, pal.accent);
    draw_mac9_fluted_bar(cr, 0.0, y0, wf, body_h, pct / 100.0, fill_c, st, false);
}

/// Builds a Mac OS 9 fluted Platinum quota meter (`10px` compact or `12px` standard).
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

/// Draws an 8x8 Mac OS 9 mini icon badge (Sherlock Crystal, Extension Puzzle, MPW Terminal,
/// Sunburst Control Panel, or Happy Mac) at `(ox, oy)` with pixel scale `step`.
pub(crate) fn draw_pixel_agent_badge(
    cr: &cairo::Context,
    ox: f64,
    oy: f64,
    step: f64,
    agent_id: &str,
    st: WidgetRenderStyle,
) {
    let pal = MacOs9Palette::from_style(st);
    let outline = if st.mode == AppearanceMode::Light {
        rgb_f(pal.ink)
    } else {
        rgb_f(pal.fg)
    };
    let (fill, hi, shade) = match agent_id {
        "antigravity-gemini" => ([0.30, 0.55, 0.96], [0.76, 0.90, 1.00], [0.16, 0.34, 0.72]),
        "antigravity-3p" => ([0.64, 0.44, 0.96], [0.86, 0.76, 1.00], [0.42, 0.24, 0.72]),
        "codex" => ([0.22, 0.86, 0.42], [0.90, 0.91, 0.94], [0.12, 0.16, 0.15]),
        "claude-code" => ([0.90, 0.49, 0.22], [1.00, 0.80, 0.48], [0.68, 0.30, 0.10]),
        _ => (rgb_f(pal.accent).into(), [0.96, 0.97, 0.99], [0.62, 0.65, 0.72]),
    };

    let _ = cr.save();
    cr.set_antialias(cairo::Antialias::None);
    let palette = [
        (b'0', [outline.0, outline.1, outline.2]),
        (b'F', fill),
        (b'H', hi),
        (b'S', shade),
        (b'W', [0.96, 0.98, 1.00]),
    ];
    let rows: [&str; 8] = match agent_id {
        "antigravity-gemini" => [
            "...00...",
            "..0HH0..",
            ".0HFF00.",
            "0HFFFFF0",
            "0FFFFSS0",
            ".0FFSS0.",
            "..0SS0..",
            "...00...",
        ],
        "antigravity-3p" => [
            "..000...",
            "..0HF0..",
            "000FF00.",
            "0HFFFFF0",
            "0FFFFF00",
            "0FFSS0..",
            "00000...",
            "........",
        ],
        "codex" => [
            "00000000",
            "0HHHHHH0",
            "00000000",
            "0SSSSSS0",
            "0SHFSSS0",
            "0SSFFSS0",
            "0SSSSSS0",
            "00000000",
        ],
        "claude-code" => [
            "0..00..0",
            ".00HH00.",
            "00HFFH00",
            "0HFFFFS0",
            "0FFFFSS0",
            "00FFSS00",
            ".00SS00.",
            "0..00..0",
        ],
        _ => [
            ".000000.",
            "0WWWWWS0",
            "0W0WW0S0",
            "0WWWWWS0",
            "0WW00WS0",
            "0HHHHHS0",
            "0SSS00S0",
            ".000000.",
        ],
    };
    draw_sprite_grid(cr, ox, oy, step, &rows, &palette);
    let _ = cr.restore();
}

/// Builds a 16x16 (`8x8` grid at `p=2`) Mac OS 9 mini icon badge.
pub fn build_pixel_agent_badge(
    agent_id: &str,
    style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(16);
    area.set_content_height(16);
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
            // Inside 180x180 card (cw=176, ch=176):
            // - titlebar at (60, 19) clears 24px header pinstripes & close/shade boxes
            // - Stickies drag bar spans y=2..20 (1px bevel at y=19), so interior is sampled at (60, 11)
            // - well body at (60, 80) and (60, 100)
            // - weather sky well starts at y=28 (well_h=142): y1 = 28 + round((142*0.36)/2)*2 = 28 + 52 = 80
            //   so band 0 is at (24, 42) and dither seam 0->1 is at (24, 77)
            (
                alpha_at(60, 19),
                alpha_at(60, 11),
                alpha_at(60, 80),
                alpha_at(60, 100),
                alpha_at(24, 42),
                alpha_at(24, 77),
            )
        };

        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let (_, _, clock_low, _, _, _) = render_alpha("clock", mode, 0.0, false);
            let (_, _, clock_high, _, _, _) = render_alpha("clock", mode, 1.0, false);
            let (_, _, clock_hc, _, _, _) = render_alpha("clock", mode, 0.0, true);
            assert!(clock_low < 90, "expected translucent clock body at tint=0.0, got {clock_low}");
            assert!(clock_high > 220, "expected solid clock body at tint=1.0, got {clock_high}");
            assert_eq!(clock_hc, 255, "high contrast must force opaque clock body");

            let (cal_hdr_low, _, _, cal_body_low, _, _) = render_alpha("calendar", mode, 0.0, false);
            let (cal_hdr_high, _, _, cal_body_high, _, _) =
                render_alpha("calendar", mode, 1.0, false);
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

            let (_, stickies_hdr_low, stickies_body_low, _, _, _) =
                render_alpha("reminders", mode, 0.0, false);
            let (_, stickies_hdr_high, stickies_body_high, _, _, _) =
                render_alpha("reminders", mode, 1.0, false);
            assert!(
                stickies_hdr_low < 90,
                "expected translucent stickies header at tint=0.0, got {stickies_hdr_low}"
            );
            assert!(
                stickies_hdr_high > 220,
                "expected solid stickies header at tint=1.0, got {stickies_hdr_high}"
            );
            assert!(
                stickies_body_low < 90,
                "expected translucent stickies body at tint=0.0, got {stickies_body_low}"
            );
            assert!(
                stickies_body_high > 220,
                "expected solid stickies body at tint=1.0, got {stickies_body_high}"
            );

            let (_, _, windoid_body_low, _, _, _) = render_alpha("stocks", mode, 0.0, false);
            let (_, _, windoid_body_high, _, _, _) = render_alpha("stocks", mode, 1.0, false);
            assert!(windoid_body_low < 90);
            assert!(windoid_body_high > 220);

            let (_, _, _, _, weather_band_low, weather_seam_low) =
                render_alpha("weather", mode, 0.0, false);
            let (_, _, _, _, weather_band_high, weather_seam_high) =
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
                "dither seam must not double-blend at low opacity"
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
    fn mac9_weather_sprites_are_exact_16x16_with_valid_palette_keys() {
        let valid = b".0HYOWLSDKCBM";
        for kind in [
            "clear",
            "few-clouds",
            "overcast",
            "fog",
            "rain",
            "snow",
            "storm",
        ] {
            let rows = mac9_weather_sprite_rows(kind);
            assert_eq!(rows.len(), 16, "row count mismatch for {kind}");
            for (r_idx, row) in rows.iter().enumerate() {
                assert_eq!(row.len(), 16, "col count mismatch for {kind} row {r_idx}");
                for b in row.bytes() {
                    assert!(
                        valid.contains(&b),
                        "invalid palette key {:?} in {kind} row {r_idx}",
                        b as char
                    );
                }
            }
        }
    }

    #[test]
    fn macos9_palette_and_all_archetypes_render_both_modes() {
        let cache = GlassBackdropCache::new();
        let light = MacOs9Palette::from_style(WidgetRenderStyle {
            pixel_art: true,
            mode: AppearanceMode::Light,
            accent_rgb: [0x35, 0x84, 0xe4],
            tint: 0.61,
            high_contrast: false,
            enable_animations: true,
        });
        let dark = MacOs9Palette::from_style(WidgetRenderStyle {
            pixel_art: true,
            mode: AppearanceMode::Dark,
            accent_rgb: [0x35, 0x84, 0xe4],
            tint: 0.61,
            high_contrast: false,
            enable_animations: true,
        });
        assert_ne!(light, dark);
        assert!(light.chrome_bg[0] > 180 && dark.chrome_bg[0] < 90);
        assert!(light.well_bg[0] > 220 && dark.well_bg[0] < 60);

        for kind in [
            "clock",
            "world-clock",
            "calendar",
            "weather",
            "reminders",
            "photos",
            "battery",
            "stocks",
            "ai-quota",
            "app-launcher",
            "memory-graph",
            "ipod",
            "screen-time",
        ] {
            for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
                let mut surf =
                    cairo::ImageSurface::create(cairo::Format::ARgb32, 176, 176).unwrap();
                {
                    let cr = cairo::Context::new(&surf).unwrap();
                    draw_pixel_widget_frame(
                        &cr,
                        176.0,
                        176.0,
                        kind,
                        WidgetRenderStyle {
                            pixel_art: true,
                            mode,
                            accent_rgb: [0x35, 0x84, 0xe4],
                            tint: 0.61,
                            high_contrast: false,
                            enable_animations: true,
                        },
                        false,
                        &cache,
                        0.0,
                        0.0,
                        1920.0,
                        1080.0,
                    );
                }
                surf.flush();
                assert!(
                    surf.data().unwrap().chunks_exact(4).any(|px| px[3] > 0),
                    "empty surface for {kind} in {mode:?}"
                );
            }
        }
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
