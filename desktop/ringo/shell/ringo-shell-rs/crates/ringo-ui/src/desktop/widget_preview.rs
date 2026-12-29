//! Real-widget visual preview (`見本`) renderer for all 13 Ringo desktop widgets.
//!
//! Renders full-size desktop widget cards (using exact `.ringo-widget-frame`,
//! `.ringo-widget-card`, `.pixel-art`, and real widget renderers) proportionally scaled
//! into the gallery card stage or detail hero stage over the live desktop wallpaper,
//! with zero timers or background threads.

use chrono::{Datelike, Local, Timelike, Utc};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use notchnux_core::calendar::CalendarStore;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::AppearanceMode;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::ai_quota::{AgentQuotaInfo, AgentQuotaStatus, AiQuotaSnapshot, QuotaBucket};
use crate::app_launcher_widget::{
    build_app_launcher_preview_content, LauncherArrangeMode, LAUNCHER_MIN_H, LAUNCHER_MIN_W,
};
use crate::calendar_widget::populate_calendar_preview_card;
use crate::glass::{rounded_rect_path, GlassBackdropCache};
use crate::ipod_music_widget::{build_ipod_preview_content, IpodFinish};
use crate::market::{MarketQuote, MarketSnapshot, PriceTickDir};
use crate::memory_graph_widget::{
    build_memory_graph_preview_content, MemoryGraphColorMode, MEMORY_GRAPH_MIN_H,
    MEMORY_GRAPH_MIN_W,
};
use crate::pixel_widgets::{
    draw_pixel_agent_badge, draw_pixel_analog_clock_dial, draw_pixel_battery_bar,
    draw_pixel_line, draw_pixel_quota_bar, draw_pixel_sparkline, draw_pixel_weather_sprite,
    draw_pixel_widget_frame_with_backdrop, draw_stepped_outline, mix_u8, pixel_widget_opacity,
    rgb_f, stepped_inner_rect_path, stepped_rect_path, WidgetRenderStyle, PIXEL_SHADOW_OFFSET,
    PIXEL_STEP,
};
use crate::screen_time_widget::populate_screen_time_preview_card;
use crate::style::glass_surface_alpha;
use crate::sysinfo::{format_time_in_zone, resolve_iana_zone};
use crate::widgets::{
    draw_default_analog_clock_dial, populate_ai_quota_rows, populate_stock_rows,
    weekday_ja_long, ReminderEntry, CARD_H, CARD_RADIUS, LARGE_H, MEDIUM_W, SMALL_W,
};

/// Configuration snapshot driving a widget preview card.
#[derive(Debug, Clone, PartialEq)]
pub struct WidgetPreviewSpec {
    pub kind: String,
    pub size: String,
    pub custom_dims: Option<(f64, f64)>,
    pub world_zones: Vec<String>,
    pub stock_symbols: Vec<String>,
    pub ai_agents: Vec<String>,
    pub weather_city: String,
    pub reminder_items: Vec<(String, bool)>,
    pub photos_label: String,
    pub launcher_mode_label: String,
    pub memory_graph_color_mode: MemoryGraphColorMode,
    pub ipod_finish: IpodFinish,
    pub launcher_arrange_mode: LauncherArrangeMode,
    pub photos_dir: Option<PathBuf>,
    pub is_gallery: bool,
}

impl WidgetPreviewSpec {
    /// Representative showcase specification used in the right-pane Gallery (`ギャラリーから追加`).
    pub fn for_gallery(kind: &str) -> Self {
        let default_size = match kind {
            "world-clock"
            | "calendar"
            | "stocks"
            | "ai-quota"
            | "app-launcher"
            | "memory-graph"
            | "ipod"
            | "screen-time" => "medium",
            _ => "small",
        };
        Self {
            kind: kind.to_string(),
            size: default_size.to_string(),
            custom_dims: None,
            world_zones: vec![
                "Asia/Tokyo".to_string(),
                "Europe/London".to_string(),
                "America/New_York".to_string(),
            ],
            stock_symbols: vec![
                "^N225".to_string(),
                "USDJPY=X".to_string(),
                "BTC-JPY".to_string(),
            ],
            ai_agents: vec![
                "antigravity-gemini".to_string(),
                "codex".to_string(),
                "claude-code".to_string(),
            ],
            weather_city: "東京".to_string(),
            reminder_items: vec![
                ("設定を確認".to_string(), true),
                ("資料をまとめる".to_string(), false),
                ("夕方のミーティング".to_string(), false),
            ],
            photos_label: "Pictures".to_string(),
            launcher_mode_label: "よく使う".to_string(),
            memory_graph_color_mode: MemoryGraphColorMode::Source,
            ipod_finish: IpodFinish::Silver,
            launcher_arrange_mode: LauncherArrangeMode::FrequentlyUsed,
            photos_dir: None,
            is_gallery: true,
        }
    }

    /// Gallery showcase specification enriched with live user settings (cities, stocks,
    /// AI agents, weather location, reminders, photos directory).
    pub fn for_gallery_with_context(
        kind: &str,
        zones: &[String],
        stocks: &[String],
        ai_agents: &[String],
        weather_city: &str,
        reminders: &[ReminderEntry],
        photos_dir: &Path,
    ) -> Self {
        let mut spec = Self::for_gallery(kind);
        if !zones.is_empty() {
            spec.world_zones = zones.to_vec();
        }
        if !stocks.is_empty() {
            spec.stock_symbols = stocks.to_vec();
        }
        if !ai_agents.is_empty() {
            spec.ai_agents = ai_agents.to_vec();
        }
        if !weather_city.trim().is_empty() {
            spec.weather_city = weather_city.trim().to_string();
        }
        if !reminders.is_empty() {
            spec.reminder_items = reminders
                .iter()
                .take(4)
                .map(|r| (r.text.clone(), r.done))
                .collect();
        }
        if let Some(name) = photos_dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        {
            spec.photos_label = name.to_string();
        }
        spec.photos_dir = Some(photos_dir.to_path_buf());
        spec.is_gallery = true;
        spec
    }
}

/// Computes the desktop-authentic logical `(width, height)` for a widget preview card.
pub fn compute_preview_logical_size(spec: &WidgetPreviewSpec) -> (f64, f64) {
    match spec.size.as_str() {
        "medium" => (MEDIUM_W, CARD_H),
        "large" => (MEDIUM_W, LARGE_H),
        "full" => (720.0, 360.0),
        "custom" => {
            let (min_w, min_h) = match spec.kind.as_str() {
                "app-launcher" => (LAUNCHER_MIN_W, LAUNCHER_MIN_H),
                "memory-graph" => (MEMORY_GRAPH_MIN_W, MEMORY_GRAPH_MIN_H),
                _ => (SMALL_W, CARD_H),
            };
            let (cw, ch) = spec.custom_dims.unwrap_or((352.0, 352.0));
            (cw.clamp(min_w, 960.0), ch.clamp(min_h, 720.0))
        }
        _ => (SMALL_W, CARD_H),
    }
}

/// Computes a centered miniature card rectangle `(x, y, w, h)` inside `(stage_w, stage_h)`
/// matching the widget's logical aspect ratio.
pub fn compute_preview_card_rect(
    stage_w: f64,
    stage_h: f64,
    spec: &WidgetPreviewSpec,
) -> (f64, f64, f64, f64) {
    let sw = stage_w.max(120.0);
    let sh = stage_h.max(80.0);
    let pad_x = (sw * 0.08).clamp(8.0, 22.0);
    let pad_y = (sh * 0.09).clamp(8.0, 14.0);
    let max_w = (sw - pad_x * 2.0).max(48.0);
    let max_h = (sh - pad_y * 2.0).max(48.0);

    let (lw, lh) = compute_preview_logical_size(spec);
    let aspect = (if lh > 1.0 { lw / lh } else { 1.0 }).clamp(0.48, 2.35);
    let height_frac = match spec.size.as_str() {
        "medium" | "custom" => 0.96,
        "large" | "full" => 1.0,
        _ => 0.94,
    };

    let target_h = max_h * height_frac;
    let mut cw = target_h * aspect;
    let mut ch = target_h;
    if cw > max_w {
        cw = max_w;
        ch = (cw / aspect).min(max_h);
    }
    cw = cw.clamp(44.0, max_w).round();
    ch = ch.clamp(44.0, max_h).round();
    let x = ((sw - cw) * 0.5).round();
    let y = ((sh - ch) * 0.5).round();
    (x, y, cw, ch)
}

#[inline]
fn set_source_u8_rgba(cr: &cairo::Context, rgb: [u8; 3], alpha: f64) {
    let (r, g, b) = rgb_f(rgb);
    cr.set_source_rgba(r, g, b, alpha);
}

/// Draws a subtle wallpaper mood backdrop behind the miniature preview card so both
/// translucent Liquid Glass and 16-bit Pixel Art cards are immediately legible.
pub fn draw_preview_stage_backdrop(
    cr: &cairo::Context,
    wf: f64,
    hf: f64,
    style: WidgetRenderStyle,
) {
    if wf <= 4.0 || hf <= 4.0 {
        return;
    }
    let [ink, shadow, accent, tint, paper] = icons8_accent_palette(style.accent_rgb);
    let is_light = style.mode == AppearanceMode::Light;

    let _ = cr.save();
    rounded_rect_path(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 10.0);
    cr.clip();

    if style.pixel_art {
        cr.set_antialias(cairo::Antialias::None);
        let base_a = if is_light {
            mix_u8(paper, tint, 0.35)
        } else {
            mix_u8(ink, [18, 22, 34], 0.60)
        };
        let base_b = if is_light {
            mix_u8(tint, accent, 0.28)
        } else {
            mix_u8(shadow, [24, 34, 58], 0.45)
        };
        let top_h = (hf * 0.52 / 4.0).round() * 4.0;
        set_source_u8_rgba(cr, base_a, 1.0);
        cr.rectangle(0.0, 0.0, wf, top_h);
        let _ = cr.fill();
        set_source_u8_rgba(cr, base_b, 1.0);
        cr.rectangle(0.0, top_h, wf, (hf - top_h).max(0.0));
        let _ = cr.fill();

        // Checkerboard dither seam
        let step = 4.0;
        let mut bx = 0.0;
        while bx < wf {
            set_source_u8_rgba(cr, base_b, 1.0);
            cr.rectangle(bx, top_h - step, step, step);
            set_source_u8_rgba(cr, base_a, 1.0);
            cr.rectangle(bx + step, top_h, step, step);
            bx += step * 2.0;
        }
        let _ = cr.fill();

        // Accent pixel stars / bokeh blocks
        let dot_c = if is_light { accent } else { tint };
        set_source_u8_rgba(cr, dot_c, if is_light { 0.32 } else { 0.38 });
        for (fx, fy, sz) in [
            (0.12, 0.20, 4.0),
            (0.84, 0.18, 6.0),
            (0.18, 0.78, 6.0),
            (0.88, 0.74, 4.0),
        ] {
            cr.rectangle((wf * fx).floor(), (hf * fy).floor(), sz, sz);
        }
        let _ = cr.fill();
    } else {
        let top_c = if is_light {
            mix_u8(paper, accent, 0.18)
        } else {
            mix_u8(shadow, [16, 20, 32], 0.65)
        };
        let bot_c = if is_light {
            mix_u8(tint, accent, 0.32)
        } else {
            mix_u8(ink, [26, 36, 58], 0.50)
        };
        let grad = cairo::LinearGradient::new(0.0, 0.0, wf, hf);
        let (tr, tg, tb) = rgb_f(top_c);
        let (br, bg, bb) = rgb_f(bot_c);
        grad.add_color_stop_rgb(0.0, tr, tg, tb);
        grad.add_color_stop_rgb(1.0, br, bg, bb);
        let _ = cr.set_source(&grad);
        cr.paint().ok();

        // Soft glowing ambient orbs to highlight liquid glass translucency
        let (ar, ag, ab) = rgb_f(accent);
        let (tr2, tg2, tb2) = rgb_f(tint);
        let glow1 = cairo::RadialGradient::new(wf * 0.2, hf * 0.25, 2.0, wf * 0.2, hf * 0.25, wf * 0.45);
        glow1.add_color_stop_rgba(0.0, ar, ag, ab, if is_light { 0.30 } else { 0.36 });
        glow1.add_color_stop_rgba(1.0, ar, ag, ab, 0.0);
        let _ = cr.set_source(&glow1);
        cr.paint().ok();

        let glow2 = cairo::RadialGradient::new(wf * 0.82, hf * 0.78, 2.0, wf * 0.82, hf * 0.78, wf * 0.42);
        glow2.add_color_stop_rgba(0.0, tr2, tg2, tb2, if is_light { 0.26 } else { 0.24 });
        glow2.add_color_stop_rgba(1.0, tr2, tg2, tb2, 0.0);
        let _ = cr.set_source(&glow2);
        cr.paint().ok();
    }

    let _ = cr.restore();

    // Subtle hairline border around the preview stage
    let _ = cr.save();
    rounded_rect_path(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 10.0);
    if is_light {
        cr.set_source_rgba(0.05, 0.07, 0.12, 0.14);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    let _ = cr.restore();
}

/// Draws the miniature card frame (Liquid Glass or 16-bit Pixel Art) at `(0, 0, w, h)`.
pub fn draw_preview_card_frame(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    kind: &str,
    style: WidgetRenderStyle,
) {
    if w <= 12.0 || h <= 12.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let t = if style.tint.is_finite() {
        style.tint.clamp(0.0, 1.0)
    } else {
        0.61
    };

    if style.pixel_art {
        let p = PIXEL_STEP;
        let cw = (w - PIXEL_SHADOW_OFFSET).max(16.0);
        let ch = (h - PIXEL_SHADOW_OFFSET).max(16.0);
        let [ink, _shadow, accent, tint, paper] = icons8_accent_palette(style.accent_rgb);
        let op = pixel_widget_opacity(t, style.high_contrast);

        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);

        // Hard offset shadow clipped outside card
        cr.push_group();
        stepped_rect_path(cr, PIXEL_SHADOW_OFFSET, PIXEL_SHADOW_OFFSET, cw, ch, p);
        set_source_u8_rgba(cr, ink, op.shadow);
        let _ = cr.fill();
        cr.set_operator(cairo::Operator::Clear);
        stepped_rect_path(cr, 0.0, 0.0, cw, ch, p);
        let _ = cr.fill();
        let _ = cr.pop_group_to_source();
        let _ = cr.paint();

        // Card interior
        let _ = cr.save();
        stepped_inner_rect_path(cr, 0.0, 0.0, cw, ch, p);
        cr.clip();
        match kind {
            "weather" => {
                let bands: [[u8; 3]; 3] = if is_light {
                    [[46, 116, 198], [74, 152, 224], [112, 184, 240]]
                } else {
                    [[22, 42, 84], [32, 64, 118], [46, 88, 146]]
                };
                let y1 = ((ch * 0.36) / p).round() * p;
                let y2 = ((ch * 0.70) / p).round() * p;
                cr.push_group();
                for (c, yt, yb) in [
                    (bands[0], 0.0, y1),
                    (bands[1], y1, y2),
                    (bands[2], y2, ch),
                ] {
                    set_source_u8_rgba(cr, c, 1.0);
                    cr.rectangle(0.0, yt, cw, (yb - yt).max(0.0));
                    let _ = cr.fill();
                }
                let mut bx = p * 2.0;
                while bx + 4.0 < cw - p * 2.0 {
                    set_source_u8_rgba(cr, bands[1], 1.0);
                    cr.rectangle(bx, y1 - p, 4.0, p);
                    let _ = cr.fill();
                    set_source_u8_rgba(cr, bands[2], 1.0);
                    cr.rectangle(bx + 4.0, y2 - p, 4.0, p);
                    let _ = cr.fill();
                    bx += 12.0;
                }
                let _ = cr.pop_group_to_source();
                let _ = cr.paint_with_alpha(op.weather_fill);
                if !is_light {
                    cr.set_source_rgba(1.0, 0.96, 0.76, 0.90);
                    for (sx, sy) in [(cw - 24.0, 10.0), (cw - 14.0, 16.0), (cw - 36.0, 18.0)] {
                        if sx > 28.0 && sy < ch - 8.0 {
                            cr.rectangle(sx, sy, p, p);
                        }
                    }
                    let _ = cr.fill();
                }
            }
            "calendar" => {
                let hdr_h = 20.0;
                let hdr_c = if is_light { [0xbe, 0x25, 0x40] } else { [0xa9, 0x23, 0x3d] };
                set_source_u8_rgba(cr, hdr_c, op.calendar_header);
                cr.rectangle(0.0, 0.0, cw, hdr_h);
                let _ = cr.fill();
                set_source_u8_rgba(cr, ink, op.border);
                cr.rectangle(0.0, hdr_h, cw, p);
                let _ = cr.fill();
                for peg_x in [cw - 20.0, cw - 12.0] {
                    if peg_x > 56.0 {
                        set_source_u8_rgba(cr, paper, 0.90);
                        cr.rectangle(peg_x, 7.0, 3.0, 3.0);
                        let _ = cr.fill();
                    }
                }
                let body_c = if is_light {
                    paper
                } else {
                    mix_u8(ink, [20, 22, 32], 0.55)
                };
                set_source_u8_rgba(cr, body_c, op.card_fill);
                cr.rectangle(0.0, hdr_h + p, cw, (ch - hdr_h - p).max(0.0));
                let _ = cr.fill();
            }
            _ => {
                if is_light {
                    set_source_u8_rgba(cr, paper, op.card_fill);
                    cr.rectangle(0.0, 0.0, cw, ch);
                    let _ = cr.fill();
                    cr.set_source_rgba(1.0, 1.0, 1.0, op.bevel_hi_light);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                    set_source_u8_rgba(cr, tint, op.bevel_shade_light);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                } else {
                    let dark_body = mix_u8(ink, [20, 22, 32], 0.55);
                    set_source_u8_rgba(cr, dark_body, op.card_fill);
                    cr.rectangle(0.0, 0.0, cw, ch);
                    let _ = cr.fill();
                    let bevel_hi = mix_u8(accent, tint, 0.35);
                    set_source_u8_rgba(cr, bevel_hi, op.bevel_hi_dark);
                    cr.rectangle(3.0 * p, p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                    set_source_u8_rgba(cr, ink, op.bevel_shade_dark);
                    cr.rectangle(3.0 * p, ch - 2.0 * p, (cw - 6.0 * p).max(0.0), p);
                    cr.rectangle(cw - 2.0 * p, 3.0 * p, p, (ch - 6.0 * p).max(0.0));
                    let _ = cr.fill();
                }
            }
        }
        let _ = cr.restore();

        // Stepped outer outline
        set_source_u8_rgba(cr, ink, op.border);
        draw_stepped_outline(cr, 0.0, 0.0, cw, ch, p);
        let _ = cr.restore();
        return;
    }

    // Default Liquid Glass card frame
    let r = 13.0_f64.min(w * 0.22).min(h * 0.22);
    let fill_alpha = if style.high_contrast {
        1.0
    } else {
        glass_surface_alpha(t, 0.26, 0.94)
    };
    let cw = (w - 2.0).max(10.0);
    let ch = (h - 3.0).max(10.0);

    let _ = cr.save();
    // Soft shadow
    rounded_rect_path(cr, 1.0, 2.5, cw, ch, r);
    cr.set_source_rgba(0.0, 0.0, 0.0, if is_light { 0.16 } else { 0.34 });
    let _ = cr.fill();

    // Card surface
    let _ = cr.save();
    rounded_rect_path(cr, 1.0, 1.0, cw, ch, r);
    cr.clip();
    if kind == "weather" {
        let grad = cairo::LinearGradient::new(0.0, 1.0, 0.0, ch + 1.0);
        if is_light {
            grad.add_color_stop_rgba(0.0, 0.22, 0.56, 0.92, fill_alpha.max(0.74));
            grad.add_color_stop_rgba(1.0, 0.42, 0.72, 0.96, fill_alpha.max(0.74));
        } else {
            grad.add_color_stop_rgba(0.0, 0.10, 0.25, 0.48, fill_alpha.max(0.72));
            grad.add_color_stop_rgba(1.0, 0.18, 0.38, 0.64, fill_alpha.max(0.72));
        }
        let _ = cr.set_source(&grad);
        cr.paint().ok();
    } else {
        let base = if is_light {
            [248u8, 250, 254]
        } else {
            mix_u8(style.accent_rgb, [24, 27, 36], 0.84)
        };
        set_source_u8_rgba(cr, base, fill_alpha);
        cr.rectangle(1.0, 1.0, cw, ch);
        let _ = cr.fill();

        if kind == "calendar" {
            let hdr_h = 20.0;
            cr.set_source_rgba(0.84, 0.20, 0.28, if style.high_contrast { 1.0 } else { 0.88 });
            cr.rectangle(1.0, 1.0, cw, hdr_h);
            let _ = cr.fill();
        }
    }
    let _ = cr.restore();

    // Inner top specular rim + outer border
    rounded_rect_path(cr, 1.5, 1.5, cw - 1.0, ch - 1.0, (r - 0.5).max(2.0));
    if is_light {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.65);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    let _ = cr.restore();
}

/// Draws a miniature weather icon (16-bit sprite in Pixel Art, smooth sun+cloud in Default).
pub fn draw_preview_weather_icon(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    style: WidgetRenderStyle,
) {
    if style.pixel_art {
        let step = 1.5_f64.min((w.min(h) / 16.0).floor().max(1.0));
        let sz = 16.0 * step;
        let ox = ((w - sz) * 0.5).floor();
        let oy = ((h - sz) * 0.5).floor();
        draw_pixel_weather_sprite(cr, ox, oy, step, "weather-few-clouds-symbolic", style);
        return;
    }

    let _ = cr.save();
    let s = w.min(h);
    let sun_x = w * 0.38;
    let sun_y = h * 0.38;
    let sun_r = s * 0.22;
    cr.set_source_rgba(1.0, 0.80, 0.22, 0.98);
    cr.arc(sun_x, sun_y, sun_r, 0.0, TAU);
    let _ = cr.fill();

    // Soft white cloud overlapping sun
    cr.set_source_rgba(0.97, 0.98, 1.0, 0.96);
    cr.arc(w * 0.44, h * 0.60, s * 0.19, 0.0, TAU);
    cr.arc(w * 0.60, h * 0.54, s * 0.22, 0.0, TAU);
    cr.arc(w * 0.72, h * 0.64, s * 0.15, 0.0, TAU);
    cr.rectangle(w * 0.40, h * 0.58, s * 0.36, s * 0.21);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Draws a miniature scenic sunset/mountain landscape for the Photos preview card.
pub fn draw_preview_photo_artwork(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    style: WidgetRenderStyle,
) {
    if w <= 8.0 || h <= 8.0 {
        return;
    }
    let _ = cr.save();
    if style.pixel_art {
        let p = PIXEL_STEP;
        let cw = (w - PIXEL_SHADOW_OFFSET).max(16.0);
        let ch = (h - PIXEL_SHADOW_OFFSET).max(16.0);
        stepped_inner_rect_path(cr, 0.0, 0.0, cw, ch, p);
        cr.clip();
        cr.set_antialias(cairo::Antialias::None);

        let bands: [([u8; 3], f64, f64); 4] = [
            ([54, 48, 108], 0.0, ch * 0.28),
            ([146, 78, 134], ch * 0.28, ch * 0.52),
            ([238, 146, 94], ch * 0.52, ch * 0.70),
            ([42, 76, 124], ch * 0.70, ch),
        ];
        for (c, y0, y1) in bands {
            set_source_u8_rgba(cr, c, 1.0);
            cr.rectangle(0.0, y0, cw, (y1 - y0).max(0.0));
            let _ = cr.fill();
        }
        // Pixel sun
        cr.set_source_rgb(1.0, 0.88, 0.46);
        let sx = (cw * 0.64 / p).round() * p;
        let sy = (ch * 0.34 / p).round() * p;
        cr.rectangle(sx, sy, 14.0, 14.0);
        let _ = cr.fill();

        // Stepped mountain silhouette
        let mtn = [32u8, 42, 72];
        set_source_u8_rgba(cr, mtn, 1.0);
        let base_y = (ch * 0.70 / p).round() * p;
        let mut x = 0.0;
        while x < cw {
            let t = x / cw.max(1.0);
            let h_peak = if t < 0.45 {
                (1.0 - ((t - 0.26).abs() * 3.8)) * ch * 0.24
            } else {
                (1.0 - ((t - 0.72).abs() * 3.6)) * ch * 0.18
            };
            let mh = (h_peak.max(2.0) / p).round() * p;
            cr.rectangle(x, base_y - mh, p * 2.0, mh);
            x += p * 2.0;
        }
        let _ = cr.fill();

        // Pixel water glint lines
        cr.set_source_rgba(1.0, 0.86, 0.48, 0.78);
        for (rx, ry, rw) in [
            (cw * 0.56, ch * 0.76, 18.0),
            (cw * 0.60, ch * 0.82, 12.0),
            (cw * 0.64, ch * 0.88, 6.0),
        ] {
            cr.rectangle((rx / p).round() * p, (ry / p).round() * p, rw, p);
        }
        let _ = cr.fill();
        let _ = cr.restore();
        return;
    }

    let cw = (w - 2.0).max(10.0);
    let ch = (h - 3.0).max(10.0);
    let r = 13.0_f64.min(w * 0.22).min(h * 0.22);
    rounded_rect_path(cr, 1.0, 1.0, cw, ch, r);
    cr.clip();

    // Smooth sunset sky gradient
    let sky = cairo::LinearGradient::new(0.0, 0.0, 0.0, ch);
    sky.add_color_stop_rgb(0.0, 0.18, 0.22, 0.48);
    sky.add_color_stop_rgb(0.45, 0.68, 0.36, 0.52);
    sky.add_color_stop_rgb(0.70, 0.96, 0.62, 0.36);
    sky.add_color_stop_rgb(0.71, 0.16, 0.30, 0.50);
    sky.add_color_stop_rgb(1.0, 0.10, 0.18, 0.34);
    let _ = cr.set_source(&sky);
    cr.paint().ok();

    // Glowing sun
    cr.set_source_rgba(1.0, 0.90, 0.56, 0.95);
    cr.arc(cw * 0.68, ch * 0.42, (cw.min(ch) * 0.11).max(6.0), 0.0, TAU);
    let _ = cr.fill();

    // Layered mountains
    let horizon = ch * 0.70;
    cr.set_source_rgba(0.16, 0.20, 0.34, 0.92);
    cr.move_to(0.0, horizon);
    cr.line_to(cw * 0.28, ch * 0.44);
    cr.line_to(cw * 0.56, horizon);
    cr.close_path();
    let _ = cr.fill();

    cr.set_source_rgba(0.11, 0.14, 0.26, 0.96);
    cr.move_to(cw * 0.38, horizon);
    cr.line_to(cw * 0.72, ch * 0.48);
    cr.line_to(cw + 2.0, horizon);
    cr.close_path();
    let _ = cr.fill();

    // Lake reflection lines
    cr.set_source_rgba(1.0, 0.86, 0.52, 0.65);
    for (fx, fy, fw) in [(0.58, 0.76, 0.22), (0.62, 0.82, 0.14), (0.65, 0.88, 0.08)] {
        rounded_rect_path(cr, cw * fx, ch * fy, cw * fw, 2.0, 1.0);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

/// Draws fallback photo artwork filling the full inner bounds `(0, 0, w, h)` inside a real
/// `.ringo-widget-photos` widget card.
pub fn draw_preview_photo_artwork_full_bleed(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    style: WidgetRenderStyle,
) {
    if w <= 4.0 || h <= 4.0 {
        return;
    }
    let _ = cr.save();
    if style.pixel_art {
        let p = PIXEL_STEP;
        cr.set_antialias(cairo::Antialias::None);
        cr.rectangle(0.0, 0.0, w, h);
        cr.clip();

        let bands: [([u8; 3], f64, f64); 4] = [
            ([54, 48, 108], 0.0, h * 0.28),
            ([146, 78, 134], h * 0.28, h * 0.52),
            ([238, 146, 94], h * 0.52, h * 0.70),
            ([42, 76, 124], h * 0.70, h),
        ];
        for (c, y0, y1) in bands {
            set_source_u8_rgba(cr, c, 1.0);
            cr.rectangle(0.0, y0, w, (y1 - y0).max(0.0));
            let _ = cr.fill();
        }
        cr.set_source_rgb(1.0, 0.88, 0.46);
        let sx = (w * 0.64 / p).round() * p;
        let sy = (h * 0.32 / p).round() * p;
        cr.rectangle(sx, sy, 16.0, 16.0);
        let _ = cr.fill();

        let mtn = [32u8, 42, 72];
        set_source_u8_rgba(cr, mtn, 1.0);
        let base_y = (h * 0.70 / p).round() * p;
        let mut x = 0.0;
        while x < w {
            let t = x / w.max(1.0);
            let h_peak = if t < 0.45 {
                (1.0 - ((t - 0.26).abs() * 3.8)) * h * 0.24
            } else {
                (1.0 - ((t - 0.72).abs() * 3.6)) * h * 0.18
            };
            let mh = (h_peak.max(2.0) / p).round() * p;
            cr.rectangle(x, base_y - mh, p * 2.0, mh);
            x += p * 2.0;
        }
        let _ = cr.fill();

        cr.set_source_rgba(1.0, 0.86, 0.48, 0.78);
        for (rx, ry, rw) in [
            (w * 0.56, h * 0.76, 20.0),
            (w * 0.60, h * 0.82, 14.0),
            (w * 0.64, h * 0.88, 8.0),
        ] {
            cr.rectangle((rx / p).round() * p, (ry / p).round() * p, rw, p);
        }
        let _ = cr.fill();
        let _ = cr.restore();
        return;
    }

    rounded_rect_path(cr, 0.0, 0.0, w, h, 10.0);
    cr.clip();

    let sky = cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
    sky.add_color_stop_rgb(0.0, 0.18, 0.22, 0.48);
    sky.add_color_stop_rgb(0.45, 0.68, 0.36, 0.52);
    sky.add_color_stop_rgb(0.70, 0.96, 0.62, 0.36);
    sky.add_color_stop_rgb(0.71, 0.16, 0.30, 0.50);
    sky.add_color_stop_rgb(1.0, 0.10, 0.18, 0.34);
    let _ = cr.set_source(&sky);
    cr.paint().ok();

    cr.set_source_rgba(1.0, 0.90, 0.56, 0.95);
    cr.arc(w * 0.68, h * 0.42, (w.min(h) * 0.11).max(7.0), 0.0, TAU);
    let _ = cr.fill();

    let horizon = h * 0.70;
    cr.set_source_rgba(0.16, 0.20, 0.34, 0.92);
    cr.move_to(0.0, horizon);
    cr.line_to(w * 0.28, h * 0.44);
    cr.line_to(w * 0.56, horizon);
    cr.close_path();
    let _ = cr.fill();

    cr.set_source_rgba(0.11, 0.14, 0.26, 0.96);
    cr.move_to(w * 0.38, horizon);
    cr.line_to(w * 0.72, h * 0.48);
    cr.line_to(w + 2.0, horizon);
    cr.close_path();
    let _ = cr.fill();

    cr.set_source_rgba(1.0, 0.86, 0.52, 0.65);
    for (fx, fy, fw) in [(0.58, 0.76, 0.22), (0.62, 0.82, 0.14), (0.65, 0.88, 0.08)] {
        rounded_rect_path(cr, w * fx, h * fy, w * fw, 2.5, 1.25);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

/// Draws a miniature battery progress bar (10-cell pixel meter or smooth rounded track).
pub fn draw_preview_battery_bar(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    pct: f64,
    charging: bool,
    style: WidgetRenderStyle,
) {
    if style.pixel_art {
        draw_pixel_battery_bar(cr, w, h, pct, charging, style);
        return;
    }
    if w < 20.0 || h < 6.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let bar_h = 6.0_f64.min(h - 2.0);
    let y0 = (h - bar_h) * 0.5;
    let r = bar_h * 0.5;

    let _ = cr.save();
    rounded_rect_path(cr, 0.0, y0, w, bar_h, r);
    if is_light {
        cr.set_source_rgba(0.08, 0.10, 0.16, 0.12);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    }
    let _ = cr.fill();

    let frac = (pct / 100.0).clamp(0.05, 1.0);
    let fill_w = (w * frac).max(bar_h);
    rounded_rect_path(cr, 0.0, y0, fill_w, bar_h, r);
    if charging {
        set_source_u8_rgba(cr, style.accent_rgb, 0.96);
    } else {
        cr.set_source_rgba(0.19, 0.82, 0.35, 0.96);
    }
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Draws a miniature AI quota bar (10-cell pixel meter or smooth rounded pill).
pub fn draw_preview_quota_bar(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    pct: f64,
    unlimited: bool,
    style: WidgetRenderStyle,
) {
    if style.pixel_art {
        draw_pixel_quota_bar(cr, w, h, pct, unlimited, true, style);
        return;
    }
    if w < 20.0 || h < 5.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let bar_h = 5.0_f64.min(h - 2.0);
    let y0 = (h - bar_h) * 0.5;
    let r = bar_h * 0.5;

    let _ = cr.save();
    rounded_rect_path(cr, 0.0, y0, w, bar_h, r);
    if is_light {
        cr.set_source_rgba(0.08, 0.10, 0.16, 0.12);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    }
    let _ = cr.fill();

    let fill_c = crate::pixel_widgets::quota_color_rgb(pct, unlimited, style.accent_rgb);
    let frac = if unlimited { 1.0 } else { (pct / 100.0).clamp(0.05, 1.0) };
    rounded_rect_path(cr, 0.0, y0, (w * frac).max(bar_h), bar_h, r);
    set_source_u8_rgba(cr, fill_c, 0.96);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Draws a miniature market sparkline.
pub fn draw_preview_sparkline(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    series: &[f64],
    up: bool,
    style: WidgetRenderStyle,
) {
    if style.pixel_art {
        draw_pixel_sparkline(cr, w, h, series, up, style);
        return;
    }
    if series.len() < 2 || w < 8.0 || h < 6.0 {
        return;
    }
    let min_v = series.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = series.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-6);
    let n = (series.len() - 1).max(1) as f64;
    let color = if up { [0.19, 0.82, 0.35] } else { [1.0, 0.27, 0.23] };

    let _ = cr.save();
    cr.set_source_rgba(color[0], color[1], color[2], 0.96);
    cr.set_line_width(1.4);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    for (i, &v) in series.iter().enumerate() {
        let x = (i as f64 / n) * (w - 2.0) + 1.0;
        let y = (1.0 - (v - min_v) / span) * (h - 4.0) + 2.0;
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();
    let _ = cr.restore();
}

/// Draws a miniature launcher app icon tile (squircle in Default, pixel-outlined tile in Pixel Art).
pub fn draw_preview_launcher_icon(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    color_rgb: [u8; 3],
    glyph_kind: u8,
    style: WidgetRenderStyle,
) {
    let sz = w.min(h).max(12.0);
    let ox = (w - sz) * 0.5;
    let oy = (h - sz) * 0.5;
    let [ink, _, _, _, _] = icons8_accent_palette(style.accent_rgb);

    let _ = cr.save();
    if style.pixel_art {
        cr.set_antialias(cairo::Antialias::None);
        let p = 2.0_f64.min((sz / 8.0).floor().max(1.0));
        set_source_u8_rgba(cr, ink, 0.96);
        cr.rectangle(ox, oy, sz, sz);
        let _ = cr.fill();
        set_source_u8_rgba(cr, color_rgb, 1.0);
        cr.rectangle(ox + p, oy + p, (sz - 2.0 * p).max(2.0), (sz - 2.0 * p).max(2.0));
        let _ = cr.fill();
        let hi = mix_u8(color_rgb, [255, 255, 255], 0.35);
        set_source_u8_rgba(cr, hi, 1.0);
        cr.rectangle(ox + p, oy + p, (sz - 2.0 * p).max(2.0), p);
        let _ = cr.fill();
    } else {
        let r = (sz * 0.26).clamp(3.0, 8.0);
        let grad = cairo::LinearGradient::new(ox, oy, ox, oy + sz);
        let top = mix_u8(color_rgb, [255, 255, 255], 0.24);
        let (tr, tg, tb) = rgb_f(top);
        let (br, bg, bb) = rgb_f(color_rgb);
        grad.add_color_stop_rgb(0.0, tr, tg, tb);
        grad.add_color_stop_rgb(1.0, br, bg, bb);
        rounded_rect_path(cr, ox, oy, sz, sz, r);
        let _ = cr.set_source(&grad);
        let _ = cr.fill();
    }

    // Simple high-contrast white symbolic mark inside the tile
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
    let cx = ox + sz * 0.5;
    let cy = oy + sz * 0.5;
    match glyph_kind % 4 {
        0 => {
            cr.rectangle(cx - sz * 0.20, cy - sz * 0.16, sz * 0.40, sz * 0.32);
            let _ = cr.fill();
        }
        1 => {
            cr.arc(cx, cy, sz * 0.20, 0.0, TAU);
            let _ = cr.fill();
        }
        2 => {
            cr.move_to(cx - sz * 0.16, cy - sz * 0.20);
            cr.line_to(cx + sz * 0.22, cy);
            cr.line_to(cx - sz * 0.16, cy + sz * 0.20);
            cr.close_path();
            let _ = cr.fill();
        }
        _ => {
            cr.rectangle(cx - sz * 0.18, cy - sz * 0.06, sz * 0.36, sz * 0.12);
            cr.rectangle(cx - sz * 0.06, cy - sz * 0.18, sz * 0.12, sz * 0.36);
            let _ = cr.fill();
        }
    }
    let _ = cr.restore();
}

/// Draws a miniature AI Shared Memory Graph constellation preview.
pub fn draw_preview_memory_graph(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    color_mode: MemoryGraphColorMode,
    style: WidgetRenderStyle,
) {
    if w <= 16.0 || h <= 16.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let [ink, _, accent, tint, _paper] = icons8_accent_palette(style.accent_rgb);

    // Normalized node layout (x, y, radius_factor, color_rgb)
    let nodes: [(f64, f64, f64, [u8; 3]); 7] = match color_mode {
        MemoryGraphColorMode::Source => [
            (0.50, 0.48, 1.35, [0x30, 0xd1, 0x58]), // shared (center hub)
            (0.22, 0.28, 1.0, [0xff, 0x9f, 0x0a]),  // claude
            (0.78, 0.26, 1.05, [0x0a, 0x84, 0xff]), // codex
            (0.26, 0.76, 0.95, [0xbf, 0x5a, 0xf2]), // opencode
            (0.76, 0.74, 1.1, [0x64, 0xd2, 0xff]),  // antigravity
            (0.50, 0.18, 0.85, [0x30, 0xd1, 0x58]),
            (0.14, 0.54, 0.80, [0x64, 0xd2, 0xff]),
        ],
        MemoryGraphColorMode::Project => [
            (0.50, 0.48, 1.35, accent),
            (0.22, 0.28, 1.0, [0x5e, 0x5c, 0xe6]),
            (0.78, 0.26, 1.05, tint),
            (0.26, 0.76, 0.95, [0xff, 0x9f, 0x0a]),
            (0.76, 0.74, 1.1, [0x30, 0xd1, 0x58]),
            (0.50, 0.18, 0.85, accent),
            (0.14, 0.54, 0.80, tint),
        ],
        MemoryGraphColorMode::Recency => [
            (0.50, 0.48, 1.35, [0x30, 0xd1, 0x58]),
            (0.22, 0.28, 1.0, [0x64, 0xd2, 0xff]),
            (0.78, 0.26, 1.05, [0x0a, 0x84, 0xff]),
            (0.26, 0.76, 0.95, [0x8e, 0x8e, 0x93]),
            (0.76, 0.74, 1.1, [0x30, 0xd1, 0x58]),
            (0.50, 0.18, 0.85, [0x64, 0xd2, 0xff]),
            (0.14, 0.54, 0.80, [0x8e, 0x8e, 0x93]),
        ],
    };
    let edges: [(usize, usize); 8] = [
        (0, 1),
        (0, 2),
        (0, 3),
        (0, 4),
        (0, 5),
        (1, 5),
        (1, 6),
        (2, 4),
    ];

    let _ = cr.save();
    if style.pixel_art {
        cr.set_antialias(cairo::Antialias::None);
        let p = PIXEL_STEP;
        let edge_c = if is_light { ink } else { tint };
        set_source_u8_rgba(cr, edge_c, if is_light { 0.36 } else { 0.42 });
        for (a, b) in edges {
            let x0 = ((nodes[a].0 * w) / p).round() as i32;
            let y0 = ((nodes[a].1 * h) / p).round() as i32;
            let x1 = ((nodes[b].0 * w) / p).round() as i32;
            let y1 = ((nodes[b].1 * h) / p).round() as i32;
            draw_pixel_line(cr, 0.0, 0.0, x0, y0, x1, y1, p, false);
        }

        // Sonar pulse box around node 4
        let px = (nodes[4].0 * w / p).round() * p;
        let py = (nodes[4].1 * h / p).round() * p;
        set_source_u8_rgba(cr, nodes[4].3, 0.55);
        cr.rectangle(px - 8.0, py - 8.0, 16.0, p);
        cr.rectangle(px - 8.0, py + 6.0, 16.0, p);
        cr.rectangle(px - 8.0, py - 6.0, p, 12.0);
        cr.rectangle(px + 6.0, py - 6.0, p, 12.0);
        let _ = cr.fill();

        for (fx, fy, rf, col) in nodes {
            let nx = ((fx * w) / p).round() * p;
            let ny = ((fy * h) / p).round() * p;
            let half = (3.0 * rf / p).round().max(1.0) * p;
            set_source_u8_rgba(cr, ink, 0.96);
            cr.rectangle(nx - half - p, ny - half - p, half * 2.0 + 2.0 * p, half * 2.0 + 2.0 * p);
            let _ = cr.fill();
            set_source_u8_rgba(cr, col, 1.0);
            cr.rectangle(nx - half, ny - half, half * 2.0, half * 2.0);
            let _ = cr.fill();
        }
    } else {
        if is_light {
            cr.set_source_rgba(0.10, 0.14, 0.24, 0.24);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.24);
        }
        cr.set_line_width(1.2);
        for (a, b) in edges {
            cr.move_to(nodes[a].0 * w, nodes[a].1 * h);
            cr.line_to(nodes[b].0 * w, nodes[b].1 * h);
        }
        let _ = cr.stroke();

        // Sonar pulse halo around hub and active node
        set_source_u8_rgba(cr, nodes[4].3, 0.35);
        cr.set_line_width(1.5);
        cr.arc(nodes[4].0 * w, nodes[4].1 * h, 9.0, 0.0, TAU);
        let _ = cr.stroke();

        for (fx, fy, rf, col) in nodes {
            let nx = fx * w;
            let ny = fy * h;
            let rad = 3.8 * rf;
            set_source_u8_rgba(cr, col, 0.26);
            cr.arc(nx, ny, rad + 2.5, 0.0, TAU);
            let _ = cr.fill();
            set_source_u8_rgba(cr, col, 0.98);
            cr.arc(nx, ny, rad, 0.0, TAU);
            let _ = cr.fill();
            if is_light {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.72);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
            }
            cr.set_line_width(0.8);
            cr.arc(nx, ny, rad, 0.0, TAU);
            let _ = cr.stroke();
        }
    }
    let _ = cr.restore();
}

/// Draws a miniature iPod Classic preview (backlit LCD + Click Wheel).
pub fn draw_preview_ipod(cr: &cairo::Context, w: f64, h: f64, style: WidgetRenderStyle) {
    if w <= 16.0 || h <= 16.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let [ink, _, accent, tint, paper] = icons8_accent_palette(style.accent_rgb);
    let landscape = w > h * 1.2;

    let (lcd_x, lcd_y, lcd_w, lcd_h, wh_cx, wh_cy, wh_r) = if landscape {
        let pad = 7.0;
        let lw = ((w - pad * 3.0) * 0.56).max(24.0);
        let lh = (h - pad * 2.0).max(24.0);
        let rw = (w - lw - pad * 3.0).max(20.0);
        let r = (rw.min(lh) * 0.45).max(11.0);
        (pad, pad, lw, lh, pad * 2.0 + lw + rw * 0.5, h * 0.5, r)
    } else {
        let pad = 7.0;
        let lw = (w - pad * 2.0).max(24.0);
        let lh = ((h - pad * 3.0) * 0.44).max(18.0);
        let rem_h = (h - lh - pad * 3.0).max(20.0);
        let r = (lw.min(rem_h) * 0.46).max(10.0);
        (pad, pad, lw, lh, w * 0.5, pad * 2.0 + lh + rem_h * 0.5, r)
    };

    let _ = cr.save();
    if style.pixel_art {
        cr.set_antialias(cairo::Antialias::None);
        let p = PIXEL_STEP;
        // LCD frame
        set_source_u8_rgba(cr, ink, 0.94);
        cr.rectangle(lcd_x, lcd_y, lcd_w, lcd_h);
        let _ = cr.fill();
        set_source_u8_rgba(cr, paper, 0.96);
        cr.rectangle(lcd_x + p, lcd_y + p, (lcd_w - 2.0 * p).max(4.0), (lcd_h - 2.0 * p).max(4.0));
        let _ = cr.fill();
        // LCD blue title bar
        let bar_h = (lcd_h * 0.28).max(7.0);
        set_source_u8_rgba(cr, accent, 0.95);
        cr.rectangle(lcd_x + p, lcd_y + p, (lcd_w - 2.0 * p).max(4.0), bar_h);
        let _ = cr.fill();
        // Mini art tile + track lines + scrub bar
        let inner_y = lcd_y + p + bar_h + 3.0;
        let art_s = (lcd_h - bar_h - 12.0).clamp(8.0, 22.0);
        if lcd_w > art_s + 14.0 && lcd_h > bar_h + 12.0 {
            set_source_u8_rgba(cr, tint, 0.90);
            cr.rectangle(lcd_x + p + 3.0, inner_y, art_s, art_s);
            let _ = cr.fill();
            set_source_u8_rgba(cr, ink, 0.72);
            cr.rectangle(lcd_x + p + art_s + 6.0, inner_y + 2.0, (lcd_w - art_s - 18.0).max(8.0), 3.0);
            cr.rectangle(lcd_x + p + art_s + 6.0, inner_y + 8.0, (lcd_w - art_s - 24.0).max(6.0), 2.0);
            let _ = cr.fill();
        }
        set_source_u8_rgba(cr, accent, 0.90);
        cr.rectangle(lcd_x + p + 3.0, lcd_y + lcd_h - p - 5.0, ((lcd_w - 10.0) * 0.62).max(4.0), 3.0);
        let _ = cr.fill();

        // Stepped pixel Click Wheel
        let ws = wh_r * 2.0;
        let wx = ((wh_cx - wh_r) / p).round() * p;
        let wy = ((wh_cy - wh_r) / p).round() * p;
        stepped_rect_path(cr, wx, wy, ws, ws, p);
        set_source_u8_rgba(cr, if is_light { [248, 250, 254] } else { [54, 58, 70] }, 0.95);
        let _ = cr.fill();
        set_source_u8_rgba(cr, ink, 0.90);
        draw_stepped_outline(cr, wx, wy, ws, ws, p);
        let cs = (ws * 0.36).max(6.0);
        let cx = wx + (ws - cs) * 0.5;
        let cy = wy + (ws - cs) * 0.5;
        set_source_u8_rgba(cr, accent, 0.92);
        cr.rectangle(cx, cy, cs, cs);
        let _ = cr.fill();
    } else {
        // Liquid Glass LCD screen
        rounded_rect_path(cr, lcd_x, lcd_y, lcd_w, lcd_h, 5.0);
        cr.set_source_rgba(0.08, 0.11, 0.16, 0.92);
        let _ = cr.fill();

        let _ = cr.save();
        rounded_rect_path(cr, lcd_x + 1.5, lcd_y + 1.5, (lcd_w - 3.0).max(4.0), (lcd_h - 3.0).max(4.0), 4.0);
        cr.clip();
        let lcd_grad = cairo::LinearGradient::new(lcd_x, lcd_y, lcd_x, lcd_y + lcd_h);
        lcd_grad.add_color_stop_rgba(0.0, 0.93, 0.96, 1.0, 0.98);
        lcd_grad.add_color_stop_rgba(1.0, 0.80, 0.87, 0.95, 0.98);
        let _ = cr.set_source(&lcd_grad);
        let _ = cr.fill();

        let bar_h = (lcd_h * 0.25).clamp(7.0, 12.0);
        let hdr_grad = cairo::LinearGradient::new(lcd_x, lcd_y, lcd_x, lcd_y + bar_h);
        set_source_u8_rgba(cr, accent, 0.92);
        let _ = hdr_grad;
        cr.rectangle(lcd_x, lcd_y, lcd_w, bar_h);
        let _ = cr.fill();

        let inner_y = lcd_y + bar_h + 4.0;
        let art_s = (lcd_h - bar_h - 14.0).clamp(10.0, 28.0);
        if lcd_w > art_s + 16.0 && lcd_h > bar_h + 14.0 {
            rounded_rect_path(cr, lcd_x + 5.0, inner_y, art_s, art_s, 3.0);
            set_source_u8_rgba(cr, tint, 0.92);
            let _ = cr.fill();
            cr.set_source_rgba(0.10, 0.14, 0.22, 0.85);
            cr.rectangle(lcd_x + 9.0 + art_s, inner_y + 2.0, (lcd_w - art_s - 18.0).max(8.0), 3.0);
            let _ = cr.fill();
            cr.set_source_rgba(0.10, 0.14, 0.22, 0.45);
            cr.rectangle(lcd_x + 9.0 + art_s, inner_y + 8.0, (lcd_w - art_s - 26.0).max(6.0), 2.5);
            let _ = cr.fill();
        }
        // Progress bar
        let pb_w = (lcd_w - 12.0).max(6.0);
        rounded_rect_path(cr, lcd_x + 6.0, lcd_y + lcd_h - 7.0, pb_w, 3.0, 1.5);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
        let _ = cr.fill();
        rounded_rect_path(cr, lcd_x + 6.0, lcd_y + lcd_h - 7.0, pb_w * 0.64, 3.0, 1.5);
        set_source_u8_rgba(cr, accent, 0.95);
        let _ = cr.fill();
        let _ = cr.restore();

        // Click Wheel
        cr.arc(wh_cx, wh_cy, wh_r, 0.0, TAU);
        if is_light {
            cr.set_source_rgba(0.98, 0.99, 1.0, 0.95);
        } else {
            cr.set_source_rgba(0.16, 0.18, 0.22, 0.96);
        }
        let _ = cr.fill();
        cr.arc(wh_cx, wh_cy, wh_r, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, if is_light { 0.22 } else { 0.55 });
        cr.set_line_width(1.0);
        let _ = cr.stroke();

        // Center select disc
        cr.arc(wh_cx, wh_cy, wh_r * 0.36, 0.0, TAU);
        set_source_u8_rgba(cr, if is_light { [218, 223, 232] } else { [74, 80, 92] }, 0.98);
        let _ = cr.fill();
        cr.arc(wh_cx, wh_cy, wh_r * 0.36, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.20);
        let _ = cr.stroke();

        // Cardinal micro glyphs
        cr.set_source_rgba(
            if is_light { 0.25 } else { 0.85 },
            if is_light { 0.28 } else { 0.88 },
            if is_light { 0.34 } else { 0.92 },
            0.85,
        );
        for (gx, gy) in [
            (wh_cx, wh_cy - wh_r * 0.68),
            (wh_cx, wh_cy + wh_r * 0.68),
            (wh_cx - wh_r * 0.68, wh_cy),
            (wh_cx + wh_r * 0.68, wh_cy),
        ] {
            cr.arc(gx, gy, 1.4, 0.0, TAU);
            let _ = cr.fill();
        }
    }
    let _ = cr.restore();
}

/// Draws a miniature Screen Time 24-hour stacked bar chart preview.
pub fn draw_preview_screen_time_bars(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    style: WidgetRenderStyle,
) {
    if w <= 16.0 || h <= 12.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let [ink, _, _, _, paper] = icons8_accent_palette(style.accent_rgb);
    let palette = ringo_common::screen_time::PALETTE_RGB;
    let cols: &[(f64, f64, f64)] = &[
        (0.18, 0.08, 0.0),
        (0.38, 0.22, 0.0),
        (0.55, 0.25, 0.10),
        (0.32, 0.42, 0.12),
        (0.20, 0.30, 0.24),
        (0.45, 0.16, 0.14),
        (0.60, 0.28, 0.18),
        (0.48, 0.20, 0.12),
        (0.24, 0.18, 0.08),
        (0.52, 0.30, 0.14),
    ];

    let _ = cr.save();
    let count = cols.len() as f64;
    let slot_w = w / count;
    let top_pad = 2.0;
    let bot = h - 2.0;
    let avail_h = (bot - top_pad).max(4.0);

    if style.pixel_art {
        cr.set_antialias(cairo::Antialias::None);
        let p = PIXEL_STEP;
        let base_c = if is_light { ink } else { paper };
        set_source_u8_rgba(cr, base_c, 0.22);
        let by = (bot / p).floor() * p;
        cr.rectangle(0.0, by, w, p);
        let _ = cr.fill();

        let bar_w = ((slot_w - 3.0).max(p) / p).floor().max(1.0) * p;
        for (i, &(a, b, c)) in cols.iter().enumerate() {
            let bx = ((i as f64 * slot_w + (slot_w - bar_w) * 0.5) / p).round() * p;
            let segs = [(palette[0], a), (palette[1], b), (palette[2], c)];
            let mut cy = by;
            for (rgb, frac) in segs {
                if frac <= 0.01 {
                    continue;
                }
                let sh = ((frac * avail_h) / p).round().max(1.0) * p;
                let ny = (cy - sh).max(top_pad);
                set_source_u8_rgba(cr, rgb, 1.0);
                cr.rectangle(bx, ny, bar_w, (cy - ny).max(0.0));
                let _ = cr.fill();
                cy = ny;
            }
        }
    } else {
        if is_light {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.10);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
        }
        cr.set_line_width(1.0);
        cr.move_to(0.0, bot);
        cr.line_to(w, bot);
        let _ = cr.stroke();

        let bar_w = (slot_w - 3.0).max(3.0);
        for (i, &(a, b, c)) in cols.iter().enumerate() {
            let bx = i as f64 * slot_w + (slot_w - bar_w) * 0.5;
            let segs = [(palette[0], a), (palette[1], b), (palette[2], c)];
            let mut cy = bot;
            for (rgb, frac) in segs {
                if frac <= 0.01 {
                    continue;
                }
                let sh = (frac * avail_h).max(1.5);
                let ny = (cy - sh).max(top_pad);
                set_source_u8_rgba(cr, rgb, 0.94);
                cr.rectangle(bx, ny, bar_w, (cy - ny).max(0.0));
                let _ = cr.fill();
                cy = ny;
            }
        }
    }
    let _ = cr.restore();
}

thread_local! {
    static PHOTO_PREVIEW_CACHE: RefCell<Option<(PathBuf, Option<gdk::Texture>)>> =
        const { RefCell::new(None) };
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ScaledWidgetPreview {
        pub child: RefCell<Option<gtk::Widget>>,
        pub logical_size: Cell<(f64, f64)>,
        pub placement: Rc<Cell<(f64, f64, f64, f64, f64)>>,
        pub card_bg: RefCell<Option<glib::WeakRef<gtk::DrawingArea>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScaledWidgetPreview {
        const NAME: &'static str = "RingoScaledWidgetPreview";
        type Type = super::ScaledWidgetPreview;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for ScaledWidgetPreview {
        fn dispose(&self) {
            if let Some(child) = self.child.borrow_mut().take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for ScaledWidgetPreview {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if let Some(child) = self.child.borrow().as_ref() {
                let _ = child.measure(orientation, -1);
            }
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let sw = width as f64;
            let sh = height as f64;
            let (raw_w, raw_h) = self.logical_size.get();
            let lw = raw_w.max(1.0);
            let lh = raw_h.max(1.0);

            let pad_x = (sw * 0.055).clamp(6.0, 16.0);
            let pad_y = (sh * 0.065).clamp(6.0, 14.0);
            let avail_w = (sw - pad_x * 2.0).max(24.0);
            let avail_h = (sh - pad_y * 2.0).max(24.0);
            let scale = (avail_w / lw).min(avail_h / lh).clamp(0.15, 1.0);
            let card_x = ((sw - lw * scale) * 0.5).floor();
            let card_y = ((sh - lh * scale) * 0.5).floor();

            let next_pl = (sw, sh, card_x, card_y, scale);
            let prev_pl = self.placement.get();
            self.placement.set(next_pl);
            let changed = (next_pl.0 - prev_pl.0).abs() > 0.25
                || (next_pl.1 - prev_pl.1).abs() > 0.25
                || (next_pl.2 - prev_pl.2).abs() > 0.25
                || (next_pl.3 - prev_pl.3).abs() > 0.25
                || (next_pl.4 - prev_pl.4).abs() > 0.002;
            if prev_pl.0 > 0.0 && changed {
                if let Some(weak_bg) = self.card_bg.borrow().clone() {
                    glib::idle_add_local_once(move || {
                        if let Some(bg) = weak_bg.upgrade() {
                            bg.queue_draw();
                        }
                    });
                }
            }

            if let Some(child) = self.child.borrow().as_ref() {
                let transform = gtk::gsk::Transform::new()
                    .translate(&gtk::graphene::Point::new(card_x as f32, card_y as f32))
                    .scale(scale as f32, scale as f32);
                child.allocate(
                    lw.round() as i32,
                    lh.round() as i32,
                    baseline,
                    Some(transform),
                );
            }
        }
    }
}

glib::wrapper! {
    /// Custom GTK4 container that lays out a full-size logical widget card and scales it
    /// proportionally into the preview stage via a `gsk::Transform`.
    pub struct ScaledWidgetPreview(ObjectSubclass<imp::ScaledWidgetPreview>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ScaledWidgetPreview {
    fn new(logical_w: f64, logical_h: f64) -> Self {
        let obj: Self = glib::Object::new();
        obj.set_can_target(false);
        obj.set_can_focus(false);
        obj.set_hexpand(true);
        obj.set_vexpand(true);
        obj.set_overflow(gtk::Overflow::Hidden);
        obj.imp().logical_size.set((logical_w, logical_h));
        obj
    }

    fn placement(&self) -> Rc<Cell<(f64, f64, f64, f64, f64)>> {
        Rc::clone(&self.imp().placement)
    }

    fn attach_child(&self, child: &impl IsA<gtk::Widget>, card_bg: &gtk::DrawingArea) {
        let imp = self.imp();
        if let Some(prev) = imp.child.borrow_mut().take() {
            prev.unparent();
        }
        let w = child.clone().upcast::<gtk::Widget>();
        w.set_parent(self);
        *imp.child.borrow_mut() = Some(w);
        *imp.card_bg.borrow_mut() = Some(card_bg.downgrade());
    }
}

/// Builds a non-animated, timer-free real widget preview rendered at logical desktop dimensions
/// and scaled smoothly over the live wallpaper inside a centered stage box.
pub fn build_widget_preview(
    spec: &WidgetPreviewSpec,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    glass_cache: GlassBackdropCache,
    calendar_store: &CalendarStore,
    stage_height: i32,
    _compact_gallery: bool,
) -> gtk::Overlay {
    let stage = gtk::Overlay::new();
    stage.add_css_class("ringo-we-preview-stage");
    stage.set_size_request(-1, stage_height);
    stage.set_hexpand(true);
    stage.set_overflow(gtk::Overflow::Hidden);

    let stage_bg = gtk::DrawingArea::new();
    stage_bg.set_can_target(false);
    stage_bg.set_hexpand(true);
    stage_bg.set_vexpand(true);
    {
        let rs = Rc::clone(&render_style);
        let gc = glass_cache.clone();
        stage_bg.set_draw_func(move |_, cr, w, h| {
            let st = rs.get();
            let wf = w as f64;
            let hf = h as f64;
            if !gc.paint_stage_cover(cr, wf, hf, true, st.pixel_art) {
                draw_preview_stage_backdrop(cr, wf, hf, st);
            }
        });
    }
    stage.set_child(Some(&stage_bg));

    let (lw, lh) = compute_preview_logical_size(spec);
    let scaled = ScaledWidgetPreview::new(lw, lh);
    let placement = scaled.placement();

    let cur_style = render_style.get();
    let is_pixel = cur_style.pixel_art;

    let frame = gtk::Overlay::new();
    frame.add_css_class("ringo-widget-frame");
    if is_pixel {
        frame.add_css_class("pixel-art");
    }
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(lw.round() as i32, lh.round() as i32);

    let card_bg = gtk::DrawingArea::new();
    card_bg.set_can_target(false);
    card_bg.set_hexpand(true);
    card_bg.set_vexpand(true);
    {
        let rs = Rc::clone(&render_style);
        let kind = spec.kind.clone();
        let gc = glass_cache;
        let pl = Rc::clone(&placement);
        card_bg.set_draw_func(move |_, cr, w, h| {
            let wf = w as f64;
            let hf = h as f64;
            let st = rs.get();
            let (sw, sh, cx, cy, sc) = pl.get();
            if st.pixel_art {
                draw_pixel_widget_frame_with_backdrop(
                    cr,
                    wf,
                    hf,
                    &kind,
                    st,
                    false,
                    |cr_bg, w_bg, h_bg| {
                        if sw > 1.0 && sc > 0.01 {
                            let _ = gc.paint_stage_subregion(
                                cr_bg, sw, sh, cx, cy, sc, w_bg, h_bg, 0.0, true,
                            );
                        }
                    },
                );
            } else if sw > 1.0 && sc > 0.01 {
                let _ = gc.paint_stage_subregion(
                    cr,
                    sw,
                    sh,
                    cx,
                    cy,
                    sc,
                    wf,
                    hf,
                    CARD_RADIUS,
                    false,
                );
            }
        });
    }

    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("ringo-widget-card");
    if is_pixel {
        card.add_css_class("pixel-art");
    }
    card.set_size_request(lw.round() as i32, lh.round() as i32);
    card.set_hexpand(true);
    card.set_vexpand(true);
    card.set_overflow(gtk::Overflow::Hidden);

    populate_preview_card_content(&card, spec, render_style, calendar_store, lw, lh);

    frame.set_child(Some(&card_bg));
    frame.add_overlay(&card);
    frame.set_measure_overlay(&card, false);
    frame.set_clip_overlay(&card, true);

    scaled.attach_child(&frame, &card_bg);
    stage.add_overlay(&scaled);
    stage.set_measure_overlay(&scaled, false);
    stage.set_clip_overlay(&scaled, true);
    stage
}

fn find_first_photo_texture(dir: &Path) -> Option<gdk::Texture> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "jpg" | "jpeg" | "png" | "webp"
                    )
                })
        })
        .collect();
    paths.sort();
    let first = paths.into_iter().next()?;
    PHOTO_PREVIEW_CACHE.with(|cache| {
        let mut guard = cache.borrow_mut();
        if let Some((cached_path, cached_tex)) = guard.as_ref() {
            if cached_path == &first {
                return cached_tex.clone();
            }
        }
        let tex = gdk_pixbuf::Pixbuf::from_file_at_scale(&first, 256, 256, true)
            .ok()
            .map(|pb| {
                let t = gdk::Texture::for_pixbuf(&pb);
                drop(pb);
                crate::glass::trim_process_heap();
                t
            });
        *guard = Some((first, tex.clone()));
        tex
    })
}

fn build_battery_row_widget(
    name: &str,
    pct: f64,
    charging: bool,
    icon_name: &str,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
) -> gtk::Box {
    let is_pixel = render_style.get().pixel_art;
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let ic: gtk::Widget = if is_pixel {
        crate::pixel_widgets::build_pixel_battery_mini_icon(charging, Rc::clone(render_style))
            .upcast()
    } else {
        let img = gtk::Image::from_icon_name(icon_name);
        img.set_pixel_size(15);
        img.upcast()
    };
    let name_lbl = gtk::Label::new(Some(name));
    name_lbl.add_css_class("ringo-widget-world-city");
    name_lbl.set_xalign(0.0);
    name_lbl.set_hexpand(true);
    name_lbl.set_ellipsize(pango::EllipsizeMode::End);
    let pct_lbl = gtk::Label::new(Some(&format!(
        "{:.0}%{}",
        pct.round(),
        if charging { " ⚡" } else { "" }
    )));
    pct_lbl.add_css_class("ringo-widget-caption");
    top.append(&ic);
    top.append(&name_lbl);
    top.append(&pct_lbl);

    let bar: gtk::Widget = if is_pixel {
        crate::pixel_widgets::build_pixel_battery_bar(pct, charging, Rc::clone(render_style))
            .upcast()
    } else {
        let pb = gtk::ProgressBar::new();
        pb.add_css_class("ringo-osd-bar");
        pb.set_fraction((pct / 100.0).clamp(0.0, 1.0));
        pb.upcast()
    };
    col.append(&top);
    col.append(&bar);
    col
}

fn build_sample_market_snapshot(symbols: &[String]) -> MarketSnapshot {
    let now = Local::now();
    let mut quotes = HashMap::new();
    for (idx, sym) in symbols.iter().enumerate() {
        let (price, change_pct, series, tick_dir) = match sym.as_str() {
            "^N225" => (
                39850.40,
                1.24,
                vec![39210.0, 39340.0, 39480.0, 39410.0, 39620.0, 39790.0, 39850.4],
                PriceTickDir::Up,
            ),
            "^GSPC" => (
                5892.30,
                0.68,
                vec![5840.0, 5852.0, 5848.0, 5865.0, 5879.0, 5892.3],
                PriceTickDir::Up,
            ),
            "^DJI" => (
                42860.0,
                0.42,
                vec![42650.0, 42710.0, 42680.0, 42790.0, 42860.0],
                PriceTickDir::Up,
            ),
            "USDJPY=X" => (
                149.82,
                -0.35,
                vec![150.45, 150.32, 150.18, 150.25, 150.05, 149.82],
                PriceTickDir::Down,
            ),
            "EURJPY=X" => (
                162.45,
                0.22,
                vec![161.90, 162.05, 162.12, 162.30, 162.45],
                PriceTickDir::Up,
            ),
            "BTC-JPY" => (
                13250000.0,
                2.45,
                vec![
                    12820000.0, 12910000.0, 13040000.0, 12990000.0, 13180000.0, 13250000.0,
                ],
                PriceTickDir::Up,
            ),
            "BTC-USD" => (
                88420.0,
                1.92,
                vec![86400.0, 86900.0, 87350.0, 87120.0, 87950.0, 88420.0],
                PriceTickDir::Up,
            ),
            "AAPL" => (
                228.40,
                0.94,
                vec![225.8, 226.4, 226.1, 227.3, 228.4],
                PriceTickDir::Up,
            ),
            "NVDA" => (
                138.60,
                1.85,
                vec![135.2, 136.0, 136.8, 137.4, 138.6],
                PriceTickDir::Up,
            ),
            _ => {
                let seed = sym
                    .bytes()
                    .fold(idx as f64 + 1.0, |acc, b| acc + f64::from(b) * 0.7);
                let base = 120.0 + (seed % 180.0);
                let up = idx % 2 == 0;
                let chg = if up { 1.12 } else { -0.54 };
                let series = if up {
                    vec![base - 3.2, base - 2.1, base - 2.5, base - 1.0, base]
                } else {
                    vec![base + 2.4, base + 1.8, base + 2.0, base + 0.9, base]
                };
                (
                    base,
                    chg,
                    series,
                    if up {
                        PriceTickDir::Up
                    } else {
                        PriceTickDir::Down
                    },
                )
            }
        };
        quotes.insert(
            sym.clone(),
            MarketQuote {
                symbol: sym.clone(),
                price,
                change_pct,
                series,
                market_time: None,
                fetched_at: now,
                tick_dir,
            },
        );
    }
    MarketSnapshot {
        revision: 1,
        quotes,
        last_updated: Some(now),
        last_error: false,
        fetching: false,
    }
}

fn build_sample_ai_quota_snapshot(selected_agents: Vec<String>) -> AiQuotaSnapshot {
    let now = Local::now();
    let mut entries = HashMap::new();
    for id in &selected_agents {
        let status = match id.as_str() {
            "antigravity-gemini" => AgentQuotaStatus::Active {
                primary: QuotaBucket {
                    label: "Gemini 5時間枠".into(),
                    short_tag: "5h".into(),
                    remaining_pct: 86.0,
                    reset_at: None,
                },
                secondary: None,
                plan: Some("Google AI".into()),
                credits_note: None,
                detail_note: None,
                is_estimate: false,
                stale: false,
            },
            "antigravity-3p" => AgentQuotaStatus::Active {
                primary: QuotaBucket {
                    label: "Claude / GPT 5時間枠".into(),
                    short_tag: "5h".into(),
                    remaining_pct: 79.0,
                    reset_at: None,
                },
                secondary: None,
                plan: None,
                credits_note: None,
                detail_note: None,
                is_estimate: false,
                stale: false,
            },
            "codex" => AgentQuotaStatus::Active {
                primary: QuotaBucket {
                    label: "5時間セッション".into(),
                    short_tag: "5h".into(),
                    remaining_pct: 72.0,
                    reset_at: None,
                },
                secondary: Some(QuotaBucket {
                    label: "週間枠".into(),
                    short_tag: "7d".into(),
                    remaining_pct: 64.0,
                    reset_at: None,
                }),
                plan: Some("Plus".into()),
                credits_note: None,
                detail_note: None,
                is_estimate: false,
                stale: false,
            },
            "claude-code" => AgentQuotaStatus::Active {
                primary: QuotaBucket {
                    label: "5時間セッション".into(),
                    short_tag: "5h".into(),
                    remaining_pct: 58.0,
                    reset_at: None,
                },
                secondary: Some(QuotaBucket {
                    label: "週間枠".into(),
                    short_tag: "7d".into(),
                    remaining_pct: 48.0,
                    reset_at: None,
                }),
                plan: Some("Pro".into()),
                credits_note: None,
                detail_note: None,
                is_estimate: false,
                stale: false,
            },
            "opencode" => AgentQuotaStatus::Unlimited {
                label: "無制限".into(),
                detail: "ローカル GPU 実行".into(),
                active: true,
            },
            _ => AgentQuotaStatus::Active {
                primary: QuotaBucket {
                    label: "5時間枠".into(),
                    short_tag: "5h".into(),
                    remaining_pct: 75.0,
                    reset_at: None,
                },
                secondary: None,
                plan: None,
                credits_note: None,
                detail_note: None,
                is_estimate: false,
                stale: false,
            },
        };
        entries.insert(
            id.clone(),
            AgentQuotaInfo {
                id: id.clone(),
                status,
                fetched_at: now,
            },
        );
    }
    AiQuotaSnapshot {
        revision: 1,
        selected_agents,
        entries,
        last_updated: Some(now),
        fetching: false,
        any_error: false,
    }
}

fn populate_preview_card_content(
    card: &gtk::Box,
    spec: &WidgetPreviewSpec,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    calendar_store: &CalendarStore,
    lw: f64,
    lh: f64,
) {
    let now = Local::now();
    let is_pixel = render_style.get().pixel_art;
    let is_wide = lw > lh + 28.0 || matches!(spec.size.as_str(), "medium" | "full");

    match spec.kind.as_str() {
        "clock" => {
            let title = gtk::Label::new(Some("時計"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            // Timer-free analog dial matching desktop `build_analog_clock_dial` / `build_pixel_analog_clock_dial`.
            let dial = gtk::DrawingArea::new();
            let dial_sz = if is_pixel { 92 } else { 94 };
            dial.set_content_width(dial_sz);
            dial.set_content_height(dial_sz);
            dial.set_halign(gtk::Align::Center);
            dial.set_valign(gtk::Align::Center);
            let rs_d = Rc::clone(&render_style);
            dial.set_draw_func(move |_, cr, w, h| {
                let st = rs_d.get();
                if st.pixel_art {
                    draw_pixel_analog_clock_dial(cr, w as f64, h as f64, st);
                } else {
                    draw_default_analog_clock_dial(cr, w as f64, h as f64);
                }
            });

            let date_lbl = gtk::Label::new(Some(&format!(
                "{}月{}日 {}",
                now.month(),
                now.day(),
                weekday_ja_long(now.weekday())
            )));
            date_lbl.add_css_class("ringo-widget-clock-date");

            if spec.size == "medium" {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
                row.set_vexpand(true);
                row.set_valign(gtk::Align::Center);
                row.append(&dial);

                let right = gtk::Box::new(gtk::Orientation::Vertical, 2);
                right.set_valign(gtk::Align::Center);
                right.set_hexpand(true);
                let dig = gtk::Label::new(Some(&format!("{:02}:{:02}", now.hour(), now.minute())));
                dig.add_css_class("ringo-widget-value");
                dig.set_xalign(0.0);
                date_lbl.set_xalign(0.0);
                right.append(&dig);
                right.append(&date_lbl);
                row.append(&right);
                card.append(&row);
            } else {
                dial.set_vexpand(true);
                date_lbl.set_halign(gtk::Align::Center);
                card.append(&dial);
                card.append(&date_lbl);
            }
        }
        "world-clock" => {
            let title = gtk::Label::new(Some("世界時計"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            let max_zones = if spec.size == "medium" { 3 } else { 2 };
            let now_utc = Utc::now();
            let zones: Vec<String> = if spec.world_zones.is_empty() {
                vec![
                    "Asia/Tokyo".to_string(),
                    "Europe/London".to_string(),
                    "America/New_York".to_string(),
                ]
            } else {
                spec.world_zones.clone()
            };
            for z in zones.iter().take(max_zones) {
                let (_, label_name) = resolve_iana_zone(z, now_utc);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                let city = gtk::Label::new(Some(&label_name));
                city.add_css_class("ringo-widget-world-city");
                city.set_xalign(0.0);
                city.set_hexpand(true);
                city.set_ellipsize(pango::EllipsizeMode::End);
                let t = gtk::Label::new(Some(&format_time_in_zone(z, now_utc)));
                t.add_css_class("ringo-widget-world-time");
                t.set_xalign(1.0);
                row.append(&city);
                row.append(&t);
                rows.append(&row);
            }
            card.append(&rows);
        }
        "calendar" => {
            populate_calendar_preview_card(card, &spec.size, calendar_store, render_style);
        }
        "weather" => {
            card.add_css_class("ringo-widget-weather");
            let city = if spec.weather_city.trim().is_empty() {
                "東京"
            } else {
                spec.weather_city.trim()
            };
            let title = gtk::Label::new(Some(city));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            title.set_ellipsize(pango::EllipsizeMode::End);

            let mid = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            mid.set_vexpand(true);
            mid.set_valign(gtk::Align::Center);
            let temp_lbl = gtk::Label::new(Some("22°"));
            temp_lbl.add_css_class("ringo-widget-value");
            temp_lbl.set_xalign(0.0);
            temp_lbl.set_hexpand(true);
            let wicon: gtk::Widget = if is_pixel {
                let icon_name = Rc::new(RefCell::new("weather-few-clouds-symbolic".to_string()));
                crate::pixel_widgets::build_pixel_weather_icon(icon_name, Rc::clone(&render_style))
                    .upcast()
            } else {
                let img = gtk::Image::from_icon_name("weather-few-clouds-symbolic");
                img.set_pixel_size(26);
                img.upcast()
            };
            mid.append(&temp_lbl);
            mid.append(&wicon);

            let desc_text = if is_wide {
                "晴れ時々曇り ・ 最高24° 最低16°"
            } else {
                "晴れ時々曇り"
            };
            let desc_lbl = gtk::Label::new(Some(desc_text));
            desc_lbl.add_css_class("ringo-widget-caption");
            desc_lbl.set_xalign(0.0);
            desc_lbl.set_ellipsize(pango::EllipsizeMode::End);

            card.append(&title);
            card.append(&mid);
            card.append(&desc_lbl);
        }
        "reminders" => {
            let title = gtk::Label::new(Some("リマインダー"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let scroll = gtk::ScrolledWindow::new();
            scroll.set_vexpand(true);
            scroll.set_propagate_natural_height(false);
            scroll.set_min_content_height(24);
            scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            scroll.set_can_focus(false);
            scroll.set_can_target(false);

            let list = gtk::Box::new(gtk::Orientation::Vertical, 3);
            let items: Vec<(String, bool)> = if spec.reminder_items.is_empty() {
                vec![("リマインダーなし".into(), false)]
            } else {
                spec.reminder_items.clone()
            };
            for (text, done) in items.iter().take(if spec.size == "small" { 3 } else { 4 }) {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let chk = gtk::CheckButton::new();
                chk.set_active(*done);
                chk.set_hexpand(true);
                chk.set_can_focus(false);
                chk.set_can_target(false);
                chk.add_css_class("ringo-widget-check");
                if *done {
                    chk.add_css_class("done");
                }
                let lbl = gtk::Label::new(Some(text));
                lbl.set_xalign(0.0);
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                chk.set_child(Some(&lbl));

                let rm = gtk::Button::from_icon_name("window-close-symbolic");
                rm.set_has_frame(false);
                rm.set_can_focus(false);
                rm.set_can_target(false);
                row.append(&chk);
                row.append(&rm);
                list.append(&row);
            }
            scroll.set_child(Some(&list));
            card.append(&scroll);

            let entry = gtk::Entry::new();
            entry.set_placeholder_text(Some("新規タスクを追加…"));
            entry.set_editable(false);
            entry.set_can_focus(false);
            entry.set_can_target(false);
            entry.set_width_chars(4);
            entry.set_hexpand(true);
            card.append(&entry);
        }
        "photos" => {
            card.add_css_class("ringo-widget-photos");
            let tex = spec
                .photos_dir
                .as_deref()
                .and_then(find_first_photo_texture);
            if let Some(tex) = tex {
                let pic = gtk::Picture::new();
                pic.set_content_fit(gtk::ContentFit::Cover);
                pic.set_can_shrink(true);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                pic.set_paintable(Some(&tex));
                card.set_spacing(0);
                card.append(&pic);
            } else if spec.is_gallery {
                let art = gtk::DrawingArea::new();
                art.add_css_class("ringo-pv-photo-art");
                art.set_overflow(gtk::Overflow::Hidden);
                art.set_hexpand(true);
                art.set_vexpand(true);
                let rs_p = Rc::clone(&render_style);
                art.set_draw_func(move |_, cr, w, h| {
                    draw_preview_photo_artwork_full_bleed(cr, w as f64, h as f64, rs_p.get());
                });
                card.set_spacing(0);
                card.append(&art);
            } else {
                let title = gtk::Label::new(Some("写真"));
                title.add_css_class("ringo-widget-title");
                title.set_xalign(0.0);
                let ic: gtk::Widget = if is_pixel {
                    crate::pixel_widgets::build_pixel_photo_icon(Rc::clone(&render_style)).upcast()
                } else {
                    let img = gtk::Image::from_icon_name("emblem-photos-symbolic");
                    img.set_pixel_size(36);
                    img.set_vexpand(true);
                    img.upcast()
                };
                let folder_name = if spec.photos_label.trim().is_empty() {
                    "Pictures"
                } else {
                    spec.photos_label.trim()
                };
                let hint = gtk::Label::new(Some(&format!("{folder_name} に画像なし")));
                hint.add_css_class("ringo-widget-caption");
                hint.set_xalign(0.0);
                hint.set_ellipsize(pango::EllipsizeMode::End);
                card.append(&title);
                card.append(&ic);
                card.append(&hint);
            }
        }
        "battery" => {
            let title = gtk::Label::new(Some("バッテリー"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            let bats = crate::sysinfo::snapshot().batteries;
            if !bats.is_empty() {
                for b in bats.iter().take(3) {
                    rows.append(&build_battery_row_widget(
                        &b.name,
                        b.percentage,
                        b.charging,
                        &b.icon_name,
                        &render_style,
                    ));
                }
            } else if spec.is_gallery {
                for (name, pct, charging, icon_name) in [
                    ("内蔵バッテリー", 84.0_f64, true, "battery-good-charging-symbolic"),
                    ("ワイヤレスマウス", 62.0_f64, false, "battery-good-symbolic"),
                ] {
                    rows.append(&build_battery_row_widget(
                        name,
                        pct,
                        charging,
                        icon_name,
                        &render_style,
                    ));
                }
            } else {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let ic: gtk::Widget = if is_pixel {
                    crate::pixel_widgets::build_pixel_ac_icon(Rc::clone(&render_style)).upcast()
                } else {
                    let img = gtk::Image::from_icon_name("ac-adapter-symbolic");
                    img.set_pixel_size(22);
                    img.upcast()
                };
                let lbl = gtk::Label::new(Some("AC 電源接続中\n(デスクトップ)"));
                lbl.add_css_class("ringo-widget-caption");
                lbl.set_xalign(0.0);
                row.append(&ic);
                row.append(&lbl);
                rows.append(&row);
            }
            card.append(&rows);
        }
        "stocks" => {
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            header.add_css_class("ringo-stock-header");

            let title = gtk::Label::new(Some("株価・市況"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            title.set_hexpand(true);
            header.append(&title);

            let live_btn = gtk::Button::new();
            live_btn.add_css_class("ringo-stock-live-btn");
            live_btn.set_has_frame(false);
            live_btn.set_valign(gtk::Align::Center);
            live_btn.set_can_focus(false);
            live_btn.set_can_target(false);

            let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            live_dot.add_css_class("ringo-stock-live-dot");
            live_dot.set_valign(gtk::Align::Center);
            let live_time = gtk::Label::new(Some("同期中…"));
            live_time.add_css_class("ringo-stock-live-time");
            live_box.append(&live_dot);
            live_box.append(&live_time);
            live_btn.set_child(Some(&live_box));
            header.append(&live_btn);
            card.append(&header);

            let (max_rows, show_details) = match spec.size.as_str() {
                "large" => (6, true),
                "medium" => (3, true),
                _ => (2, false),
            };
            let rows = gtk::Box::new(
                gtk::Orientation::Vertical,
                if spec.size == "large" { 6 } else { 4 },
            );
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            card.append(&rows);

            let all_syms = crate::market::sanitize_symbol_list(&spec.stock_symbols);
            let syms: Vec<String> = all_syms.iter().take(max_rows).cloned().collect();
            let live_snap = crate::market::snapshot();
            let has_live = syms.iter().any(|s| live_snap.quotes.contains_key(s));
            let fmt = if show_details { "%H:%M:%S" } else { "%H:%M" };
            let snap = if has_live {
                if live_snap.fetching {
                    live_dot.add_css_class("syncing");
                    let lbl = live_snap
                        .last_updated
                        .map(|t| t.format(fmt).to_string())
                        .unwrap_or_else(|| "同期中…".to_string());
                    live_time.set_text(&lbl);
                } else if live_snap.last_error {
                    live_dot.add_css_class("offline");
                    let lbl = live_snap
                        .last_updated
                        .map(|t| t.format(fmt).to_string())
                        .unwrap_or_else(|| "オフライン".to_string());
                    live_time.set_text(&lbl);
                } else if let Some(t) = live_snap.last_updated {
                    live_dot.add_css_class("live");
                    live_time.set_text(&t.format(fmt).to_string());
                } else {
                    live_dot.add_css_class("live");
                    live_time.set_text(&now.format(fmt).to_string());
                }
                live_snap
            } else {
                live_dot.add_css_class("live");
                live_time.set_text(&now.format(fmt).to_string());
                build_sample_market_snapshot(&syms)
            };
            populate_stock_rows(&rows, &syms, &snap, show_details, &render_style);
        }
        "ai-quota" => {
            if spec.size == "large" {
                card.set_spacing(3);
            }
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            header.add_css_class("ringo-stock-header");
            header.add_css_class("ringo-aiq-header");

            let title_str = if spec.size == "small" {
                "AI 利用枠"
            } else {
                "AI 残り利用枠"
            };
            let title = gtk::Label::new(Some(title_str));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            title.set_hexpand(true);
            header.append(&title);

            let live_btn = gtk::Button::new();
            live_btn.add_css_class("ringo-stock-live-btn");
            live_btn.set_has_frame(false);
            live_btn.set_valign(gtk::Align::Center);
            live_btn.set_can_focus(false);
            live_btn.set_can_target(false);

            let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            live_dot.add_css_class("ringo-stock-live-dot");
            live_dot.set_valign(gtk::Align::Center);
            let live_time = gtk::Label::new(Some("同期中…"));
            live_time.add_css_class("ringo-stock-live-time");
            live_box.append(&live_dot);
            live_box.append(&live_time);
            live_btn.set_child(Some(&live_box));
            header.append(&live_btn);
            card.append(&header);

            let rows = gtk::Box::new(
                gtk::Orientation::Vertical,
                if spec.size == "large" { 4 } else { 5 },
            );
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            card.append(&rows);

            let mut live_snap = crate::ai_quota::snapshot();
            let desired_agents = if spec.ai_agents.is_empty() {
                if live_snap.selected_agents.is_empty() {
                    crate::ai_quota::default_agents()
                } else {
                    live_snap.selected_agents.clone()
                }
            } else {
                crate::ai_quota::sanitize_agent_list(&spec.ai_agents)
            };
            let has_live = desired_agents
                .iter()
                .any(|id| live_snap.entries.contains_key(id));
            let fmt = if spec.size == "small" {
                "%H:%M"
            } else {
                "%H:%M:%S"
            };
            let snap = if has_live {
                live_snap.selected_agents = desired_agents;
                if live_snap.fetching {
                    live_dot.add_css_class("syncing");
                    let lbl = live_snap
                        .last_updated
                        .map(|t| t.format(fmt).to_string())
                        .unwrap_or_else(|| "同期中…".to_string());
                    live_time.set_text(&lbl);
                } else if live_snap.any_error && live_snap.last_updated.is_none() {
                    live_dot.add_css_class("offline");
                    live_time.set_text("エラー");
                } else if let Some(t) = live_snap.last_updated {
                    live_dot.add_css_class(if live_snap.any_error { "syncing" } else { "live" });
                    live_time.set_text(&t.format(fmt).to_string());
                } else {
                    live_dot.add_css_class("live");
                    live_time.set_text(&now.format(fmt).to_string());
                }
                live_snap
            } else {
                live_dot.add_css_class("live");
                live_time.set_text(&now.format(fmt).to_string());
                build_sample_ai_quota_snapshot(desired_agents)
            };
            populate_ai_quota_rows(&rows, &spec.size, &snap, &render_style);
        }
        "app-launcher" => {
            build_app_launcher_preview_content(
                card,
                lw,
                lh,
                spec.launcher_arrange_mode,
                render_style,
            );
        }
        "memory-graph" => {
            build_memory_graph_preview_content(
                card,
                lw,
                lh,
                spec.memory_graph_color_mode,
                render_style,
            );
        }
        "ipod" => {
            build_ipod_preview_content(card, &spec.size, spec.ipod_finish, render_style);
        }
        "screen-time" => {
            populate_screen_time_preview_card(card, &spec.size, render_style);
        }
        _ => {
            let title = gtk::Label::new(Some("ウィジェット"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            let icon = gtk::Image::from_icon_name("application-x-executable-symbolic");
            icon.set_pixel_size(36);
            icon.set_vexpand(true);
            card.append(&title);
            card.append(&icon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_KINDS: &[&str] = &[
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
    ];

    #[test]
    fn compute_preview_card_rect_fits_and_centers_all_sizes() {
        for (stage_w, stage_h) in [(340.0, 160.0), (220.0, 132.0), (160.0, 120.0)] {
            for (sz, custom) in [
                ("small", None),
                ("medium", None),
                ("large", None),
                ("full", None),
                ("custom", Some((756.0, 368.0))),
                ("custom", Some((120.0, 720.0))),
                ("custom", Some((900.0, 110.0))),
            ] {
                let mut spec = WidgetPreviewSpec::for_gallery("app-launcher");
                spec.size = sz.to_string();
                spec.custom_dims = custom;
                let (x, y, w, h) = compute_preview_card_rect(stage_w, stage_h, &spec);
                assert!(w >= 44.0 && h >= 44.0, "too small {w}x{h} for {sz}");
                assert!(x >= 0.0 && y >= 0.0, "negative origin {x},{y} for {sz}");
                assert!(
                    x + w <= stage_w + 0.5 && y + h <= stage_h + 0.5,
                    "overflows stage {stage_w}x{stage_h}: ({x},{y},{w},{h})"
                );
            }
        }
    }

    #[test]
    fn cairo_preview_renderers_draw_all_11_kinds_in_both_styles_and_modes() {
        for pixel_art in [false, true] {
            for mode in [AppearanceMode::Dark, AppearanceMode::Light] {
                let st = WidgetRenderStyle {
                    pixel_art,
                    mode,
                    accent_rgb: [0x35, 0x84, 0xe4],
                    tint: 0.61,
                    high_contrast: false,
                    enable_animations: false,
                };
                for kind in ALL_KINDS {
                    let mut surf =
                        cairo::ImageSurface::create(cairo::Format::ARgb32, 220, 132).unwrap();
                    {
                        let cr = cairo::Context::new(&surf).unwrap();
                        draw_preview_stage_backdrop(&cr, 220.0, 132.0, st);
                        let spec = WidgetPreviewSpec::for_gallery(kind);
                        let (cx, cy, cw, ch) = compute_preview_card_rect(220.0, 132.0, &spec);
                        cr.translate(cx, cy);
                        draw_preview_card_frame(&cr, cw, ch, kind, st);
                        match *kind {
                            "clock" => {
                                if pixel_art {
                                    draw_pixel_analog_clock_dial(&cr, 64.0, 64.0, st);
                                } else {
                                    draw_default_analog_clock_dial(&cr, 64.0, 64.0);
                                }
                            }
                            "weather" => draw_preview_weather_icon(&cr, 32.0, 32.0, st),
                            "photos" => draw_preview_photo_artwork(&cr, cw, ch, st),
                            "battery" => draw_preview_battery_bar(&cr, 84.0, 14.0, 80.0, true, st),
                            "stocks" => draw_preview_sparkline(
                                &cr,
                                52.0,
                                18.0,
                                &[10.0, 12.0, 11.5, 13.0],
                                true,
                                st,
                            ),
                            "ai-quota" => {
                                draw_preview_quota_bar(&cr, 84.0, 12.0, 72.0, false, st);
                                draw_pixel_agent_badge(&cr, 4.0, 4.0, 2.0, "codex", st);
                            }
                            "app-launcher" => {
                                draw_preview_launcher_icon(&cr, 24.0, 24.0, [0x0a, 0x84, 0xff], 1, st);
                            }
                            "memory-graph" => draw_preview_memory_graph(
                                &cr,
                                cw,
                                ch,
                                MemoryGraphColorMode::Source,
                                st,
                            ),
                            "ipod" => draw_preview_ipod(&cr, cw, ch, st),
                            "screen-time" => draw_preview_screen_time_bars(&cr, cw, ch, st),
                            _ => {}
                        }
                    }
                    surf.flush();
                    let data = surf.data().unwrap();
                    let non_zero = data.chunks_exact(4).any(|px| px[3] > 0);
                    assert!(
                        non_zero,
                        "preview surface blank for kind={kind}, pixel_art={pixel_art}, mode={mode:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn compute_preview_logical_size_and_gallery_context_match_desktop_presets() {
        let mut spec = WidgetPreviewSpec::for_gallery("clock");
        assert!(spec.is_gallery);
        assert_eq!(compute_preview_logical_size(&spec), (SMALL_W, CARD_H));

        spec.size = "medium".into();
        assert_eq!(compute_preview_logical_size(&spec), (MEDIUM_W, CARD_H));

        spec.size = "large".into();
        assert_eq!(compute_preview_logical_size(&spec), (MEDIUM_W, LARGE_H));

        spec.size = "full".into();
        assert_eq!(compute_preview_logical_size(&spec), (720.0, 360.0));

        spec.size = "custom".into();
        spec.kind = "memory-graph".into();
        spec.custom_dims = Some((90.0, 120.0));
        assert_eq!(
            compute_preview_logical_size(&spec),
            (MEMORY_GRAPH_MIN_W, MEMORY_GRAPH_MIN_H)
        );
        spec.kind = "app-launcher".into();
        spec.custom_dims = Some((80.0, 80.0));
        assert_eq!(
            compute_preview_logical_size(&spec),
            (LAUNCHER_MIN_W, LAUNCHER_MIN_H)
        );

        let ctx_spec = WidgetPreviewSpec::for_gallery_with_context(
            "weather",
            &["Europe/Paris".into()],
            &["AAPL".into()],
            &["codex".into()],
            "横浜",
            &[ReminderEntry {
                text: "牛乳を買う".into(),
                done: false,
            }],
            Path::new("/home/takeshi/Pictures"),
        );
        assert!(ctx_spec.is_gallery);
        assert_eq!(ctx_spec.weather_city, "横浜");
        assert_eq!(
            ctx_spec.photos_dir.as_deref(),
            Some(Path::new("/home/takeshi/Pictures"))
        );
        assert_eq!(ctx_spec.reminder_items, vec![("牛乳を買う".into(), false)]);
    }
}
