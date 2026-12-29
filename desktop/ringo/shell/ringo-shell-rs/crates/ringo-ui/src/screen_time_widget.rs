//! Real-time graphical Screen Time desktop widget (`kind = "screen-time"`).
//!
//! Renders today's per-app usage donut chart, 24-hour stacked bar chart, and
//! live-ticking ranked app bars across `small` (168×168), `medium` (352×168),
//! and `large` (352×352) sizes in both Liquid Glass and 16-bit Pixel Art styles.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, Local, Timelike};
use gtk::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_common::screen_time::{
    date_key_from_ymd, format_duration_compact_ja, format_duration_ja, format_duration_live_ja,
    AppUsageEntry, ScreenTimeStore, StackedBarSlot,
};
use ringo_ipc::AppearanceMode;

use crate::pixel_widgets::{self, WidgetRenderStyle};
use crate::{app_resolver, screen_time, sysinfo};

const ACTIVE_FRESH_SECS: i64 = 15;

#[derive(Debug, Clone)]
pub(crate) struct ScreenTimeWidgetData {
    pub total_secs: u64,
    pub active_app_id: Option<String>,
    pub active_display_name: Option<String>,
    pub active_session_secs: u64,
    pub ranked_apps: Vec<AppUsageEntry>,
    pub hourly_slots: Vec<StackedBarSlot>,
    pub donut: Vec<(String, [u8; 3], u64)>,
    pub current_hour: usize,
}

impl Default for ScreenTimeWidgetData {
    fn default() -> Self {
        Self {
            total_secs: 0,
            active_app_id: None,
            active_display_name: None,
            active_session_secs: 0,
            ranked_apps: Vec::new(),
            hourly_slots: Vec::new(),
            donut: Vec::new(),
            current_hour: 0,
        }
    }
}

pub(crate) fn compute_widget_data(store: &ScreenTimeStore) -> ScreenTimeWidgetData {
    let now = Local::now();
    let today_key = date_key_from_ymd(now.year(), now.month(), now.day());
    let current_hour = now.hour().min(23) as usize;
    let now_unix = now.timestamp();

    let ranked_apps = store.ranked_apps_for_dates(&[today_key.clone()]);
    let total_secs: u64 = ranked_apps.iter().map(|a| a.seconds).sum();
    let hourly_slots = store.hourly_stacked_slots(&today_key, &ranked_apps, 5);
    let donut = ScreenTimeStore::donut_segments(&ranked_apps, 5);

    let live_act = store
        .active
        .as_ref()
        .filter(|a| (now_unix - a.updated_at_unix).abs() <= ACTIVE_FRESH_SECS);
    let (active_app_id, active_display_name, active_session_secs) = match live_act {
        Some(a) => (
            Some(a.app_id.clone()),
            Some(a.display_name.clone()),
            a.session_secs,
        ),
        None => (None, None, 0),
    };

    ScreenTimeWidgetData {
        total_secs,
        active_app_id,
        active_display_name,
        active_session_secs,
        ranked_apps,
        hourly_slots,
        donut,
        current_hour,
    }
}

/// Opens System Settings directly to the Applications (Screen Time) tab.
pub(crate) fn open_screen_time_settings() {
    sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "applications"]);
}

pub(crate) fn draw_donut_chart(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    data: &ScreenTimeWidgetData,
    style: WidgetRenderStyle,
) {
    if w <= 8.0 || h <= 8.0 {
        return;
    }
    let cx = w * 0.5;
    let cy = h * 0.5;
    let is_light = style.mode == AppearanceMode::Light;
    let total: u64 = data.donut.iter().map(|(_, _, s)| *s).sum();

    if style.pixel_art {
        let [ink, _, _, _, paper] = icons8_accent_palette(style.accent_rgb);
        let p = pixel_widgets::PIXEL_STEP;
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);

        let outer_r = (w.min(h) * 0.5 - 2.0).max(10.0);
        let inner_r = (outer_r - 8.0).max(4.0);
        let track_c = if is_light { ink } else { paper };
        let steps = ((outer_r * 2.0 * PI) / p).ceil().max(24.0) as usize;

        for i in 0..steps {
            let a = (i as f64 / steps as f64) * 2.0 * PI - 0.5 * PI;
            let mid_r = (outer_r + inner_r) * 0.5;
            for dr in [-2.0_f64, 0.0, 2.0] {
                let r = (mid_r + dr).clamp(inner_r, outer_r);
                let px = ((cx + r * a.cos()) / p).round() * p;
                let py = ((cy + r * a.sin()) / p).round() * p;
                cr.set_source_rgba(
                    f64::from(track_c[0]) / 255.0,
                    f64::from(track_c[1]) / 255.0,
                    f64::from(track_c[2]) / 255.0,
                    0.18,
                );
                cr.rectangle(px - 1.0, py - 1.0, p, p);
                let _ = cr.fill();
            }
        }

        if total > 0 {
            let mut cursor = 0usize;
            for (idx, (_, rgb, secs)) in data.donut.iter().enumerate() {
                let frac = *secs as f64 / total as f64;
                let seg_steps = if idx + 1 == data.donut.len() {
                    steps.saturating_sub(cursor)
                } else {
                    ((frac * steps as f64).round() as usize).max(1)
                };
                let end = (cursor + seg_steps).min(steps);
                cr.set_source_rgb(
                    f64::from(rgb[0]) / 255.0,
                    f64::from(rgb[1]) / 255.0,
                    f64::from(rgb[2]) / 255.0,
                );
                for i in cursor..end {
                    let a = (i as f64 / steps as f64) * 2.0 * PI - 0.5 * PI;
                    let mid_r = (outer_r + inner_r) * 0.5;
                    for dr in [-2.0_f64, 0.0, 2.0] {
                        let r = (mid_r + dr).clamp(inner_r, outer_r);
                        let px = ((cx + r * a.cos()) / p).round() * p;
                        let py = ((cy + r * a.sin()) / p).round() * p;
                        cr.rectangle(px - 1.0, py - 1.0, p, p);
                    }
                }
                let _ = cr.fill();
                cursor = end;
            }
        }

        let _ = cr.restore();
        return;
    }

    let stroke_w = if w >= 54.0 { 7.5 } else { 6.0 };
    let radius = (w.min(h) * 0.5 - stroke_w * 0.5 - 2.0).max(8.0);
    cr.set_line_width(stroke_w);
    cr.set_line_cap(cairo::LineCap::Butt);
    if is_light {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.09);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
    }
    cr.arc(cx, cy, radius, 0.0, 2.0 * PI);
    let _ = cr.stroke();

    if total > 0 {
        let gap = if data.donut.len() > 1 { 0.04 } else { 0.0 };
        let mut angle = -0.5 * PI;
        for (_, rgb, secs) in &data.donut {
            let full = (*secs as f64 / total as f64) * 2.0 * PI;
            let draw = (full - gap).max(0.03);
            cr.set_source_rgba(
                f64::from(rgb[0]) / 255.0,
                f64::from(rgb[1]) / 255.0,
                f64::from(rgb[2]) / 255.0,
                0.96,
            );
            cr.arc(cx, cy, radius, angle, angle + draw);
            let _ = cr.stroke();
            angle += full;
        }
    }
}

pub(crate) fn draw_hourly_stacked_bars(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    data: &ScreenTimeWidgetData,
    style: WidgetRenderStyle,
    show_axis_labels: bool,
) {
    if w < 40.0 || h < 20.0 {
        return;
    }
    let is_light = style.mode == AppearanceMode::Light;
    let bottom_pad = if show_axis_labels { 14.0 } else { 2.0 };
    let top_pad = 3.0;
    let plot_h = (h - top_pad - bottom_pad).max(6.0);
    let y_bot = top_pad + plot_h;
    let count = data.hourly_slots.len().max(1);
    let slot_w = w / count as f64;
    let max_secs = data
        .hourly_slots
        .iter()
        .map(|s| s.total_secs)
        .max()
        .unwrap_or(0)
        .max(60);

    if style.pixel_art {
        let [ink, _, _, _, paper] = icons8_accent_palette(style.accent_rgb);
        let p = pixel_widgets::PIXEL_STEP;
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);

        let base_c = if is_light { ink } else { paper };
        cr.set_source_rgba(
            f64::from(base_c[0]) / 255.0,
            f64::from(base_c[1]) / 255.0,
            f64::from(base_c[2]) / 255.0,
            0.22,
        );
        let by = (y_bot / p).floor() * p;
        cr.rectangle(0.0, by, w, p);
        let _ = cr.fill();

        let bar_w = ((slot_w - 2.0).max(p) / p).floor().max(1.0) * p;
        for (idx, slot) in data.hourly_slots.iter().enumerate() {
            let bx = ((idx as f64 * slot_w + (slot_w - bar_w) * 0.5) / p).round() * p;
            if idx == data.current_hour {
                cr.set_source_rgba(
                    f64::from(base_c[0]) / 255.0,
                    f64::from(base_c[1]) / 255.0,
                    f64::from(base_c[2]) / 255.0,
                    0.10,
                );
                cr.rectangle(bx, top_pad, bar_w, (by - top_pad).max(0.0));
                let _ = cr.fill();
            }
            if slot.total_secs == 0 {
                continue;
            }
            let total_h = ((((slot.total_secs as f64 / max_secs as f64) * (by - top_pad)) / p)
                .round()
                * p)
                .clamp(p, (by - top_pad).max(p));
            let y_top = by - total_h;
            let mut cur_y = by;
            for (sidx, (_, rgb, seg_secs)) in slot.segments.iter().enumerate() {
                if *seg_secs == 0 {
                    continue;
                }
                let seg_h = if sidx + 1 == slot.segments.len() {
                    (cur_y - y_top).max(0.0)
                } else {
                    (((*seg_secs as f64 / slot.total_secs as f64) * total_h) / p)
                        .round()
                        .max(1.0)
                        * p
                };
                let ny = (cur_y - seg_h).max(y_top);
                cr.set_source_rgb(
                    f64::from(rgb[0]) / 255.0,
                    f64::from(rgb[1]) / 255.0,
                    f64::from(rgb[2]) / 255.0,
                );
                cr.rectangle(bx, ny, bar_w, (cur_y - ny).max(0.0));
                let _ = cr.fill();
                cur_y = ny;
            }
        }
        let _ = cr.restore();
    } else {
        // Baseline + middle subtle guide
        if is_light {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.10);
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
        }
        cr.set_line_width(1.0);
        cr.move_to(0.0, y_bot);
        cr.line_to(w, y_bot);
        let _ = cr.stroke();

        let gap = (slot_w * 0.28).clamp(1.2, 4.0);
        let bar_w = (slot_w - gap).max(2.0);
        for (idx, slot) in data.hourly_slots.iter().enumerate() {
            let bx = idx as f64 * slot_w + (slot_w - bar_w) * 0.5;
            if idx == data.current_hour {
                if is_light {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.06);
                } else {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
                }
                cr.rectangle(idx as f64 * slot_w + 0.5, top_pad, (slot_w - 1.0).max(1.0), plot_h);
                let _ = cr.fill();
            }
            if slot.total_secs == 0 || slot.segments.is_empty() {
                continue;
            }
            let total_h = ((slot.total_secs as f64 / max_secs as f64) * plot_h).clamp(2.0, plot_h);
            let y_top = y_bot - total_h;
            let r = (bar_w * 0.35).min(2.5).min(total_h * 0.5);
            let _ = cr.save();
            cr.new_sub_path();
            cr.move_to(bx, y_bot);
            cr.line_to(bx, y_top + r);
            cr.arc(bx + r, y_top + r, r, PI, 1.5 * PI);
            cr.line_to(bx + bar_w - r, y_top);
            cr.arc(bx + bar_w - r, y_top + r, r, 1.5 * PI, 2.0 * PI);
            cr.line_to(bx + bar_w, y_bot);
            cr.close_path();
            cr.clip();

            let mut cur_y = y_bot;
            for (sidx, (_, rgb, seg_secs)) in slot.segments.iter().enumerate() {
                if *seg_secs == 0 {
                    continue;
                }
                let seg_h = if sidx + 1 == slot.segments.len() {
                    (cur_y - y_top).max(0.0)
                } else {
                    ((*seg_secs as f64 / slot.total_secs as f64) * total_h).max(1.0)
                };
                let ny = (cur_y - seg_h).max(y_top);
                cr.set_source_rgba(
                    f64::from(rgb[0]) / 255.0,
                    f64::from(rgb[1]) / 255.0,
                    f64::from(rgb[2]) / 255.0,
                    0.95,
                );
                cr.rectangle(bx, ny, bar_w, (cur_y - ny).max(0.0));
                let _ = cr.fill();
                cur_y = ny;
            }
            let _ = cr.restore();
        }
    }

    if show_axis_labels {
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(8.5);
        if is_light {
            cr.set_source_rgba(0.18, 0.20, 0.24, 0.70);
        } else {
            cr.set_source_rgba(0.92, 0.93, 0.96, 0.65);
        }
        for &(hour, lbl) in &[(0usize, "0時"), (6, "6時"), (12, "12時"), (18, "18時"), (23, "24時")]
        {
            if let Ok(ext) = cr.text_extents(lbl) {
                let raw_x = if hour == 23 {
                    w - ext.width()
                } else {
                    hour as f64 * slot_w
                };
                let tx = raw_x.clamp(0.0, (w - ext.width()).max(0.0));
                cr.move_to(tx, h - 2.0);
                let _ = cr.show_text(lbl);
            }
        }
    }
}

pub(crate) fn draw_app_progress_bar(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    frac: f64,
    rgb: [u8; 3],
    style: WidgetRenderStyle,
) {
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let f = frac.clamp(0.0, 1.0);
    let is_light = style.mode == AppearanceMode::Light;

    if style.pixel_art {
        let [ink, _, _, _, paper] = icons8_accent_palette(style.accent_rgb);
        let p = pixel_widgets::PIXEL_STEP;
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        let track_c = if is_light { ink } else { paper };
        cr.set_source_rgba(
            f64::from(track_c[0]) / 255.0,
            f64::from(track_c[1]) / 255.0,
            f64::from(track_c[2]) / 255.0,
            0.18,
        );
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();

        if f > 0.0 {
            let fw = (((w * f) / p).round() * p).clamp(p, w);
            cr.set_source_rgb(
                f64::from(rgb[0]) / 255.0,
                f64::from(rgb[1]) / 255.0,
                f64::from(rgb[2]) / 255.0,
            );
            cr.rectangle(0.0, 0.0, fw, h);
            let _ = cr.fill();
        }
        let _ = cr.restore();
        return;
    }

    let r = (h * 0.5).min(w * 0.5);
    if is_light {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.09);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
    }
    cr.new_sub_path();
    cr.arc(r, r, r, 0.5 * PI, 1.5 * PI);
    cr.line_to(w - r, 0.0);
    cr.arc(w - r, r, r, 1.5 * PI, 0.5 * PI);
    cr.close_path();
    let _ = cr.fill();

    if f > 0.0 {
        let fw = (w * f).max(h.min(w));
        let fr = (h * 0.5).min(fw * 0.5);
        cr.set_source_rgba(
            f64::from(rgb[0]) / 255.0,
            f64::from(rgb[1]) / 255.0,
            f64::from(rgb[2]) / 255.0,
            0.95,
        );
        cr.new_sub_path();
        cr.arc(fr, fr, fr, 0.5 * PI, 1.5 * PI);
        cr.line_to(fw - fr, 0.0);
        cr.arc(fw - fr, fr, fr, 1.5 * PI, 0.5 * PI);
        cr.close_path();
        let _ = cr.fill();
    }
}

pub(crate) fn draw_color_dot(cr: &cairo::Context, w: f64, h: f64, rgb: [u8; 3], pixel_art: bool) {
    cr.set_source_rgb(
        f64::from(rgb[0]) / 255.0,
        f64::from(rgb[1]) / 255.0,
        f64::from(rgb[2]) / 255.0,
    );
    if pixel_art {
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();
        let _ = cr.restore();
    } else {
        cr.arc(w * 0.5, h * 0.5, w.min(h) * 0.5, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }
}

#[derive(Clone)]
struct WidgetAppRowHandle {
    time_lbl: gtk::Label,
    bar_frac: Rc<Cell<f64>>,
    bar_area: Option<gtk::DrawingArea>,
}

fn rebuild_widget_app_rows(
    container: &gtk::Box,
    cache: &RefCell<Vec<WidgetAppRowHandle>>,
    last_sig: &RefCell<Option<(bool, Vec<(String, String, bool, [u8; 3])>)>>,
    data: &ScreenTimeWidgetData,
    size: &str,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    force_bar_redraw: bool,
) {
    let max_rows = match size {
        "large" => 5,
        "medium" => 3,
        _ => 2,
    };
    let is_pixel = render_style.get().pixel_art;
    let visible: Vec<&AppUsageEntry> = data.ranked_apps.iter().take(max_rows).collect();
    let sig_entries: Vec<(String, String, bool, [u8; 3])> = visible
        .iter()
        .map(|a| (a.app_id.clone(), a.display_name.clone(), a.is_active, a.color_rgb))
        .collect();
    let sig = (is_pixel, sig_entries);
    let max_secs = data.ranked_apps.iter().map(|a| a.seconds).max().unwrap_or(0);

    let format_row_time = |app: &AppUsageEntry| -> String {
        match size {
            "large" => {
                let dur = if app.is_active {
                    format_duration_live_ja(app.seconds)
                } else {
                    format_duration_ja(app.seconds)
                };
                let pct = (app.share * 100.0).clamp(0.0, 100.0);
                format!("{dur} · {pct:.0}%")
            }
            "medium" => {
                if app.is_active {
                    format_duration_live_ja(app.seconds)
                } else {
                    format_duration_compact_ja(app.seconds)
                }
            }
            _ => format_duration_compact_ja(app.seconds),
        }
    };

    if last_sig.borrow().as_ref() == Some(&sig) && !visible.is_empty() {
        let guard = cache.borrow();
        if guard.len() == visible.len() {
            for (h, app) in guard.iter().zip(visible.iter()) {
                let row_txt = format_row_time(app);
                if h.time_lbl.text().as_str() != row_txt {
                    h.time_lbl.set_text(&row_txt);
                }
                let frac = if max_secs > 0 {
                    (app.seconds as f64 / max_secs as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if (h.bar_frac.get() - frac).abs() > 1e-4 {
                    h.bar_frac.set(frac);
                    if let Some(ref ba) = h.bar_area {
                        ba.queue_draw();
                    }
                } else if force_bar_redraw {
                    if let Some(ref ba) = h.bar_area {
                        ba.queue_draw();
                    }
                }
            }
            return;
        }
    }

    *last_sig.borrow_mut() = Some(sig);
    cache.borrow_mut().clear();
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }

    if visible.is_empty() {
        let msg = if size == "small" {
            "操作で自動計測"
        } else {
            "アプリ操作でリアルタイム計測します"
        };
        let empty = gtk::Label::new(Some(msg));
        empty.add_css_class("ringo-widget-caption");
        empty.add_css_class("ringo-st-empty");
        empty.set_xalign(0.0);
        empty.set_ellipsize(pango::EllipsizeMode::End);
        empty.set_max_width_chars(if size == "small" { 14 } else { 24 });
        container.append(&empty);
        return;
    }

    for app in visible {
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(6);
        dot.set_content_height(6);
        dot.set_valign(gtk::Align::Center);
        let dot_rgb = app.color_rgb;
        let rs_dot = Rc::clone(render_style);
        dot.set_draw_func(move |_, cr, w, h| {
            draw_color_dot(cr, w as f64, h as f64, dot_rgb, rs_dot.get().pixel_art);
        });

        let name_lbl = gtk::Label::new(Some(&app.display_name));
        name_lbl.add_css_class("ringo-st-app-name");
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        name_lbl.set_max_width_chars(match size {
            "small" => 7,
            "medium" => 9,
            _ => 14,
        });

        let time_lbl = gtk::Label::new(Some(&format_row_time(app)));
        time_lbl.add_css_class("ringo-st-app-time");
        if app.is_active {
            time_lbl.add_css_class("is-active");
        }
        time_lbl.set_xalign(1.0);
        time_lbl.set_ellipsize(pango::EllipsizeMode::End);

        let bar_frac = Rc::new(Cell::new(if max_secs > 0 {
            (app.seconds as f64 / max_secs as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }));

        if size == "small" {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.add_css_class("ringo-st-app-row");
            row.append(&dot);
            row.append(&name_lbl);
            row.append(&time_lbl);
            container.append(&row);
            cache.borrow_mut().push(WidgetAppRowHandle {
                time_lbl,
                bar_frac,
                bar_area: None,
            });
        } else {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
            row.add_css_class("ringo-st-app-row");

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let icon_px = if size == "large" { 15 } else { 13 };
            let icon_img = app_resolver::build_desktop_icon_image(&app.app_id, icon_px);
            icon_img.set_valign(gtk::Align::Center);
            top.append(&icon_img);
            top.append(&dot);
            top.append(&name_lbl);
            top.append(&time_lbl);

            let bar_area = gtk::DrawingArea::new();
            bar_area.set_content_height(if size == "large" { 5 } else { 4 });
            bar_area.set_hexpand(true);
            let bar_rgb = app.color_rgb;
            let frac_draw = Rc::clone(&bar_frac);
            let rs_bar = Rc::clone(render_style);
            bar_area.set_draw_func(move |_, cr, w, h| {
                draw_app_progress_bar(
                    cr,
                    w as f64,
                    h as f64,
                    frac_draw.get(),
                    bar_rgb,
                    rs_bar.get(),
                );
            });

            row.append(&top);
            row.append(&bar_area);
            container.append(&row);
            cache.borrow_mut().push(WidgetAppRowHandle {
                time_lbl,
                bar_frac,
                bar_area: Some(bar_area),
            });
        }
    }
}

fn sample_screen_time_data() -> ScreenTimeWidgetData {
    let palette = ringo_common::screen_time::PALETTE_RGB;
    let total_secs = 3 * 3600 + 24 * 60;
    let ranked_apps = vec![
        AppUsageEntry {
            app_id: "firefox".to_string(),
            display_name: "Firefox".to_string(),
            icon: None,
            seconds: 2 * 3600 + 10 * 60,
            share: 0.637,
            activations: 12,
            is_active: true,
            color_rgb: palette[0],
        },
        AppUsageEntry {
            app_id: "org.ringo.Terminal".to_string(),
            display_name: "Terminal".to_string(),
            icon: None,
            seconds: 54 * 60,
            share: 0.265,
            activations: 7,
            is_active: false,
            color_rgb: palette[1],
        },
        AppUsageEntry {
            app_id: "code".to_string(),
            display_name: "Editor".to_string(),
            icon: None,
            seconds: 20 * 60,
            share: 0.098,
            activations: 4,
            is_active: false,
            color_rgb: palette[2],
        },
    ];
    let current_hour = Local::now().hour().min(23) as usize;
    let hourly_slots: Vec<StackedBarSlot> = (0..24usize)
        .map(|h| {
            if h < 8 || h > current_hour.max(12) {
                StackedBarSlot {
                    label: format!("{h}"),
                    date_key: None,
                    total_secs: 0,
                    segments: Vec::new(),
                }
            } else {
                let s0 = ((h * 317 + 420) % 1800) as u64 + 300;
                let s1 = ((h * 193 + 180) % 1200) as u64 + 120;
                let s2 = ((h * 97 + 60) % 600) as u64;
                StackedBarSlot {
                    label: format!("{h}"),
                    date_key: None,
                    total_secs: s0 + s1 + s2,
                    segments: vec![
                        ("firefox".to_string(), palette[0], s0),
                        ("org.ringo.Terminal".to_string(), palette[1], s1),
                        ("code".to_string(), palette[2], s2),
                    ],
                }
            }
        })
        .collect();
    let donut = ScreenTimeStore::donut_segments(&ranked_apps, 5);
    ScreenTimeWidgetData {
        total_secs,
        active_app_id: Some("firefox".to_string()),
        active_display_name: Some("Firefox".to_string()),
        active_session_secs: 18 * 60 + 42,
        ranked_apps,
        hourly_slots,
        donut,
        current_hour,
    }
}

/// Populates a static, timer-free `screen-time` preview card matching real `small` / `medium` / `large` layouts.
pub(crate) fn populate_screen_time_preview_card(
    card: &gtk::Box,
    size: &str,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-screen-time");
    card.add_css_class(match size {
        "large" => "st-large",
        "medium" => "st-medium",
        _ => "st-small",
    });
    card.set_spacing(if size == "large" { 6 } else { 4 });

    let live = compute_widget_data(&screen_time::snapshot());
    let data = if live.total_secs > 0 && !live.ranked_apps.is_empty() {
        live
    } else {
        sample_screen_time_data()
    };
    let data_rc = Rc::new(RefCell::new(data));

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    header.add_css_class("ringo-st-header");

    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-st-live-dot");
    live_dot.add_css_class(if data_rc.borrow().active_app_id.is_some() {
        "active"
    } else {
        "idle"
    });
    live_dot.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(Some(if size == "small" {
        "スクリーン"
    } else {
        "スクリーンタイム"
    }));
    title.add_css_class("ringo-widget-title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let open_btn = gtk::Button::with_label(if size == "small" { "↗" } else { "詳細 ↗" });
    open_btn.add_css_class("ringo-st-open-btn");
    open_btn.set_has_frame(false);
    open_btn.set_valign(gtk::Align::Center);

    header.append(&live_dot);
    header.append(&title);
    header.append(&open_btn);
    card.append(&header);

    let total_lbl = gtk::Label::new(None);
    total_lbl.set_xalign(0.0);
    total_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let active_lbl = gtk::Label::new(None);
    active_lbl.add_css_class("ringo-st-active-lbl");
    active_lbl.set_xalign(0.0);
    active_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let rows_box = gtk::Box::new(gtk::Orientation::Vertical, if size == "large" { 4 } else { 3 });

    match size {
        "small" => {
            total_lbl.add_css_class("ringo-st-total-sm");
            total_lbl.set_max_width_chars(9);
            active_lbl.set_max_width_chars(9);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            hero.set_vexpand(true);
            hero.set_valign(gtk::Align::Center);

            let da = gtk::DrawingArea::new();
            da.set_content_width(50);
            da.set_content_height(50);
            da.set_valign(gtk::Align::Center);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            da.set_draw_func(move |_, cr, w, h| {
                draw_donut_chart(cr, w as f64, h as f64, &d_ref.borrow(), rs_ref.get());
            });

            let right = gtk::Box::new(gtk::Orientation::Vertical, 1);
            right.set_valign(gtk::Align::Center);
            right.set_hexpand(true);
            let cap = gtk::Label::new(Some("今日の合計"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            cap.set_ellipsize(pango::EllipsizeMode::End);
            right.append(&cap);
            right.append(&total_lbl);
            right.append(&active_lbl);

            hero.append(&da);
            hero.append(&right);
            card.append(&hero);
            card.append(&rows_box);
        }
        "medium" => {
            total_lbl.add_css_class("ringo-st-total-med");
            total_lbl.set_max_width_chars(11);
            active_lbl.set_max_width_chars(15);

            let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            body.set_vexpand(true);

            let left = gtk::Box::new(gtk::Orientation::Vertical, 3);
            left.set_size_request(124, -1);
            left.set_valign(gtk::Align::Center);

            let ch = gtk::DrawingArea::new();
            ch.set_content_width(120);
            ch.set_content_height(42);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            ch.set_draw_func(move |_, cr, w, h| {
                draw_hourly_stacked_bars(
                    cr,
                    w as f64,
                    h as f64,
                    &d_ref.borrow(),
                    rs_ref.get(),
                    false,
                );
            });

            left.append(&total_lbl);
            left.append(&ch);
            left.append(&active_lbl);

            rows_box.set_hexpand(true);
            rows_box.set_valign(gtk::Align::Center);

            body.append(&left);
            body.append(&rows_box);
            card.append(&body);
        }
        _ => {
            total_lbl.add_css_class("ringo-st-total-lg");
            total_lbl.set_max_width_chars(14);
            active_lbl.set_max_width_chars(24);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let hero_left = gtk::Box::new(gtk::Orientation::Vertical, 1);
            hero_left.set_hexpand(true);
            hero_left.set_valign(gtk::Align::Center);
            let cap = gtk::Label::new(Some("今日のスクリーンタイム"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            hero_left.append(&cap);
            hero_left.append(&total_lbl);
            hero_left.append(&active_lbl);

            let da = gtk::DrawingArea::new();
            da.set_content_width(54);
            da.set_content_height(54);
            da.set_valign(gtk::Align::Center);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            da.set_draw_func(move |_, cr, w, h| {
                draw_donut_chart(cr, w as f64, h as f64, &d_ref.borrow(), rs_ref.get());
            });
            hero.append(&hero_left);
            hero.append(&da);
            card.append(&hero);

            let ch = gtk::DrawingArea::new();
            ch.set_content_width(290);
            ch.set_content_height(68);
            ch.set_hexpand(true);
            let d_ref_c = Rc::clone(&data_rc);
            let rs_ref_c = Rc::clone(&render_style);
            ch.set_draw_func(move |_, cr, w, h| {
                draw_hourly_stacked_bars(
                    cr,
                    w as f64,
                    h as f64,
                    &d_ref_c.borrow(),
                    rs_ref_c.get(),
                    true,
                );
            });
            card.append(&ch);

            rows_box.set_vexpand(true);
            rows_box.set_valign(gtk::Align::Start);
            card.append(&rows_box);
        }
    }

    let d_snap = data_rc.borrow();
    let total_txt = if size == "small" {
        format_duration_ja(d_snap.total_secs)
    } else {
        format_duration_live_ja(d_snap.total_secs)
    };
    total_lbl.set_text(&total_txt);

    let act_txt = match d_snap.active_display_name.as_deref() {
        Some(name) if size == "large" => format!(
            "計測中: {name} ({})",
            format_duration_live_ja(d_snap.active_session_secs)
        ),
        Some(name) if size == "medium" => format!("計測中: {name}"),
        Some(_) => "計測中".to_string(),
        None => "待機中".to_string(),
    };
    active_lbl.set_text(&act_txt);

    let rows_cache = RefCell::new(Vec::new());
    let last_sig = RefCell::new(None);
    rebuild_widget_app_rows(
        &rows_box,
        &rows_cache,
        &last_sig,
        &d_snap,
        size,
        &render_style,
        false,
    );
}

/// Populates a `screen-time` desktop widget card (`small`, `medium`, or `large`).
pub fn populate_screen_time_widget_card(
    card: &gtk::Box,
    size: &str,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-screen-time");
    card.add_css_class(match size {
        "large" => "st-large",
        "medium" => "st-medium",
        _ => "st-small",
    });
    if size == "large" {
        card.set_spacing(6);
    } else {
        card.set_spacing(4);
    }

    let data_rc = Rc::new(RefCell::new(compute_widget_data(&screen_time::snapshot())));

    // Header
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    header.add_css_class("ringo-st-header");

    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-st-live-dot");
    live_dot.set_valign(gtk::Align::Center);

    let title_str = if size == "small" {
        "スクリーン"
    } else {
        "スクリーンタイム"
    };
    let title = gtk::Label::new(Some(title_str));
    title.add_css_class("ringo-widget-title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let open_btn = gtk::Button::with_label(if size == "small" { "↗" } else { "詳細 ↗" });
    open_btn.add_css_class("ringo-st-open-btn");
    open_btn.set_has_frame(false);
    open_btn.set_valign(gtk::Align::Center);
    open_btn.set_cursor_from_name(Some("pointer"));
    open_btn.set_tooltip_text(Some("システム設定 → アプリケーションを開く"));
    open_btn.connect_clicked(|_| {
        open_screen_time_settings();
    });

    header.append(&live_dot);
    header.append(&title);
    header.append(&open_btn);
    card.append(&header);

    // Body widgets per size
    let total_lbl = gtk::Label::new(None);
    total_lbl.set_xalign(0.0);
    total_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let active_lbl = gtk::Label::new(None);
    active_lbl.add_css_class("ringo-st-active-lbl");
    active_lbl.set_xalign(0.0);
    active_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let mut donut_area: Option<gtk::DrawingArea> = None;
    let mut chart_area: Option<gtk::DrawingArea> = None;
    let rows_box = gtk::Box::new(gtk::Orientation::Vertical, if size == "large" { 4 } else { 3 });

    match size {
        "small" => {
            total_lbl.add_css_class("ringo-st-total-sm");
            total_lbl.set_max_width_chars(9);
            active_lbl.set_max_width_chars(9);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            hero.set_vexpand(true);
            hero.set_valign(gtk::Align::Center);

            let da = gtk::DrawingArea::new();
            da.set_content_width(50);
            da.set_content_height(50);
            da.set_valign(gtk::Align::Center);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            da.set_draw_func(move |_, cr, w, h| {
                draw_donut_chart(cr, w as f64, h as f64, &d_ref.borrow(), rs_ref.get());
            });

            let right = gtk::Box::new(gtk::Orientation::Vertical, 1);
            right.set_valign(gtk::Align::Center);
            right.set_hexpand(true);
            let cap = gtk::Label::new(Some("今日の合計"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            cap.set_ellipsize(pango::EllipsizeMode::End);
            right.append(&cap);
            right.append(&total_lbl);
            right.append(&active_lbl);

            hero.append(&da);
            hero.append(&right);
            card.append(&hero);
            card.append(&rows_box);
            donut_area = Some(da);
        }
        "medium" => {
            total_lbl.add_css_class("ringo-st-total-med");
            total_lbl.set_max_width_chars(11);
            active_lbl.set_max_width_chars(15);

            let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            body.set_vexpand(true);

            let left = gtk::Box::new(gtk::Orientation::Vertical, 3);
            left.set_size_request(124, -1);
            left.set_valign(gtk::Align::Center);

            let ch = gtk::DrawingArea::new();
            ch.set_content_width(120);
            ch.set_content_height(42);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            ch.set_draw_func(move |_, cr, w, h| {
                draw_hourly_stacked_bars(
                    cr,
                    w as f64,
                    h as f64,
                    &d_ref.borrow(),
                    rs_ref.get(),
                    false,
                );
            });

            left.append(&total_lbl);
            left.append(&ch);
            left.append(&active_lbl);

            rows_box.set_hexpand(true);
            rows_box.set_valign(gtk::Align::Center);

            body.append(&left);
            body.append(&rows_box);
            card.append(&body);
            chart_area = Some(ch);
        }
        _ => {
            total_lbl.add_css_class("ringo-st-total-lg");
            total_lbl.set_max_width_chars(14);
            active_lbl.set_max_width_chars(24);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let hero_left = gtk::Box::new(gtk::Orientation::Vertical, 1);
            hero_left.set_hexpand(true);
            hero_left.set_valign(gtk::Align::Center);
            let cap = gtk::Label::new(Some("今日のスクリーンタイム"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            hero_left.append(&cap);
            hero_left.append(&total_lbl);
            hero_left.append(&active_lbl);

            let da = gtk::DrawingArea::new();
            da.set_content_width(54);
            da.set_content_height(54);
            da.set_valign(gtk::Align::Center);
            let d_ref = Rc::clone(&data_rc);
            let rs_ref = Rc::clone(&render_style);
            da.set_draw_func(move |_, cr, w, h| {
                draw_donut_chart(cr, w as f64, h as f64, &d_ref.borrow(), rs_ref.get());
            });
            hero.append(&hero_left);
            hero.append(&da);
            card.append(&hero);

            let ch = gtk::DrawingArea::new();
            ch.set_content_width(290);
            ch.set_content_height(68);
            ch.set_hexpand(true);
            let d_ref_c = Rc::clone(&data_rc);
            let rs_ref_c = Rc::clone(&render_style);
            ch.set_draw_func(move |_, cr, w, h| {
                draw_hourly_stacked_bars(
                    cr,
                    w as f64,
                    h as f64,
                    &d_ref_c.borrow(),
                    rs_ref_c.get(),
                    true,
                );
            });
            card.append(&ch);

            rows_box.set_vexpand(true);
            rows_box.set_valign(gtk::Align::Start);
            card.append(&rows_box);

            donut_area = Some(da);
            chart_area = Some(ch);
        }
    }

    let rows_cache: Rc<RefCell<Vec<WidgetAppRowHandle>>> = Rc::new(RefCell::new(Vec::new()));
    let last_sig: Rc<RefCell<Option<(bool, Vec<(String, String, bool, [u8; 3])>)>>> =
        Rc::new(RefCell::new(None));

    let last_chart_draw: Rc<Cell<Option<std::time::Instant>>> = Rc::new(Cell::new(None));
    let last_chart_style: Rc<Cell<WidgetRenderStyle>> = Rc::new(Cell::new(render_style.get()));

    let apply_snapshot = {
        let data_c = Rc::clone(&data_rc);
        let dot_c = live_dot.clone();
        let total_c = total_lbl.clone();
        let act_c = active_lbl.clone();
        let rows_c = rows_box.clone();
        let cache_c = Rc::clone(&rows_cache);
        let sig_c = Rc::clone(&last_sig);
        let rs_c = Rc::clone(&render_style);
        let donut_c = donut_area.clone();
        let chart_c = chart_area.clone();
        let chart_draw_c = Rc::clone(&last_chart_draw);
        let chart_style_c = Rc::clone(&last_chart_style);
        let sz = size.to_string();
        move |snap: &ScreenTimeStore| {
            let next = compute_widget_data(snap);
            if next.active_app_id.is_some() {
                if dot_c.has_css_class("idle") {
                    dot_c.remove_css_class("idle");
                }
                if !dot_c.has_css_class("active") {
                    dot_c.add_css_class("active");
                }
            } else {
                if dot_c.has_css_class("active") {
                    dot_c.remove_css_class("active");
                }
                if !dot_c.has_css_class("idle") {
                    dot_c.add_css_class("idle");
                }
            }

            let total_txt = if sz == "small" {
                format_duration_ja(next.total_secs)
            } else {
                format_duration_live_ja(next.total_secs)
            };
            if total_c.text().as_str() != total_txt {
                total_c.set_text(&total_txt);
            }

            let act_txt = match next.active_display_name.as_deref() {
                Some(name) if sz == "large" => format!(
                    "計測中: {name} ({})",
                    format_duration_live_ja(next.active_session_secs)
                ),
                Some(name) if sz == "medium" => format!("計測中: {name}"),
                Some(_) => "計測中".to_string(),
                None => "待機中".to_string(),
            };
            if act_c.text().as_str() != act_txt {
                act_c.set_text(&act_txt);
            }

            let rs_now = rs_c.get();
            let style_changed = rs_now != chart_style_c.get();
            rebuild_widget_app_rows(
                &rows_c,
                &cache_c,
                &sig_c,
                &next,
                &sz,
                &rs_c,
                style_changed,
            );
            let top_sig_changed = {
                let prev = data_c.borrow();
                prev.active_app_id != next.active_app_id
                    || prev.ranked_apps.len().min(5) != next.ranked_apps.len().min(5)
                    || prev
                        .ranked_apps
                        .iter()
                        .take(5)
                        .zip(next.ranked_apps.iter().take(5))
                        .any(|(a, b)| {
                            a.app_id != b.app_id
                                || a.is_active != b.is_active
                                || a.color_rgb != b.color_rgb
                                || (a.share * 100.0).round() as i32
                                    != (b.share * 100.0).round() as i32
                        })
            };
            let time_due = chart_draw_c
                .get()
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
            *data_c.borrow_mut() = next;
            if style_changed || top_sig_changed || time_due {
                chart_style_c.set(rs_now);
                chart_draw_c.set(Some(std::time::Instant::now()));
                if let Some(ref d) = donut_c {
                    d.queue_draw();
                }
                if let Some(ref c) = chart_c {
                    c.queue_draw();
                }
            }
        }
    };

    apply_snapshot(&screen_time::snapshot());

    let mut last_rev = screen_time::revision();
    let mut last_style = render_style.get();
    let card_w = card.downgrade();
    let rs_poll = Rc::clone(&render_style);
    glib::timeout_add_local(Duration::from_millis(500), move || {
        let Some(card_c) = card_w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if !card_c.is_mapped() {
            return glib::ControlFlow::Continue;
        }
        let rev = screen_time::revision();
        let st = rs_poll.get();
        if rev != last_rev || st != last_style {
            last_rev = rev;
            last_style = st;
            apply_snapshot(&screen_time::snapshot());
        }
        glib::ControlFlow::Continue
    });
}
