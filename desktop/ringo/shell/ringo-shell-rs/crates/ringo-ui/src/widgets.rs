//! Desktop Widgets (`Layer::Bottom`, namespace `"ringo-desktop-widgets"`, `exclusive_zone = -1`)
//! faithfully matching `desktop/ringo/extensions/ringo-desktop/lib/desktop-widgets.js`,
//! `lib/widget-glass.js`, `stylesheet-widgets.css`, and `hotpath-core/src/widgets_stocks.rs`.
//!
//! All 8 macOS widget kinds are implemented:
//! - `clock` (analog dial + medium digital side-by-side)
//! - `world-clock` (true IANA TZif DST offsets & localized Japanese cities)
//! - `calendar` (Sunday-first white/dark grid, midnight refresh, `#be2540` today circle)
//! - `weather` (Open-Meteo async fetch + 15-min refresh + leak-free channel handling)
//! - `reminders` (interactive JSON checklist with toggle, add & delete)
//! - `photos` (30-second slideshow from configured `photos-directory`)
//! - `battery` (live UPower devices + desktop AC fallback)
//! - `stocks` (async Yahoo Finance quotes + Cairo sparkline chart)

use chrono::{Datelike, Local, Timelike, Utc, Weekday};
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use ringo_ipc::MonitorSnapshot;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use crate::desktop::DesktopManager;
use crate::glass::{make_glass_backdrop, GlassBackdropCache};
use crate::panel::{LEFT_BAR_WIDTH, PANEL_HEIGHT};
use crate::sysinfo;

const GAP: f64 = 16.0;
const SMALL_W: f64 = 168.0;
const MEDIUM_W: f64 = 352.0;
const CARD_H: f64 = 168.0;
const CARD_RADIUS: f64 = 24.0;
const DOCK_RESERVE_FIXED: f64 = 69.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetItem {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default = "default_size")]
    pub size: String,
    #[serde(default)]
    pub monitor: usize,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

fn default_size() -> String {
    "small".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReminderEntry {
    text: String,
    done: bool,
}

#[derive(Debug, Clone)]
struct StockQuote {
    symbol: String,
    price: f64,
    change_pct: f64,
    series: Vec<f64>,
}

pub struct WidgetsWindow {
    pub monitor_name: String,
    pub monitor_index: usize,
    pub window: gtk::ApplicationWindow,
    canvas: gtk::Fixed,
    widget_cards: Vec<gtk::Widget>,
    card_boxes: Vec<gtk::Box>,
    backdrops: Vec<gtk::DrawingArea>,
    desktop: DesktopManager,
    last_dims: (i32, i32, bool),
    subdued: bool,
}

fn dconf_read_str(path: &str) -> Option<String> {
    let out = Command::new("dconf").args(["read", path]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn unquote_gvariant(raw: &str) -> String {
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("\\'", "'").replace("\\\\", "\\");
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    t.to_string()
}

pub fn load_widget_layout() -> Vec<WidgetItem> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/layout") {
        let json = unquote_gvariant(&raw);
        if let Ok(items) = serde_json::from_str::<Vec<WidgetItem>>(&json) {
            if !items.is_empty() {
                return items;
            }
        }
    }
    vec![
        WidgetItem {
            id: "clock-default".into(),
            kind: "clock".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
        },
        WidgetItem {
            id: "calendar-default".into(),
            kind: "calendar".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.236,
        },
        WidgetItem {
            id: "weather-default".into(),
            kind: "weather".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.472,
        },
    ]
}

pub fn load_world_zones() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/world-zones") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let zones: Vec<String> = inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
            if !zones.is_empty() {
                return zones;
            }
        }
    }
    vec![
        "Asia/Tokyo".into(),
        "Europe/London".into(),
        "America/New_York".into(),
    ]
}

fn load_stock_symbols() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/stock-symbols") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let syms: Vec<String> = inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
            if !syms.is_empty() {
                return syms;
            }
        }
    }
    vec!["^N225".into(), "AAPL".into(), "7203.T".into()]
}

fn load_photos_dir() -> PathBuf {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/photos-directory") {
        let s = unquote_gvariant(&raw);
        if !s.is_empty() {
            let p = PathBuf::from(&s);
            if p.is_dir() {
                return p;
            }
        }
    }
    glib::user_special_dir(glib::UserDirectory::Pictures)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Pictures")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn reminders_path() -> PathBuf {
    glib::user_data_dir().join("ringo").join("reminders.json")
}

fn load_reminders() -> Vec<ReminderEntry> {
    let p = reminders_path();
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(list) = serde_json::from_str::<Vec<ReminderEntry>>(&raw) {
            return list;
        }
    }
    vec![
        ReminderEntry {
            text: "リマインダーを追加…".into(),
            done: false,
        },
    ]
}

fn save_reminders(items: &[ReminderEntry]) {
    let p = reminders_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        let _ = fs::write(p, json);
    }
}

/// Exact coordinate math mirrored from `apps/ringo-shell-hotpath-rs/crates/hotpath-core/src/widgets_stocks.rs`.
pub fn compute_widget_geometry(
    item: &WidgetItem,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> (f64, f64, f64, f64) {
    let area_x = LEFT_BAR_WIDTH as f64;
    let area_y = PANEL_HEIGHT as f64;
    let dock_reserve = if dock_fixed { DOCK_RESERVE_FIXED } else { 0.0 };
    let area_w = (mon_w - area_x).max(320.0);
    let area_h = (mon_h - area_y - dock_reserve).max(200.0);

    let base_w = if item.size == "medium" { MEDIUM_W } else { SMALL_W };
    let width = base_w.min(area_w - 2.0 * GAP).max(1.0);
    let height = CARD_H.min(area_h - 2.0 * GAP).max(1.0);
    let left = area_x + GAP;
    let top = area_y + GAP;
    let travel_x = (area_w - width - 2.0 * GAP).max(0.0);
    let travel_y = (area_h - height - 2.0 * GAP).max(0.0);

    let px = (left + item.x.clamp(0.0, 1.0) * travel_x).round();
    let py = (top + item.y.clamp(0.0, 1.0) * travel_y).round();
    (px, py, width.round(), height.round())
}

fn weekday_ja_long(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "月曜日",
        Weekday::Tue => "火曜日",
        Weekday::Wed => "水曜日",
        Weekday::Thu => "木曜日",
        Weekday::Fri => "金曜日",
        Weekday::Sat => "土曜日",
        Weekday::Sun => "日曜日",
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Draws the macOS-style 96x96 analog clock dial mirroring `desktop-widgets.js::_renderClock`.
fn build_analog_clock_dial() -> gtk::DrawingArea {
    let dial = gtk::DrawingArea::new();
    dial.set_content_width(94);
    dial.set_content_height(94);
    dial.set_halign(gtk::Align::Center);
    dial.set_valign(gtk::Align::Center);

    dial.set_draw_func(|_da, cr, w, h| {
        let now = Local::now();
        let wf = w as f64;
        let hf = h as f64;
        let radius = wf.min(hf) * 0.5 - 2.0;

        let _ = cr.save();
        cr.translate(wf * 0.5, hf * 0.5);

        cr.set_source_rgba(0.98, 0.98, 0.99, 1.0);
        cr.arc(0.0, 0.0, radius, 0.0, 2.0 * PI);
        let _ = cr.fill();

        for tick in 0..60 {
            let angle = (tick as f64) * PI / 30.0;
            let major = tick % 5 == 0;
            cr.set_source_rgba(0.08, 0.09, 0.12, if major { 0.92 } else { 0.32 });
            cr.set_line_width(if major { 2.0 } else { 0.7 });
            cr.set_line_cap(cairo::LineCap::Round);
            let inner = if major { 0.77 } else { 0.87 };
            cr.move_to(angle.sin() * radius * inner, -angle.cos() * radius * inner);
            cr.line_to(angle.sin() * radius * 0.93, -angle.cos() * radius * 0.93);
            let _ = cr.stroke();
        }

        let draw_hand = |angle: f64, length: f64, width: f64, r: f64, g: f64, b: f64| {
            cr.set_source_rgba(r, g, b, 1.0);
            cr.set_line_width(width);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(-angle.sin() * radius * 0.12, angle.cos() * radius * 0.12);
            cr.line_to(angle.sin() * radius * length, -angle.cos() * radius * length);
            let _ = cr.stroke();
        };
        let hour_angle = (((now.hour() % 12) as f64) + (now.minute() as f64) / 60.0) * PI / 6.0;
        let min_angle = ((now.minute() as f64) + (now.second() as f64) / 60.0) * PI / 30.0;
        let sec_angle = (now.second() as f64) * PI / 30.0;
        draw_hand(hour_angle, 0.50, 3.4, 0.06, 0.07, 0.10);
        draw_hand(min_angle, 0.72, 2.2, 0.06, 0.07, 0.10);
        draw_hand(sec_angle, 0.78, 1.0, 0.92, 0.32, 0.18);

        cr.set_source_rgba(0.06, 0.07, 0.10, 1.0);
        cr.arc(0.0, 0.0, 3.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
        let _ = cr.restore();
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

pub(crate) fn build_calendar_grid(year: i32, month: u32, today: u32) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(2);
    grid.set_column_spacing(2);
    grid.set_column_homogeneous(true);
    grid.set_vexpand(true);
    for (i, wd) in ["日", "月", "火", "水", "木", "金", "土"].iter().enumerate() {
        let wl = gtk::Label::new(Some(wd));
        wl.add_css_class("ringo-widget-weekday");
        grid.attach(&wl, i as i32, 0, 1, 1);
    }
    let first_wd = chrono::NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.weekday().num_days_from_sunday() as i32)
        .unwrap_or(0);
    let dim = days_in_month(year, month);
    for day in 1..=dim {
        let slot = first_wd + (day as i32 - 1);
        let col = slot % 7;
        let row_idx = 1 + (slot / 7);
        let dl = gtk::Label::new(Some(&day.to_string()));
        dl.add_css_class("ringo-widget-day");
        if day == today {
            dl.add_css_class("ringo-widget-day-today");
        }
        grid.attach(&dl, col, row_idx, 1, 1);
    }
    grid
}

fn build_widget_card(
    item: &WidgetItem,
    zones: &[String],
    px: f64,
    py: f64,
    w: i32,
    h: i32,
    mon_w: f64,
    mon_h: f64,
    glass_cache: GlassBackdropCache,
) -> (gtk::Overlay, gtk::Box, gtk::DrawingArea) {
    let backdrop = make_glass_backdrop(glass_cache, px, py, mon_w, mon_h, CARD_RADIUS);

    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("ringo-widget-card");
    card.set_size_request(w, h);
    card.set_hexpand(false);
    card.set_vexpand(false);

    match item.kind.as_str() {
        "clock" => {
            let title = gtk::Label::new(Some("時計"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let dial = build_analog_clock_dial();
            let now = Local::now();
            let date_lbl = gtk::Label::new(Some(&format!(
                "{}月{}日 {}",
                now.month(),
                now.day(),
                weekday_ja_long(now.weekday())
            )));
            date_lbl.add_css_class("ringo-widget-clock-date");

            if item.size == "medium" {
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

                let wdig = dig.downgrade();
                let wdat = date_lbl.downgrade();
                let mut last_time = dig.text().to_string();
                let mut last_date = date_lbl.text().to_string();
                glib::timeout_add_seconds_local(1, move || {
                    let (Some(dg), Some(dt)) = (wdig.upgrade(), wdat.upgrade()) else {
                        return glib::ControlFlow::Break;
                    };
                    let n = Local::now();
                    let time_str = format!("{:02}:{:02}", n.hour(), n.minute());
                    if time_str != last_time {
                        dg.set_text(&time_str);
                        last_time = time_str;
                    }
                    let date_str = format!(
                        "{}月{}日 {}",
                        n.month(),
                        n.day(),
                        weekday_ja_long(n.weekday())
                    );
                    if date_str != last_date {
                        dt.set_text(&date_str);
                        last_date = date_str;
                    }
                    glib::ControlFlow::Continue
                });
            } else {
                dial.set_vexpand(true);
                date_lbl.set_halign(gtk::Align::Center);
                card.append(&dial);
                card.append(&date_lbl);

                let wd = date_lbl.downgrade();
                glib::timeout_add_seconds_local(30, move || {
                    let Some(d) = wd.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    let n = Local::now();
                    d.set_text(&format!(
                        "{}月{}日 {}",
                        n.month(),
                        n.day(),
                        weekday_ja_long(n.weekday())
                    ));
                    glib::ControlFlow::Continue
                });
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
            let max_zones = if item.size == "medium" { 3 } else { 2 };
            let now_utc = Utc::now();
            let mut time_labels: Vec<(String, gtk::Label)> = Vec::new();
            for z in zones.iter().take(max_zones) {
                let (_, label_name) = sysinfo::resolve_iana_zone(z, now_utc);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                let city = gtk::Label::new(Some(&label_name));
                city.add_css_class("ringo-widget-world-city");
                city.set_xalign(0.0);
                city.set_hexpand(true);
                let t = gtk::Label::new(Some(&sysinfo::format_time_in_zone(z, now_utc)));
                t.add_css_class("ringo-widget-world-time");
                t.set_xalign(1.0);
                row.append(&city);
                row.append(&t);
                rows.append(&row);
                time_labels.push((z.clone(), t));
            }
            card.append(&rows);

            let weak_labels: Vec<(String, glib::WeakRef<gtk::Label>)> = time_labels
                .into_iter()
                .map(|(z, lbl)| (z, lbl.downgrade()))
                .collect();
            glib::timeout_add_seconds_local(15, move || {
                let mut alive = false;
                let now_utc = Utc::now();
                for (z, wl) in &weak_labels {
                    if let Some(lbl) = wl.upgrade() {
                        alive = true;
                        lbl.set_text(&sysinfo::format_time_in_zone(z, now_utc));
                    }
                }
                if alive {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }
        "calendar" => {
            card.add_css_class("ringo-widget-calendar");
            let now = Local::now();
            let year = now.year();
            let month = now.month();
            let today = now.day();

            let header = gtk::Button::with_label(&format!("{year}年 {month}月"));
            header.add_css_class("ringo-widget-cal-title");
            header.set_has_frame(false);
            header.set_halign(gtk::Align::Start);
            header.connect_clicked(|_| {
                if !crate::sysinfo::spawn_detached_app("google-calendar", &[]) {
                    crate::sysinfo::spawn_detached_app("gtk-launch", &["org.nixos.GoogleCalendar"]);
                }
            });
            card.append(&header);

            let grid_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
            grid_slot.set_vexpand(true);
            grid_slot.append(&build_calendar_grid(year, month, today));
            card.append(&grid_slot);

            // Auto-refresh calendar grid when crossing midnight.
            let mut last_ymd = (year, month, today);
            let wh = header.downgrade();
            let wg = grid_slot.downgrade();
            glib::timeout_add_seconds_local(60, move || {
                let (Some(hdr), Some(slot)) = (wh.upgrade(), wg.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                let n = Local::now();
                let ymd = (n.year(), n.month(), n.day());
                if ymd != last_ymd {
                    last_ymd = ymd;
                    hdr.set_label(&format!("{}年 {}月", ymd.0, ymd.1));
                    while let Some(c) = slot.first_child() {
                        slot.remove(&c);
                    }
                    slot.append(&build_calendar_grid(ymd.0, ymd.1, ymd.2));
                }
                glib::ControlFlow::Continue
            });
        }
        "weather" => {
            card.add_css_class("ringo-widget-weather");
            let title = gtk::Label::new(Some("東京"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);

            let mid = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            mid.set_vexpand(true);
            mid.set_valign(gtk::Align::Center);
            let temp_lbl = gtk::Label::new(Some("--°"));
            temp_lbl.add_css_class("ringo-widget-value");
            temp_lbl.set_xalign(0.0);
            temp_lbl.set_hexpand(true);
            let wicon = gtk::Image::from_icon_name("weather-few-clouds-symbolic");
            wicon.set_pixel_size(26);
            mid.append(&temp_lbl);
            mid.append(&wicon);

            let desc_lbl = gtk::Label::new(Some("更新中…"));
            desc_lbl.add_css_class("ringo-widget-caption");
            desc_lbl.set_xalign(0.0);

            card.append(&title);
            card.append(&mid);
            card.append(&desc_lbl);

            let spawn_fetch = |tl: &gtk::Label, dl: &gtk::Label, ic: &gtk::Image| {
                let (tx, rx) = mpsc::channel::<Option<(String, String, String)>>();
                std::thread::Builder::new()
                    .name("ringo-weather".to_string())
                    .spawn(move || {
                        let _ = tx.send(fetch_tokyo_weather());
                    })
                    .ok();
                let wt = tl.downgrade();
                let wd = dl.downgrade();
                let wi = ic.downgrade();
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    let (Some(tl), Some(dl), Some(ic)) = (wt.upgrade(), wd.upgrade(), wi.upgrade())
                    else {
                        return glib::ControlFlow::Break;
                    };
                    match rx.try_recv() {
                        Ok(Some((temp, desc, icon_name))) => {
                            tl.set_text(&temp);
                            dl.set_text(&desc);
                            ic.set_icon_name(Some(&icon_name));
                            glib::ControlFlow::Break
                        }
                        Ok(None) => {
                            dl.set_text("オフライン");
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    }
                });
            };
            spawn_fetch(&temp_lbl, &desc_lbl, &wicon);

            // Refresh every 15 minutes cleanly.
            let wt = temp_lbl.downgrade();
            let wd = desc_lbl.downgrade();
            let wi = wicon.downgrade();
            glib::timeout_add_seconds_local(900, move || {
                let (Some(tl), Some(dl), Some(ic)) = (wt.upgrade(), wd.upgrade(), wi.upgrade())
                else {
                    return glib::ControlFlow::Break;
                };
                spawn_fetch(&tl, &dl, &ic);
                glib::ControlFlow::Continue
            });
        }
        "reminders" => {
            let title = gtk::Label::new(Some("リマインダー"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let items_state = Rc::new(RefCell::new(load_reminders()));
            let scroll = gtk::ScrolledWindow::new();
            scroll.set_vexpand(true);
            scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 3);
            scroll.set_child(Some(&list));
            card.append(&scroll);

            let entry = gtk::Entry::new();
            entry.set_placeholder_text(Some("新規タスクを追加…"));
            {
                let st_e = Rc::clone(&items_state);
                let list_e = list.clone();
                entry.connect_activate(move |e| {
                    let txt = e.text().trim().to_string();
                    if txt.is_empty() {
                        return;
                    }
                    {
                        let mut guard = st_e.borrow_mut();
                        guard.push(ReminderEntry {
                            text: txt,
                            done: false,
                        });
                        save_reminders(&guard);
                    }
                    e.set_text("");
                    rebuild_reminders_list(&list_e, &st_e);
                });
            }
            card.append(&entry);
            rebuild_reminders_list(&list, &items_state);
        }
        "photos" => {
            let photos_dir = load_photos_dir();
            let images: Vec<PathBuf> = fs::read_dir(&photos_dir)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|ext| {
                                        matches!(
                                            ext.to_ascii_lowercase().as_str(),
                                            "jpg" | "jpeg" | "png" | "webp"
                                        )
                                    })
                        })
                        .take(40)
                        .collect()
                })
                .unwrap_or_default();

            if images.is_empty() {
                let title = gtk::Label::new(Some("写真"));
                title.add_css_class("ringo-widget-title");
                title.set_xalign(0.0);
                let ic = gtk::Image::from_icon_name("emblem-photos-symbolic");
                ic.set_pixel_size(36);
                ic.set_vexpand(true);
                let hint = gtk::Label::new(Some("Pictures に画像なし"));
                hint.add_css_class("ringo-widget-caption");
                card.append(&title);
                card.append(&ic);
                card.append(&hint);
            } else {
                let pic = gtk::Picture::new();
                pic.set_content_fit(gtk::ContentFit::Cover);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                pic.set_filename(Some(&images[0]));
                card.set_spacing(0);
                card.append(&pic);

                if images.len() > 1 {
                    let wp = pic.downgrade();
                    let mut idx = 0usize;
                    glib::timeout_add_seconds_local(30, move || {
                        let Some(p) = wp.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        idx = (idx + 1) % images.len();
                        p.set_filename(Some(&images[idx]));
                        glib::ControlFlow::Continue
                    });
                }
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
            card.append(&rows);

            populate_battery_rows(&rows);
            let wr = rows.downgrade();
            let mut last_rev = sysinfo::telemetry_revision();
            glib::timeout_add_seconds_local(5, move || {
                let Some(r) = wr.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let rev = sysinfo::telemetry_revision();
                if rev != last_rev {
                    last_rev = rev;
                    populate_battery_rows(&r);
                }
                glib::ControlFlow::Continue
            });
        }
        "stocks" => {
            let title = gtk::Label::new(Some("株価"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            card.append(&title);

            let rows = gtk::Box::new(gtk::Orientation::Vertical, 4);
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            let loading = gtk::Label::new(Some("市況を取得中…"));
            loading.add_css_class("ringo-widget-caption");
            loading.set_xalign(0.0);
            rows.append(&loading);
            card.append(&rows);

            let max_rows = if item.size == "medium" { 3 } else { 2 };
            let syms: Vec<String> = load_stock_symbols().into_iter().take(max_rows).collect();
            let is_medium = item.size == "medium";
            let spawn_stocks = move |target: &gtk::Box| {
                let syms_bg = syms.clone();
                let (tx, rx) = mpsc::channel::<Vec<StockQuote>>();
                std::thread::Builder::new()
                    .name("ringo-stocks".to_string())
                    .spawn(move || {
                        let quotes: Vec<StockQuote> = syms_bg
                            .iter()
                            .filter_map(|s| fetch_yahoo_quote(s))
                            .collect();
                        let _ = tx.send(quotes);
                    })
                    .ok();
                let wt = target.downgrade();
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    let Some(box_w) = wt.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    match rx.try_recv() {
                        Ok(quotes) => {
                            populate_stock_rows(&box_w, &quotes, is_medium);
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    }
                });
            };
            spawn_stocks(&rows);

            let wr = rows.downgrade();
            glib::timeout_add_seconds_local(300, move || {
                let Some(r) = wr.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                spawn_stocks(&r);
                glib::ControlFlow::Continue
            });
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

    card.set_overflow(gtk::Overflow::Hidden);
    let frame = gtk::Overlay::new();
    frame.add_css_class("ringo-widget-frame");
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(w, h);
    frame.set_child(Some(&backdrop));
    frame.add_overlay(&card);
    frame.set_measure_overlay(&card, true);

    (frame, card, backdrop)
}

fn rebuild_reminders_list(list: &gtk::Box, state: &Rc<RefCell<Vec<ReminderEntry>>>) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let snapshot = state.borrow().clone();
    for (idx, item) in snapshot.iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let chk = gtk::CheckButton::with_label(&item.text);
        chk.set_active(item.done);
        chk.set_hexpand(true);
        chk.add_css_class("ringo-widget-check");
        if item.done {
            chk.add_css_class("done");
        }
        let st_t = Rc::clone(state);
        chk.connect_toggled(move |b| {
            let active = b.is_active();
            if active {
                b.add_css_class("done");
            } else {
                b.remove_css_class("done");
            }
            let mut guard = st_t.borrow_mut();
            if let Some(target) = guard.get_mut(idx) {
                target.done = active;
                save_reminders(&guard);
            }
        });

        let rm = gtk::Button::from_icon_name("window-close-symbolic");
        rm.set_has_frame(false);
        let st_r = Rc::clone(state);
        let list_r = list.clone();
        rm.connect_clicked(move |_| {
            {
                let mut guard = st_r.borrow_mut();
                if idx < guard.len() {
                    guard.remove(idx);
                    save_reminders(&guard);
                }
            }
            rebuild_reminders_list(&list_r, &st_r);
        });

        row.append(&chk);
        row.append(&rm);
        list.append(&row);
    }
}

fn populate_battery_rows(rows: &gtk::Box) {
    while let Some(c) = rows.first_child() {
        rows.remove(&c);
    }
    let bats = sysinfo::snapshot().batteries;
    if bats.is_empty() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let ic = gtk::Image::from_icon_name("ac-adapter-symbolic");
        ic.set_pixel_size(22);
        let lbl = gtk::Label::new(Some("AC 電源接続中\n(デスクトップ)"));
        lbl.add_css_class("ringo-widget-caption");
        lbl.set_xalign(0.0);
        row.append(&ic);
        row.append(&lbl);
        rows.append(&row);
        return;
    }
    for b in bats.iter().take(3) {
        let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let ic = gtk::Image::from_icon_name(&b.icon_name);
        ic.set_pixel_size(15);
        let name = gtk::Label::new(Some(&b.name));
        name.add_css_class("ringo-widget-world-city");
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(pango::EllipsizeMode::End);
        let pct = gtk::Label::new(Some(&format!(
            "{:.0}%{}",
            b.percentage.round(),
            if b.charging { " ⚡" } else { "" }
        )));
        pct.add_css_class("ringo-widget-caption");
        top.append(&ic);
        top.append(&name);
        top.append(&pct);

        let bar = gtk::ProgressBar::new();
        bar.add_css_class("ringo-osd-bar");
        bar.set_fraction((b.percentage / 100.0).clamp(0.0, 1.0));
        col.append(&top);
        col.append(&bar);
        rows.append(&col);
    }
}

fn populate_stock_rows(rows: &gtk::Box, quotes: &[StockQuote], show_sparkline: bool) {
    while let Some(c) = rows.first_child() {
        rows.remove(&c);
    }
    if quotes.is_empty() {
        let off = gtk::Label::new(Some("市況データ未取得"));
        off.add_css_class("ringo-widget-caption");
        off.set_xalign(0.0);
        rows.append(&off);
        return;
    }
    for q in quotes {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let sym = gtk::Label::new(Some(&q.symbol));
        sym.add_css_class("ringo-widget-world-city");
        sym.set_xalign(0.0);
        sym.set_hexpand(true);
        row.append(&sym);

        if show_sparkline && q.series.len() >= 2 {
            let spark = gtk::DrawingArea::new();
            spark.set_content_width(72);
            spark.set_content_height(22);
            let pts = q.series.clone();
            let up = q.change_pct >= 0.0;
            spark.set_draw_func(move |_, cr, w, h| {
                let min_v = pts.iter().copied().fold(f64::INFINITY, f64::min);
                let max_v = pts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let span = (max_v - min_v).max(1e-6);
                if up {
                    cr.set_source_rgba(0.19, 0.82, 0.35, 0.95);
                } else {
                    cr.set_source_rgba(1.0, 0.27, 0.23, 0.95);
                }
                cr.set_line_width(1.6);
                let n = (pts.len() - 1).max(1) as f64;
                for (i, &v) in pts.iter().enumerate() {
                    let x = (i as f64 / n) * (w as f64 - 2.0) + 1.0;
                    let y = (1.0 - (v - min_v) / span) * (h as f64 - 4.0) + 2.0;
                    if i == 0 {
                        cr.move_to(x, y);
                    } else {
                        cr.line_to(x, y);
                    }
                }
                let _ = cr.stroke();
            });
            row.append(&spark);
        }

        let right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        right.set_halign(gtk::Align::End);
        let price = gtk::Label::new(Some(&format!("{:.1}", q.price)));
        price.add_css_class("ringo-widget-caption");
        price.set_xalign(1.0);
        let pct = gtk::Label::new(Some(&format!("{:+.1}%", q.change_pct)));
        pct.add_css_class(if q.change_pct >= 0.0 {
            "ringo-stock-up"
        } else {
            "ringo-stock-down"
        });
        pct.set_xalign(1.0);
        right.append(&price);
        right.append(&pct);
        row.append(&right);
        rows.append(&row);
    }
}

fn fetch_yahoo_quote(symbol: &str) -> Option<StockQuote> {
    let url = format!(
        "https://query1.finance.yahoo.com/v8/finance/chart/{}?interval=15m&range=1d",
        symbol.replace('^', "%5E")
    );
    let out = Command::new("curl")
        .args(["-fsS", "--max-time", "5", "-A", "Mozilla/5.0", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let res = val.get("chart")?.get("result")?.get(0)?;
    let meta = res.get("meta")?;
    let price = meta.get("regularMarketPrice")?.as_f64()?;
    let prev = meta
        .get("chartPreviousClose")
        .or_else(|| meta.get("previousClose"))
        .and_then(|v| v.as_f64())
        .unwrap_or(price);
    let change_pct = if prev > 0.0 {
        (price - prev) / prev * 100.0
    } else {
        0.0
    };
    let series: Vec<f64> = res
        .get("indicators")
        .and_then(|i| i.get("quote"))
        .and_then(|q| q.get(0))
        .and_then(|q| q.get("close"))
        .and_then(|c| c.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_f64()).collect())
        .unwrap_or_default();
    Some(StockQuote {
        symbol: symbol.to_string(),
        price,
        change_pct,
        series,
    })
}

pub(crate) fn fetch_tokyo_weather() -> Option<(String, String, String)> {
    let out = Command::new("curl")
        .args([
            "-fsS",
            "--max-time",
            "5",
            "https://api.open-meteo.com/v1/forecast?latitude=35.6762&longitude=139.6503&current=temperature_2m,weather_code&timezone=Asia%2FTokyo",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let temp = val.get("current")?.get("temperature_2m")?.as_f64()?;
    let code = val
        .get("current")?
        .get("weather_code")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let (desc, icon) = match code {
        0 => ("快晴", "weather-clear-symbolic"),
        1 | 2 => ("晴れ", "weather-few-clouds-symbolic"),
        3 => ("曇り", "weather-overcast-symbolic"),
        45 | 48 => ("霧", "weather-fog-symbolic"),
        51..=57 => ("霧雨", "weather-showers-scattered-symbolic"),
        61..=67 => ("雨", "weather-showers-symbolic"),
        71..=77 => ("雪", "weather-snow-symbolic"),
        80..=82 => ("にわか雨", "weather-showers-symbolic"),
        95..=99 => ("雷雨", "weather-storm-symbolic"),
        _ => ("東京", "weather-few-clouds-symbolic"),
    };
    Some((format!("{:.0}°", temp.round()), desc.to_string(), icon.to_string()))
}

impl WidgetsWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        monitor_name: String,
        monitor_index: usize,
        mon_snap: Option<&MonitorSnapshot>,
        layout: &[WidgetItem],
        zones: &[String],
        dock_fixed: bool,
        glass_cache: GlassBackdropCache,
        desktop: DesktopManager,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Bottom);
        window.set_namespace(Some("ringo-desktop-widgets"));
        window.set_monitor(Some(monitor));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let geo = monitor.geometry();
        let mon_w = mon_snap.map(|m| m.width).unwrap_or_else(|| geo.width().max(1280));
        let mon_h = mon_snap.map(|m| m.height).unwrap_or_else(|| geo.height().max(720));
        window.set_default_size(mon_w, mon_h);

        let canvas = gtk::Fixed::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);

        let rubberband_area = gtk::DrawingArea::new();
        rubberband_area.set_can_target(false);
        rubberband_area.set_hexpand(true);
        rubberband_area.set_vexpand(true);

        let root_overlay = gtk::Overlay::new();
        root_overlay.set_child(Some(&canvas));
        root_overlay.add_overlay(&rubberband_area);
        window.set_child(Some(&root_overlay));

        let mut this = Self {
            monitor_name: monitor_name.clone(),
            monitor_index,
            window: window.clone(),
            canvas: canvas.clone(),
            widget_cards: Vec::new(),
            card_boxes: Vec::new(),
            backdrops: Vec::new(),
            desktop: desktop.clone(),
            last_dims: (0, 0, dock_fixed),
            subdued: false,
        };
        let (widget_rects, widget_meta) =
            this.populate_inner(mon_w, mon_h, dock_fixed, layout, zones, glass_cache);
        desktop.attach_monitor(
            monitor_name.clone(),
            monitor.clone(),
            monitor_index,
            window,
            canvas,
            rubberband_area,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            widget_rects.clone(),
        );
        desktop.update_monitor_layout(
            &monitor_name,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            widget_rects,
            widget_meta,
        );
        this.window.present();
        this
    }

    pub fn populate(
        &mut self,
        mon_w: i32,
        mon_h: i32,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        glass_cache: GlassBackdropCache,
    ) {
        let (rects, meta) = self.populate_inner(mon_w, mon_h, dock_fixed, layout, zones, glass_cache);
        self.desktop.update_monitor_layout(
            &self.monitor_name,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            rects,
            meta,
        );
    }

    fn populate_inner(
        &mut self,
        mon_w: i32,
        mon_h: i32,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        glass_cache: GlassBackdropCache,
    ) -> (Vec<(f64, f64, f64, f64)>, Vec<(String, String, f64, f64, f64, f64)>) {
        self.last_dims = (mon_w, mon_h, dock_fixed);
        self.backdrops.clear();
        self.card_boxes.clear();
        for old in self.widget_cards.drain(..) {
            if old.parent().is_some() {
                self.canvas.remove(&old);
            }
        }

        let mut rects = Vec::new();
        let mut meta = Vec::new();
        for item in layout.iter().filter(|w| w.monitor == self.monitor_index) {
            let (px, py, cw, ch) = compute_widget_geometry(item, mon_w as f64, mon_h as f64, dock_fixed);
            let (frame, card_box, bg) = build_widget_card(
                item,
                zones,
                px,
                py,
                cw as i32,
                ch as i32,
                mon_w as f64,
                mon_h as f64,
                glass_cache.clone(),
            );
            if self.subdued {
                card_box.add_css_class("subdued");
            }
            let rclick = gtk::GestureClick::builder().button(3).build();
            let desk = self.desktop.clone();
            let mon_name = self.monitor_name.clone();
            let wid = item.id.clone();
            let wsz = item.size.clone();
            rclick.connect_pressed(move |gesture, _, lx, ly| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                desk.open_widget_context_menu(&mon_name, wid.clone(), wsz.clone(), px + lx, py + ly);
            });
            frame.add_controller(rclick);

            self.canvas.put(&frame, px, py);
            self.widget_cards.push(frame.upcast());
            self.card_boxes.push(card_box);
            self.backdrops.push(bg);
            rects.push((px, py, cw, ch));
            meta.push((item.id.clone(), item.size.clone(), px, py, cw, ch));
        }
        (rects, meta)
    }

    pub fn set_subdued(&mut self, subdued: bool) {
        if self.subdued == subdued {
            return;
        }
        self.subdued = subdued;
        for c in &self.card_boxes {
            if subdued {
                c.add_css_class("subdued");
            } else {
                c.remove_css_class("subdued");
            }
        }
    }

    pub fn sync_monitor(
        &mut self,
        mon: &MonitorSnapshot,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        glass_cache: GlassBackdropCache,
    ) {
        let dims = (mon.width, mon.height, dock_fixed);
        if self.last_dims != dims {
            self.window.set_default_size(mon.width.max(1), mon.height.max(1));
            self.populate(mon.width, mon.height, dock_fixed, layout, zones, glass_cache);
        }
    }

    pub fn refresh_backdrop(&self) {
        for bg in &self.backdrops {
            bg.queue_draw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_widget_layout_json() {
        let raw = r#"[{"id":"c1","type":"clock","size":"small","monitor":0,"x":0,"y":0.25},{"id":"w1","type":"world-clock","size":"medium","monitor":1,"x":0,"y":0}]"#;
        let items: Vec<WidgetItem> = serde_json::from_str(raw).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, "clock");
        assert_eq!(items[1].monitor, 1);
        assert_eq!(items[1].size, "medium");
    }

    #[test]
    fn widget_geometry_matches_gnome_shell_grid() {
        let world = WidgetItem { id: "a".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: 0.0, y: 0.0 };
        let clock = WidgetItem { id: "b".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.2362002567394095 };
        let cal = WidgetItem { id: "c".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.472400513478819 };
        let weather = WidgetItem { id: "d".into(), kind: "weather".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.7086007702182285 };
        let g0 = compute_widget_geometry(&world, 1920.0, 1080.0, true);
        let g1 = compute_widget_geometry(&clock, 1920.0, 1080.0, true);
        let g2 = compute_widget_geometry(&cal, 1920.0, 1080.0, true);
        let g3 = compute_widget_geometry(&weather, 1920.0, 1080.0, true);
        assert_eq!(g0, (48.0, 48.0, 352.0, 168.0));
        assert_eq!(g1, (48.0, 232.0, 168.0, 168.0));
        assert_eq!(g2, (48.0, 416.0, 168.0, 168.0));
        assert_eq!(g3, (48.0, 600.0, 168.0, 168.0));
    }
}
