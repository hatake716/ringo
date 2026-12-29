//! Graphical per-application Screen Time dashboard inside System Settings -> Applications.
//!
//! Displays live-updating Today (24h stacked bar + donut) and Past 7 Days (daily stacked bar
//! + daily average line + donut) charts, interactive hover breakdowns, per-app progress bars,
//! one-click desktop widget placement, and reset controls.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use ringo_common::screen_time::{
    self as st_common, date_key_from_ymd, default_persistent_path, default_reset_request_path,
    default_runtime_live_path, format_duration_compact_ja, format_duration_ja,
    format_duration_live_ja, recent_dates, AppUsageEntry, ResetScope, ScreenTimeStore,
    StackedBarSlot,
};
use serde::{Deserialize, Serialize};

use crate::{helpers, notifications};

const WIDGETS_SCHEMA: &str = "org.ringo.shell.extensions.desktop.widgets";
const WIDGETS_LAYOUT_KEY: &str = "layout";
const ACTIVE_FRESH_SECS: i64 = 15;
const COMPACT_APP_LIMIT: usize = 8;
const CHART_TOP_APPS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenTimePeriod {
    Today,
    Last7Days,
}

#[derive(Clone, Debug)]
struct DashboardData {
    period: ScreenTimePeriod,
    current_hour: usize,
    total_secs: u64,
    avg_daily_secs: u64,
    ranked_apps: Vec<AppUsageEntry>,
    slots: Vec<StackedBarSlot>,
    donut: Vec<(String, [u8; 3], u64)>,
    active_text: String,
    is_live_active: bool,
}

impl Default for DashboardData {
    fn default() -> Self {
        Self {
            period: ScreenTimePeriod::Today,
            current_hour: 0,
            total_secs: 0,
            avg_daily_secs: 0,
            ranked_apps: Vec::new(),
            slots: Vec::new(),
            donut: Vec::new(),
            active_text: "待機中".to_string(),
            is_live_active: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ChartPlotGeometry {
    left: f64,
    top: f64,
    plot_w: f64,
    plot_h: f64,
    count: usize,
}

impl ChartPlotGeometry {
    fn compute(w: f64, h: f64, count: usize) -> Option<Self> {
        if w < 80.0 || h < 60.0 || count == 0 {
            return None;
        }
        let left = 46.0;
        let right = 10.0;
        let top = 14.0;
        let bottom = 24.0;
        let plot_w = (w - left - right).max(1.0);
        let plot_h = (h - top - bottom).max(1.0);
        Some(Self {
            left,
            top,
            plot_w,
            plot_h,
            count,
        })
    }

    fn slot_rect(&self, index: usize) -> (f64, f64) {
        let slot_w = self.plot_w / self.count as f64;
        let gap = if self.count >= 20 {
            (slot_w * 0.28).clamp(2.0, 6.0)
        } else {
            (slot_w * 0.36).clamp(8.0, 26.0)
        };
        let bar_w = (slot_w - gap).max(3.0);
        let x = self.left + index as f64 * slot_w + (slot_w - bar_w) * 0.5;
        (x, bar_w)
    }

    fn bar_index_at_x(&self, px: f64) -> Option<usize> {
        if px < self.left || px > self.left + self.plot_w || self.count == 0 {
            return None;
        }
        let idx = (((px - self.left) / self.plot_w) * self.count as f64).floor() as isize;
        if idx >= 0 && (idx as usize) < self.count {
            Some(idx as usize)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct WidgetLayoutEntry {
    #[serde(default)]
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default = "default_widget_size")]
    size: String,
    #[serde(default)]
    monitor: usize,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<f64>,
}

fn default_widget_size() -> String {
    "small".to_string()
}

fn local_now_parts() -> (i32, u32, u32, usize, i64, i64) {
    if let Ok(dt) = glib::DateTime::now_local() {
        let y = dt.year();
        let m = dt.month().clamp(1, 12) as u32;
        let d = dt.day_of_month().clamp(1, 31) as u32;
        let h = dt.hour().clamp(0, 23) as usize;
        let unix_s = dt.to_unix();
        let unix_ms = unix_s
            .saturating_mul(1000)
            .saturating_add(i64::from(dt.microsecond() / 1000));
        return (y, m, d, h, unix_s, unix_ms);
    }
    (1970, 1, 1, 0, 0, 0)
}

pub fn has_screen_time_widget_in_layout_json(raw: &str) -> bool {
    let Ok(items) = serde_json::from_str::<Vec<WidgetLayoutEntry>>(raw) else {
        return false;
    };
    items.iter().any(|w| w.kind == st_common::WIDGET_KIND)
}

fn entry_ref_rect(item: &WidgetLayoutEntry) -> (f64, f64, f64, f64) {
    const LEFT_BAR: f64 = 32.0;
    const PANEL_H: f64 = 32.0;
    const GAP: f64 = 16.0;
    const DOCK_RESERVE: f64 = 69.0;
    const SMALL_W: f64 = 168.0;
    const MEDIUM_W: f64 = 352.0;
    const CARD_H: f64 = 168.0;
    const LARGE_H: f64 = CARD_H * 2.0 + GAP;

    let left = LEFT_BAR + GAP;
    let top = PANEL_H + GAP;
    let usable_w = 1920.0 - LEFT_BAR - 2.0 * GAP;
    let usable_h = 1080.0 - PANEL_H - DOCK_RESERVE - 2.0 * GAP;

    let (w, h) = match item.size.as_str() {
        "medium" => (MEDIUM_W, CARD_H),
        "large" => (MEDIUM_W, LARGE_H),
        "full" => (usable_w, usable_h),
        "custom" => (
            item.width.unwrap_or(SMALL_W).clamp(96.0, usable_w),
            item.height.unwrap_or(CARD_H).clamp(96.0, usable_h),
        ),
        _ => (SMALL_W, CARD_H),
    };
    let max_x = (usable_w - w).max(0.0);
    let max_y = (usable_h - h).max(0.0);
    let px = left + item.x.clamp(0.0, 1.0) * max_x;
    let py = top + item.y.clamp(0.0, 1.0) * max_y;
    (px, py, w, h)
}

fn find_free_medium_normalized(existing: &[WidgetLayoutEntry]) -> (f64, f64) {
    const LEFT_BAR: f64 = 32.0;
    const PANEL_H: f64 = 32.0;
    const GAP: f64 = 16.0;
    const DOCK_RESERVE: f64 = 69.0;
    const CELL_STRIDE: f64 = 184.0;
    const MEDIUM_W: f64 = 352.0;
    const CARD_H: f64 = 168.0;

    let left = LEFT_BAR + GAP;
    let top = PANEL_H + GAP;
    let usable_w = 1920.0 - LEFT_BAR - 2.0 * GAP;
    let usable_h = 1080.0 - PANEL_H - DOCK_RESERVE - 2.0 * GAP;
    let grid_cols = (((usable_w + GAP) / CELL_STRIDE).floor() as i32).max(1);
    let grid_rows = (((usable_h + GAP) / CELL_STRIDE).floor() as i32).max(1);

    let rects: Vec<(f64, f64, f64, f64)> = existing.iter().map(entry_ref_rect).collect();
    let max_col = (grid_cols - 2).max(0);
    for col in 0..=max_col {
        for row in 0..grid_rows {
            let px = left + col as f64 * CELL_STRIDE;
            let py = top + row as f64 * CELL_STRIDE;
            let collides = rects.iter().any(|&(ex, ey, ew, eh)| {
                px < ex + ew + 4.0
                    && px + MEDIUM_W + 4.0 > ex
                    && py < ey + eh + 4.0
                    && py + CARD_H + 4.0 > ey
            });
            if !collides {
                let max_x = (usable_w - MEDIUM_W).max(1.0);
                let max_y = (usable_h - CARD_H).max(1.0);
                return (
                    ((px - left) / max_x).clamp(0.0, 1.0),
                    ((py - top) / max_y).clamp(0.0, 1.0),
                );
            }
        }
    }
    (0.0, 1.0)
}

/// Adds or removes the `"screen-time"` desktop widget inside the widget layout JSON.
/// Returns `Some((updated_json, placed_now))`.
pub fn toggle_screen_time_widget_in_layout_json(raw: &str, now_ms: i64) -> Option<(String, bool)> {
    let mut items: Vec<WidgetLayoutEntry> = if raw.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(raw).ok()?
    };
    let placed_now = if items.iter().any(|w| w.kind == st_common::WIDGET_KIND) {
        items.retain(|w| w.kind != st_common::WIDGET_KIND);
        false
    } else {
        let (nx, ny) = find_free_medium_normalized(&items);
        items.push(WidgetLayoutEntry {
            id: format!("{}-{}", st_common::WIDGET_KIND, now_ms.max(0)),
            kind: st_common::WIDGET_KIND.to_string(),
            size: "medium".to_string(),
            monitor: 0,
            x: nx,
            y: ny,
            width: None,
            height: None,
        });
        true
    };
    let json = serde_json::to_string(&items).ok()?;
    Some((json, placed_now))
}

/// Rounds `max_secs` up to a clean chart Y-axis ceiling (minimum 60 seconds).
pub fn nice_y_axis_max_secs(max_secs: u64) -> u64 {
    if max_secs <= 60 {
        return 60;
    }
    const STEPS: &[u64] = &[
        120,
        300,
        600,
        900,
        1200,
        1800,
        2400,
        3600,
        5400,
        7200,
        10800,
        14400,
        21600,
        28800,
        43200,
        57600,
        86400,
    ];
    for &step in STEPS {
        if max_secs <= step {
            return step;
        }
    }
    let hours = (max_secs + 3599) / 3600;
    hours * 3600
}

fn compute_dashboard_data(store: &ScreenTimeStore, period: ScreenTimePeriod) -> DashboardData {
    let (y, m, d, hour, now_unix, _) = local_now_parts();
    let today_key = date_key_from_ymd(y, m, d);
    let dates = recent_dates((y, m, d), 7);
    let date_keys: Vec<String> = match period {
        ScreenTimePeriod::Today => vec![today_key.clone()],
        ScreenTimePeriod::Last7Days => dates.iter().map(|it| it.3.clone()).collect(),
    };

    let ranked_apps = store.ranked_apps_for_dates(&date_keys);
    let total_secs: u64 = ranked_apps.iter().map(|a| a.seconds).sum();
    let slots = match period {
        ScreenTimePeriod::Today => {
            store.hourly_stacked_slots(&today_key, &ranked_apps, CHART_TOP_APPS)
        }
        ScreenTimePeriod::Last7Days => {
            store.daily_stacked_slots(&dates, &ranked_apps, CHART_TOP_APPS)
        }
    };
    let active_days = match period {
        ScreenTimePeriod::Today => 1,
        ScreenTimePeriod::Last7Days => {
            let count = slots.iter().filter(|s| s.total_secs > 0).count() as u64;
            count.max(1)
        }
    };
    let avg_daily_secs = total_secs / active_days;
    let donut = ScreenTimeStore::donut_segments(&ranked_apps, CHART_TOP_APPS);

    let live_act = store
        .active
        .as_ref()
        .filter(|a| (now_unix - a.updated_at_unix).abs() <= ACTIVE_FRESH_SECS);
    let is_live_active = live_act.is_some();
    let active_text = if let Some(act) = live_act {
        format!(
            "計測中: {} (現在 {})",
            act.display_name,
            format_duration_live_ja(act.session_secs)
        )
    } else {
        "待機中 (ウィンドウ操作で自動計測)".to_string()
    };

    DashboardData {
        period,
        current_hour: hour,
        total_secs,
        avg_daily_secs,
        ranked_apps,
        slots,
        donut,
        active_text,
        is_live_active,
    }
}

fn app_icon_for_entry(app_id: &str, fallback_icon: Option<&str>) -> gio::Icon {
    if let Some(ic) = notifications::resolve_installed_desktop_info(app_id).and_then(|i| i.icon()) {
        return ic;
    }
    if let Some(name) = fallback_icon.map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(name);
        if path.is_absolute() && path.exists() {
            return gio::FileIcon::new(&gio::File::for_path(path)).upcast();
        }
        return gio::ThemedIcon::new(name).upcast();
    }
    gio::ThemedIcon::new("application-x-executable-symbolic").upcast()
}

fn draw_stacked_bar_rounded_top(
    cr: &cairo::Context,
    x: f64,
    y_bot: f64,
    w: f64,
    segments: &[(String, [u8; 3], u64)],
    total_secs: u64,
    max_secs: u64,
    plot_h: f64,
) {
    if total_secs == 0 || max_secs == 0 || segments.is_empty() {
        return;
    }
    let total_h = ((total_secs as f64 / max_secs as f64) * plot_h).clamp(2.0, plot_h);
    let y_top = y_bot - total_h;
    let r = (w * 0.25).min(4.0).min(total_h * 0.5);

    let _ = cr.save();
    cr.new_sub_path();
    cr.move_to(x, y_bot);
    cr.line_to(x, y_top + r);
    cr.arc(x + r, y_top + r, r, PI, 1.5 * PI);
    cr.line_to(x + w - r, y_top);
    cr.arc(x + w - r, y_top + r, r, 1.5 * PI, 2.0 * PI);
    cr.line_to(x + w, y_bot);
    cr.close_path();
    cr.clip();

    let mut cur_y = y_bot;
    for (idx, (_, rgb, seg_secs)) in segments.iter().enumerate() {
        if *seg_secs == 0 {
            continue;
        }
        let seg_h = if idx + 1 == segments.len() {
            (cur_y - y_top).max(0.0)
        } else {
            ((*seg_secs as f64 / total_secs as f64) * total_h).max(1.0)
        };
        let next_y = (cur_y - seg_h).max(y_top);
        cr.set_source_rgba(
            f64::from(rgb[0]) / 255.0,
            f64::from(rgb[1]) / 255.0,
            f64::from(rgb[2]) / 255.0,
            0.94,
        );
        cr.rectangle(x, next_y, w, (cur_y - next_y).max(0.0));
        let _ = cr.fill();
        cur_y = next_y;
    }
    let _ = cr.restore();
}

fn format_slot_tooltip(slot: &StackedBarSlot) -> String {
    if slot.total_secs == 0 {
        return format!("{}: 記録なし", slot.label);
    }
    let mut lines = Vec::with_capacity(slot.segments.len() + 1);
    lines.push(format!(
        "{}: 合計 {}",
        slot.label,
        format_duration_live_ja(slot.total_secs)
    ));
    for (name, _, secs) in &slot.segments {
        lines.push(format!("  • {name}: {}", format_duration_live_ja(*secs)));
    }
    lines.join("\n")
}

#[derive(Clone)]
struct RenderedAppRow {
    duration_lbl: gtk::Label,
    acts_lbl: gtk::Label,
    bar_frac: Rc<Cell<f64>>,
    bar_area: gtk::DrawingArea,
    is_active: bool,
}

fn rebuild_apps_list(
    list_box: &gtk::Box,
    rows_cache: &RefCell<Vec<RenderedAppRow>>,
    last_row_sig: &RefCell<Option<(ScreenTimePeriod, bool, bool, Vec<(String, String, bool)>)>>,
    data: &DashboardData,
    show_all: bool,
) {
    let limit = if show_all {
        data.ranked_apps.len()
    } else {
        COMPACT_APP_LIMIT
    };
    let visible_apps: Vec<&AppUsageEntry> = data.ranked_apps.iter().take(limit).collect();
    let sig_apps: Vec<(String, String, bool)> = visible_apps
        .iter()
        .map(|a| (a.app_id.clone(), a.display_name.clone(), a.is_active))
        .collect();
    let sig = (data.period, show_all, data.is_live_active, sig_apps);

    let max_app_secs = data
        .ranked_apps
        .iter()
        .map(|a| a.seconds)
        .max()
        .unwrap_or(0);

    if last_row_sig.borrow().as_ref() == Some(&sig) && !visible_apps.is_empty() {
        let cache = rows_cache.borrow();
        if cache.len() == visible_apps.len() {
            for (row, app) in cache.iter().zip(visible_apps.iter()) {
                let dur_str = if app.is_active && data.is_live_active {
                    format_duration_live_ja(app.seconds)
                } else {
                    format_duration_ja(app.seconds)
                };
                let pct = (app.share * 100.0).clamp(0.0, 100.0);
                row.duration_lbl.set_text(&format!("{dur_str} · {pct:.1}%"));
                if app.activations > 0 {
                    row.acts_lbl.set_text(&format!("切替 {}回", app.activations));
                    row.acts_lbl.set_visible(true);
                } else {
                    row.acts_lbl.set_visible(false);
                }
                let frac = if max_app_secs > 0 {
                    (app.seconds as f64 / max_app_secs as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if (row.bar_frac.get() - frac).abs() > 1e-4 {
                    row.bar_frac.set(frac);
                    row.bar_area.queue_draw();
                } else if row.is_active {
                    row.bar_area.queue_draw();
                }
            }
            return;
        }
    }

    *last_row_sig.borrow_mut() = Some(sig);
    rows_cache.borrow_mut().clear();
    while let Some(c) = list_box.first_child() {
        list_box.remove(&c);
    }

    if visible_apps.is_empty() {
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 4);
        empty.add_css_class("screen-time-empty-box");
        let ttl = gtk::Label::new(Some("まだこの期間の記録がありません"));
        ttl.add_css_class("screen-time-empty-title");
        ttl.set_xalign(0.0);
        let sub = gtk::Label::new(Some(
            "アプリを開いて操作すると、1秒ごとに使用時間とグラフがリアルタイムに記録・表示されます",
        ));
        sub.add_css_class("caption");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        empty.append(&ttl);
        empty.append(&sub);
        list_box.append(&empty);
        return;
    }

    for app in visible_apps {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_box.add_css_class("screen-time-app-row");

        let gicon = app_icon_for_entry(&app.app_id, app.icon.as_deref());
        let icon_img = gtk::Image::from_gicon(&gicon);
        icon_img.set_pixel_size(26);
        icon_img.set_valign(gtk::Align::Center);
        row_box.append(&icon_img);

        let right_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        right_col.set_hexpand(true);
        right_col.set_valign(gtk::Align::Center);

        let top_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);

        let dot = gtk::DrawingArea::new();
        dot.set_content_width(8);
        dot.set_content_height(8);
        dot.set_valign(gtk::Align::Center);
        let dot_rgb = app.color_rgb;
        dot.set_draw_func(move |_, cr, w, h| {
            let r = (w.min(h) as f64) * 0.5;
            cr.set_source_rgb(
                f64::from(dot_rgb[0]) / 255.0,
                f64::from(dot_rgb[1]) / 255.0,
                f64::from(dot_rgb[2]) / 255.0,
            );
            cr.arc(w as f64 * 0.5, h as f64 * 0.5, r, 0.0, 2.0 * PI);
            let _ = cr.fill();
        });
        top_line.append(&dot);

        let name_lbl = gtk::Label::new(Some(&app.display_name));
        name_lbl.add_css_class("screen-time-app-name");
        name_lbl.set_xalign(0.0);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        name_lbl.set_hexpand(true);
        top_line.append(&name_lbl);

        if app.is_active && data.is_live_active {
            let live_pill = gtk::Label::new(Some("計測中"));
            live_pill.add_css_class("screen-time-active-badge");
            live_pill.set_valign(gtk::Align::Center);
            top_line.append(&live_pill);
        }

        let acts_lbl = gtk::Label::new(None);
        acts_lbl.add_css_class("caption");
        acts_lbl.set_valign(gtk::Align::Center);
        if app.activations > 0 {
            acts_lbl.set_text(&format!("切替 {}回", app.activations));
        } else {
            acts_lbl.set_visible(false);
        }
        top_line.append(&acts_lbl);

        let dur_str = if app.is_active && data.is_live_active {
            format_duration_live_ja(app.seconds)
        } else {
            format_duration_ja(app.seconds)
        };
        let pct = (app.share * 100.0).clamp(0.0, 100.0);
        let duration_lbl = gtk::Label::new(Some(&format!("{dur_str} · {pct:.1}%")));
        duration_lbl.add_css_class("screen-time-app-duration");
        duration_lbl.set_xalign(1.0);
        duration_lbl.set_valign(gtk::Align::Center);
        top_line.append(&duration_lbl);

        let bar_frac = Rc::new(Cell::new(if max_app_secs > 0 {
            (app.seconds as f64 / max_app_secs as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }));
        let bar_area = gtk::DrawingArea::new();
        bar_area.set_content_height(8);
        bar_area.set_hexpand(true);
        let bar_rgb = app.color_rgb;
        let frac_draw = Rc::clone(&bar_frac);
        bar_area.set_draw_func(move |_, cr, w, h| {
            if w <= 2 || h <= 2 {
                return;
            }
            let wf = w as f64;
            let hf = h as f64;
            let r = hf * 0.5;
            let is_dark = adw::StyleManager::default().is_dark();
            if is_dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.11);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.08);
            }
            draw_pill(cr, 0.0, 0.0, wf, hf, r);
            let _ = cr.fill();

            let frac = frac_draw.get().clamp(0.0, 1.0);
            if frac > 0.0 {
                let fill_w = (wf * frac).max(hf.min(wf));
                cr.set_source_rgba(
                    f64::from(bar_rgb[0]) / 255.0,
                    f64::from(bar_rgb[1]) / 255.0,
                    f64::from(bar_rgb[2]) / 255.0,
                    0.95,
                );
                draw_pill(cr, 0.0, 0.0, fill_w, hf, r);
                let _ = cr.fill();
            }
        });

        right_col.append(&top_line);
        right_col.append(&bar_area);
        row_box.append(&right_col);
        row_box.set_tooltip_text(Some(&format!("{} ({})", app.display_name, app.app_id)));
        list_box.append(&row_box);

        rows_cache.borrow_mut().push(RenderedAppRow {
            duration_lbl,
            acts_lbl,
            bar_frac,
            bar_area,
            is_active: app.is_active,
        });
    }
}

fn draw_pill(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5);
    cr.new_sub_path();
    cr.arc(x + r, y + r, r, 0.5 * PI, 1.5 * PI);
    cr.line_to(x + w - r, y);
    cr.arc(x + w - r, y + r, r, 1.5 * PI, 0.5 * PI);
    cr.close_path();
}

fn rebuild_legend(
    flow: &gtk::FlowBox,
    last_legend: &RefCell<Vec<(String, [u8; 3])>>,
    donut: &[(String, [u8; 3], u64)],
) {
    let next_sig: Vec<(String, [u8; 3])> = donut.iter().map(|(n, c, _)| (n.clone(), *c)).collect();
    if *last_legend.borrow() == next_sig {
        flow.set_visible(!next_sig.is_empty());
        return;
    }
    *last_legend.borrow_mut() = next_sig.clone();
    while let Some(c) = flow.first_child() {
        flow.remove(&c);
    }
    flow.set_visible(!next_sig.is_empty());

    for (name, rgb) in next_sig {
        let chip = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        chip.add_css_class("screen-time-legend-chip");
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(8);
        dot.set_content_height(8);
        dot.set_valign(gtk::Align::Center);
        dot.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(
                f64::from(rgb[0]) / 255.0,
                f64::from(rgb[1]) / 255.0,
                f64::from(rgb[2]) / 255.0,
            );
            cr.arc(
                w as f64 * 0.5,
                h as f64 * 0.5,
                (w.min(h) as f64) * 0.5,
                0.0,
                2.0 * PI,
            );
            let _ = cr.fill();
        });
        let lbl = gtk::Label::new(Some(&name));
        lbl.add_css_class("screen-time-legend-label");
        lbl.set_ellipsize(pango::EllipsizeMode::End);
        lbl.set_max_width_chars(16);
        chip.append(&dot);
        chip.append(&lbl);
        flow.insert(&chip, -1);
    }
}

fn apply_reset_locally(scope: ResetScope) {
    let (y, m, d, _, now_unix, now_ms) = local_now_parts();
    let today = date_key_from_ymd(y, m, d);
    if let Some(rp) = default_reset_request_path() {
        let _ = st_common::write_reset_request(&rp, scope, now_ms);
    }
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    let mut store = ScreenTimeStore::load_freshest(live_p.as_deref(), persist_p.as_deref());
    match scope {
        ResetScope::Today => store.reset_today(&today, now_unix),
        ResetScope::All => store.reset_all(now_unix),
    }
    if let Some(ref lp) = live_p {
        let _ = store.save_atomic(lp);
    }
    if let Some(ref pp) = persist_p {
        let _ = store.save_atomic(pp);
    }
}

/// Builds the Screen Time graphical dashboard `AdwPreferencesGroup` for the Applications tab.
/// Automatically ties file monitors, 1s live polling, and theme watchers to `page_root`.
pub fn build_screen_time_section(page_root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("スクリーンタイム")
        .description("各アプリごとの画面使用時間（リアルタイム同期・最長30日間保存）")
        .build();

    let period_state = Rc::new(Cell::new(ScreenTimePeriod::Today));
    let show_all_apps = Rc::new(Cell::new(false));
    let hovered_bar: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let dash_data: Rc<RefCell<DashboardData>> = Rc::new(RefCell::new(DashboardData::default()));

    // Header suffix controls: [今日 / 過去7日間] + [ウィジェット配置] + [リセット]
    let header_controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header_controls.set_valign(gtk::Align::Center);

    let seg_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    seg_box.add_css_class("screen-time-seg-group");
    let today_btn = gtk::ToggleButton::with_label("今日");
    today_btn.add_css_class("screen-time-seg-btn");
    today_btn.set_active(true);
    let week_btn = gtk::ToggleButton::with_label("過去7日間");
    week_btn.add_css_class("screen-time-seg-btn");
    week_btn.set_group(Some(&today_btn));
    seg_box.append(&today_btn);
    seg_box.append(&week_btn);
    header_controls.append(&seg_box);

    let widget_settings = helpers::try_settings(WIDGETS_SCHEMA);
    let widget_btn = gtk::Button::new();
    widget_btn.add_css_class("screen-time-widget-btn");
    widget_btn.set_valign(gtk::Align::Center);
    let widget_btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let widget_btn_icon = gtk::Image::from_icon_name("view-grid-symbolic");
    widget_btn_icon.set_pixel_size(14);
    let widget_btn_lbl = gtk::Label::new(Some("ウィジェット配置"));
    widget_btn_box.append(&widget_btn_icon);
    widget_btn_box.append(&widget_btn_lbl);
    widget_btn.set_child(Some(&widget_btn_box));
    if let Some(ref ws) = widget_settings {
        let sync_widget_btn = {
            let btn = widget_btn.clone();
            let lbl = widget_btn_lbl.clone();
            let ic = widget_btn_icon.clone();
            move |settings: &gio::Settings| {
                let raw = settings.string(WIDGETS_LAYOUT_KEY);
                let placed = has_screen_time_widget_in_layout_json(raw.as_str());
                if placed {
                    btn.add_css_class("is-placed");
                    lbl.set_text("ウィジェット配置済み");
                    ic.set_icon_name(Some("object-select-symbolic"));
                    btn.set_tooltip_text(Some("デスクトップのスクリーンタイムウィジェットを削除"));
                } else {
                    btn.remove_css_class("is-placed");
                    lbl.set_text("ウィジェット配置");
                    ic.set_icon_name(Some("view-grid-symbolic"));
                    btn.set_tooltip_text(Some("デスクトップにリアルタイム表示ウィジェットを追加"));
                }
            }
        };
        sync_widget_btn(ws);
        let sync_cb = sync_widget_btn.clone();
        ws.connect_changed(Some(WIDGETS_LAYOUT_KEY), move |s, _| sync_cb(s));

        let ws_click = ws.clone();
        widget_btn.connect_clicked(move |_| {
            let raw = ws_click.string(WIDGETS_LAYOUT_KEY);
            let (_, _, _, _, _, now_ms) = local_now_parts();
            if let Some((next_json, _)) =
                toggle_screen_time_widget_in_layout_json(raw.as_str(), now_ms)
            {
                let _ = ws_click.set_string(WIDGETS_LAYOUT_KEY, &next_json);
            }
        });
    } else {
        widget_btn.set_visible(false);
    }
    header_controls.append(&widget_btn);

    let reset_btn = gtk::MenuButton::new();
    reset_btn.set_icon_name("user-trash-symbolic");
    reset_btn.add_css_class("screen-time-reset-btn");
    reset_btn.set_valign(gtk::Align::Center);
    reset_btn.set_tooltip_text(Some("スクリーンタイムの記録をリセット"));
    let reset_pop = gtk::Popover::new();
    let reset_menu_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    reset_menu_box.add_css_class("screen-time-reset-menu");
    let reset_today_item = gtk::Button::with_label("今日の記録をリセット");
    reset_today_item.set_halign(gtk::Align::Fill);
    let reset_all_item = gtk::Button::with_label("すべての記録をリセット");
    reset_all_item.add_css_class("is-danger");
    reset_all_item.set_halign(gtk::Align::Fill);
    reset_menu_box.append(&reset_today_item);
    reset_menu_box.append(&reset_all_item);
    reset_pop.set_child(Some(&reset_menu_box));
    reset_btn.set_popover(Some(&reset_pop));
    header_controls.append(&reset_btn);

    group.set_header_suffix(Some(&header_controls));

    // Main Dashboard Card
    let card = gtk::Box::new(gtk::Orientation::Vertical, 12);
    card.add_css_class("settings-card");
    card.add_css_class("screen-time-card");

    // 1. Summary Row (Totals + Active Status + Donut Chart)
    let summary_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let sum_left = gtk::Box::new(gtk::Orientation::Vertical, 4);
    sum_left.set_hexpand(true);
    sum_left.set_valign(gtk::Align::Center);

    let period_caption = gtk::Label::new(Some("今日のスクリーンタイム"));
    period_caption.add_css_class("screen-time-period-caption");
    period_caption.set_xalign(0.0);

    let total_label = gtk::Label::new(Some("0秒"));
    total_label.add_css_class("screen-time-hero-total");
    total_label.set_xalign(0.0);

    let active_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    active_row.set_margin_top(2);
    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("screen-time-live-dot");
    live_dot.set_valign(gtk::Align::Center);
    let active_label = gtk::Label::new(Some("待機中"));
    active_label.add_css_class("screen-time-active-label");
    active_label.set_xalign(0.0);
    active_label.set_ellipsize(pango::EllipsizeMode::End);
    active_row.append(&live_dot);
    active_row.append(&active_label);

    sum_left.append(&period_caption);
    sum_left.append(&total_label);
    sum_left.append(&active_row);

    let donut_area = gtk::DrawingArea::new();
    donut_area.set_content_width(112);
    donut_area.set_content_height(112);
    donut_area.set_valign(gtk::Align::Center);
    {
        let data_d = Rc::clone(&dash_data);
        donut_area.set_draw_func(move |_, cr, w, h| {
            let d = data_d.borrow();
            let wf = w as f64;
            let hf = h as f64;
            let cx = wf * 0.5;
            let cy = hf * 0.5;
            let radius = (wf.min(hf) * 0.5 - 9.0).max(16.0);
            let ring_w = 12.0;
            let is_dark = adw::StyleManager::default().is_dark();

            cr.set_line_width(ring_w);
            cr.set_line_cap(cairo::LineCap::Butt);
            if is_dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.08);
            }
            cr.arc(cx, cy, radius, 0.0, 2.0 * PI);
            let _ = cr.stroke();

            let total: u64 = d.donut.iter().map(|(_, _, s)| *s).sum();
            if total > 0 {
                let gap_rad = if d.donut.len() > 1 { 0.03 } else { 0.0 };
                let mut angle = -0.5 * PI;
                for (_, rgb, secs) in &d.donut {
                    let full_span = (*secs as f64 / total as f64) * 2.0 * PI;
                    let draw_span = (full_span - gap_rad).max(0.02);
                    cr.set_source_rgba(
                        f64::from(rgb[0]) / 255.0,
                        f64::from(rgb[1]) / 255.0,
                        f64::from(rgb[2]) / 255.0,
                        0.96,
                    );
                    cr.arc(cx, cy, radius, angle, angle + draw_span);
                    let _ = cr.stroke();
                    angle += full_span;
                }
            }

            // Center readout
            let fg_rgba = if is_dark {
                (0.96, 0.96, 0.98, 0.95)
            } else {
                (0.11, 0.11, 0.12, 0.92)
            };
            let dim_rgba = if is_dark {
                (0.75, 0.76, 0.80, 0.78)
            } else {
                (0.35, 0.35, 0.40, 0.78)
            };

            let app_count = d.ranked_apps.len();
            let top_txt = if app_count > 0 {
                format!("{app_count}件")
            } else {
                "0件".to_string()
            };
            let sub_txt = if let Some(top) = d.ranked_apps.first() {
                format!("{:.0}%", (top.share * 100.0).clamp(0.0, 100.0))
            } else {
                "記録なし".to_string()
            };

            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(14.0);
            cr.set_source_rgba(fg_rgba.0, fg_rgba.1, fg_rgba.2, fg_rgba.3);
            if let Ok(ext) = cr.text_extents(&top_txt) {
                cr.move_to(cx - ext.width() * 0.5 - ext.x_bearing(), cy - 1.0);
                let _ = cr.show_text(&top_txt);
            }

            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
            cr.set_font_size(10.5);
            cr.set_source_rgba(dim_rgba.0, dim_rgba.1, dim_rgba.2, dim_rgba.3);
            if let Ok(ext) = cr.text_extents(&sub_txt) {
                cr.move_to(cx - ext.width() * 0.5 - ext.x_bearing(), cy + 13.0);
                let _ = cr.show_text(&sub_txt);
            }
        });
    }

    summary_row.append(&sum_left);
    summary_row.append(&donut_area);
    card.append(&summary_row);

    // 2. Time-Series Stacked Bar Chart
    let chart_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let chart_title = gtk::Label::new(Some("時間帯ごとの使用状況"));
    chart_title.add_css_class("screen-time-sub-heading");
    chart_title.set_xalign(0.0);
    chart_title.set_hexpand(true);
    let chart_hint = gtk::Label::new(Some("棒にカーソルを合わせると内訳を表示"));
    chart_hint.add_css_class("caption");
    chart_hdr.append(&chart_title);
    chart_hdr.append(&chart_hint);
    card.append(&chart_hdr);

    let chart_area = gtk::DrawingArea::new();
    chart_area.set_hexpand(true);
    chart_area.set_content_height(176);
    {
        let data_c = Rc::clone(&dash_data);
        let hov_c = Rc::clone(&hovered_bar);
        chart_area.set_draw_func(move |_, cr, w, h| {
            let d = data_c.borrow();
            let Some(geo) = ChartPlotGeometry::compute(w as f64, h as f64, d.slots.len()) else {
                return;
            };
            let is_dark = adw::StyleManager::default().is_dark();
            let grid_rgba = if is_dark {
                (1.0, 1.0, 1.0, 0.10)
            } else {
                (0.0, 0.0, 0.0, 0.08)
            };
            let label_rgba = if is_dark {
                (0.80, 0.82, 0.86, 0.72)
            } else {
                (0.32, 0.34, 0.38, 0.78)
            };

            let raw_max = d
                .slots
                .iter()
                .map(|s| s.total_secs)
                .max()
                .unwrap_or(0)
                .max(if d.period == ScreenTimePeriod::Last7Days {
                    d.avg_daily_secs
                } else {
                    0
                });
            let y_max = nice_y_axis_max_secs(raw_max);

            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
            cr.set_font_size(10.0);

            for step_idx in 0..=2 {
                let frac = step_idx as f64 * 0.5;
                let gy = geo.top + geo.plot_h * (1.0 - frac);
                cr.set_source_rgba(grid_rgba.0, grid_rgba.1, grid_rgba.2, grid_rgba.3);
                cr.set_line_width(1.0);
                cr.move_to(geo.left, gy);
                cr.line_to(geo.left + geo.plot_w, gy);
                let _ = cr.stroke();

                let tick_val = (y_max as f64 * frac).round() as u64;
                let tick_lbl = if step_idx == 0 {
                    "0".to_string()
                } else {
                    format_duration_compact_ja(tick_val)
                };
                cr.set_source_rgba(label_rgba.0, label_rgba.1, label_rgba.2, label_rgba.3);
                if let Ok(ext) = cr.text_extents(&tick_lbl) {
                    cr.move_to((geo.left - ext.width() - 6.0).max(0.0), gy + 3.5);
                    let _ = cr.show_text(&tick_lbl);
                }
            }

            let y_bot = geo.top + geo.plot_h;
            let hovered = hov_c.get();
            for (idx, slot) in d.slots.iter().enumerate() {
                let (bx, bw) = geo.slot_rect(idx);
                let is_hovered = hovered == Some(idx);
                let is_cur_hour =
                    d.period == ScreenTimePeriod::Today && idx == d.current_hour;

                if is_hovered || is_cur_hour {
                    let slot_w = geo.plot_w / geo.count as f64;
                    let sx = geo.left + idx as f64 * slot_w;
                    let alpha = if is_hovered { 0.12 } else { 0.06 };
                    if is_dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
                    } else {
                        cr.set_source_rgba(0.0, 0.0, 0.0, alpha);
                    }
                    cr.rectangle(sx + 1.0, geo.top, (slot_w - 2.0).max(2.0), geo.plot_h);
                    let _ = cr.fill();
                }

                draw_stacked_bar_rounded_top(
                    cr,
                    bx,
                    y_bot,
                    bw,
                    &slot.segments,
                    slot.total_secs,
                    y_max,
                    geo.plot_h,
                );

                let draw_x_lbl = match d.period {
                    ScreenTimePeriod::Today => idx == 0 || idx == 6 || idx == 12 || idx == 18 || idx == 23,
                    ScreenTimePeriod::Last7Days => true,
                };
                if draw_x_lbl {
                    cr.set_source_rgba(label_rgba.0, label_rgba.1, label_rgba.2, label_rgba.3);
                    if let Ok(ext) = cr.text_extents(&slot.label) {
                        let tx = (bx + bw * 0.5 - ext.width() * 0.5)
                            .clamp(geo.left, (geo.left + geo.plot_w - ext.width()).max(geo.left));
                        cr.move_to(tx, y_bot + 16.0);
                        let _ = cr.show_text(&slot.label);
                    }
                }
            }

            if d.period == ScreenTimePeriod::Last7Days && d.avg_daily_secs > 0 {
                let frac = (d.avg_daily_secs as f64 / y_max as f64).clamp(0.0, 1.0);
                let ay = geo.top + geo.plot_h * (1.0 - frac);
                let _ = cr.save();
                cr.set_dash(&[4.0, 4.0], 0.0);
                cr.set_line_width(1.4);
                cr.set_source_rgba(0.19, 0.82, 0.35, 0.85);
                cr.move_to(geo.left, ay);
                cr.line_to(geo.left + geo.plot_w, ay);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
                let avg_txt = format!("平均 {}", format_duration_compact_ja(d.avg_daily_secs));
                cr.set_font_size(10.0);
                if let Ok(ext) = cr.text_extents(&avg_txt) {
                    let tx = geo.left + geo.plot_w - ext.width() - 4.0;
                    let ty = (ay - 4.0).max(geo.top + 10.0);
                    cr.move_to(tx, ty);
                    let _ = cr.show_text(&avg_txt);
                }
                let _ = cr.restore();
            }
        });
    }

    // Hover controller for stacked bar tooltip
    {
        let motion = gtk::EventControllerMotion::new();
        let area_m = chart_area.clone();
        let data_m = Rc::clone(&dash_data);
        let hov_m = Rc::clone(&hovered_bar);
        motion.connect_motion(move |_, x, _y| {
            let d = data_m.borrow();
            let next = ChartPlotGeometry::compute(
                area_m.width() as f64,
                area_m.height() as f64,
                d.slots.len(),
            )
            .and_then(|g| g.bar_index_at_x(x));
            if hov_m.get() != next {
                hov_m.set(next);
                if let Some(idx) = next {
                    if let Some(slot) = d.slots.get(idx) {
                        area_m.set_tooltip_text(Some(&format_slot_tooltip(slot)));
                    }
                } else {
                    area_m.set_tooltip_text(None);
                }
                area_m.queue_draw();
            }
        });
        let area_l = chart_area.clone();
        let hov_l = Rc::clone(&hovered_bar);
        motion.connect_leave(move |_| {
            if hov_l.replace(None).is_some() {
                area_l.set_tooltip_text(None);
                area_l.queue_draw();
            }
        });
        chart_area.add_controller(motion);
    }
    card.append(&chart_area);

    let legend_flow = gtk::FlowBox::new();
    legend_flow.add_css_class("screen-time-legend-flow");
    legend_flow.set_selection_mode(gtk::SelectionMode::None);
    legend_flow.set_homogeneous(false);
    legend_flow.set_min_children_per_line(1);
    legend_flow.set_max_children_per_line(6);
    legend_flow.set_row_spacing(4);
    legend_flow.set_column_spacing(10);
    card.append(&legend_flow);

    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.add_css_class("settings-card-sep");
    card.append(&sep);

    // 3. Per-App Ranked List
    let apps_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let apps_title = gtk::Label::new(Some("アプリ別の使用時間"));
    apps_title.add_css_class("screen-time-sub-heading");
    apps_title.set_xalign(0.0);
    apps_title.set_hexpand(true);
    let apps_count_lbl = gtk::Label::new(Some("0 件"));
    apps_count_lbl.add_css_class("caption");
    apps_hdr.append(&apps_title);
    apps_hdr.append(&apps_count_lbl);
    card.append(&apps_hdr);

    let apps_list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    card.append(&apps_list);

    let expand_btn = gtk::Button::with_label("すべて表示");
    expand_btn.add_css_class("screen-time-expand-btn");
    expand_btn.set_halign(gtk::Align::Center);
    expand_btn.set_visible(false);
    card.append(&expand_btn);

    group.add(&card);

    // Refresh controller
    let rows_cache: Rc<RefCell<Vec<RenderedAppRow>>> = Rc::new(RefCell::new(Vec::new()));
    let last_row_sig: Rc<RefCell<Option<(ScreenTimePeriod, bool, bool, Vec<(String, String, bool)>)>>> =
        Rc::new(RefCell::new(None));
    let last_legend: Rc<RefCell<Vec<(String, [u8; 3])>>> = Rc::new(RefCell::new(Vec::new()));

    let refresh_ui: Rc<dyn Fn()> = {
        let period_c = Rc::clone(&period_state);
        let show_all_c = Rc::clone(&show_all_apps);
        let dash_c = Rc::clone(&dash_data);
        let period_cap_c = period_caption.clone();
        let total_lbl_c = total_label.clone();
        let dot_c = live_dot.clone();
        let active_lbl_c = active_label.clone();
        let chart_title_c = chart_title.clone();
        let donut_c = donut_area.clone();
        let chart_c = chart_area.clone();
        let legend_c = legend_flow.clone();
        let last_leg_c = Rc::clone(&last_legend);
        let apps_list_c = apps_list.clone();
        let apps_cnt_c = apps_count_lbl.clone();
        let rows_cache_c = Rc::clone(&rows_cache);
        let last_sig_c = Rc::clone(&last_row_sig);
        let exp_btn_c = expand_btn.clone();
        let hov_c = Rc::clone(&hovered_bar);
        Rc::new(move || {
            let live_p = default_runtime_live_path();
            let persist_p = default_persistent_path();
            let store = ScreenTimeStore::load_freshest(live_p.as_deref(), persist_p.as_deref());
            let period = period_c.get();
            let data = compute_dashboard_data(&store, period);

            match period {
                ScreenTimePeriod::Today => {
                    period_cap_c.set_text("今日のスクリーンタイム");
                    total_lbl_c.set_text(&format_duration_live_ja(data.total_secs));
                    chart_title_c.set_text("時間帯ごとの使用状況");
                }
                ScreenTimePeriod::Last7Days => {
                    period_cap_c.set_text(&format!(
                        "過去7日間の合計 · 1日平均 {}",
                        format_duration_ja(data.avg_daily_secs)
                    ));
                    total_lbl_c.set_text(&format_duration_ja(data.total_secs));
                    chart_title_c.set_text("日別の使用状況");
                }
            }

            if data.is_live_active {
                dot_c.add_css_class("is-active");
            } else {
                dot_c.remove_css_class("is-active");
            }
            active_lbl_c.set_text(&data.active_text);
            apps_cnt_c.set_text(&format!("{} 件", data.ranked_apps.len()));

            if data.ranked_apps.len() > COMPACT_APP_LIMIT {
                exp_btn_c.set_visible(true);
                let expand_lbl = if show_all_c.get() {
                    "上位8件のみ表示".to_string()
                } else {
                    format!("すべて表示 (全 {} 件)", data.ranked_apps.len())
                };
                exp_btn_c.set_label(&expand_lbl);
            } else {
                exp_btn_c.set_visible(false);
            }

            rebuild_legend(&legend_c, &last_leg_c, &data.donut);
            rebuild_apps_list(
                &apps_list_c,
                &rows_cache_c,
                &last_sig_c,
                &data,
                show_all_c.get(),
            );

            if let Some(h_idx) = hov_c.get() {
                if let Some(slot) = data.slots.get(h_idx) {
                    chart_c.set_tooltip_text(Some(&format_slot_tooltip(slot)));
                } else {
                    hov_c.set(None);
                    chart_c.set_tooltip_text(None);
                }
            }

            *dash_c.borrow_mut() = data;
            donut_c.queue_draw();
            chart_c.queue_draw();
        })
    };

    // Period switches
    {
        let p_c = Rc::clone(&period_state);
        let hov_c = Rc::clone(&hovered_bar);
        let ref_c = Rc::clone(&refresh_ui);
        today_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                p_c.set(ScreenTimePeriod::Today);
                hov_c.set(None);
                ref_c();
            }
        });
    }
    {
        let p_c = Rc::clone(&period_state);
        let hov_c = Rc::clone(&hovered_bar);
        let ref_c = Rc::clone(&refresh_ui);
        week_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                p_c.set(ScreenTimePeriod::Last7Days);
                hov_c.set(None);
                ref_c();
            }
        });
    }

    // Expand / collapse app list
    {
        let sa_c = Rc::clone(&show_all_apps);
        let ref_c = Rc::clone(&refresh_ui);
        expand_btn.connect_clicked(move |_| {
            sa_c.set(!sa_c.get());
            ref_c();
        });
    }

    // Reset handlers
    {
        let pop_c = reset_pop.clone();
        let ref_c = Rc::clone(&refresh_ui);
        reset_today_item.connect_clicked(move |_| {
            pop_c.popdown();
            apply_reset_locally(ResetScope::Today);
            ref_c();
        });
    }
    {
        let pop_c = reset_pop.clone();
        let ref_c = Rc::clone(&refresh_ui);
        reset_all_item.connect_clicked(move |_| {
            pop_c.popdown();
            apply_reset_locally(ResetScope::All);
            ref_c();
        });
    }

    // Initial render
    refresh_ui();

    // Coalesced idle refresh scheduler
    let refresh_queued = Rc::new(Cell::new(false));
    let schedule_refresh: Rc<dyn Fn()> = {
        let queued = Rc::clone(&refresh_queued);
        let ref_c = Rc::clone(&refresh_ui);
        Rc::new(move || {
            if queued.replace(true) {
                return;
            }
            let q = Rc::clone(&queued);
            let r = Rc::clone(&ref_c);
            glib::idle_add_local_once(move || {
                q.set(false);
                r();
            });
        })
    };

    // File monitors on runtime live dir & persistent state dir
    let file_monitors: Rc<RefCell<Vec<gio::FileMonitor>>> = Rc::new(RefCell::new(Vec::new()));
    let mut watch_dirs: HashSet<PathBuf> = HashSet::new();
    if let Some(lp) = default_runtime_live_path().and_then(|p| p.parent().map(PathBuf::from)) {
        watch_dirs.insert(lp);
    }
    if let Some(pp) = default_persistent_path().and_then(|p| p.parent().map(PathBuf::from)) {
        watch_dirs.insert(pp);
    }
    for dir in watch_dirs {
        if dir.is_dir() {
            let gfile = gio::File::for_path(&dir);
            if let Ok(mon) =
                gfile.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            {
                let sched = Rc::clone(&schedule_refresh);
                mon.connect_changed(move |_, file, _, _| {
                    let fname = file.basename().map(|b| b.to_string_lossy().into_owned());
                    if matches!(
                        fname.as_deref(),
                        Some(st_common::LIVE_FILE | st_common::PERSISTENT_FILE)
                    ) {
                        sched();
                    }
                });
                file_monitors.borrow_mut().push(mon);
            }
        }
    }

    // Immediate refresh on map
    {
        let sched = Rc::clone(&schedule_refresh);
        page_root.connect_map(move |_| sched());
    }

    // Live 1s poll while visible so second counters and charts tick smoothly
    let poll_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    {
        let root_w = page_root.downgrade();
        let sched = Rc::clone(&schedule_refresh);
        let poll_slot = Rc::clone(&poll_source);
        let src = glib::timeout_add_seconds_local(1, move || {
            let Some(live) = root_w.upgrade() else {
                *poll_slot.borrow_mut() = None;
                return glib::ControlFlow::Break;
            };
            if live.is_mapped() {
                sched();
            }
            glib::ControlFlow::Continue
        });
        *poll_source.borrow_mut() = Some(src);
    }

    // Theme Light/Dark live redraw
    let style_mgr = adw::StyleManager::default();
    let style_sig = {
        let donut_s = donut_area.clone();
        let chart_s = chart_area.clone();
        let rows_s = Rc::clone(&rows_cache);
        style_mgr.connect_dark_notify(move |_| {
            donut_s.queue_draw();
            chart_s.queue_draw();
            for row in rows_s.borrow().iter() {
                row.bar_area.queue_draw();
            }
        })
    };

    // Clean teardown
    let style_sig_cell = RefCell::new(Some(style_sig));
    page_root.connect_destroy(move |_| {
        for mon in file_monitors.borrow_mut().drain(..) {
            mon.cancel();
        }
        if let Some(src) = poll_source.borrow_mut().take() {
            if glib::MainContext::default().find_source_by_id(&src).is_some() {
                src.remove();
            }
        }
        if let Some(sig) = style_sig_cell.borrow_mut().take() {
            adw::StyleManager::default().disconnect(sig);
        }
    });

    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_screen_time_widget_adds_without_overlap_and_removes_cleanly() {
        let initial = r#"[{"id":"world-clock-default","type":"world-clock","size":"medium","monitor":0,"x":0.0,"y":0.0},{"id":"clock-default","type":"clock","size":"small","monitor":0,"x":0.0,"y":0.235}]"#;
        assert!(!has_screen_time_widget_in_layout_json(initial));

        let (added_json, placed) = toggle_screen_time_widget_in_layout_json(initial, 12345).unwrap();
        assert!(placed);
        assert!(has_screen_time_widget_in_layout_json(&added_json));
        let parsed: Vec<WidgetLayoutEntry> = serde_json::from_str(&added_json).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[2].kind, "screen-time");
        assert_eq!(parsed[2].size, "medium");

        // Ensure added medium rect does not collide with world-clock or clock
        let r0 = entry_ref_rect(&parsed[0]);
        let r1 = entry_ref_rect(&parsed[1]);
        let r2 = entry_ref_rect(&parsed[2]);
        for existing in [r0, r1] {
            let overlaps = r2.0 < existing.0 + existing.2
                && r2.0 + r2.2 > existing.0
                && r2.1 < existing.1 + existing.3
                && r2.1 + r2.3 > existing.1;
            assert!(!overlaps, "new widget {r2:?} overlapped {existing:?}");
        }

        let (removed_json, placed_after) =
            toggle_screen_time_widget_in_layout_json(&added_json, 12346).unwrap();
        assert!(!placed_after);
        assert!(!has_screen_time_widget_in_layout_json(&removed_json));
        let parsed_removed: Vec<WidgetLayoutEntry> = serde_json::from_str(&removed_json).unwrap();
        assert_eq!(parsed_removed.len(), 2);
    }

    #[test]
    fn nice_y_axis_scales_cleanly_and_geometry_hit_tests() {
        assert_eq!(nice_y_axis_max_secs(0), 60);
        assert_eq!(nice_y_axis_max_secs(45), 60);
        assert_eq!(nice_y_axis_max_secs(75), 120);
        assert_eq!(nice_y_axis_max_secs(1500), 1800);
        assert_eq!(nice_y_axis_max_secs(4000), 5400);
        assert_eq!(nice_y_axis_max_secs(90000), 90000);

        let geo = ChartPlotGeometry::compute(500.0, 176.0, 24).unwrap();
        assert!(geo.bar_index_at_x(0.0).is_none());
        assert_eq!(geo.bar_index_at_x(geo.left + 1.0), Some(0));
        assert_eq!(geo.bar_index_at_x(geo.left + geo.plot_w - 1.0), Some(23));
        assert!(geo.bar_index_at_x(geo.left + geo.plot_w + 5.0).is_none());
    }
}
