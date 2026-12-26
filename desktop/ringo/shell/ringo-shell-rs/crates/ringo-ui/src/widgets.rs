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
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use crate::desktop::DesktopManager;
use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache};
use crate::panel::{LEFT_BAR_WIDTH, PANEL_HEIGHT};
use crate::sysinfo;

pub(crate) const GAP: f64 = 16.0;
pub(crate) const SMALL_W: f64 = 168.0;
pub(crate) const MEDIUM_W: f64 = 352.0;
pub(crate) const CARD_H: f64 = 168.0;
pub(crate) const CARD_RADIUS: f64 = 24.0;
pub(crate) const DOCK_RESERVE_FIXED: f64 = 69.0;
pub(crate) const CELL_STRIDE: f64 = SMALL_W + GAP;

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

struct PlacedWidgetCard {
    id: String,
    kind: String,
    size: String,
    frame: gtk::Overlay,
    card_box: gtk::Box,
    backdrop: gtk::DrawingArea,
    pos: Rc<Cell<(f64, f64)>>,
    width: f64,
    height: f64,
}

#[derive(Default)]
struct DragGuideState {
    snap_rect: Option<(f64, f64, f64, f64)>,
    v_lines: Vec<f64>,
    h_lines: Vec<f64>,
}

struct ActiveWidgetDrag {
    id: String,
    size: String,
    frame: gtk::Overlay,
    card_box: gtk::Box,
    backdrop: gtk::DrawingArea,
    pos: Rc<Cell<(f64, f64)>>,
    orig_px: f64,
    orig_py: f64,
    sibling_rects: Vec<(f64, f64, f64, f64)>,
    active: bool,
}

pub struct WidgetsWindow {
    pub monitor_name: String,
    pub monitor_index: usize,
    pub window: gtk::ApplicationWindow,
    canvas: gtk::Fixed,
    cards: Rc<RefCell<Vec<PlacedWidgetCard>>>,
    desktop: DesktopManager,
    dims: Rc<Cell<(i32, i32, bool)>>,
    last_zones: Vec<String>,
    subdued: bool,
    guide_state: Rc<RefCell<DragGuideState>>,
    guide_area: gtk::DrawingArea,
    drag_state: Rc<RefCell<Option<ActiveWidgetDrag>>>,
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

pub fn load_widget_auto_align() -> bool {
    dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/auto-align")
        .is_some_and(|raw| raw.trim() == "true")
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidgetWorkArea {
    pub area_x: f64,
    pub area_y: f64,
    pub area_w: f64,
    pub area_h: f64,
    pub left: f64,
    pub top: f64,
    pub usable_w: f64,
    pub usable_h: f64,
    pub grid_cols: i32,
    pub grid_rows: i32,
}

impl WidgetWorkArea {
    /// Computes the usable widget placement region and 184px grid dimensions for a monitor.
    pub fn compute(mon_w: f64, mon_h: f64, dock_fixed: bool) -> Self {
        let area_x = LEFT_BAR_WIDTH as f64;
        let area_y = PANEL_HEIGHT as f64;
        let dock_reserve = if dock_fixed { DOCK_RESERVE_FIXED } else { 0.0 };
        let area_w = (mon_w - area_x).max(320.0);
        let area_h = (mon_h - area_y - dock_reserve).max(200.0);
        let left = area_x + GAP;
        let top = area_y + GAP;
        let usable_w = (area_w - 2.0 * GAP).max(1.0);
        let usable_h = (area_h - 2.0 * GAP).max(1.0);
        let grid_cols = (((usable_w + GAP) / CELL_STRIDE).floor() as i32).max(1);
        let grid_rows = (((usable_h + GAP) / CELL_STRIDE).floor() as i32).max(1);
        Self {
            area_x,
            area_y,
            area_w,
            area_h,
            left,
            top,
            usable_w,
            usable_h,
            grid_cols,
            grid_rows,
        }
    }

    pub fn card_dims(&self, size: &str) -> (f64, f64) {
        let base_w = if size == "medium" { MEDIUM_W } else { SMALL_W };
        (base_w.min(self.usable_w).max(1.0), CARD_H.min(self.usable_h).max(1.0))
    }

    pub fn col_span(&self, size: &str) -> i32 {
        (if size == "medium" { 2 } else { 1 }).min(self.grid_cols).max(1)
    }

    pub fn travel(&self, size: &str) -> (f64, f64) {
        let (w, h) = self.card_dims(size);
        ((self.usable_w - w).max(0.0), (self.usable_h - h).max(0.0))
    }

    pub fn normalized_to_pixel(&self, size: &str, nx: f64, ny: f64) -> (f64, f64, f64, f64) {
        let (w, h) = self.card_dims(size);
        let (tx, ty) = self.travel(size);
        let px = (self.left + nx.clamp(0.0, 1.0) * tx).round();
        let py = (self.top + ny.clamp(0.0, 1.0) * ty).round();
        (px, py, w.round(), h.round())
    }

    pub fn clamp_pixel(&self, size: &str, px: f64, py: f64) -> (f64, f64) {
        let (tx, ty) = self.travel(size);
        let x = px.clamp(self.left, self.left + tx).round();
        let y = py.clamp(self.top, self.top + ty).round();
        (x, y)
    }

    pub fn pixel_to_normalized(&self, size: &str, px: f64, py: f64) -> (f64, f64) {
        let (cx, cy) = self.clamp_pixel(size, px, py);
        let (tx, ty) = self.travel(size);
        let nx = if tx > 0.5 {
            ((cx - self.left) / tx).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ny = if ty > 0.5 {
            ((cy - self.top) / ty).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (nx, ny)
    }

    pub fn cell_to_pixel(&self, col: i32, row: i32, size: &str) -> (f64, f64) {
        let span = self.col_span(size);
        let c = col.clamp(0, (self.grid_cols - span).max(0));
        let r = row.clamp(0, (self.grid_rows - 1).max(0));
        let px = self.left + (c as f64) * CELL_STRIDE;
        let py = self.top + (r as f64) * CELL_STRIDE;
        self.clamp_pixel(size, px, py)
    }

    pub fn pixel_to_nearest_cell(&self, px: f64, py: f64, size: &str) -> (i32, i32) {
        let (cx, cy) = self.clamp_pixel(size, px, py);
        let span = self.col_span(size);
        let max_col = (self.grid_cols - span).max(0);
        let max_row = (self.grid_rows - 1).max(0);
        let col = (((cx - self.left) / CELL_STRIDE).round() as i32).clamp(0, max_col);
        let row = (((cy - self.top) / CELL_STRIDE).round() as i32).clamp(0, max_row);
        (col, row)
    }

    pub fn snap_pixel_rect(&self, px: f64, py: f64, size: &str) -> (f64, f64, f64, f64) {
        let (col, row) = self.pixel_to_nearest_cell(px, py, size);
        let (sx, sy) = self.cell_to_pixel(col, row, size);
        let (w, h) = self.card_dims(size);
        (sx, sy, w.round(), h.round())
    }
}

/// Exact coordinate math mirrored from `apps/ringo-shell-hotpath-rs/crates/hotpath-core/src/widgets_stocks.rs`.
pub fn compute_widget_geometry(
    item: &WidgetItem,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> (f64, f64, f64, f64) {
    WidgetWorkArea::compute(mon_w, mon_h, dock_fixed).normalized_to_pixel(&item.size, item.x, item.y)
}

fn fits_at(
    occupied: &HashSet<(i32, i32)>,
    col: i32,
    row: i32,
    span: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> bool {
    if col < 0 || row < 0 || row >= grid_rows || col + span > grid_cols {
        return false;
    }
    (0..span).all(|dc| !occupied.contains(&(col + dc, row)))
}

fn mark_cells(occupied: &mut HashSet<(i32, i32)>, col: i32, row: i32, span: i32) {
    for dc in 0..span {
        occupied.insert((col + dc, row));
    }
}

fn find_nearest_free_cell(
    occupied: &HashSet<(i32, i32)>,
    target_col: i32,
    target_row: i32,
    span: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> Option<(i32, i32)> {
    let max_col = (grid_cols - span).max(0);
    let mut best: Option<(i32, i32, i32)> = None;
    for col in 0..=max_col {
        for row in 0..grid_rows {
            if !fits_at(occupied, col, row, span, grid_cols, grid_rows) {
                continue;
            }
            let dc = col - target_col;
            let dr = row - target_row;
            let cand = (dc * dc + dr * dr, col, row);
            if best.is_none_or(|b| cand < b) {
                best = Some(cand);
            }
        }
    }
    best.map(|(_, c, r)| (c, r))
}

fn find_first_packed_cell(
    occupied: &HashSet<(i32, i32)>,
    span: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> Option<(i32, i32)> {
    let max_col = (grid_cols - span).max(0);
    for col in 0..=max_col {
        for row in 0..grid_rows {
            if fits_at(occupied, col, row, span, grid_cols, grid_rows) {
                return Some((col, row));
            }
        }
    }
    None
}

fn spans_collide(c1: i32, r1: i32, s1: i32, c2: i32, r2: i32, s2: i32) -> bool {
    r1 == r2 && c1 < c2 + s2 && c2 < c1 + s1
}

/// Moves a widget freely to clamped pixel coordinates `(target_px, target_py)` without grid snapping.
#[allow(clippy::too_many_arguments)]
pub fn move_widget_freely(
    items: &mut [WidgetItem],
    monitor_idx: usize,
    widget_id: &str,
    target_px: f64,
    target_py: f64,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items
        .iter()
        .position(|w| w.id == widget_id && w.monitor == monitor_idx)
        .or_else(|| items.iter().position(|w| w.id == widget_id))
    else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (nx, ny) = area.pixel_to_normalized(&items[idx].size, target_px, target_py);
    items[idx].x = nx;
    items[idx].y = ny;
    true
}

/// Drops a widget onto its nearest grid cell with 1-to-1 swap or nearest-free-cell collision resolution.
#[allow(clippy::too_many_arguments)]
pub fn snap_widget_drop(
    items: &mut [WidgetItem],
    monitor_idx: usize,
    widget_id: &str,
    target_px: f64,
    target_py: f64,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(drag_idx) = items
        .iter()
        .position(|w| w.id == widget_id && w.monitor == monitor_idx)
        .or_else(|| items.iter().position(|w| w.id == widget_id))
    else {
        return false;
    };

    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let drag_size = items[drag_idx].size.clone();
    let drag_span = area.col_span(&drag_size);
    let (orig_px, orig_py, _, _) =
        area.normalized_to_pixel(&drag_size, items[drag_idx].x, items[drag_idx].y);
    let orig_cell = area.pixel_to_nearest_cell(orig_px, orig_py, &drag_size);
    let target_cell = area.pixel_to_nearest_cell(target_px, target_py, &drag_size);

    let mut other_sorted: Vec<(usize, i32, i32, i32)> = items
        .iter()
        .enumerate()
        .filter(|&(i, w)| i != drag_idx && w.monitor == monitor_idx)
        .map(|(i, w)| {
            let (px, py, _, _) = area.normalized_to_pixel(&w.size, w.x, w.y);
            (i, px.round() as i32, py.round() as i32, i as i32)
        })
        .collect();
    other_sorted.sort_by_key(|&(_, px, py, idx)| (px, py, idx));

    let mut base_occ = HashSet::<(i32, i32)>::new();
    let mut other_cells: Vec<(usize, i32, i32, i32)> = Vec::with_capacity(other_sorted.len());
    for (i, _, _, _) in other_sorted {
        let span = area.col_span(&items[i].size);
        let (px, py, _, _) = area.normalized_to_pixel(&items[i].size, items[i].x, items[i].y);
        let desired = area.pixel_to_nearest_cell(px, py, &items[i].size);
        let cell = find_nearest_free_cell(
            &base_occ,
            desired.0,
            desired.1,
            span,
            area.grid_cols,
            area.grid_rows,
        )
        .or_else(|| find_first_packed_cell(&base_occ, span, area.grid_cols, area.grid_rows))
        .unwrap_or(desired);
        mark_cells(&mut base_occ, cell.0, cell.1, span);
        other_cells.push((i, cell.0, cell.1, span));
    }

    let colliding: Vec<usize> = other_cells
        .iter()
        .enumerate()
        .filter(|&(_, &(_, c, r, s))| {
            spans_collide(target_cell.0, target_cell.1, drag_span, c, r, s)
        })
        .map(|(pos, _)| pos)
        .collect();

    if colliding.len() == 1 {
        let ci = colliding[0];
        let other_span = other_cells[ci].3;
        let mut occ = HashSet::<(i32, i32)>::new();
        mark_cells(&mut occ, target_cell.0, target_cell.1, drag_span);
        for (pos, &(_, c, r, s)) in other_cells.iter().enumerate() {
            if pos != ci {
                mark_cells(&mut occ, c, r, s);
            }
        }
        if fits_at(&occ, orig_cell.0, orig_cell.1, other_span, area.grid_cols, area.grid_rows) {
            other_cells[ci].1 = orig_cell.0;
            other_cells[ci].2 = orig_cell.1;
        } else {
            let reloc = find_nearest_free_cell(
                &occ,
                other_cells[ci].1,
                other_cells[ci].2,
                other_span,
                area.grid_cols,
                area.grid_rows,
            )
            .or_else(|| find_first_packed_cell(&occ, other_span, area.grid_cols, area.grid_rows))
            .unwrap_or((0, 0));
            other_cells[ci].1 = reloc.0;
            other_cells[ci].2 = reloc.1;
        }
    } else if !colliding.is_empty() {
        let mut occ = HashSet::<(i32, i32)>::new();
        mark_cells(&mut occ, target_cell.0, target_cell.1, drag_span);
        for (pos, &(_, c, r, s)) in other_cells.iter().enumerate() {
            if !colliding.contains(&pos) {
                mark_cells(&mut occ, c, r, s);
            }
        }
        for ci in colliding {
            let (_, cc, cr, cspan) = other_cells[ci];
            let reloc = find_nearest_free_cell(
                &occ,
                cc,
                cr,
                cspan,
                area.grid_cols,
                area.grid_rows,
            )
            .or_else(|| find_first_packed_cell(&occ, cspan, area.grid_cols, area.grid_rows))
            .unwrap_or((0, 0));
            mark_cells(&mut occ, reloc.0, reloc.1, cspan);
            other_cells[ci].1 = reloc.0;
            other_cells[ci].2 = reloc.1;
        }
    }

    let (dpx, dpy) = area.cell_to_pixel(target_cell.0, target_cell.1, &drag_size);
    let (dnx, dny) = area.pixel_to_normalized(&drag_size, dpx, dpy);
    items[drag_idx].x = dnx;
    items[drag_idx].y = dny;

    for (idx, col, row, _) in other_cells {
        let (px, py) = area.cell_to_pixel(col, row, &items[idx].size);
        let (nx, ny) = area.pixel_to_normalized(&items[idx].size, px, py);
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Packs and aligns all widgets on `monitor_idx` cleanly onto the grid in reading order.
pub fn auto_arrange_monitor_widgets(
    items: &mut [WidgetItem],
    monitor_idx: usize,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mut entries: Vec<(usize, i32, i32, i32, i32)> = items
        .iter()
        .enumerate()
        .filter(|(_, w)| w.monitor == monitor_idx)
        .map(|(i, w)| {
            let (px, py, _, _) = area.normalized_to_pixel(&w.size, w.x, w.y);
            let (col, row) = area.pixel_to_nearest_cell(px, py, &w.size);
            (i, col, row, px.round() as i32, py.round() as i32)
        })
        .collect();
    if entries.is_empty() {
        return false;
    }
    entries.sort_by_key(|&(i, col, row, px, py)| (col, row, px, py, i));

    let mut occupied = HashSet::<(i32, i32)>::new();
    for (idx, _, _, _, _) in entries {
        let span = area.col_span(&items[idx].size);
        let (col, row) =
            find_first_packed_cell(&occupied, span, area.grid_cols, area.grid_rows).unwrap_or((0, 0));
        mark_cells(&mut occupied, col, row, span);
        let (px, py) = area.cell_to_pixel(col, row, &items[idx].size);
        let (nx, ny) = area.pixel_to_normalized(&items[idx].size, px, py);
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Snaps all widgets on `monitor_idx` to their nearest non-overlapping grid cells.
pub fn snap_all_monitor_widgets_to_grid(
    items: &mut [WidgetItem],
    monitor_idx: usize,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
    anchor_id: Option<&str>,
) -> bool {
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mut entries: Vec<(usize, bool, i32, i32)> = items
        .iter()
        .enumerate()
        .filter(|(_, w)| w.monitor == monitor_idx)
        .map(|(i, w)| {
            let (px, py, _, _) = area.normalized_to_pixel(&w.size, w.x, w.y);
            let is_anchor = anchor_id.is_some_and(|aid| aid == w.id);
            (i, is_anchor, px.round() as i32, py.round() as i32)
        })
        .collect();
    if entries.is_empty() {
        return false;
    }
    entries.sort_by_key(|&(i, is_anchor, px, py)| (!is_anchor, px, py, i));

    let mut occupied = HashSet::<(i32, i32)>::new();
    for (idx, _, _, _) in entries {
        let span = area.col_span(&items[idx].size);
        let (px, py, _, _) = area.normalized_to_pixel(&items[idx].size, items[idx].x, items[idx].y);
        let desired = area.pixel_to_nearest_cell(px, py, &items[idx].size);
        let (col, row) = find_nearest_free_cell(
            &occupied,
            desired.0,
            desired.1,
            span,
            area.grid_cols,
            area.grid_rows,
        )
        .or_else(|| find_first_packed_cell(&occupied, span, area.grid_cols, area.grid_rows))
        .unwrap_or((0, 0));
        mark_cells(&mut occupied, col, row, span);
        let (spx, spy) = area.cell_to_pixel(col, row, &items[idx].size);
        let (nx, ny) = area.pixel_to_normalized(&items[idx].size, spx, spy);
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Resizes a widget while keeping its pixel origin clamped and resolving overlaps if `auto_align` is active.
pub fn resize_widget_in_layout(
    items: &mut [WidgetItem],
    widget_id: &str,
    new_size: &str,
    auto_align: bool,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mon_idx = items[idx].monitor;
    let (cur_px, cur_py, _, _) =
        area.normalized_to_pixel(&items[idx].size, items[idx].x, items[idx].y);
    items[idx].size = new_size.to_string();
    let (nx, ny) = area.pixel_to_normalized(new_size, cur_px, cur_py);
    items[idx].x = nx;
    items[idx].y = ny;
    if auto_align {
        snap_all_monitor_widgets_to_grid(items, mon_idx, mon_w, mon_h, dock_fixed, Some(widget_id));
    }
    true
}

/// Computes visual-only alignment guide coordinates when dragging a widget near sibling edges/workarea bounds.
pub fn compute_free_drag_guides(
    drag_rect: (f64, f64, f64, f64),
    sibling_rects: &[(f64, f64, f64, f64)],
    area: &WidgetWorkArea,
) -> (Vec<f64>, Vec<f64>) {
    const THRESHOLD: f64 = 2.5;
    let (dx, dy, dw, dh) = drag_rect;
    let drag_xs = [dx, dx + dw * 0.5, dx + dw];
    let drag_ys = [dy, dy + dh * 0.5, dy + dh];

    let mut targets_x = vec![area.left, area.left + area.usable_w];
    let mut targets_y = vec![area.top, area.top + area.usable_h];
    for &(sx, sy, sw, sh) in sibling_rects {
        targets_x.push(sx);
        targets_x.push(sx + sw * 0.5);
        targets_x.push(sx + sw);
        targets_y.push(sy);
        targets_y.push(sy + sh * 0.5);
        targets_y.push(sy + sh);
    }

    let mut v_lines: Vec<f64> = Vec::new();
    for &tx in &targets_x {
        if drag_xs.iter().any(|&x| (x - tx).abs() <= THRESHOLD)
            && !v_lines.iter().any(|&ex| (ex - tx).abs() <= 1.0)
        {
            v_lines.push(tx.round());
        }
    }

    let mut h_lines: Vec<f64> = Vec::new();
    for &ty in &targets_y {
        if drag_ys.iter().any(|&y| (y - ty).abs() <= THRESHOLD)
            && !h_lines.iter().any(|&ey| (ey - ty).abs() <= 1.0)
        {
            h_lines.push(ty.round());
        }
    }

    (v_lines, h_lines)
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

#[allow(clippy::too_many_arguments)]
fn build_widget_card(
    item: &WidgetItem,
    zones: &[String],
    pos: Rc<Cell<(f64, f64)>>,
    w: i32,
    h: i32,
    mon_w: f64,
    mon_h: f64,
    glass_cache: GlassBackdropCache,
) -> (gtk::Overlay, gtk::Box, gtk::DrawingArea) {
    let pos_bg = Rc::clone(&pos);
    let backdrop = make_dynamic_glass_backdrop(glass_cache, CARD_RADIUS, move |_w, _h| {
        let (cx, cy) = pos_bg.get();
        (cx, cy, mon_w, mon_h)
    });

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
            header.set_cursor_from_name(Some("pointer"));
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
    frame.set_cursor_from_name(Some("grab"));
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

fn is_interactive_descendant(picked: &gtk::Widget, root: &gtk::Widget) -> bool {
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if w == *root {
            return false;
        }
        if w.is::<gtk::Entry>()
            || w.is::<gtk::Text>()
            || w.is::<gtk::CheckButton>()
            || w.is::<gtk::Button>()
            || w.is::<gtk::Scrollbar>()
            || w.is::<gtk::Switch>()
            || w.is::<gtk::Scale>()
            || w.is::<gtk::Editable>()
        {
            return true;
        }
        cur = w.parent();
    }
    false
}

fn find_card_index_for_picked(cards: &[PlacedWidgetCard], picked: &gtk::Widget) -> Option<usize> {
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if let Some(idx) = cards
            .iter()
            .position(|c| *c.frame.upcast_ref::<gtk::Widget>() == w)
        {
            return Some(idx);
        }
        cur = w.parent();
    }
    None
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

        let guide_area = gtk::DrawingArea::new();
        guide_area.set_can_target(false);
        guide_area.set_hexpand(true);
        guide_area.set_vexpand(true);

        let guide_state = Rc::new(RefCell::new(DragGuideState::default()));
        {
            let gs_draw = Rc::clone(&guide_state);
            let desk_draw = desktop.clone();
            guide_area.set_draw_func(move |_, cr, w, h| {
                let st = gs_draw.borrow();
                if st.snap_rect.is_none() && st.v_lines.is_empty() && st.h_lines.is_empty() {
                    return;
                }
                let [r, g, b] = desk_draw.accent_rgb();
                if let Some((sx, sy, sw, sh)) = st.snap_rect {
                    crate::glass::rounded_rect_path(
                        cr,
                        sx + 1.0,
                        sy + 1.0,
                        (sw - 2.0).max(1.0),
                        (sh - 2.0).max(1.0),
                        CARD_RADIUS,
                    );
                    cr.set_source_rgba(r, g, b, 0.14);
                    let _ = cr.fill_preserve();
                    cr.set_line_width(2.0);
                    cr.set_source_rgba(r, g, b, 0.85);
                    let _ = cr.stroke();
                }
                if !st.v_lines.is_empty() || !st.h_lines.is_empty() {
                    cr.set_line_width(1.0);
                    cr.set_source_rgba(r, g, b, 0.55);
                    for &vx in &st.v_lines {
                        cr.move_to(vx + 0.5, 0.0);
                        cr.line_to(vx + 0.5, h as f64);
                        let _ = cr.stroke();
                    }
                    for &hy in &st.h_lines {
                        cr.move_to(0.0, hy + 0.5);
                        cr.line_to(w as f64, hy + 0.5);
                        let _ = cr.stroke();
                    }
                }
            });
        }

        let root_overlay = gtk::Overlay::new();
        root_overlay.set_child(Some(&canvas));
        root_overlay.add_overlay(&rubberband_area);
        root_overlay.add_overlay(&guide_area);
        window.set_child(Some(&root_overlay));

        let cards: Rc<RefCell<Vec<PlacedWidgetCard>>> = Rc::new(RefCell::new(Vec::new()));
        let dims = Rc::new(Cell::new((0, 0, dock_fixed)));
        let drag_state: Rc<RefCell<Option<ActiveWidgetDrag>>> = Rc::new(RefCell::new(None));

        // Attach widget drag controller on the stationary `canvas` (never on moving `frame`)
        // so moving `frame` never shifts the gesture's local coordinate origin mid-drag.
        let widget_drag = gtk::GestureDrag::builder().button(1).build();
        {
            let canvas_b = canvas.clone();
            let cards_b = Rc::clone(&cards);
            let drag_b = Rc::clone(&drag_state);
            widget_drag.connect_drag_begin(move |gesture, sx, sy| {
                let Some(picked) = canvas_b.pick(sx, sy, gtk::PickFlags::DEFAULT) else {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                };
                let cards_ref = cards_b.borrow();
                let Some(card_idx) = find_card_index_for_picked(&cards_ref, &picked) else {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                };
                let card = &cards_ref[card_idx];
                if is_interactive_descendant(&picked, card.frame.upcast_ref()) {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                let (orig_px, orig_py) = card.pos.get();
                let sibling_rects: Vec<(f64, f64, f64, f64)> = cards_ref
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| i != card_idx)
                    .map(|(_, c)| {
                        let (cx, cy) = c.pos.get();
                        (cx, cy, c.width, c.height)
                    })
                    .collect();
                *drag_b.borrow_mut() = Some(ActiveWidgetDrag {
                    id: card.id.clone(),
                    size: card.size.clone(),
                    frame: card.frame.clone(),
                    card_box: card.card_box.clone(),
                    backdrop: card.backdrop.clone(),
                    pos: Rc::clone(&card.pos),
                    orig_px,
                    orig_py,
                    sibling_rects,
                    active: false,
                });
            });
        }
        {
            let canvas_u = canvas.clone();
            let drag_u = Rc::clone(&drag_state);
            let dims_u = Rc::clone(&dims);
            let desk_u = desktop.clone();
            let guide_u = Rc::clone(&guide_state);
            let guide_area_u = guide_area.clone();
            widget_drag.connect_drag_update(move |gesture, dx, dy| {
                let mut guard = drag_u.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return;
                };
                if !st.active {
                    if dx.hypot(dy) < 6.0 {
                        return;
                    }
                    st.active = true;
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    desk_u.close_menu();
                    if let Some(last) = canvas_u.last_child() {
                        if last != *st.frame.upcast_ref::<gtk::Widget>() {
                            st.frame.insert_after(&canvas_u, Some(&last));
                        }
                    }
                    st.frame.add_css_class("dragging");
                    st.card_box.add_css_class("dragging");
                    st.frame.set_cursor_from_name(Some("grabbing"));
                }
                let (mw, mh, dock_fixed) = dims_u.get();
                let area = WidgetWorkArea::compute(mw.max(1) as f64, mh.max(1) as f64, dock_fixed);
                let (nx, ny) = area.clamp_pixel(&st.size, st.orig_px + dx, st.orig_py + dy);
                st.pos.set((nx, ny));
                canvas_u.move_(&st.frame, nx, ny);
                st.backdrop.queue_draw();

                let shift = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                let snap_active = shift || desk_u.widget_auto_align();
                let mut gs = guide_u.borrow_mut();
                if snap_active {
                    gs.snap_rect = Some(area.snap_pixel_rect(nx, ny, &st.size));
                    gs.v_lines.clear();
                    gs.h_lines.clear();
                } else {
                    let (cw, ch) = area.card_dims(&st.size);
                    let (vl, hl) = compute_free_drag_guides(
                        (nx, ny, cw.round(), ch.round()),
                        &st.sibling_rects,
                        &area,
                    );
                    gs.snap_rect = None;
                    gs.v_lines = vl;
                    gs.h_lines = hl;
                }
                drop(gs);
                guide_area_u.queue_draw();
            });
        }
        {
            let drag_e = Rc::clone(&drag_state);
            let dims_e = Rc::clone(&dims);
            let desk_e = desktop.clone();
            let mon_e = monitor_name.clone();
            let guide_e = Rc::clone(&guide_state);
            let guide_area_e = guide_area.clone();
            widget_drag.connect_drag_end(move |gesture, dx, dy| {
                {
                    let mut gs = guide_e.borrow_mut();
                    gs.snap_rect = None;
                    gs.v_lines.clear();
                    gs.h_lines.clear();
                }
                guide_area_e.queue_draw();

                let Some(st) = drag_e.borrow_mut().take() else {
                    return;
                };
                st.frame.remove_css_class("dragging");
                st.card_box.remove_css_class("dragging");
                st.frame.set_cursor_from_name(Some("grab"));
                if !st.active {
                    return;
                }
                let (mw, mh, dock_fixed) = dims_e.get();
                let area = WidgetWorkArea::compute(mw.max(1) as f64, mh.max(1) as f64, dock_fixed);
                let (fx, fy) = area.clamp_pixel(&st.size, st.orig_px + dx, st.orig_py + dy);
                let shift = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                desk_e.handle_widget_drag_finished(&mon_e, &st.id, fx, fy, shift);
            });
        }
        {
            let canvas_c = canvas.clone();
            let drag_c = Rc::clone(&drag_state);
            let guide_c = Rc::clone(&guide_state);
            let guide_area_c = guide_area.clone();
            widget_drag.connect_cancel(move |_, _| {
                {
                    let mut gs = guide_c.borrow_mut();
                    gs.snap_rect = None;
                    gs.v_lines.clear();
                    gs.h_lines.clear();
                }
                guide_area_c.queue_draw();

                let Some(st) = drag_c.borrow_mut().take() else {
                    return;
                };
                st.frame.remove_css_class("dragging");
                st.card_box.remove_css_class("dragging");
                st.frame.set_cursor_from_name(Some("grab"));
                if st.active {
                    st.pos.set((st.orig_px, st.orig_py));
                    canvas_c.move_(&st.frame, st.orig_px, st.orig_py);
                    st.backdrop.queue_draw();
                }
            });
        }
        canvas.add_controller(widget_drag);

        let mut this = Self {
            monitor_name: monitor_name.clone(),
            monitor_index,
            window: window.clone(),
            canvas: canvas.clone(),
            cards,
            desktop: desktop.clone(),
            dims,
            last_zones: Vec::new(),
            subdued: false,
            guide_state,
            guide_area,
            drag_state,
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

    pub fn last_dims(&self) -> (i32, i32) {
        let (w, h, _) = self.dims.get();
        (w.max(1280), h.max(720))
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
        let mon_items: Vec<&WidgetItem> = layout
            .iter()
            .filter(|w| w.monitor == self.monitor_index)
            .collect();

        let unique_ids = {
            let mut seen = HashSet::with_capacity(mon_items.len());
            mon_items.iter().all(|w| seen.insert(w.id.as_str()))
        };

        let can_reuse_in_place = unique_ids
            && self.dims.get() == (mon_w, mon_h, dock_fixed)
            && self.last_zones == zones
            && {
                let cards = self.cards.borrow();
                cards.len() == mon_items.len()
                    && cards
                        .iter()
                        .zip(mon_items.iter())
                        .all(|(c, item)| c.id == item.id && c.kind == item.kind && c.size == item.size)
            };

        if can_reuse_in_place {
            let mut rects = Vec::with_capacity(mon_items.len());
            let mut meta = Vec::with_capacity(mon_items.len());
            for (card, item) in self.cards.borrow_mut().iter_mut().zip(mon_items.iter()) {
                let (px, py, cw, ch) =
                    compute_widget_geometry(item, mon_w as f64, mon_h as f64, dock_fixed);
                let (cur_x, cur_y) = card.pos.get();
                if (cur_x - px).abs() > 0.5 || (cur_y - py).abs() > 0.5 {
                    self.canvas.move_(&card.frame, px, py);
                    card.pos.set((px, py));
                    card.backdrop.queue_draw();
                }
                card.width = cw;
                card.height = ch;
                rects.push((px, py, cw, ch));
                meta.push((item.id.clone(), item.size.clone(), px, py, cw, ch));
            }
            return (rects, meta);
        }

        // Full rebuild path when monitor size, world zones, or widget membership/sizes change.
        *self.drag_state.borrow_mut() = None;
        {
            let mut gs = self.guide_state.borrow_mut();
            gs.snap_rect = None;
            gs.v_lines.clear();
            gs.h_lines.clear();
        }
        self.guide_area.queue_draw();

        self.dims.set((mon_w, mon_h, dock_fixed));
        self.last_zones = zones.to_vec();
        for old in self.cards.borrow_mut().drain(..) {
            if old.frame.parent().is_some() {
                self.canvas.remove(&old.frame);
            }
        }

        let mut rects = Vec::with_capacity(mon_items.len());
        let mut meta = Vec::with_capacity(mon_items.len());
        let mut new_cards = Vec::with_capacity(mon_items.len());
        for item in mon_items {
            let (px, py, cw, ch) =
                compute_widget_geometry(item, mon_w as f64, mon_h as f64, dock_fixed);
            let pos = Rc::new(Cell::new((px, py)));
            let (frame, card_box, bg) = build_widget_card(
                item,
                zones,
                Rc::clone(&pos),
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
            let pos_rc = Rc::clone(&pos);
            rclick.connect_pressed(move |gesture, _, lx, ly| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let (cx, cy) = pos_rc.get();
                desk.open_widget_context_menu(&mon_name, wid.clone(), wsz.clone(), cx + lx, cy + ly);
            });
            frame.add_controller(rclick);

            self.canvas.put(&frame, px, py);
            new_cards.push(PlacedWidgetCard {
                id: item.id.clone(),
                kind: item.kind.clone(),
                size: item.size.clone(),
                frame,
                card_box,
                backdrop: bg,
                pos,
                width: cw,
                height: ch,
            });
            rects.push((px, py, cw, ch));
            meta.push((item.id.clone(), item.size.clone(), px, py, cw, ch));
        }
        *self.cards.borrow_mut() = new_cards;
        (rects, meta)
    }

    pub fn set_subdued(&mut self, subdued: bool) {
        if self.subdued == subdued {
            return;
        }
        self.subdued = subdued;
        for c in self.cards.borrow().iter() {
            if subdued {
                c.card_box.add_css_class("subdued");
            } else {
                c.card_box.remove_css_class("subdued");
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
        if self.dims.get() != dims {
            self.window.set_default_size(mon.width.max(1), mon.height.max(1));
            self.populate(mon.width, mon.height, dock_fixed, layout, zones, glass_cache);
        }
    }

    pub fn refresh_backdrop(&self) {
        for c in self.cards.borrow().iter() {
            c.backdrop.queue_draw();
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

    fn rects_overlap(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
        a.0 < b.0 + b.2 && a.0 + a.2 > b.0 && a.1 < b.1 + b.3 && a.1 + a.3 > b.1
    }

    fn assert_no_overlaps(items: &[WidgetItem], mon: usize, mw: f64, mh: f64, dock_fixed: bool) {
        let rects: Vec<(f64, f64, f64, f64)> = items
            .iter()
            .filter(|w| w.monitor == mon)
            .map(|w| compute_widget_geometry(w, mw, mh, dock_fixed))
            .collect();
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(
                    !rects_overlap(rects[i], rects[j]),
                    "widgets {i} ({:?}) and {j} ({:?}) overlap",
                    rects[i],
                    rects[j]
                );
            }
        }
    }

    #[test]
    fn workarea_roundtrip_and_clamping() {
        for dock_fixed in [true, false] {
            let area = WidgetWorkArea::compute(1920.0, 1080.0, dock_fixed);
            for size in ["small", "medium"] {
                let (nx, ny) = area.pixel_to_normalized(size, 317.0, 293.0);
                let (px, py, w, h) = area.normalized_to_pixel(size, nx, ny);
                assert!((px - 317.0).abs() <= 1.0);
                assert!((py - 293.0).abs() <= 1.0);
                assert_eq!(w, if size == "medium" { MEDIUM_W } else { SMALL_W });
                assert_eq!(h, CARD_H);

                let (cmin_x, cmin_y) = area.clamp_pixel(size, -100.0, -50.0);
                assert_eq!((cmin_x, cmin_y), (48.0, 48.0));

                let (cmax_x, cmax_y) = area.clamp_pixel(size, 5000.0, 5000.0);
                assert!(cmax_x + w <= 1920.0 - GAP + 1.0);
                assert!(cmax_y + h <= 1080.0 - (if dock_fixed { DOCK_RESERVE_FIXED } else { 0.0 }) - GAP + 1.0);
            }
        }
    }

    #[test]
    fn move_widget_freely_places_arbitrary_pixels_and_clamps() {
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0 },
            WidgetItem { id: "b".into(), kind: "weather".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.0 },
        ];
        assert!(move_widget_freely(&mut items, 0, "a", 312.0, 275.0, 1920.0, 1080.0, true));
        let ga = compute_widget_geometry(&items[0], 1920.0, 1080.0, true);
        assert!((ga.0 - 312.0).abs() <= 1.0);
        assert!((ga.1 - 275.0).abs() <= 1.0);
        assert_eq!((items[1].x, items[1].y), (0.0, 0.0));
    }

    #[test]
    fn snap_widget_drop_handles_empty_swap_multi_collision_and_right_edge() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (c2x, c2y) = area.cell_to_pixel(2, 1, "small");
        let (c1x, c1y) = area.cell_to_pixel(1, 0, "small");
        let (n1x, n1y) = area.pixel_to_normalized("small", c1x, c1y);
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0 },
            WidgetItem { id: "b".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: n1x, y: n1y },
        ];
        // Drop "a" onto empty cell (2, 1).
        assert!(snap_widget_drop(&mut items, 0, "a", c2x + 12.0, c2y - 10.0, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&items[0], 1920.0, 1080.0, true), (c2x, c2y, SMALL_W, CARD_H));

        // Drop "a" onto "b" at (1, 0) -> 1-to-1 swap puts "b" into (2, 1).
        assert!(snap_widget_drop(&mut items, 0, "a", c1x, c1y, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&items[0], 1920.0, 1080.0, true), (c1x, c1y, SMALL_W, CARD_H));
        assert_eq!(compute_widget_geometry(&items[1], 1920.0, 1080.0, true), (c2x, c2y, SMALL_W, CARD_H));

        // Drop medium "m" onto two smalls at (0, 0) and (1, 0) -> relocates both smalls with zero overlaps.
        let (s0x, s0y) = area.cell_to_pixel(0, 0, "small");
        let (s1x, s1y) = area.cell_to_pixel(1, 0, "small");
        let (s0nx, s0ny) = area.pixel_to_normalized("small", s0x, s0y);
        let (s1nx, s1ny) = area.pixel_to_normalized("small", s1x, s1y);
        let (m0x, m0y) = area.cell_to_pixel(0, 2, "medium");
        let (m0nx, m0ny) = area.pixel_to_normalized("medium", m0x, m0y);
        let mut multi = vec![
            WidgetItem { id: "s0".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: s0nx, y: s0ny },
            WidgetItem { id: "s1".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: s1nx, y: s1ny },
            WidgetItem { id: "m".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: m0nx, y: m0ny },
        ];
        assert!(snap_widget_drop(&mut multi, 0, "m", s0x, s0y, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&multi[2], 1920.0, 1080.0, true), (s0x, s0y, MEDIUM_W, CARD_H));
        assert_no_overlaps(&multi, 0, 1920.0, 1080.0, true);

        // Right-edge drop clamps medium span cleanly inside grid_cols - 2.
        assert!(snap_widget_drop(&mut multi, 0, "m", 1900.0, 48.0, 1920.0, 1080.0, true));
        let gm = compute_widget_geometry(&multi[2], 1920.0, 1080.0, true);
        let expected_rx = area.cell_to_pixel(area.grid_cols - 2, 0, "medium");
        assert_eq!((gm.0, gm.1), expected_rx);
    }

    #[test]
    fn auto_arrange_packs_without_overlap_preserves_order_and_is_idempotent() {
        let mut items = vec![
            WidgetItem { id: "w_bot".into(), kind: "weather".into(), size: "small".into(), monitor: 0, x: 0.02, y: 0.45 },
            WidgetItem { id: "w_top".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.01, y: 0.03 },
            WidgetItem { id: "w_mid".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: 0.03, y: 0.22 },
            WidgetItem { id: "other_mon".into(), kind: "calendar".into(), size: "small".into(), monitor: 1, x: 0.5, y: 0.5 },
        ];
        assert!(!auto_arrange_monitor_widgets(&mut items, 2, 1920.0, 1080.0, true));
        assert!(auto_arrange_monitor_widgets(&mut items, 0, 1920.0, 1080.0, true));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);
        // Monitor 1 must be untouched.
        assert_eq!((items[3].x, items[3].y), (0.5, 0.5));
        // Top widget stays at row 0 before mid and bot.
        let g_top = compute_widget_geometry(&items[1], 1920.0, 1080.0, true);
        let g_mid = compute_widget_geometry(&items[2], 1920.0, 1080.0, true);
        let g_bot = compute_widget_geometry(&items[0], 1920.0, 1080.0, true);
        assert_eq!((g_top.0, g_top.1), (48.0, 48.0));
        assert_eq!((g_mid.0, g_mid.1), (48.0, 232.0));
        assert_eq!((g_bot.0, g_bot.1), (48.0, 416.0));

        // Idempotent on second run.
        let snapshot = items.clone();
        assert!(auto_arrange_monitor_widgets(&mut items, 0, 1920.0, 1080.0, true));
        assert_eq!(items, snapshot);
    }

    #[test]
    fn snap_all_and_resize_resolve_overlaps() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (c1x, c1y) = area.cell_to_pixel(1, 0, "small");
        let (n1x, n1y) = area.pixel_to_normalized("small", c1x, c1y);
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.01, y: 0.01 },
            WidgetItem { id: "b".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: n1x, y: n1y },
        ];
        assert!(snap_all_monitor_widgets_to_grid(&mut items, 0, 1920.0, 1080.0, true, None));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        // Resizing "a" from small -> medium in auto-align mode pushes "b" out cleanly.
        assert!(resize_widget_in_layout(&mut items, "a", "medium", true, 1920.0, 1080.0, true));
        assert_eq!(items[0].size, "medium");
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        // Free mode preserves pixel origin (clamped).
        assert!(move_widget_freely(&mut items, 0, "b", 420.0, 310.0, 1920.0, 1080.0, true));
        assert!(resize_widget_in_layout(&mut items, "b", "medium", false, 1920.0, 1080.0, true));
        let gb = compute_widget_geometry(&items[1], 1920.0, 1080.0, true);
        assert!((gb.0 - 420.0).abs() <= 1.0 && (gb.1 - 310.0).abs() <= 1.0);
    }

    #[test]
    fn compute_free_drag_guides_detects_aligned_edges() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let siblings = vec![(48.0, 48.0, 168.0, 168.0)];
        let (vl, hl) = compute_free_drag_guides((49.0, 260.0, 168.0, 168.0), &siblings, &area);
        assert!(vl.contains(&48.0), "left edge should align with 48.0: {vl:?}");
        assert!(hl.is_empty(), "y=260 should not trigger horizontal guide: {hl:?}");
    }
}
