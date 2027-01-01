//! Per-monitor macOS Liquid Glass bottom Dock (`Layer::Overlay`, Bottom anchor,
//! namespace `ringo-glass-dock`) matching `desktop/ringo/extensions/ringo-desktop/lib/dock/config.js`:
//! - `EDGE_DISTANCE = 5`, `BORDER_RADIUS = 18`, `RUNNING_DOT_SIZE = 4`, `DOCK_PADDING = 8`
//! - Dynamic cosine-bell magnification (`dock_core::magnify`) synchronized 1-to-1 with
//!   System Settings (`org.ringo.shell.extensions.desktop::dock-magnification-scale`, `1.00`..=`3.00`)
//! - Smoothly expanding Liquid Glass frosted pill + high-res icon paintables + non-scaling indicator dots
//! - Dynamic Wayland input region so transparent hover headroom never blocks clicks on windows behind
//! - In-place `.ringo-dock-focused` updates (no widget/popover teardown on focus switch)
//! - Pinned Favorites | Running Apps | Minimized Windows | Live Trash (empty/full + Empty Trash)
//! - Pin/Unpin (`favorite-apps`), Window List, Shift-click minimize, Middle-click new window,
//!   and real edge-hover auto-hide when `!dock_fixed`.

use dock_core::magnify::{
    compute_drag_slot_translations, compute_drag_target_index, compute_pulsar_magnification,
    ease_step, magnify_smoothing_factor, MagnifyItemInput, MagnifyItemOutput,
    PULSAR_MAGNIFY_CONVEXITY, PULSAR_MAGNIFY_DRAG_THRESHOLD, PULSAR_MAGNIFY_EXTENT,
};
use gdk::prelude::*;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use ringo_ipc::{CompositorCommand, MonitorSnapshot, RectI32, WindowSnapshot};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::rc::Rc;

use crate::app_resolver;
use crate::glass::GlassBackdropCache;
use crate::ipc_client::IpcClient;
use crate::style::DockPillStyle;
use gtk::subclass::prelude::*;

pub const EDGE_DISTANCE: i32 = 5;
pub const DOCK_WINDOW_GAP: i32 = 8;
const AUTOHIDE_HIDE_DELAY_MS: u64 = 300;
/// Vertical chrome height around icons inside `.ringo-dock-frame` at the default 48px icon size:
/// 4px top + 2px item padding + 1px dot gap + 5px dot wrap + 4px bottom = 16px (`rest_pill_h = 64px`).
#[allow(dead_code)]
pub const DOCK_PILL_CHROME_H: i32 = 16;
const REF_ICON_SIZE: f64 = 48.0;
const MIN_PROPORTIONAL_ICON_SIZE: i32 = 16;
const MIN_COMPACT_ICON_SIZE: i32 = 8;
const MIN_EXTREME_ICON_SIZE: i32 = 4;
const MAX_BASE_ICON_SIZE: i32 = 56;
const DOCK_BORDER_RADIUS: f64 = 18.0;
const DOCK_PILL_PAD_X: f64 = 8.0;
const DOCK_PILL_BORDER: f64 = 1.0;
const DOCK_ITEM_SPACING: f64 = 4.0;
const DOCK_SEP_SLOT_W: f64 = 9.0;
const DOCK_SHADOW_PAD_X: f64 = 14.0;
const DOCK_DOT_WRAP_W: f64 = 10.0;
const DOCK_MAGNIFY_THRESHOLD: f64 = 1.001;

/// Proportionally scaled dimensions for the entire Dock (icons, slot padding, inter-item spacing,
/// pill inner padding, corner radius, separators, indicator dots, and side shadow margins).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DockFitMetrics {
    pub icon_size: i32,
    pub item_pad: i32,
    pub item_w: f64,
    pub spacing: f64,
    pub pill_pad_x: f64,
    pub pill_pad_top: f64,
    pub pill_pad_bottom: f64,
    pub border_radius: f64,
    pub sep_slot_w: f64,
    pub sep_h: i32,
    pub dot_size: i32,
    pub dot_wrap_w: f64,
    pub dot_wrap_h: f64,
    pub dot_gap: f64,
    pub shadow_pad_x: f64,
    pub rest_pill_h: f64,
}

impl DockFitMetrics {
    /// Stage 1: proportional shrink from configured base size down to 16px, preserving exact
    /// macOS proportions at the 48px default (`rest_pill_h = 64px`, `border_radius = 18px`).
    pub fn proportional(icon_size: i32) -> Self {
        let sz = icon_size.clamp(MIN_PROPORTIONAL_ICON_SIZE, MAX_BASE_ICON_SIZE);
        let ratio = (sz as f64) / REF_ICON_SIZE;
        let item_pad = if sz >= 24 { 1 } else { 0 };
        let item_w = (sz + 2 * item_pad) as f64;
        let spacing = (DOCK_ITEM_SPACING * ratio).clamp(2.0, 6.0);
        let pill_pad_x = (DOCK_PILL_PAD_X * ratio).clamp(4.0, 11.0);
        let pill_pad_top = (4.0 * ratio).round().clamp(2.0, 5.0);
        let pill_pad_bottom = (4.0 * ratio).round().clamp(2.0, 5.0);
        let sep_slot_w = (DOCK_SEP_SLOT_W * ratio).clamp(4.0, 12.0);
        let sep_h = ((sz as f64) * 0.72)
            .round()
            .clamp(10.0, (sz - 6).max(10) as f64) as i32;
        let dot_size = if sz >= 28 {
            4
        } else if sz >= 18 {
            3
        } else {
            2
        };
        let dot_wrap_w = (dot_size + 6) as f64;
        let dot_wrap_h = (dot_size + 1) as f64;
        let dot_gap = 1.0;
        let rest_pill_h = pill_pad_top + item_w + dot_gap + dot_wrap_h + pill_pad_bottom;
        let border_radius = (DOCK_BORDER_RADIUS * ratio)
            .clamp(6.0, 20.0)
            .min(rest_pill_h * 0.5);
        let shadow_pad_x = (DOCK_SHADOW_PAD_X * ratio).clamp(6.0, 16.0);

        Self {
            icon_size: sz,
            item_pad,
            item_w,
            spacing,
            pill_pad_x,
            pill_pad_top,
            pill_pad_bottom,
            border_radius,
            sep_slot_w,
            sep_h,
            dot_size,
            dot_wrap_w,
            dot_wrap_h,
            dot_gap,
            shadow_pad_x,
            rest_pill_h,
        }
    }

    /// Stage 2: tighter chrome (`item_pad = 0`, 1..=2px spacing) for dense Docks (`8..=16px`).
    pub fn compact(icon_size: i32) -> Self {
        let sz = icon_size.clamp(MIN_COMPACT_ICON_SIZE, MIN_PROPORTIONAL_ICON_SIZE);
        let ratio = (sz as f64) / REF_ICON_SIZE;
        let item_w = sz as f64;
        let spacing = (DOCK_ITEM_SPACING * ratio).clamp(1.0, 2.0);
        let pill_pad_x = (DOCK_PILL_PAD_X * ratio).clamp(4.0, 5.0);
        let pill_pad_top = 3.0;
        let pill_pad_bottom = 3.0;
        let sep_slot_w = 3.0;
        let sep_h = (sz - 2).max(6);
        let dot_size = 2;
        let dot_wrap_w = 6.0;
        let dot_wrap_h = 4.0;
        let dot_gap = 1.0;
        let rest_pill_h = pill_pad_top + item_w + dot_gap + dot_wrap_h + pill_pad_bottom;
        let border_radius = (DOCK_BORDER_RADIUS * ratio)
            .clamp(5.0, 10.0)
            .min(rest_pill_h * 0.5);
        let shadow_pad_x = 4.0;

        Self {
            icon_size: sz,
            item_pad: 0,
            item_w,
            spacing,
            pill_pad_x,
            pill_pad_top,
            pill_pad_bottom,
            border_radius,
            sep_slot_w,
            sep_h,
            dot_size,
            dot_wrap_w,
            dot_wrap_h,
            dot_gap,
            shadow_pad_x,
            rest_pill_h,
        }
    }

    /// Stage 3: extreme-density fallback (`4..=8px`, zero inter-item gap) so the Dock never clips.
    pub fn ultra_compact(avail_w: f64, item_count: usize, sep_count: usize) -> Self {
        let pill_pad_x = 2.0;
        let sep_slot_w = 2.0;
        let shadow_pad_x = 2.0;
        let fixed_overhead = 2.0 * (shadow_pad_x + pill_pad_x + DOCK_PILL_BORDER)
            + (sep_count as f64) * sep_slot_w;
        let items = item_count.max(1) as f64;
        let sz = (((avail_w - fixed_overhead) / items).floor() as i32)
            .clamp(MIN_EXTREME_ICON_SIZE, MIN_COMPACT_ICON_SIZE);
        let item_w = sz as f64;
        let pill_pad_top = 2.0;
        let pill_pad_bottom = 2.0;
        let dot_size = 2;
        let dot_wrap_w = 4.0;
        let dot_wrap_h = 3.0;
        let dot_gap = 1.0;
        let rest_pill_h = pill_pad_top + item_w + dot_gap + dot_wrap_h + pill_pad_bottom;
        let border_radius = 4.0_f64.min(rest_pill_h * 0.5);

        Self {
            icon_size: sz,
            item_pad: 0,
            item_w,
            spacing: 0.0,
            pill_pad_x,
            pill_pad_top,
            pill_pad_bottom,
            border_radius,
            sep_slot_w,
            sep_h: (sz - 1).max(4),
            dot_size,
            dot_wrap_w,
            dot_wrap_h,
            dot_gap,
            shadow_pad_x,
            rest_pill_h,
        }
    }

    pub fn for_icon_size(icon_size: i32) -> Self {
        if icon_size >= MIN_PROPORTIONAL_ICON_SIZE {
            Self::proportional(icon_size)
        } else {
            Self::compact(icon_size)
        }
    }

    pub fn inner_pad(&self) -> f64 {
        self.pill_pad_x + DOCK_PILL_BORDER
    }

    pub fn rest_content_width(&self, item_count: usize, sep_count: usize) -> f64 {
        let total_slots = item_count + sep_count;
        (item_count as f64) * self.item_w
            + (sep_count as f64) * self.sep_slot_w
            + (total_slots.saturating_sub(1) as f64) * self.spacing
    }

    pub fn rest_pill_width(&self, item_count: usize, sep_count: usize) -> f64 {
        self.rest_content_width(item_count, sep_count) + 2.0 * self.inner_pad()
    }

    pub fn total_footprint_width(&self, item_count: usize, sep_count: usize) -> f64 {
        self.rest_pill_width(item_count, sep_count) + 2.0 * self.shadow_pad_x
    }

    /// Minimum horizontal margin preserved between the live Dock pill and screen edges during hover.
    pub fn hover_edge_margin(&self) -> f64 {
        (self.shadow_pad_x * 0.5).clamp(4.0, 10.0).min(self.shadow_pad_x)
    }
}

/// Horizontal width reserved on the left edge by `ringo-glass-left-bar` when the monitor
/// is wide enough to host both the left bar and a 320px minimum Dock span.
pub(crate) fn dock_left_inset(mon_width: i32) -> i32 {
    let left_w = crate::panel::LEFT_BAR_WIDTH;
    if mon_width > left_w + 320 {
        left_w
    } else {
        0
    }
}

/// Available horizontal span to the right of `ringo-glass-left-bar` where the Dock is laid out
/// and centered by `LayerMap::arrange()`.
pub(crate) fn dock_available_width(mon_width: i32) -> i32 {
    (mon_width - dock_left_inset(mon_width)).max(320)
}

/// Picks the largest proportionally scaled Dock metrics whose complete resting footprint
/// (all icons, separators, inner padding, glass border, and side shadow margins) fits strictly
/// within `mon_width`.
pub(crate) fn fit_dock_metrics(
    mon_width: i32,
    base_icon_size: i32,
    item_count: usize,
    sep_count: usize,
) -> DockFitMetrics {
    let max_icon = base_icon_size.clamp(MIN_PROPORTIONAL_ICON_SIZE, MAX_BASE_ICON_SIZE);
    let avail = mon_width.max(320) as f64;
    let items = item_count.max(1);

    for size in (MIN_PROPORTIONAL_ICON_SIZE..=max_icon).rev() {
        let m = DockFitMetrics::proportional(size);
        if m.total_footprint_width(items, sep_count) <= avail {
            return m;
        }
    }

    for size in (MIN_COMPACT_ICON_SIZE..=MIN_PROPORTIONAL_ICON_SIZE.min(max_icon)).rev() {
        let m = DockFitMetrics::compact(size);
        if m.total_footprint_width(items, sep_count) <= avail {
            return m;
        }
    }

    DockFitMetrics::ultra_compact(avail, items, sep_count)
}

/// Exact layer-shell `exclusive_zone` for a Dock pill of height `pill_h` when anchored flush
/// at the bottom edge (`margin.bottom == 0`): bottom pad + pill + gap to windows.
pub fn dock_exclusive_zone_for_pill(pill_h: i32) -> i32 {
    EDGE_DISTANCE + pill_h.max(16) + DOCK_WINDOW_GAP
}

/// Exact layer-shell `exclusive_zone` so maximized/tiled windows clear the visible Dock pill by `DOCK_WINDOW_GAP`.
#[allow(dead_code)]
pub fn dock_exclusive_zone(icon_size: i32) -> i32 {
    let m = DockFitMetrics::for_icon_size(icon_size.clamp(MIN_COMPACT_ICON_SIZE, MAX_BASE_ICON_SIZE));
    dock_exclusive_zone_for_pill(m.rest_pill_h.ceil() as i32)
}

/// Total screen height reserved at the bottom when the Dock is fixed (`EDGE_DISTANCE + pill + WINDOW_GAP`).
#[allow(dead_code)]
pub fn dock_total_reserve(icon_size: i32) -> i32 {
    dock_exclusive_zone(icon_size)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DockCanvasLayout {
    canvas_w: i32,
    canvas_h: i32,
    rest_pill_x: f64,
    rest_pill_y: f64,
    rest_pill_w: f64,
    rest_pill_h: f64,
    row_start_x: f64,
    work_start: f64,
    work_end: f64,
    effective_zoom: f64,
    hover_edge_margin: f64,
    border_radius: f64,
}

/// Computes the fixed-size layer-shell canvas geometry that provides unclipped vertical headroom
/// and horizontal expansion room for any magnification scale in `1.00..=3.00`, while keeping the
/// resting frosted pill strictly centered horizontally and capping hover magnification so neither
/// the resting nor the expanded Dock can ever clip at the left or right screen edges.
fn compute_dock_canvas_layout(
    mon_width: i32,
    metrics: DockFitMetrics,
    zoom: f64,
    slots: &[(f64, bool)],
) -> DockCanvasLayout {
    let requested_zoom = if zoom.is_finite() && zoom > DOCK_MAGNIFY_THRESHOLD {
        zoom.clamp(1.0, 3.0)
    } else {
        1.0
    };
    let max_w = mon_width.max(320);
    let max_w_f = max_w as f64;
    let icon_f = metrics.icon_size.max(MIN_EXTREME_ICON_SIZE) as f64;
    let rest_pill_h = metrics.rest_pill_h;
    let rest_content_w: f64 = slots.iter().map(|(w, _)| *w).sum::<f64>()
        + (slots.len().saturating_sub(1) as f64) * metrics.spacing;
    let inner_pad = metrics.inner_pad();
    let rest_pill_w = rest_content_w + 2.0 * inner_pad;
    let hover_edge_margin = metrics.hover_edge_margin().min(max_w_f * 0.25);

    let mut rel_inputs = Vec::with_capacity(slots.len());
    let mut cx = 0.0_f64;
    for &(sw, magnifies) in slots {
        rel_inputs.push(MagnifyItemInput {
            center: cx + sw * 0.5,
            length: sw,
            magnifies,
        });
        cx += sw + metrics.spacing;
    }

    // Cap effective hover magnification in O(N) by sampling extremal cursor positions
    // (first magnifying slot, middle slot, last magnifying slot) rather than all N slots.
    let mag_indices: Vec<usize> = rel_inputs
        .iter()
        .enumerate()
        .filter_map(|(i, inp)| inp.magnifies.then_some(i))
        .collect();
    let sample_indices: [usize; 3] = if mag_indices.is_empty() {
        [0, 0, 0]
    } else {
        [
            mag_indices[0],
            mag_indices[mag_indices.len() / 2],
            mag_indices[mag_indices.len() - 1],
        ]
    };
    let max_work_span = (max_w_f - 2.0 * (hover_edge_margin + inner_pad)).max(0.0);
    let mut effective_zoom = requested_zoom;
    if requested_zoom > DOCK_MAGNIFY_THRESHOLD && !mag_indices.is_empty() {
        let mut max_unit_growth = 0.0_f64;
        let mut prev_idx = usize::MAX;
        for idx in sample_indices {
            if idx == prev_idx {
                continue;
            }
            prev_idx = idx;
            let inp_cursor = &rel_inputs[idx];
            let out = compute_pulsar_magnification(
                &rel_inputs,
                inp_cursor.center,
                icon_f,
                2.0,
                PULSAR_MAGNIFY_EXTENT,
                PULSAR_MAGNIFY_CONVEXITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
            );
            let mut min_l = f64::INFINITY;
            let mut max_r = f64::NEG_INFINITY;
            for (inp, o) in rel_inputs.iter().zip(out.iter()) {
                let scale = if inp.magnifies { 1.0 + o.level } else { 1.0 };
                let half = (inp.length * scale) * 0.5;
                min_l = min_l.min(inp.center + o.translation - half);
                max_r = max_r.max(inp.center + o.translation + half);
            }
            if min_l.is_finite() && max_r.is_finite() {
                max_unit_growth = max_unit_growth.max((max_r - min_l) - rest_content_w);
            }
        }
        let avail_growth = (max_work_span - rest_content_w).max(0.0);
        if max_unit_growth > 1e-6 {
            effective_zoom = (1.0 + avail_growth / max_unit_growth).clamp(1.0, requested_zoom);
        }
        if effective_zoom <= DOCK_MAGNIFY_THRESHOLD {
            effective_zoom = 1.0;
        }
    }

    // Vertical headroom above the pill:
    // - When zoom == 1.0: 20px covers launch bounce (-14px) and top shadow without excess height.
    // - When zoom > 1.0: covers full bottom-anchored icon growth + lift (4px) + launch bounce + shadow.
    let top_headroom = if effective_zoom > DOCK_MAGNIFY_THRESHOLD {
        ((metrics.item_w * (effective_zoom - 1.0)) + 28.0)
            .ceil()
            .max(24.0)
    } else {
        20.0
    };

    // Worst-case horizontal overhang at `effective_zoom` evaluated at extremal cursor positions.
    let mut side_extra = 0.0_f64;
    if effective_zoom > DOCK_MAGNIFY_THRESHOLD && !mag_indices.is_empty() {
        let rest_min = 0.0_f64;
        let rest_max = rest_content_w;
        let mut prev_idx = usize::MAX;
        for idx in sample_indices {
            if idx == prev_idx {
                continue;
            }
            prev_idx = idx;
            let inp_cursor = &rel_inputs[idx];
            let out = compute_pulsar_magnification(
                &rel_inputs,
                inp_cursor.center,
                icon_f,
                effective_zoom,
                PULSAR_MAGNIFY_EXTENT,
                PULSAR_MAGNIFY_CONVEXITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
            );
            for (inp, o) in rel_inputs.iter().zip(out.iter()) {
                let scale = if inp.magnifies {
                    1.0 + (effective_zoom - 1.0) * o.level
                } else {
                    1.0
                };
                let half = (inp.length * scale) * 0.5;
                let left = inp.center + o.translation - half;
                let right = inp.center + o.translation + half;
                side_extra = side_extra.max(rest_min - left).max(right - rest_max);
            }
        }
        if side_extra > 0.0 {
            side_extra = side_extra.ceil() + 4.0;
        }
    }

    let desired_w = (rest_pill_w + 2.0 * (metrics.shadow_pad_x + side_extra)).ceil() as i32;
    let min_canvas_w = (rest_pill_w + 2.0 * hover_edge_margin).ceil() as i32;
    let canvas_w = desired_w.min(max_w).max(min_canvas_w.min(max_w));
    let canvas_h = (top_headroom + rest_pill_h + EDGE_DISTANCE as f64).ceil() as i32;
    let rest_pill_x = (((canvas_w as f64) - rest_pill_w) * 0.5).max(0.0);
    let rest_pill_y = top_headroom;
    let row_start_x = rest_pill_x + inner_pad;

    let work_inset = (hover_edge_margin + inner_pad).min((canvas_w as f64) * 0.25);
    let work_start = work_inset.min(row_start_x);
    let work_end = (canvas_w as f64 - work_inset).max(row_start_x + rest_content_w);

    DockCanvasLayout {
        canvas_w,
        canvas_h,
        rest_pill_x,
        rest_pill_y,
        rest_pill_w,
        rest_pill_h,
        row_start_x,
        work_start,
        work_end,
        effective_zoom,
        hover_edge_margin,
        border_radius: metrics.border_radius,
    }
}

const DOCK_BOUNCE_DURATION_US: i64 = 1_050_000;
const DOCK_PRESS_SCALE: f64 = 0.94;
const DOCK_DRAG_SCALE: f64 = 1.12;
const DOCK_DRAG_LIFT_PX: f64 = 6.0;

fn rgba_to_gdk(c: [f64; 4]) -> gdk::RGBA {
    gdk::RGBA::new(c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32)
}

fn ease_out_cubic(t: f64) -> f64 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Evaluates the 1050ms 2-hop macOS Dock launch bounce matching `@keyframes ringo-dock-bounce`.
fn eval_dock_bounce_frame(elapsed_us: i64) -> Option<(f64, f64)> {
    if elapsed_us < 0 || elapsed_us >= DOCK_BOUNCE_DURATION_US {
        return None;
    }
    let p = (elapsed_us as f64) / (DOCK_BOUNCE_DURATION_US as f64);
    const KF: [(f64, f64, f64); 6] = [
        (0.00, 0.0, 1.00),
        (0.22, -14.0, 1.10),
        (0.46, 0.0, 0.98),
        (0.68, -9.0, 1.05),
        (0.86, 0.0, 0.99),
        (1.00, 0.0, 1.00),
    ];
    for w in KF.windows(2) {
        let (p0, ty0, s0) = w[0];
        let (p1, ty1, s1) = w[1];
        if p <= p1 {
            let local = if p1 > p0 { (p - p0) / (p1 - p0) } else { 1.0 };
            let e = ease_out_cubic(local);
            return Some((ty0 + (ty1 - ty0) * e, s0 + (s1 - s0) * e));
        }
    }
    None
}

#[derive(Clone)]
enum DockEntryKind {
    App {
        slot_key: String,
        desktop_id: Option<String>,
        display_name: String,
        is_pinned: bool,
        running: bool,
        focused: bool,
        match_ids: Vec<u64>,
        quit_app_id: Option<String>,
        win_states: Vec<(u64, bool, bool)>,
        menu_windows: Vec<(u64, String, bool, bool)>,
    },
    Minimized {
        win_id: u64,
        tooltip: String,
        min_icon_size: f64,
    },
    Trash {
        full: bool,
        tooltip: String,
        trash_hi_px: i32,
        scale_factor: i32,
    },
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockDragMode {
    ReorderPinned {
        source_idx: usize,
        target_idx: usize,
    },
    PinUnpinned {
        source_idx: usize,
        target_pinned_idx: Option<usize>,
    },
}

#[derive(Debug, Clone)]
struct DockDragState {
    mode: DockDragMode,
    slot_key: String,
    desktop_id: Option<String>,
    start_x: f64,
    start_y: f64,
    pointer_x: f64,
    pointer_y: f64,
    grab_offset_x: f64,
    started: bool,
    lift_progress: f64,
}

impl DockDragState {
    fn source_idx(&self) -> usize {
        match self.mode {
            DockDragMode::ReorderPinned { source_idx, .. }
            | DockDragMode::PinUnpinned { source_idx, .. } => source_idx,
        }
    }
}

fn entry_anim_key(kind: &DockEntryKind) -> String {
    match kind {
        DockEntryKind::App {
            slot_key,
            is_pinned,
            ..
        } => format!("app:{}:{is_pinned}", slot_key.to_ascii_lowercase()),
        DockEntryKind::Minimized { win_id, .. } => format!("min:{win_id}"),
        DockEntryKind::Trash { .. } => "trash".to_string(),
        DockEntryKind::Separator => "sep".to_string(),
    }
}

fn normalize_favorites(favorites: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for fav in favorites {
        let trimmed = fav.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Reorders a pinned favorite slot to `to_pinned_idx`, returning `None` if unchanged or invalid.
pub(crate) fn reorder_pinned_favorites(
    favorites: &[String],
    from_slot_key: &str,
    to_pinned_idx: usize,
) -> Option<Vec<String>> {
    let mut list = normalize_favorites(favorites);
    if list.len() < 2 {
        return None;
    }
    let key_trimmed = from_slot_key.trim();
    if key_trimmed.is_empty() {
        return None;
    }
    let from_idx = list
        .iter()
        .position(|f| f == key_trimmed)
        .or_else(|| list.iter().position(|f| f.eq_ignore_ascii_case(key_trimmed)))?;
    let to_idx = to_pinned_idx.min(list.len() - 1);
    if from_idx == to_idx {
        return None;
    }
    let item = list.remove(from_idx);
    list.insert(to_idx, item);
    Some(list)
}

pub(crate) const DEFAULT_FAVORITE_APPS: &[&str] = &[
    "org.nixos.Spotlight.desktop",
    "org.ringo.Terminal.desktop",
    "org.nixos.SystemSettings.desktop",
    "io.github.hatake716.SystemManager.desktop",
    "org.ringo.FilesRs.desktop",
];

fn strip_desktop_suffix(id: &str) -> &str {
    let trimmed = id.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() > 8 && bytes[bytes.len() - 8..].eq_ignore_ascii_case(b".desktop") {
        // Safe because the final 8 bytes matched ASCII ".desktop".
        &trimmed[..trimmed.len() - 8]
    } else {
        trimmed
    }
}

fn desktop_ids_match(a: &str, b: &str) -> bool {
    let ta = a.trim();
    let tb = b.trim();
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    let sa = strip_desktop_suffix(ta);
    let sb = strip_desktop_suffix(tb);
    ta.eq_ignore_ascii_case(tb)
        || ta.eq_ignore_ascii_case(sb)
        || tb.eq_ignore_ascii_case(sa)
        || sa.eq_ignore_ascii_case(sb)
}

fn effective_pinned_favorites(favorites: &[String]) -> Vec<String> {
    let mut list = normalize_favorites(favorites);
    if list.is_empty() {
        list.extend(DEFAULT_FAVORITE_APPS.iter().map(|s| (*s).to_string()));
    }
    list
}

/// Inserts an unpinned app's desktop ID into the pinned favorites list at `insert_pinned_idx`.
pub(crate) fn insert_pinned_favorite(
    favorites: &[String],
    desktop_id: &str,
    insert_pinned_idx: usize,
) -> Option<Vec<String>> {
    let did_trimmed = desktop_id.trim();
    if did_trimmed.is_empty() {
        return None;
    }
    let mut list = effective_pinned_favorites(favorites);
    if list.iter().any(|f| desktop_ids_match(f, did_trimmed)) {
        return None;
    }
    let idx = insert_pinned_idx.min(list.len());
    list.insert(idx, did_trimmed.to_string());
    Some(list)
}

/// Returns `true` if `desktop_id` is pinned in the effective Dock favorites list.
pub(crate) fn is_pinned_favorite(favorites: &[String], desktop_id: &str) -> bool {
    effective_pinned_favorites(favorites)
        .iter()
        .any(|f| desktop_ids_match(f, desktop_id))
}

/// Appends `desktop_id` to the effective Dock favorites list if not already present.
pub(crate) fn append_pinned_favorite(
    favorites: &[String],
    desktop_id: &str,
) -> Option<Vec<String>> {
    let did_trimmed = desktop_id.trim();
    if did_trimmed.is_empty() {
        return None;
    }
    let mut list = effective_pinned_favorites(favorites);
    if list.iter().any(|f| desktop_ids_match(f, did_trimmed)) {
        return None;
    }
    list.push(did_trimmed.to_string());
    Some(list)
}

/// Removes `desktop_id` from the effective Dock favorites list, returning `None` if not present.
pub(crate) fn remove_pinned_favorite(
    favorites: &[String],
    desktop_id: &str,
) -> Option<Vec<String>> {
    let did_trimmed = desktop_id.trim();
    if did_trimmed.is_empty() {
        return None;
    }
    let mut list = effective_pinned_favorites(favorites);
    let before = list.len();
    list.retain(|f| !desktop_ids_match(f, did_trimmed));
    (list.len() != before).then_some(list)
}

struct MagEntry {
    kind: DockEntryKind,
    texture: Option<gdk::Texture>,
    rest_x: f64,
    rest_y: f64,
    dot_rest_y: f64,
    width: f64,
    height: f64,
    rest_center_x: f64,
    magnifies: bool,
    level: f64,
    tx: f64,
    press_scale: f64,
    drop_ty: f64,
    drop_scale: f64,
    bounce_start_us: Option<i64>,
    bounce_ty: f64,
    bounce_scale: f64,
}

impl MagEntry {
    fn tooltip_text(&self) -> Option<&str> {
        match &self.kind {
            DockEntryKind::App { display_name, .. } => Some(display_name.as_str()),
            DockEntryKind::Minimized { tooltip, .. } => Some(tooltip.as_str()),
            DockEntryKind::Trash { tooltip, .. } => Some(tooltip.as_str()),
            DockEntryKind::Separator => None,
        }
    }
}

struct MagAnimState {
    entries: Vec<MagEntry>,
    eff_size: f64,
    item_w: f64,
    item_pad: f64,
    spacing: f64,
    pill_pad_x: f64,
    border_radius: f64,
    hover_edge_margin: f64,
    dot_size: f64,
    dot_wrap_h: f64,
    zoom: f64,
    enable_animations: bool,
    pixel_art_icons: bool,
    canvas_w: f64,
    canvas_h: f64,
    rest_pill: (f64, f64, f64, f64),
    live_pill: (f64, f64, f64, f64),
    work_start: f64,
    work_end: f64,
    pointer_inside: bool,
    pointer_x: f64,
    pointer_y: f64,
    mag_active: bool,
    pressed_index: Option<usize>,
    drag: Option<DockDragState>,
    tick_running: bool,
    last_frame_us: i64,
    last_input_rect: Option<(i32, i32, i32, i32)>,
    popover_open_count: u32,
    cached_inputs: Vec<MagnifyItemInput>,
    cached_targets: Vec<MagnifyItemOutput>,
    last_target_pointer_x: f64,
    last_target_active: bool,
    targets_dirty: bool,
}

impl Default for MagAnimState {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            eff_size: 48.0,
            item_w: 50.0,
            item_pad: 1.0,
            spacing: DOCK_ITEM_SPACING,
            pill_pad_x: DOCK_PILL_PAD_X,
            border_radius: DOCK_BORDER_RADIUS,
            hover_edge_margin: 7.0,
            dot_size: 4.0,
            dot_wrap_h: 5.0,
            zoom: 1.0,
            enable_animations: true,
            pixel_art_icons: false,
            canvas_w: 320.0,
            canvas_h: 84.0,
            rest_pill: (16.0, 20.0, 288.0, 64.0),
            live_pill: (16.0, 20.0, 288.0, 64.0),
            work_start: 28.0,
            work_end: 292.0,
            pointer_inside: false,
            pointer_x: 0.0,
            pointer_y: 0.0,
            mag_active: false,
            pressed_index: None,
            drag: None,
            tick_running: false,
            last_frame_us: 0,
            last_input_rect: None,
            popover_open_count: 0,
            cached_inputs: Vec::new(),
            cached_targets: Vec::new(),
            last_target_pointer_x: f64::NAN,
            last_target_active: false,
            targets_dirty: true,
        }
    }
}

impl MagAnimState {
    fn magnification_enabled(&self) -> bool {
        self.zoom.is_finite() && self.zoom > DOCK_MAGNIFY_THRESHOLD && !self.entries.is_empty()
    }

    fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.started)
    }

    fn has_pending_or_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    fn active_drag_source_idx(&self) -> Option<usize> {
        self.drag.as_ref().filter(|d| d.started).map(DockDragState::source_idx)
    }

    fn pinned_entry_count(&self) -> usize {
        self.entries
            .iter()
            .take_while(|e| matches!(e.kind, DockEntryKind::App { is_pinned: true, .. }))
            .count()
    }

    fn drag_visual_pose(&self, drag: &DockDragState) -> Option<(f64, f64, f64)> {
        let entry = self.entries.get(drag.source_idx())?;
        let lift = drag.lift_progress.clamp(0.0, 1.0);
        let scale = 1.0 + (DOCK_DRAG_SCALE - 1.0) * lift;
        let icon_draw = self.eff_size * scale;
        let half = icon_draw * 0.5;
        let raw_cx = drag.pointer_x + drag.grab_offset_x;
        let min_cx = half + 2.0;
        let max_cx = (self.canvas_w - half - 2.0).max(min_cx);
        let cx = if raw_cx.is_finite() {
            raw_cx.clamp(min_cx, max_cx)
        } else {
            entry.rest_center_x.clamp(min_cx, max_cx)
        };
        let raw_pivot_y = entry.rest_y + entry.height - DOCK_DRAG_LIFT_PX * lift
            + (drag.pointer_y - drag.start_y) * 0.5;
        let min_pivot_y = (self.item_pad + self.eff_size) * scale + 2.0;
        let max_pivot_y = (self.canvas_h - 2.0).max(min_pivot_y);
        let pivot_y = if raw_pivot_y.is_finite() {
            raw_pivot_y.clamp(min_pivot_y, max_pivot_y)
        } else {
            (entry.rest_y + entry.height).clamp(min_pivot_y, max_pivot_y)
        };
        Some((cx, pivot_y, scale))
    }

    fn begin_drag_candidate(&mut self, idx: usize, start_x: f64, start_y: f64) {
        self.drag = None;
        let pinned_count = self.pinned_entry_count();
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        let (slot_key, desktop_id, is_pinned) = match &entry.kind {
            DockEntryKind::App {
                slot_key,
                desktop_id,
                is_pinned,
                ..
            } => (slot_key.clone(), desktop_id.clone(), *is_pinned),
            _ => return,
        };
        let mode = if is_pinned {
            if pinned_count < 2 {
                return;
            }
            DockDragMode::ReorderPinned {
                source_idx: idx,
                target_idx: idx,
            }
        } else {
            if desktop_id.is_none() {
                return;
            }
            DockDragMode::PinUnpinned {
                source_idx: idx,
                target_pinned_idx: None,
            }
        };
        let grab_offset_x = (entry.rest_center_x + entry.tx - start_x)
            .clamp(-self.item_w * 0.5, self.item_w * 0.5);
        self.drag = Some(DockDragState {
            mode,
            slot_key,
            desktop_id,
            start_x,
            start_y,
            pointer_x: start_x,
            pointer_y: start_y,
            grab_offset_x,
            started: false,
            lift_progress: 0.0,
        });
    }

    fn update_drag_target(&mut self) -> bool {
        let pinned_count = self.pinned_entry_count();
        let Some(drag) = self.drag.as_ref() else {
            return false;
        };
        let drag_cx = drag.pointer_x + drag.grab_offset_x;
        let next_mode = match drag.mode {
            DockDragMode::ReorderPinned {
                source_idx,
                target_idx,
            } => {
                let pinned_centers: Vec<f64> = self
                    .entries
                    .iter()
                    .take(pinned_count)
                    .map(|e| e.rest_center_x)
                    .collect();
                let next_target = compute_drag_target_index(&pinned_centers, drag_cx, target_idx);
                if next_target == target_idx {
                    return false;
                }
                DockDragMode::ReorderPinned {
                    source_idx,
                    target_idx: next_target,
                }
            }
            DockDragMode::PinUnpinned {
                source_idx,
                target_pinned_idx,
            } => {
                let next_target = if pinned_count > 0 {
                    self.entries
                        .get(pinned_count)
                        .filter(|e| !e.magnifies && drag_cx <= e.rest_center_x)
                        .map(|_| {
                            self.entries
                                .iter()
                                .take(pinned_count)
                                .filter(|e| e.rest_center_x < drag_cx)
                                .count()
                        })
                } else {
                    None
                };
                if next_target == target_pinned_idx {
                    return false;
                }
                DockDragMode::PinUnpinned {
                    source_idx,
                    target_pinned_idx: next_target,
                }
            }
        };
        if let Some(drag_mut) = self.drag.as_mut() {
            drag_mut.mode = next_mode;
        }
        true
    }

    fn update_drag_pointer(&mut self, cur_x: f64, cur_y: f64) -> (bool, bool) {
        self.pointer_x = cur_x;
        self.pointer_y = cur_y;
        let mut just_started = false;
        let mut needs_draw = false;
        let should_start = self.drag.as_ref().is_some_and(|d| {
            !d.started && (cur_x - d.start_x).hypot(cur_y - d.start_y) >= PULSAR_MAGNIFY_DRAG_THRESHOLD
        });
        if should_start {
            if let Some(drag) = self.drag.as_mut() {
                drag.started = true;
                drag.pointer_x = cur_x;
                drag.pointer_y = cur_y;
                drag.lift_progress = if self.enable_animations { 0.0 } else { 1.0 };
            }
            self.pressed_index = None;
            self.mag_active = false;
            self.targets_dirty = true;
            self.update_drag_target();
            just_started = true;
            needs_draw = true;
        } else if self.is_dragging() {
            if let Some(drag) = self.drag.as_mut() {
                drag.pointer_x = cur_x;
                drag.pointer_y = cur_y;
            }
            if self.update_drag_target() {
                self.targets_dirty = true;
            }
            needs_draw = true;
        }
        (just_started, needs_draw)
    }

    fn commit_pinned_reorder_in_place(
        &mut self,
        drag: &DockDragState,
        source_idx: usize,
        target_idx: usize,
    ) {
        let pinned_count = self.pinned_entry_count();
        if source_idx >= pinned_count || target_idx >= pinned_count || source_idx == target_idx {
            return;
        }
        let drag_pose = self.drag_visual_pose(drag);
        let slot_rest: Vec<(f64, f64)> = self.entries[..pinned_count]
            .iter()
            .map(|e| (e.rest_x, e.rest_center_x))
            .collect();
        let mut old_vis_cx: Vec<f64> = self.entries[..pinned_count]
            .iter()
            .map(|e| e.rest_center_x + e.tx)
            .collect();

        let item = self.entries.remove(source_idx);
        self.entries.insert(target_idx, item);
        let moved_vis = old_vis_cx.remove(source_idx);
        old_vis_cx.insert(target_idx, moved_vis);

        for i in 0..pinned_count {
            let e = &mut self.entries[i];
            e.rest_x = slot_rest[i].0;
            e.rest_center_x = slot_rest[i].1;
            e.level = 0.0;
            e.press_scale = 1.0;
            if i == target_idx {
                if let Some((drag_cx, drag_pivot_y, drag_scale)) = drag_pose {
                    e.tx = drag_cx - e.rest_center_x;
                    e.drop_ty = drag_pivot_y - (e.rest_y + e.height);
                    e.drop_scale = drag_scale;
                } else {
                    e.tx = 0.0;
                    e.drop_ty = 0.0;
                    e.drop_scale = 1.0;
                }
            } else {
                e.tx = old_vis_cx[i] - e.rest_center_x;
                e.drop_ty = 0.0;
                e.drop_scale = 1.0;
            }
        }
        self.rebuild_target_inputs();
        self.recompute_live_pill();
    }

    fn commit_pin_unpinned_in_place(
        &mut self,
        drag: &DockDragState,
        source_idx: usize,
        insert_pinned_idx: usize,
    ) {
        let pinned_count = self.pinned_entry_count();
        if source_idx >= self.entries.len() || insert_pinned_idx > pinned_count || insert_pinned_idx >= source_idx {
            return;
        }
        let drag_pose = self.drag_visual_pose(drag);
        let start_cx = self.entries[insert_pinned_idx].rest_x;
        let mut old_vis_cx: Vec<f64> = self
            .entries
            .iter()
            .map(|e| e.rest_center_x + e.tx)
            .collect();

        let mut moved = self.entries.remove(source_idx);
        if let DockEntryKind::App { is_pinned, .. } = &mut moved.kind {
            *is_pinned = true;
        }
        self.entries.insert(insert_pinned_idx, moved);
        let moved_vis = old_vis_cx.remove(source_idx);
        old_vis_cx.insert(insert_pinned_idx, moved_vis);

        let mut cx = start_cx;
        for i in insert_pinned_idx..=source_idx {
            let e = &mut self.entries[i];
            let center = cx + e.width * 0.5;
            if e.magnifies {
                e.rest_x = cx;
            } else {
                e.rest_x = center - 0.5;
            }
            e.rest_center_x = center;
            e.level = 0.0;
            e.press_scale = 1.0;
            if i == insert_pinned_idx {
                if let Some((drag_cx, drag_pivot_y, drag_scale)) = drag_pose {
                    e.tx = drag_cx - e.rest_center_x;
                    e.drop_ty = drag_pivot_y - (e.rest_y + e.height);
                    e.drop_scale = drag_scale;
                } else {
                    e.tx = 0.0;
                    e.drop_ty = 0.0;
                    e.drop_scale = 1.0;
                }
            } else {
                e.tx = old_vis_cx[i] - e.rest_center_x;
                e.drop_ty = 0.0;
                e.drop_scale = 1.0;
            }
            cx += e.width + self.spacing;
        }
        self.rebuild_target_inputs();
        self.recompute_live_pill();
    }

    fn apply_glide_back(&mut self, drag: &DockDragState) {
        let src_idx = drag.source_idx();
        let drag_pose = self.drag_visual_pose(drag);
        if let (Some(e), Some((drag_cx, drag_pivot_y, drag_scale))) =
            (self.entries.get_mut(src_idx), drag_pose)
        {
            e.tx = drag_cx - e.rest_center_x;
            e.drop_ty = drag_pivot_y - (e.rest_y + e.height);
            e.drop_scale = drag_scale;
            e.press_scale = 1.0;
        }
    }

    fn finish_drag(&mut self, favorites: &mut Vec<String>) -> Option<Vec<String>> {
        let drag = self.drag.take()?;
        self.pressed_index = None;
        self.targets_dirty = true;
        if !drag.started {
            return None;
        }
        match drag.mode {
            DockDragMode::ReorderPinned {
                source_idx,
                target_idx,
            } => {
                if source_idx != target_idx {
                    if let Some(next_favs) =
                        reorder_pinned_favorites(favorites, &drag.slot_key, target_idx)
                    {
                        *favorites = next_favs.clone();
                        self.commit_pinned_reorder_in_place(&drag, source_idx, target_idx);
                        return Some(next_favs);
                    }
                }
                self.apply_glide_back(&drag);
                None
            }
            DockDragMode::PinUnpinned {
                source_idx,
                target_pinned_idx,
            } => {
                if let (Some(ins_idx), Some(did)) = (target_pinned_idx, drag.desktop_id.as_deref()) {
                    if let Some(next_favs) = insert_pinned_favorite(favorites, did, ins_idx) {
                        *favorites = next_favs.clone();
                        self.commit_pin_unpinned_in_place(&drag, source_idx, ins_idx);
                        return Some(next_favs);
                    }
                }
                self.apply_glide_back(&drag);
                None
            }
        }
    }

    fn cancel_drag(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.pressed_index = None;
        self.targets_dirty = true;
        if drag.started {
            self.apply_glide_back(&drag);
            true
        } else {
            false
        }
    }

    fn has_displaced(&self) -> bool {
        self.is_dragging()
            || self.entries.iter().any(|e| {
                e.level > 0.0005
                    || e.tx.abs() > 0.05
                    || (e.press_scale - 1.0).abs() > 0.001
                    || e.drop_ty.abs() > 0.05
                    || (e.drop_scale - 1.0).abs() > 0.001
                    || e.bounce_start_us.is_some()
            })
    }

    fn active_air(&self) -> f64 {
        if self.magnification_enabled() {
            self.item_w * (self.zoom - 1.0) + 12.0
        } else {
            0.0
        }
    }

    fn is_pointer_in_zone(&self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        if !self.mag_active {
            let (rx, ry, rw, _rh) = self.rest_pill;
            x >= rx - 2.0 && x <= rx + rw + 2.0 && y >= ry - 2.0 && y <= self.canvas_h
        } else {
            let (lx, ly, lw, _lh) = self.live_pill;
            let top = (ly - self.active_air()).max(0.0);
            x >= lx - 14.0 && x <= lx + lw + 14.0 && y >= top && y <= self.canvas_h
        }
    }

    fn desired_input_rect(&self) -> (i32, i32, i32, i32) {
        let cw = self.canvas_w.ceil().max(1.0) as i32;
        let ch = self.canvas_h.ceil().max(1.0) as i32;
        if self.is_dragging() {
            return (0, 0, cw, ch);
        }
        let (x0, y0, x1, y1) = if self.mag_active && self.magnification_enabled() {
            let (lx, ly, lw, _) = self.live_pill;
            let top = (ly - self.active_air()).floor().max(0.0);
            let left = (lx - 16.0).floor().max(0.0);
            let right = (lx + lw + 16.0).ceil().min(self.canvas_w);
            (left as i32, top as i32, right as i32, ch)
        } else {
            let (rx, ry, rw, _rh) = self.rest_pill;
            let left = rx.floor().max(0.0) as i32;
            let top = ry.floor().max(0.0) as i32;
            let right = (rx + rw).ceil().min(self.canvas_w) as i32;
            (left, top, right, ch)
        };
        let rx0 = x0.clamp(0, cw.saturating_sub(1));
        let ry0 = y0.clamp(0, ch.saturating_sub(1));
        let rw = (x1 - rx0).clamp(1, cw - rx0);
        let rh = (y1 - ry0).clamp(1, ch - ry0);
        (rx0, ry0, rw, rh)
    }

    fn entry_live_rect(&self, entry: &MagEntry) -> (f64, f64, f64, f64) {
        let zoom = if self.zoom.is_finite() {
            self.zoom.clamp(1.0, 3.0)
        } else {
            1.0
        };
        let scale = if entry.magnifies {
            (1.0 + (zoom - 1.0) * entry.level)
                * entry.press_scale
                * entry.drop_scale
                * entry.bounce_scale
        } else {
            1.0
        };
        let lift = if entry.magnifies {
            (4.0 * entry.level).min(6.0)
        } else {
            0.0
        };
        let cx = entry.rest_center_x + entry.tx;
        let w = entry.width * scale;
        let h = entry.height * scale;
        let pivot_y = entry.rest_y + entry.height - lift + entry.bounce_ty + entry.drop_ty;
        (cx - w * 0.5, pivot_y - h, w, h)
    }

    fn entry_index_at(&self, x: f64, y: f64) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let mut best: Option<(usize, f64, f64)> = None;
        for (idx, entry) in self.entries.iter().enumerate() {
            if !entry.magnifies {
                continue;
            }
            let (rx, ry, rw, rh) = self.entry_live_rect(entry);
            let bottom = (ry + rh).max(self.canvas_h);
            if x >= rx - 2.0 && x <= rx + rw + 2.0 && y >= ry - 2.0 && y <= bottom {
                let cx = rx + rw * 0.5;
                let dist = (x - cx).abs();
                let replace = match best {
                    None => true,
                    Some((_, best_level, best_dist)) => {
                        entry.level > best_level + 1e-4
                            || ((entry.level - best_level).abs() <= 1e-4 && dist < best_dist)
                    }
                };
                if replace {
                    best = Some((idx, entry.level, dist));
                }
            }
        }
        best.map(|(idx, _, _)| idx)
    }

    fn recompute_live_pill(&mut self) -> bool {
        let prev_pill = self.live_pill;
        if self.is_dragging() {
            self.live_pill = self.rest_pill;
            return (self.live_pill.0 - prev_pill.0).abs() > 0.05
                || (self.live_pill.2 - prev_pill.2).abs() > 0.05;
        }
        let zoom = if self.zoom.is_finite() {
            self.zoom.clamp(1.0, 3.0)
        } else {
            1.0
        };
        let mut min_left = f64::INFINITY;
        let mut max_right = f64::NEG_INFINITY;

        for e in &self.entries {
            let scale = if e.magnifies {
                1.0 + (zoom - 1.0) * e.level
            } else {
                1.0
            };
            let cx = e.rest_center_x + e.tx;
            let half_w = (e.width * scale) * 0.5;
            min_left = min_left.min(cx - half_w);
            max_right = max_right.max(cx + half_w);
        }

        if min_left.is_finite() && max_right.is_finite() && max_right > min_left {
            let inner_pad = self.pill_pad_x + DOCK_PILL_BORDER;
            let edge_pad = self
                .hover_edge_margin
                .clamp(2.0, (self.canvas_w * 0.25).max(2.0));
            let min_pill_w = (2.0 * inner_pad + 8.0).min((self.canvas_w - 2.0 * edge_pad).max(8.0));
            let px = (min_left - inner_pad)
                .clamp(edge_pad, (self.canvas_w - edge_pad - min_pill_w).max(edge_pad));
            let pr = (max_right + inner_pad)
                .clamp(px + min_pill_w, (self.canvas_w - edge_pad).max(px + min_pill_w));
            self.live_pill = (px, self.rest_pill.1, pr - px, self.rest_pill.3);
        } else {
            self.live_pill = self.rest_pill;
        }

        (self.live_pill.0 - prev_pill.0).abs() > 0.05
            || (self.live_pill.2 - prev_pill.2).abs() > 0.05
    }

    fn reset_to_rest(&mut self) -> bool {
        self.mag_active = false;
        self.pressed_index = None;
        self.last_frame_us = 0;
        self.targets_dirty = true;
        let mut changed = false;
        for e in &mut self.entries {
            if e.level > 0.0
                || e.tx.abs() > 0.0
                || (e.press_scale - 1.0).abs() > 1e-4
                || e.drop_ty.abs() > 1e-4
                || (e.drop_scale - 1.0).abs() > 1e-4
            {
                changed = true;
            }
            e.level = 0.0;
            e.tx = 0.0;
            e.press_scale = 1.0;
            e.drop_ty = 0.0;
            e.drop_scale = 1.0;
        }
        let pill_changed = self.recompute_live_pill();
        changed || pill_changed
    }

    fn rebuild_target_inputs(&mut self) {
        self.cached_inputs.clear();
        self.cached_inputs.reserve(self.entries.len());
        for e in &self.entries {
            self.cached_inputs.push(MagnifyItemInput {
                center: e.rest_center_x,
                length: e.width,
                magnifies: e.magnifies,
            });
        }
        self.targets_dirty = true;
    }

    /// Advances magnification, press scale, and launch bounce by `dt_us` microseconds.
    /// Returns `(any_visual_change, all_settled)`. Crucially starts `all_settled = true` so
    /// stationary hovers converge and put the tick callback to sleep (0% idle CPU).
    fn step_animation(&mut self, dt_us: i64, now_us: i64) -> (bool, bool) {
        let dragging = self.is_dragging();
        let active = !dragging && self.mag_active && self.magnification_enabled();
        let need_recompute = self.targets_dirty
            || self.cached_targets.len() != self.entries.len()
            || self.last_target_active != active
            || (active && (self.pointer_x - self.last_target_pointer_x).abs() > 0.05);

        if need_recompute {
            if dragging {
                self.cached_targets.clear();
                self.cached_targets
                    .resize(self.entries.len(), MagnifyItemOutput::default());
                if let Some(drag) = self.drag.as_ref() {
                    match drag.mode {
                        DockDragMode::ReorderPinned {
                            source_idx,
                            target_idx,
                        } => {
                            let pinned_count = self.pinned_entry_count();
                            let pinned_centers: Vec<f64> = self
                                .entries
                                .iter()
                                .take(pinned_count)
                                .map(|e| e.rest_center_x)
                                .collect();
                            let shifts = compute_drag_slot_translations(
                                &pinned_centers,
                                source_idx,
                                target_idx,
                            );
                            for (i, shift) in shifts.into_iter().enumerate() {
                                if let Some(tgt) = self.cached_targets.get_mut(i) {
                                    tgt.translation = shift;
                                }
                            }
                        }
                        DockDragMode::PinUnpinned {
                            source_idx,
                            target_pinned_idx: Some(ins_idx),
                        } => {
                            let shift = self.item_w + self.spacing;
                            for i in ins_idx..source_idx.min(self.entries.len()) {
                                if let Some(tgt) = self.cached_targets.get_mut(i) {
                                    tgt.translation = shift;
                                }
                            }
                        }
                        DockDragMode::PinUnpinned {
                            target_pinned_idx: None,
                            ..
                        } => {}
                    }
                }
            } else if active {
                if self.cached_inputs.len() != self.entries.len() {
                    self.rebuild_target_inputs();
                }
                self.cached_targets = compute_pulsar_magnification(
                    &self.cached_inputs,
                    self.pointer_x,
                    self.eff_size,
                    self.zoom,
                    PULSAR_MAGNIFY_EXTENT,
                    PULSAR_MAGNIFY_CONVEXITY,
                    self.work_start,
                    self.work_end,
                );
            } else {
                self.cached_targets.clear();
                self.cached_targets
                    .resize(self.entries.len(), MagnifyItemOutput::default());
            }
            self.last_target_pointer_x = self.pointer_x;
            self.last_target_active = active;
            self.targets_dirty = false;
        }

        let smooth = if self.enable_animations {
            magnify_smoothing_factor(dt_us)
        } else {
            1.0
        };
        let press_smooth = if self.enable_animations {
            1.0 - (-(dt_us as f64) / 30_000.0).exp()
        } else {
            1.0
        };

        let mut all_settled = true;
        let mut any_visual_change = false;
        let pressed_index = if dragging { None } else { self.pressed_index };

        if let Some(drag) = self.drag.as_mut().filter(|d| d.started) {
            let prev_lift = drag.lift_progress;
            let next_lift = prev_lift + (1.0 - prev_lift) * press_smooth;
            if (1.0 - next_lift).abs() < 0.005 {
                drag.lift_progress = 1.0;
            } else {
                drag.lift_progress = next_lift;
                all_settled = false;
            }
            if (drag.lift_progress - prev_lift).abs() > 1e-4 {
                any_visual_change = true;
            }
        }

        for (idx, (e, tgt)) in self
            .entries
            .iter_mut()
            .zip(self.cached_targets.iter())
            .enumerate()
        {
            let prev_l = e.level;
            let prev_tx = e.tx;
            let prev_ps = e.press_scale;
            let prev_dty = e.drop_ty;
            let prev_dsc = e.drop_scale;

            let (next_l, l_done) = ease_step(e.level, tgt.level, smooth);
            let (next_tx, tx_done) = ease_step(e.tx, tgt.translation, smooth);
            e.level = if next_l.is_finite() {
                next_l.clamp(0.0, 1.0)
            } else {
                0.0
            };
            e.tx = if next_tx.is_finite() { next_tx } else { 0.0 };
            if (e.level - prev_l).abs() > 1e-4 || (e.tx - prev_tx).abs() > 1e-4 {
                any_visual_change = true;
            }
            if !l_done || !tx_done {
                all_settled = false;
            }

            let target_ps = if pressed_index == Some(idx) {
                DOCK_PRESS_SCALE
            } else {
                1.0
            };
            let next_ps = prev_ps + (target_ps - prev_ps) * press_smooth;
            if (target_ps - next_ps).abs() < 0.001 {
                e.press_scale = target_ps;
            } else {
                e.press_scale = next_ps;
                all_settled = false;
            }
            if (e.press_scale - prev_ps).abs() > 1e-4 {
                any_visual_change = true;
            }

            let (next_dty, dty_done) = ease_step(e.drop_ty, 0.0, smooth);
            e.drop_ty = if next_dty.is_finite() { next_dty } else { 0.0 };
            if !dty_done {
                all_settled = false;
            }
            if (e.drop_ty - prev_dty).abs() > 1e-4 {
                any_visual_change = true;
            }

            let next_dsc = prev_dsc + (1.0 - prev_dsc) * smooth;
            if (1.0 - next_dsc).abs() < 0.001 {
                e.drop_scale = 1.0;
            } else {
                e.drop_scale = if next_dsc.is_finite() { next_dsc } else { 1.0 };
                all_settled = false;
            }
            if (e.drop_scale - prev_dsc).abs() > 1e-4 {
                any_visual_change = true;
            }

            if let Some(start_us) = e.bounce_start_us {
                let elapsed = if start_us <= 0 {
                    e.bounce_start_us = Some(now_us);
                    0
                } else {
                    now_us.saturating_sub(start_us)
                };
                if let Some((ty, sc)) = eval_dock_bounce_frame(elapsed) {
                    e.bounce_ty = ty;
                    e.bounce_scale = sc;
                    any_visual_change = true;
                    all_settled = false;
                } else {
                    e.bounce_start_us = None;
                    e.bounce_ty = 0.0;
                    e.bounce_scale = 1.0;
                    any_visual_change = true;
                }
            }
        }

        let pill_changed = self.recompute_live_pill();
        (any_visual_change || pill_changed, all_settled)
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DockGpuCanvas {
        pub mag_state: RefCell<Option<Rc<RefCell<MagAnimState>>>>,
        pub mon_dims: RefCell<Option<Rc<Cell<(f64, f64)>>>>,
        pub pill_style: RefCell<Option<Rc<Cell<DockPillStyle>>>>,
        pub glass_cache: RefCell<Option<GlassBackdropCache>>,
        pub last_alloc: Cell<(i32, i32)>,
        pub on_resize: RefCell<Option<Box<dyn Fn(&super::DockGpuCanvas)>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DockGpuCanvas {
        const NAME: &'static str = "RingoDockGpuCanvas";
        type Type = super::DockGpuCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for DockGpuCanvas {
        fn dispose(&self) {
            let obj = self.obj();
            while let Some(child) = obj.first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for DockGpuCanvas {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let (cw, ch) = if let Some(st_rc) = self.mag_state.borrow().as_ref() {
                let st = st_rc.borrow();
                (
                    st.canvas_w.ceil().max(1.0) as i32,
                    st.canvas_h.ceil().max(1.0) as i32,
                )
            } else {
                (320, 84)
            };
            match orientation {
                gtk::Orientation::Horizontal => (cw, cw, -1, -1),
                gtk::Orientation::Vertical => (ch, ch, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let obj = self.obj();
            let mut next = obj.first_child();
            while let Some(child) = next {
                next = child.next_sibling();
                if let Ok(pop) = child.downcast::<gtk::Popover>() {
                    pop.present();
                }
            }
            if self.last_alloc.replace((width, height)) != (width, height) {
                if let Some(cb) = self.on_resize.borrow().as_ref() {
                    cb(&obj);
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (Some(st_rc), Some(dims_rc), Some(style_rc), Some(gc)) = (
                self.mag_state.borrow().clone(),
                self.mon_dims.borrow().clone(),
                self.pill_style.borrow().clone(),
                self.glass_cache.borrow().clone(),
            ) else {
                return;
            };
            let (mon_w, mon_h) = dims_rc.get();
            let ps = style_rc.get();
            let st = st_rc.borrow();

            let (px, py, pw, ph) = st.live_pill;
            if pw > 2.0 && ph > 2.0 {
                let radius = st.border_radius.clamp(2.0, (ph * 0.5).min(pw * 0.5));
                let shadow_scale = (radius / DOCK_BORDER_RADIUS).clamp(0.45, 1.0);
                let pill_rect =
                    gtk::graphene::Rect::new(px as f32, py as f32, pw as f32, ph as f32);
                let pill_rrect = gtk::gsk::RoundedRect::from_rect(pill_rect, radius as f32);

                // 1. GPU outset drop shadow.
                let shadow_color = gdk::RGBA::new(0.0, 0.0, 0.0, 0.22);
                snapshot.append_outset_shadow(
                    &pill_rrect,
                    &shadow_color,
                    0.0,
                    (4.0 * shadow_scale) as f32,
                    0.0,
                    (14.0 * shadow_scale) as f32,
                );

                // 2. Pixel-locked GPU-resident blurred wallpaper texture + Liquid Glass tint fill.
                snapshot.push_rounded_clip(&pill_rrect);
                if let Some((wp_tex, wp_w, wp_h)) = gc.gpu_texture() {
                    if wp_w > 0 && wp_h > 0 && mon_w > 1.0 && mon_h > 1.0 {
                        let left_inset = dock_left_inset(mon_w.round() as i32) as f64;
                        let avail_w = (mon_w - left_inset).max(st.canvas_w);
                        let screen_x = (left_inset + (avail_w - st.canvas_w) * 0.5 + px).max(0.0);
                        let screen_y = (mon_h - EDGE_DISTANCE as f64 - ph).max(0.0);
                        let scale = (mon_w / wp_w as f64).max(mon_h / wp_h as f64);
                        let scaled_w = wp_w as f64 * scale;
                        let scaled_h = wp_h as f64 * scale;
                        let ox = (mon_w - scaled_w) * 0.5 - screen_x;
                        let oy = (mon_h - scaled_h) * 0.5 - screen_y;
                        let wp_rect = gtk::graphene::Rect::new(
                            (px + ox) as f32,
                            (py + oy) as f32,
                            scaled_w as f32,
                            scaled_h as f32,
                        );
                        snapshot.append_scaled_texture(
                            &wp_tex,
                            gtk::gsk::ScalingFilter::Linear,
                            &wp_rect,
                        );
                    }
                }
                snapshot.append_color(&rgba_to_gdk(ps.bg), &pill_rect);
                snapshot.pop();

                // 3. Directional specular glass rim (top highlight, side edge, bottom rim).
                let rim_top = rgba_to_gdk(ps.rim_top);
                let rim_side = rgba_to_gdk(ps.border);
                let rim_bottom = rgba_to_gdk(ps.rim_bottom);
                snapshot.append_border(
                    &pill_rrect,
                    &[1.0, 1.0, 1.0, 1.0],
                    &[rim_top, rim_side, rim_bottom, rim_side],
                );
            }

            let sep_rgba = rgba_to_gdk(ps.sep);
            let dot_rgba = rgba_to_gdk(ps.dot);
            let dot_focused_rgba = rgba_to_gdk(ps.dot_focused);
            let tile_bg_rgba = rgba_to_gdk(ps.tile_bg);
            let tile_border_rgba = rgba_to_gdk(ps.tile_border);
            let zoom = if st.zoom.is_finite() {
                st.zoom.clamp(1.0, 3.0)
            } else {
                1.0
            };

            // 4. Vertical separators (drawn first, behind magnified icons if close).
            for e in &st.entries {
                if !e.magnifies {
                    let cx = e.rest_center_x + e.tx;
                    let sep_rect = gtk::graphene::Rect::new(
                        (cx - 0.5) as f32,
                        e.rest_y as f32,
                        1.0,
                        e.height as f32,
                    );
                    snapshot.append_color(&sep_rgba, &sep_rect);
                }
            }

            // 5. Non-scaling running / focused indicator dots.
            let drag_source_idx = st.active_drag_source_idx();
            for (idx, e) in st.entries.iter().enumerate() {
                if drag_source_idx == Some(idx) {
                    continue;
                }
                if let DockEntryKind::App {
                    running: true,
                    focused,
                    ..
                } = &e.kind
                {
                    let cx = e.rest_center_x + e.tx;
                    let dw = if *focused {
                        st.dot_size + 2.0
                    } else {
                        st.dot_size
                    };
                    let dh = st.dot_size;
                    let dx = cx - dw * 0.5;
                    let dy = e.dot_rest_y + (st.dot_wrap_h - dh) * 0.5;
                    let drect =
                        gtk::graphene::Rect::new(dx as f32, dy as f32, dw as f32, dh as f32);
                    let drrect = gtk::gsk::RoundedRect::from_rect(drect, (dh * 0.5) as f32);
                    snapshot.push_rounded_clip(&drrect);
                    snapshot.append_color(
                        if *focused { &dot_focused_rgba } else { &dot_rgba },
                        &drect,
                    );
                    snapshot.pop();
                }
            }

            // 6. GPU-scaled app icons, minimized tiles, and Trash.
            for (idx, e) in st.entries.iter().enumerate() {
                if !e.magnifies || drag_source_idx == Some(idx) {
                    continue;
                }
                let scale = (1.0 + (zoom - 1.0) * e.level)
                    * e.press_scale
                    * e.drop_scale
                    * e.bounce_scale;
                let lift = (4.0 * e.level).min(6.0);
                let cx = e.rest_center_x + e.tx;
                let pivot_y = e.rest_y + e.height - lift + e.bounce_ty + e.drop_ty;
                let slot_h = e.height * scale;
                let slot_top = pivot_y - slot_h;

                match &e.kind {
                    DockEntryKind::Minimized { min_icon_size, .. } => {
                        let tile_sz = ((*min_icon_size + 6.0).min(e.width)) * scale;
                        let tx = cx - tile_sz * 0.5;
                        let ty = slot_top + (slot_h - tile_sz) * 0.5;
                        let tile_rect = gtk::graphene::Rect::new(
                            tx as f32,
                            ty as f32,
                            tile_sz as f32,
                            tile_sz as f32,
                        );
                        let tile_rrect =
                            gtk::gsk::RoundedRect::from_rect(tile_rect, (6.0 * scale) as f32);
                        snapshot.push_opacity(0.92);
                        snapshot.push_rounded_clip(&tile_rrect);
                        snapshot.append_color(&tile_bg_rgba, &tile_rect);
                        snapshot.pop();
                        snapshot.append_border(
                            &tile_rrect,
                            &[1.0, 1.0, 1.0, 1.0],
                            &[
                                tile_border_rgba,
                                tile_border_rgba,
                                tile_border_rgba,
                                tile_border_rgba,
                            ],
                        );
                        if let Some(tex) = &e.texture {
                            let icon_draw = *min_icon_size * scale;
                            let ix = cx - icon_draw * 0.5;
                            let iy = slot_top + (slot_h - icon_draw) * 0.5;
                            let icon_rect = gtk::graphene::Rect::new(
                                ix as f32,
                                iy as f32,
                                icon_draw as f32,
                                icon_draw as f32,
                            );
                            let filter = if st.pixel_art_icons {
                                if (icon_draw - icon_draw.round()).abs() < 0.05
                                    && ((icon_draw.round() as i32) % 20 == 0)
                                {
                                    gtk::gsk::ScalingFilter::Nearest
                                } else {
                                    gtk::gsk::ScalingFilter::Linear
                                }
                            } else {
                                gtk::gsk::ScalingFilter::Trilinear
                            };
                            snapshot.append_scaled_texture(tex, filter, &icon_rect);
                        }
                        snapshot.pop();
                    }
                    DockEntryKind::App { .. } | DockEntryKind::Trash { .. } => {
                        if let Some(tex) = &e.texture {
                            let icon_draw = st.eff_size * scale;
                            let ix = cx - icon_draw * 0.5;
                            let iy = pivot_y - (st.item_pad + st.eff_size) * scale;
                            let icon_rect = gtk::graphene::Rect::new(
                                ix as f32,
                                iy as f32,
                                icon_draw as f32,
                                icon_draw as f32,
                            );
                            let filter = if st.pixel_art_icons {
                                if (icon_draw - icon_draw.round()).abs() < 0.05
                                    && ((icon_draw.round() as i32) % 20 == 0)
                                {
                                    gtk::gsk::ScalingFilter::Nearest
                                } else {
                                    gtk::gsk::ScalingFilter::Linear
                                }
                            } else {
                                gtk::gsk::ScalingFilter::Trilinear
                            };
                            snapshot.append_scaled_texture(tex, filter, &icon_rect);
                        }
                    }
                    DockEntryKind::Separator => {}
                }
            }

            // 7. Floating dragged app icon rendered last (on top) with subtle GPU drop shadow.
            if let Some(drag) = st.drag.as_ref().filter(|d| d.started) {
                if let Some((cx, pivot_y, scale)) = st.drag_visual_pose(drag) {
                    if let Some(tex) = st
                        .entries
                        .get(drag.source_idx())
                        .and_then(|e| e.texture.as_ref())
                    {
                        let icon_draw = st.eff_size * scale;
                        let ix = cx - icon_draw * 0.5;
                        let iy = pivot_y - (st.item_pad + st.eff_size) * scale;
                        let icon_rect = gtk::graphene::Rect::new(
                            ix as f32,
                            iy as f32,
                            icon_draw as f32,
                            icon_draw as f32,
                        );
                        let shadow_alpha = (0.34 * drag.lift_progress).clamp(0.0, 0.34) as f32;
                        let shadow = gtk::gsk::Shadow::new(
                            gdk::RGBA::new(0.0, 0.0, 0.0, shadow_alpha),
                            0.0,
                            (6.0 * drag.lift_progress) as f32,
                            (12.0 * drag.lift_progress) as f32,
                        );
                        snapshot.push_shadow(&[shadow]);
                        let filter = if st.pixel_art_icons {
                            if (icon_draw - icon_draw.round()).abs() < 0.05
                                && ((icon_draw.round() as i32) % 20 == 0)
                            {
                                gtk::gsk::ScalingFilter::Nearest
                            } else {
                                gtk::gsk::ScalingFilter::Linear
                            }
                        } else {
                            gtk::gsk::ScalingFilter::Trilinear
                        };
                        snapshot.append_scaled_texture(tex, filter, &icon_rect);
                        snapshot.pop();
                    }
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct DockGpuCanvas(ObjectSubclass<imp::DockGpuCanvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl DockGpuCanvas {
    fn new(
        mag_state: Rc<RefCell<MagAnimState>>,
        mon_dims: Rc<Cell<(f64, f64)>>,
        pill_style: Rc<Cell<DockPillStyle>>,
        glass_cache: GlassBackdropCache,
        on_resize: impl Fn(&Self) + 'static,
    ) -> Self {
        let obj: Self = glib::Object::builder().build();
        let imp = obj.imp();
        *imp.mag_state.borrow_mut() = Some(mag_state);
        *imp.mon_dims.borrow_mut() = Some(mon_dims);
        *imp.pill_style.borrow_mut() = Some(pill_style);
        *imp.glass_cache.borrow_mut() = Some(glass_cache);
        *imp.on_resize.borrow_mut() = Some(Box::new(on_resize));
        obj.set_focusable(false);
        obj.set_overflow(gtk::Overflow::Visible);
        obj
    }
}

fn adjust_pointer_for_dock_resize(
    pointer_x: f64,
    pointer_y: f64,
    old_w: f64,
    old_h: f64,
    new_w: f64,
    new_h: f64,
) -> (f64, f64) {
    if old_w > 0.0 && old_h > 0.0 {
        (
            pointer_x + (new_w - old_w) * 0.5,
            pointer_y + (new_h - old_h),
        )
    } else {
        (pointer_x, pointer_y)
    }
}

type SavedEntryAnim = (
    String,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    Option<i64>,
    f64,
    f64,
    bool,
);

fn restore_entries_anim_from_saved(entries: &mut [MagEntry], saved_anims: &mut [SavedEntryAnim]) {
    let apply = |e: &mut MagEntry, saved: &mut SavedEntryAnim| {
        saved.10 = true;
        e.level = saved.2;
        e.tx = saved.3;
        e.press_scale = saved.4;
        e.drop_ty = saved.5;
        e.drop_scale = saved.6;
        e.bounce_start_us = saved.7;
        e.bounce_ty = saved.8;
        e.bounce_scale = saved.9;
    };
    let mut matched = vec![false; entries.len()];
    for (idx, e) in entries.iter_mut().enumerate() {
        let key = entry_anim_key(&e.kind);
        if let Some(saved) = saved_anims
            .iter_mut()
            .find(|s| !s.10 && s.0 == key && (s.1 - e.rest_center_x).abs() < 0.5)
        {
            apply(e, saved);
            matched[idx] = true;
        }
    }
    for (idx, e) in entries.iter_mut().enumerate() {
        if matched[idx] {
            continue;
        }
        let key = entry_anim_key(&e.kind);
        if let Some(saved) = saved_anims.iter_mut().find(|s| !s.10 && s.0 == key) {
            apply(e, saved);
        }
    }
}

fn sync_input_region(window: &gtk::ApplicationWindow, state: &mut MagAnimState, force: bool) {
    let rect = state.desired_input_rect();
    if !force {
        if let Some(prev) = state.last_input_rect {
            if (prev.0 - rect.0).abs() < 2
                && (prev.1 - rect.1).abs() < 2
                && (prev.2 - rect.2).abs() < 2
                && (prev.3 - rect.3).abs() < 2
            {
                return;
            }
        }
    }
    if let Some(surface) = window.surface() {
        let region = cairo::Region::create_rectangle(&cairo::RectangleInt::new(
            rect.0, rect.1, rect.2, rect.3,
        ));
        surface.set_input_region(&region);
        state.last_input_rect = Some(rect);
    }
}

fn ensure_mag_tick(
    dock_canvas: &DockGpuCanvas,
    window: &gtk::ApplicationWindow,
    mag_state: &Rc<RefCell<MagAnimState>>,
) {
    {
        let mut st = mag_state.borrow_mut();
        if st.tick_running {
            return;
        }
        st.tick_running = true;
        st.last_frame_us = 0;
    }
    let canvas_c = dock_canvas.clone();
    let win_c = window.clone();
    let st_c = Rc::clone(mag_state);
    dock_canvas.add_tick_callback(move |_widget, clock| {
        let now_us = clock.frame_time();
        let Ok(mut st) = st_c.try_borrow_mut() else {
            return glib::ControlFlow::Continue;
        };
        if st.entries.is_empty() {
            st.tick_running = false;
            st.last_frame_us = 0;
            return glib::ControlFlow::Break;
        }

        let dt_us = if st.last_frame_us > 0 {
            (now_us - st.last_frame_us).clamp(1_000, 100_000)
        } else {
            16_667
        };
        st.last_frame_us = now_us;

        let active = !st.is_dragging() && st.mag_active && st.magnification_enabled();
        let (needs_draw, all_settled) = st.step_animation(dt_us, now_us);
        sync_input_region(&win_c, &mut st, false);
        if needs_draw {
            canvas_c.queue_draw();
        }

        if all_settled {
            if !active && !st.is_dragging() && st.reset_to_rest() {
                canvas_c.queue_draw();
            }
            sync_input_region(&win_c, &mut st, false);
            st.tick_running = false;
            st.last_frame_us = 0;
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[derive(Debug)]
struct DockSlot<'a> {
    key: String,
    desktop_id: Option<String>,
    windows: Vec<&'a WindowSnapshot>,
    is_pinned: bool,
}

fn plan_dock_groups<'a>(
    favorites: &[String],
    windows: &'a [WindowSnapshot],
    mut resolve: impl FnMut(&WindowSnapshot) -> Option<String>,
    mut canonical: impl FnMut(&str) -> Option<String>,
) -> (Vec<DockSlot<'a>>, Vec<DockSlot<'a>>) {
    let mut pinned_slots: Vec<DockSlot<'a>> = Vec::new();
    let mut pinned_lookup: HashMap<String, usize> = HashMap::new();
    let mut seen_pinned = HashSet::new();

    for fav in favorites {
        let fav_trimmed = fav.trim();
        if fav_trimmed.is_empty() || !seen_pinned.insert(fav_trimmed.to_ascii_lowercase()) {
            continue;
        }
        let canon = canonical(fav_trimmed);
        let idx = pinned_slots.len();
        pinned_lookup.insert(fav_trimmed.to_ascii_lowercase(), idx);
        pinned_lookup.insert(
            strip_desktop_suffix(fav_trimmed).to_ascii_lowercase(),
            idx,
        );
        if let Some(c) = canon.as_deref() {
            pinned_lookup.entry(c.to_ascii_lowercase()).or_insert(idx);
            pinned_lookup
                .entry(strip_desktop_suffix(c).to_ascii_lowercase())
                .or_insert(idx);
        }
        pinned_slots.push(DockSlot {
            key: fav_trimmed.to_string(),
            desktop_id: canon.or_else(|| Some(fav_trimmed.to_string())),
            windows: Vec::new(),
            is_pinned: true,
        });
    }

    if pinned_slots.is_empty() {
        for &def_str in DEFAULT_FAVORITE_APPS {
            let def = def_str.to_string();
            let canon = canonical(&def);
            let idx = pinned_slots.len();
            pinned_lookup.entry(def.to_ascii_lowercase()).or_insert(idx);
            pinned_lookup
                .entry(strip_desktop_suffix(&def).to_ascii_lowercase())
                .or_insert(idx);
            if let Some(c) = canon.as_deref() {
                pinned_lookup.entry(c.to_ascii_lowercase()).or_insert(idx);
                pinned_lookup
                    .entry(strip_desktop_suffix(c).to_ascii_lowercase())
                    .or_insert(idx);
            }
            pinned_slots.push(DockSlot {
                key: def.clone(),
                desktop_id: canon.or(Some(def)),
                windows: Vec::new(),
                is_pinned: true,
            });
        }
    }

    let mut unpinned_map: HashMap<String, DockSlot<'a>> = HashMap::new();
    for w in windows {
        if app_resolver::is_shell_ui_app_id(&w.app_id) {
            continue;
        }
        let resolved_id = resolve(w);
        if let Some(did) = resolved_id.as_deref() {
            let did_lower = did.to_ascii_lowercase();
            let stem_lower = strip_desktop_suffix(did).to_ascii_lowercase();
            if let Some(&idx) = pinned_lookup
                .get(&did_lower)
                .or_else(|| pinned_lookup.get(&stem_lower))
            {
                pinned_slots[idx].windows.push(w);
                continue;
            }
            let slot = unpinned_map.entry(did_lower).or_insert_with(|| DockSlot {
                key: did.to_string(),
                desktop_id: Some(did.to_string()),
                windows: Vec::new(),
                is_pinned: false,
            });
            slot.windows.push(w);
            continue;
        }

        // Unresolved fallback: check raw window identifiers against pinned stems case-insensitively.
        let mut matched_pinned = None;
        for raw in [&w.app_id, &w.wm_class, &w.wm_class_instance] {
            let t = raw.trim();
            if t.is_empty() {
                continue;
            }
            let tl = t.to_ascii_lowercase();
            let sl = strip_desktop_suffix(t).to_ascii_lowercase();
            if let Some(&idx) = pinned_lookup.get(&tl).or_else(|| pinned_lookup.get(&sl)) {
                matched_pinned = Some(idx);
                break;
            }
        }
        if let Some(idx) = matched_pinned {
            pinned_slots[idx].windows.push(w);
            continue;
        }

        let raw_key = [&w.app_id, &w.wm_class, &w.wm_class_instance]
            .into_iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("window:{}", w.id));
        let map_key = format!("raw:{}", raw_key.to_ascii_lowercase());
        let slot = unpinned_map.entry(map_key).or_insert_with(|| DockSlot {
            key: raw_key,
            desktop_id: None,
            windows: Vec::new(),
            is_pinned: false,
        });
        slot.windows.push(w);
    }

    let mut unpinned_slots: Vec<DockSlot<'a>> = unpinned_map.into_values().collect();
    unpinned_slots.sort_by(|a, b| {
        a.key
            .to_ascii_lowercase()
            .cmp(&b.key.to_ascii_lowercase())
            .then_with(|| a.key.cmp(&b.key))
    });

    (pinned_slots, unpinned_slots)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DockAutohideAction {
    ShowFixed,
    HideSuppressed,
    RevealAutohide,
    HideAutohide,
}

pub(crate) fn evaluate_dock_autohide(
    dock_allowed: bool,
    dock_fixed: bool,
    pointer_inside: bool,
    edge_hovered: bool,
    popover_open: bool,
) -> DockAutohideAction {
    if !dock_allowed {
        return DockAutohideAction::HideSuppressed;
    }
    if dock_fixed {
        return DockAutohideAction::ShowFixed;
    }
    if pointer_inside || edge_hovered || popover_open {
        DockAutohideAction::RevealAutohide
    } else {
        DockAutohideAction::HideAutohide
    }
}

struct AutohideState {
    dock_fixed: bool,
    dock_allowed: bool,
    hidden: bool,
    edge_hovered: bool,
    hide_timer: Option<glib::SourceId>,
}

fn cancel_hide_timer(ah: &mut AutohideState) {
    if let Some(id) = ah.hide_timer.take() {
        id.remove();
    }
}

fn reveal_dock(
    window: &gtk::ApplicationWindow,
    dock_canvas: &DockGpuCanvas,
    autohide_state: &Rc<RefCell<AutohideState>>,
) {
    let was_hidden = {
        let mut ah = autohide_state.borrow_mut();
        cancel_hide_timer(&mut ah);
        if ah.hidden {
            ah.hidden = false;
            true
        } else {
            false
        }
    };
    if was_hidden || !window.is_visible() {
        dock_canvas.set_opacity(1.0);
        window.set_visible(true);
        window.queue_draw();
        dock_canvas.queue_draw();
    }
}

fn hide_dock_now(
    window: &gtk::ApplicationWindow,
    mag_state: &Rc<RefCell<MagAnimState>>,
    autohide_state: &Rc<RefCell<AutohideState>>,
) {
    {
        let mut ah = autohide_state.borrow_mut();
        cancel_hide_timer(&mut ah);
        ah.hidden = true;
    }
    {
        let mut st = mag_state.borrow_mut();
        st.pointer_inside = false;
        st.drag = None;
        st.reset_to_rest();
        st.last_input_rect = None;
    }
    window.set_visible(false);
}

fn schedule_autohide_hide(
    window: &gtk::ApplicationWindow,
    mag_state: &Rc<RefCell<MagAnimState>>,
    autohide_state: &Rc<RefCell<AutohideState>>,
) {
    let should_schedule = {
        let ah = autohide_state.borrow();
        let (pointer_inside, hold_open) = {
            let st = mag_state.borrow();
            (st.pointer_inside, st.popover_open_count > 0 || st.is_dragging())
        };
        !ah.hidden
            && ah.hide_timer.is_none()
            && evaluate_dock_autohide(
                ah.dock_allowed,
                ah.dock_fixed,
                pointer_inside,
                ah.edge_hovered,
                hold_open,
            ) == DockAutohideAction::HideAutohide
    };
    if !should_schedule {
        return;
    }
    let win_w = window.downgrade();
    let mag_w = Rc::downgrade(mag_state);
    let ah_w = Rc::downgrade(autohide_state);
    let id = glib::timeout_add_local_once(
        std::time::Duration::from_millis(AUTOHIDE_HIDE_DELAY_MS),
        move || {
            let (Some(win), Some(mag), Some(ah_rc)) =
                (win_w.upgrade(), mag_w.upgrade(), ah_w.upgrade())
            else {
                return;
            };
            let should_hide = {
                let mut ah = ah_rc.borrow_mut();
                // One-shot GLib source is automatically removed once it fires.
                ah.hide_timer = None;
                if ah.hidden {
                    false
                } else {
                    let (pointer_inside, hold_open) = {
                        let st = mag.borrow();
                        (st.pointer_inside, st.popover_open_count > 0 || st.is_dragging())
                    };
                    if evaluate_dock_autohide(
                        ah.dock_allowed,
                        ah.dock_fixed,
                        pointer_inside,
                        ah.edge_hovered,
                        hold_open,
                    ) == DockAutohideAction::HideAutohide
                    {
                        ah.hidden = true;
                        true
                    } else {
                        false
                    }
                }
            };
            if should_hide {
                {
                    let mut st = mag.borrow_mut();
                    st.reset_to_rest();
                    st.last_input_rect = None;
                }
                win.set_visible(false);
            }
        },
    );
    autohide_state.borrow_mut().hide_timer = Some(id);
}

#[allow(clippy::too_many_arguments)]
fn open_entry_context_menu(
    popover: &gtk::Popover,
    dock_canvas: &DockGpuCanvas,
    mag_state: &Rc<RefCell<MagAnimState>>,
    favorites: &[String],
    ipc: &IpcClient,
    entry_idx: usize,
) {
    let (kind, live_rect) = {
        let st = mag_state.borrow();
        let Some(entry) = st.entries.get(entry_idx) else {
            return;
        };
        (entry.kind.clone(), st.entry_live_rect(entry))
    };

    let mbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let add_item = |lbl: &str, sensitive: bool, f: Box<dyn Fn()>| {
        let mb = gtk::Button::with_label(lbl);
        mb.add_css_class("ringo-menu-item");
        mb.set_has_frame(false);
        mb.set_sensitive(sensitive);
        if let Some(l) = mb.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
            l.set_xalign(0.0);
            l.set_ellipsize(pango::EllipsizeMode::End);
            l.set_max_width_chars(30);
        }
        let mp = popover.clone();
        mb.connect_clicked(move |_| {
            mp.popdown();
            f();
        });
        mbox.append(&mb);
    };
    let add_sep = || {
        let s = gtk::Separator::new(gtk::Orientation::Horizontal);
        s.add_css_class("ringo-menu-sep");
        mbox.append(&s);
    };

    match kind {
        DockEntryKind::App {
            slot_key,
            desktop_id,
            is_pinned,
            running,
            match_ids,
            quit_app_id,
            menu_windows,
            ..
        } => {
            mbox.set_size_request(210, -1);
            if !menu_windows.is_empty() {
                for (wid, title, is_min, is_foc) in menu_windows.into_iter().take(6) {
                    let label = if is_min {
                        format!("▾ {title}")
                    } else if is_foc {
                        format!("✓ {title}")
                    } else {
                        title
                    };
                    let ipc_w = ipc.clone();
                    add_item(
                        &label,
                        true,
                        Box::new(move || {
                            if is_min {
                                ipc_w.send(CompositorCommand::UnminimizeWindow(wid));
                            } else {
                                ipc_w.send(CompositorCommand::FocusWindow(wid));
                            }
                        }),
                    );
                }
                if desktop_id.is_some() || is_pinned {
                    add_sep();
                }
            }

            if let Some(did) = desktop_id.as_deref() {
                let ipc_nw = ipc.clone();
                let d_nw = did.to_string();
                add_item(
                    "新規ウィンドウ",
                    true,
                    Box::new(move || {
                        crate::app_launcher_widget::record_app_launch(&d_nw);
                        ipc_nw.send(CompositorCommand::LaunchApp {
                            desktop_id: d_nw.clone(),
                            discrete_gpu: false,
                            origin_rect: None,
                            origin_monitor: None,
                            match_hints: Vec::new(),
                        })
                    }),
                );
            }

            if is_pinned {
                let favs_cur = favorites.to_vec();
                let d_unpin = slot_key;
                add_item(
                    "Dock から削除",
                    true,
                    Box::new(move || {
                        let mut next = favs_cur.clone();
                        next.retain(|f| f != &d_unpin);
                        write_favorite_apps_dconf(&next);
                    }),
                );
            } else if let Some(did) = desktop_id {
                let favs_cur = favorites.to_vec();
                let d_pin = did;
                add_item(
                    "Dock に残す",
                    true,
                    Box::new(move || {
                        let mut next = favs_cur.clone();
                        if !next.iter().any(|f| f.eq_ignore_ascii_case(&d_pin)) {
                            next.push(d_pin.clone());
                        }
                        write_favorite_apps_dconf(&next);
                    }),
                );
            }

            if running {
                add_sep();
                let ipc_q = ipc.clone();
                add_item(
                    "終了",
                    true,
                    Box::new(move || {
                        if let Some(ref aid) = quit_app_id {
                            ipc_q.send(CompositorCommand::QuitApp(aid.clone()));
                        } else {
                            for wid in &match_ids {
                                ipc_q.send(CompositorCommand::CloseWindow(*wid));
                            }
                        }
                    }),
                );
            }
        }
        DockEntryKind::Trash {
            full,
            trash_hi_px,
            scale_factor,
            ..
        } => {
            add_item(
                "開く",
                true,
                Box::new(|| {
                    if !crate::sysinfo::spawn_detached_app("files-rs", &["trash:///"]) {
                        crate::sysinfo::spawn_detached_app("xdg-open", &["trash:///"]);
                    }
                }),
            );
            let mag_w = Rc::downgrade(mag_state);
            let canvas_w = dock_canvas.downgrade();
            add_item(
                "ゴミ箱を空にする",
                full,
                Box::new(move || {
                    let (tx, rx) = std::sync::mpsc::channel::<()>();
                    std::thread::Builder::new()
                        .name("ringo-dock-empty-trash".to_string())
                        .spawn(move || {
                            empty_trash_blocking();
                            let _ = tx.send(());
                        })
                        .ok();
                    let mw = mag_w.clone();
                    let cw = canvas_w.clone();
                    glib::timeout_add_local(
                        std::time::Duration::from_millis(80),
                        move || match rx.try_recv() {
                            Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                if let (Some(mag), Some(canvas)) = (mw.upgrade(), cw.upgrade()) {
                                    let renderer = canvas
                                        .root()
                                        .and_then(|r| r.downcast::<gtk::Window>().ok())
                                        .and_then(|w| w.renderer());
                                    let new_tex = app_resolver::resolve_named_icon_texture(
                                        "user-trash",
                                        trash_hi_px,
                                        scale_factor,
                                        renderer.as_ref(),
                                    );
                                    let mut st = mag.borrow_mut();
                                    for e in &mut st.entries {
                                        if let DockEntryKind::Trash {
                                            full: ref mut tf,
                                            ref mut tooltip,
                                            ..
                                        } = e.kind
                                        {
                                            *tf = false;
                                            *tooltip = "ゴミ箱".to_string();
                                            if new_tex.is_some() {
                                                e.texture = new_tex.clone();
                                            }
                                        }
                                    }
                                    drop(st);
                                    canvas.queue_draw();
                                }
                                glib::ControlFlow::Break
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {
                                glib::ControlFlow::Continue
                            }
                        },
                    );
                }),
            );
        }
        DockEntryKind::Minimized { .. } | DockEntryKind::Separator => return,
    }

    popover.set_child(Some(&mbox));
    let rect = gdk::Rectangle::new(
        live_rect.0.round() as i32,
        live_rect.1.round() as i32,
        live_rect.2.round().max(1.0) as i32,
        live_rect.3.round().max(1.0) as i32,
    );
    popover.set_pointing_to(Some(&rect));
    popover.popup();
}

pub struct DockWindow {
    pub monitor_name: String,
    pub window: gtk::ApplicationWindow,
    dock_canvas: DockGpuCanvas,
    context_popover: gtk::Popover,
    mon_dims: Rc<Cell<(f64, f64)>>,
    pill_style: Rc<Cell<DockPillStyle>>,
    mag_state: Rc<RefCell<MagAnimState>>,
    last_key: String,
    ipc: IpcClient,
    favorites: Rc<RefCell<Vec<String>>>,
    base_icon_size: i32,
    eff_icon_size: i32,
    eff_pill_h: i32,
    dock_visible: bool,
    dock_fixed: bool,
    dock_magnify: f64,
    effective_magnify: f64,
    enable_animations: bool,
    autohide_state: Rc<RefCell<AutohideState>>,
    last_exclusive_zone: Cell<i32>,
    last_trash_full: Cell<bool>,
    last_trash_check: Cell<std::time::Instant>,
}

impl DockWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        monitor_name: String,
        mon_snap: Option<&MonitorSnapshot>,
        glass_cache: GlassBackdropCache,
        pill_style: DockPillStyle,
        favorites: Vec<String>,
        base_icon_size: i32,
        dock_visible: bool,
        dock_fixed: bool,
        dock_magnify: f64,
        enable_animations: bool,
        ipc: IpcClient,
    ) -> Self {
        let eff_zoom = if dock_magnify.is_finite() && dock_magnify > DOCK_MAGNIFY_THRESHOLD {
            dock_magnify.clamp(1.0, 3.0)
        } else {
            1.0
        };
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-glass-dock"));
        window.set_monitor(Some(monitor));
        window.set_anchor(Edge::Bottom, true);
        window.set_margin(Edge::Bottom, 0);
        let init_metrics = DockFitMetrics::for_icon_size(
            base_icon_size.clamp(MIN_PROPORTIONAL_ICON_SIZE, MAX_BASE_ICON_SIZE),
        );
        let init_pill_h = init_metrics.rest_pill_h.ceil() as i32;
        let init_exclusive_zone = if dock_fixed {
            dock_exclusive_zone_for_pill(init_pill_h)
        } else {
            0
        };
        window.set_exclusive_zone(init_exclusive_zone);
        window.set_keyboard_mode(KeyboardMode::None);

        let geo = monitor.geometry();
        let init_w = mon_snap
            .map(|m| m.width as f64)
            .unwrap_or_else(|| geo.width().max(1280) as f64);
        let init_h = mon_snap
            .map(|m| m.height as f64)
            .unwrap_or_else(|| geo.height().max(720) as f64);
        let mon_dims = Rc::new(Cell::new((init_w, init_h)));
        let pill_style_cell = Rc::new(Cell::new(pill_style));
        let favorites_rc = Rc::new(RefCell::new(favorites));

        let mag_state = Rc::new(RefCell::new(MagAnimState {
            eff_size: init_metrics.icon_size as f64,
            item_w: init_metrics.item_w,
            item_pad: init_metrics.item_pad as f64,
            spacing: init_metrics.spacing,
            pill_pad_x: init_metrics.pill_pad_x,
            border_radius: init_metrics.border_radius,
            hover_edge_margin: init_metrics.hover_edge_margin(),
            dot_size: init_metrics.dot_size as f64,
            dot_wrap_h: init_metrics.dot_wrap_h,
            zoom: eff_zoom,
            enable_animations,
            canvas_w: 320.0,
            canvas_h: (init_pill_h + 20) as f64,
            ..MagAnimState::default()
        }));

        let autohide_state = Rc::new(RefCell::new(AutohideState {
            dock_fixed,
            dock_allowed: dock_visible,
            hidden: !dock_fixed,
            edge_hovered: false,
            hide_timer: None,
        }));

        // Pure-GPU GSK RenderNode canvas: zero per-frame Cairo rasterization or GtkFixed relayout.
        let dock_canvas = {
            let st_res = Rc::clone(&mag_state);
            let win_res = window.clone();
            DockGpuCanvas::new(
                Rc::clone(&mag_state),
                Rc::clone(&mon_dims),
                Rc::clone(&pill_style_cell),
                glass_cache,
                move |dc| {
                    let st_idle = Rc::clone(&st_res);
                    let win_idle = win_res.clone();
                    let dc_weak = dc.downgrade();
                    glib::idle_add_local_once(move || {
                        {
                            let mut st = st_idle.borrow_mut();
                            sync_input_region(&win_idle, &mut st, true);
                        }
                        if let Some(dc) = dc_weak.upgrade() {
                            dc.queue_draw();
                        }
                    });
                },
            )
        };
        dock_canvas.set_size_request(320, init_pill_h + 20);
        dock_canvas.set_has_tooltip(true);

        // Single reusable context menu popover populated on demand on right-click.
        let context_popover = gtk::Popover::new();
        context_popover.add_css_class("ringo-menu-popover");
        context_popover.set_has_arrow(false);
        context_popover.set_position(gtk::PositionType::Top);
        context_popover.set_parent(&dock_canvas);
        {
            let st_p = Rc::clone(&mag_state);
            let ah_p = Rc::clone(&autohide_state);
            let dc_p = dock_canvas.clone();
            let w_p = window.clone();
            context_popover.connect_visible_notify(move |p| {
                let (should_tick, schedule_hide, reset_cursor) = {
                    let mut st = st_p.borrow_mut();
                    if p.is_visible() {
                        let canceled_drag = st.cancel_drag();
                        st.popover_open_count = st.popover_open_count.saturating_add(1);
                        st.mag_active = false;
                        st.targets_dirty = true;
                        cancel_hide_timer(&mut ah_p.borrow_mut());
                        sync_input_region(&w_p, &mut st, false);
                        (canceled_drag || st.has_displaced(), false, canceled_drag)
                    } else {
                        st.popover_open_count = st.popover_open_count.saturating_sub(1);
                        (false, st.popover_open_count == 0, false)
                    }
                };
                if reset_cursor {
                    dc_p.set_cursor_from_name(None);
                }
                if should_tick {
                    ensure_mag_tick(&dc_p, &w_p, &st_p);
                }
                if schedule_hide {
                    schedule_autohide_hide(&w_p, &st_p, &ah_p);
                }
            });
        }

        // Native GTK4 tooltip mapped directly to live (magnified) entry rects.
        {
            let st_tip = Rc::clone(&mag_state);
            dock_canvas.connect_query_tooltip(move |_w, x, y, _keyboard_mode, tooltip| {
                let st = st_tip.borrow();
                if st.is_dragging() {
                    return false;
                }
                let Some(idx) = st.entry_index_at(x as f64, y as f64) else {
                    return false;
                };
                let Some(entry) = st.entries.get(idx) else {
                    return false;
                };
                let Some(text) = entry.tooltip_text() else {
                    return false;
                };
                let (rx, ry, rw, rh) = st.entry_live_rect(entry);
                tooltip.set_text(Some(text));
                tooltip.set_tip_area(&gdk::Rectangle::new(
                    rx.round() as i32,
                    ry.round() as i32,
                    rw.round().max(1.0) as i32,
                    rh.round().max(1.0) as i32,
                ));
                true
            });
        }

        // Unified pointer tracking in fixed canvas coordinates.
        let motion = gtk::EventControllerMotion::new();
        {
            let st_enter = Rc::clone(&mag_state);
            let ah_enter = Rc::clone(&autohide_state);
            let dc_enter = dock_canvas.clone();
            let w_enter = window.clone();
            motion.connect_enter(move |_, x, y| {
                let should_reveal = {
                    let mut ah = ah_enter.borrow_mut();
                    cancel_hide_timer(&mut ah);
                    ah.dock_allowed && !ah.dock_fixed && ah.hidden
                };
                if should_reveal {
                    reveal_dock(&w_enter, &dc_enter, &ah_enter);
                }
                let should_tick = {
                    let mut st = st_enter.borrow_mut();
                    st.pointer_inside = true;
                    st.pointer_x = x;
                    st.pointer_y = y;
                    if st.is_dragging() {
                        sync_input_region(&w_enter, &mut st, false);
                        true
                    } else {
                        let in_zone = st.magnification_enabled()
                            && st.popover_open_count == 0
                            && st.is_pointer_in_zone(x, y);
                        if st.mag_active != in_zone {
                            st.targets_dirty = true;
                        }
                        st.mag_active = in_zone;
                        sync_input_region(&w_enter, &mut st, false);
                        in_zone || st.has_displaced()
                    }
                };
                if should_tick {
                    ensure_mag_tick(&dc_enter, &w_enter, &st_enter);
                }
            });

            let st_move = Rc::clone(&mag_state);
            let ah_move = Rc::clone(&autohide_state);
            let dc_move = dock_canvas.clone();
            let w_move = window.clone();
            motion.connect_motion(move |_, x, y| {
                if ah_move.borrow().hidden {
                    return;
                }
                let should_tick = {
                    let Ok(mut st) = st_move.try_borrow_mut() else {
                        return;
                    };
                    st.pointer_inside = true;
                    st.pointer_x = x;
                    st.pointer_y = y;
                    if st.is_dragging() {
                        true
                    } else {
                        let in_zone = st.magnification_enabled()
                            && st.popover_open_count == 0
                            && st.is_pointer_in_zone(x, y);
                        if st.mag_active != in_zone {
                            st.targets_dirty = true;
                        }
                        st.mag_active = in_zone;
                        in_zone || st.has_displaced()
                    }
                };
                if should_tick {
                    ensure_mag_tick(&dc_move, &w_move, &st_move);
                }
            });

            let st_leave = Rc::clone(&mag_state);
            let ah_leave = Rc::clone(&autohide_state);
            let dc_leave = dock_canvas.clone();
            let w_leave = window.clone();
            motion.connect_leave(move |_| {
                let (should_tick, should_hide) = {
                    let mut st = st_leave.borrow_mut();
                    st.pointer_inside = false;
                    if st.has_pending_or_active_drag() {
                        (st.is_dragging() || st.has_displaced(), false)
                    } else {
                        let had_press = st.pressed_index.take().is_some();
                        st.mag_active = false;
                        st.targets_dirty = true;
                        sync_input_region(&w_leave, &mut st, false);
                        (had_press || st.has_displaced(), true)
                    }
                };
                if should_tick {
                    ensure_mag_tick(&dc_leave, &w_leave, &st_leave);
                }
                if should_hide {
                    schedule_autohide_hide(&w_leave, &st_leave, &ah_leave);
                }
            });
        }
        dock_canvas.add_controller(motion);

        // Unified left-button press & drag:
        // - Drag past threshold (>= 8px): reorder pinned icons (or drag an unpinned app into pinned zone).
        // - Click (< 8px): press-scale 0.94x feedback, launch with GPU bounce, focus/unminimize/minimize/Trash.
        let ldrag = gtk::GestureDrag::builder().button(1).build();
        {
            let shift_pressed = Rc::new(Cell::new(false));
            let drag_start = Rc::new(Cell::new((0.0_f64, 0.0_f64)));

            let st_p = Rc::clone(&mag_state);
            let dc_p = dock_canvas.clone();
            let w_p = window.clone();
            let sp_p = Rc::clone(&shift_pressed);
            let ds_p = Rc::clone(&drag_start);
            ldrag.connect_drag_begin(move |g, x, y| {
                sp_p.set(g.current_event_state().contains(gdk::ModifierType::SHIFT_MASK));
                ds_p.set((x, y));
                let hit = {
                    let Ok(mut st) = st_p.try_borrow_mut() else {
                        return;
                    };
                    if st.popover_open_count > 0 {
                        st.pressed_index = None;
                        st.drag = None;
                        false
                    } else {
                        let idx = st.entry_index_at(x, y);
                        st.pressed_index = idx;
                        if let Some(i) = idx {
                            st.begin_drag_candidate(i, x, y);
                        } else {
                            st.drag = None;
                        }
                        idx.is_some()
                    }
                };
                if hit {
                    ensure_mag_tick(&dc_p, &w_p, &st_p);
                }
            });

            let st_u = Rc::clone(&mag_state);
            let ah_u = Rc::clone(&autohide_state);
            let dc_u = dock_canvas.clone();
            let w_u = window.clone();
            let ds_u = Rc::clone(&drag_start);
            ldrag.connect_drag_update(move |g, dx, dy| {
                let (sx, sy) = ds_u.get();
                let (just_started, needs_draw) = {
                    let Ok(mut st) = st_u.try_borrow_mut() else {
                        return;
                    };
                    let (js, nd) = st.update_drag_pointer(sx + dx, sy + dy);
                    if js {
                        if let Ok(mut ah) = ah_u.try_borrow_mut() {
                            cancel_hide_timer(&mut ah);
                        }
                        sync_input_region(&w_u, &mut st, false);
                    }
                    (js, nd)
                };
                if just_started {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    dc_u.set_cursor_from_name(Some("grabbing"));
                }
                if needs_draw {
                    dc_u.queue_draw();
                    ensure_mag_tick(&dc_u, &w_u, &st_u);
                }
            });

            let st_r = Rc::clone(&mag_state);
            let ah_r = Rc::clone(&autohide_state);
            let dc_r = dock_canvas.clone();
            let w_r = window.clone();
            let fav_r = Rc::clone(&favorites_rc);
            let ipc_r = ipc.clone();
            let sp_r = Rc::clone(&shift_pressed);
            let ds_r = Rc::clone(&drag_start);
            ldrag.connect_drag_end(move |_, dx, dy| {
                dc_r.set_cursor_from_name(None);
                let (sx, sy) = ds_r.get();
                let (cur_x, cur_y) = (sx + dx, sy + dy);

                let (was_dragging, persisted_favs, action_idx, action_kind, needs_tick) = {
                    let Ok(mut st) = st_r.try_borrow_mut() else {
                        return;
                    };
                    if st.is_dragging() {
                        let persisted = fav_r
                            .try_borrow_mut()
                            .ok()
                            .and_then(|mut favs| st.finish_drag(&mut favs));
                        st.pointer_x = cur_x;
                        st.pointer_y = cur_y;
                        if st.pointer_inside
                            && st.magnification_enabled()
                            && st.popover_open_count == 0
                            && st.is_pointer_in_zone(cur_x, cur_y)
                        {
                            st.mag_active = true;
                            st.targets_dirty = true;
                        }
                        sync_input_region(&w_r, &mut st, false);
                        (true, persisted, None, None, true)
                    } else {
                        st.drag = None;
                        let pressed = st.pressed_index.take();
                        let released = st.entry_index_at(cur_x, cur_y);
                        let matched = pressed.filter(|&pi| released == Some(pi));
                        let kind =
                            matched.and_then(|i| st.entries.get(i).map(|e| e.kind.clone()));
                        (false, None, matched, kind, pressed.is_some())
                    }
                };

                if was_dragging {
                    if let Some(next_favs) = persisted_favs {
                        write_favorite_apps_dconf(&next_favs);
                    }
                    dc_r.queue_draw();
                    ensure_mag_tick(&dc_r, &w_r, &st_r);
                    schedule_autohide_hide(&w_r, &st_r, &ah_r);
                    return;
                }

                let mut start_bounce = false;
                if let (Some(idx), Some(kind)) = (action_idx, action_kind) {
                    match kind {
                        DockEntryKind::App {
                            desktop_id,
                            win_states,
                            ..
                        } => {
                            if let Some(&(first_id, first_min, first_foc)) = win_states.first() {
                                if sp_r.get() {
                                    ipc_r.send(CompositorCommand::MinimizeWindow(first_id));
                                } else if let Some(&(min_id, _, _)) =
                                    win_states.iter().find(|&&(_, m, _)| m)
                                {
                                    ipc_r.send(CompositorCommand::UnminimizeWindow(min_id));
                                } else if win_states.len() > 1 {
                                    let next_id = win_states
                                        .iter()
                                        .find(|&&(_, _, f)| !f)
                                        .map(|&(id, _, _)| id)
                                        .unwrap_or(first_id);
                                    ipc_r.send(CompositorCommand::FocusWindow(next_id));
                                } else if first_foc && !first_min {
                                    ipc_r.send(CompositorCommand::MinimizeWindow(first_id));
                                } else {
                                    ipc_r.send(CompositorCommand::FocusWindow(first_id));
                                }
                            } else if let Some(did) = desktop_id {
                                let now_us = dc_r
                                    .frame_clock()
                                    .map(|fc| fc.frame_time())
                                    .unwrap_or(0);
                                let mut st = st_r.borrow_mut();
                                if let Some(e) = st.entries.get_mut(idx) {
                                    e.bounce_start_us = Some(now_us);
                                    e.bounce_ty = 0.0;
                                    e.bounce_scale = 1.0;
                                    start_bounce = st.enable_animations;
                                }
                                crate::app_launcher_widget::record_app_launch(&did);
                                ipc_r.send(CompositorCommand::LaunchApp {
                                    desktop_id: did,
                                    discrete_gpu: false,
                                    origin_rect: None,
                                    origin_monitor: None,
                                    match_hints: Vec::new(),
                                });
                            }
                        }
                        DockEntryKind::Minimized { win_id, .. } => {
                            ipc_r.send(CompositorCommand::UnminimizeWindow(win_id));
                        }
                        DockEntryKind::Trash { .. } => {
                            if !crate::sysinfo::spawn_detached_app("files-rs", &["trash:///"]) {
                                crate::sysinfo::spawn_detached_app("xdg-open", &["trash:///"]);
                            }
                        }
                        DockEntryKind::Separator => {}
                    }
                }
                if needs_tick || start_bounce {
                    ensure_mag_tick(&dc_r, &w_r, &st_r);
                }
                schedule_autohide_hide(&w_r, &st_r, &ah_r);
            });

            let st_c = Rc::clone(&mag_state);
            let ah_c = Rc::clone(&autohide_state);
            let dc_c = dock_canvas.clone();
            let w_c = window.clone();
            ldrag.connect_cancel(move |_, _| {
                dc_c.set_cursor_from_name(None);
                let needs_tick = {
                    let Ok(mut st) = st_c.try_borrow_mut() else {
                        return;
                    };
                    let had_press = st.pressed_index.take().is_some();
                    let canceled = st.cancel_drag();
                    sync_input_region(&w_c, &mut st, false);
                    had_press || canceled || st.has_displaced()
                };
                if needs_tick {
                    dc_c.queue_draw();
                    ensure_mag_tick(&dc_c, &w_c, &st_c);
                }
                schedule_autohide_hide(&w_c, &st_c, &ah_c);
            });
        }
        dock_canvas.add_controller(ldrag);

        // Middle-click opens a new window immediately when backed by a desktop entry.
        let mclick = gtk::GestureClick::builder().button(2).build();
        {
            let st_m = Rc::clone(&mag_state);
            let ipc_m = ipc.clone();
            mclick.connect_pressed(move |_, _, x, y| {
                let did = {
                    let st = st_m.borrow();
                    st.entry_index_at(x, y).and_then(|i| {
                        match st.entries.get(i).map(|e| &e.kind) {
                            Some(DockEntryKind::App { desktop_id, .. }) => desktop_id.clone(),
                            _ => None,
                        }
                    })
                };
                if let Some(desktop_id) = did {
                    crate::app_launcher_widget::record_app_launch(&desktop_id);
                    ipc_m.send(CompositorCommand::LaunchApp {
                        desktop_id,
                        discrete_gpu: false,
                        origin_rect: None,
                        origin_monitor: None,
                        match_hints: Vec::new(),
                    });
                }
            });
        }
        dock_canvas.add_controller(mclick);

        // Right-click opens the reusable context popover anchored to the live icon rect.
        // If a drag is active, right-click cancels the drag instead of opening the menu.
        let rclick = gtk::GestureClick::builder().button(3).build();
        {
            let st_rc = Rc::clone(&mag_state);
            let dc_rc = dock_canvas.clone();
            let w_rc = window.clone();
            let pop_rc = context_popover.clone();
            let fav_rc = Rc::clone(&favorites_rc);
            let ipc_rc = ipc.clone();
            rclick.connect_pressed(move |_, _, x, y| {
                let (canceled, idx) = {
                    let mut st = st_rc.borrow_mut();
                    if st.is_dragging() {
                        st.cancel_drag();
                        sync_input_region(&w_rc, &mut st, false);
                        (true, None)
                    } else {
                        (false, st.entry_index_at(x, y))
                    }
                };
                if canceled {
                    dc_rc.set_cursor_from_name(None);
                    dc_rc.queue_draw();
                    ensure_mag_tick(&dc_rc, &w_rc, &st_rc);
                    return;
                }
                if let Some(entry_idx) = idx {
                    let favs = fav_rc.borrow().clone();
                    open_entry_context_menu(&pop_rc, &dc_rc, &st_rc, &favs, &ipc_rc, entry_idx);
                }
            });
        }
        dock_canvas.add_controller(rclick);

        // Re-apply pill-tight Wayland input region after map.
        {
            let st_map = Rc::clone(&mag_state);
            window.connect_map(move |win| {
                let st_idle = Rc::clone(&st_map);
                let win_idle = win.clone();
                glib::idle_add_local_once(move || {
                    let mut st = st_idle.borrow_mut();
                    sync_input_region(&win_idle, &mut st, true);
                });
            });
        }

        window.set_child(Some(&dock_canvas));
        let show_dock_init = dock_visible && dock_fixed;
        window.set_visible(show_dock_init);
        if show_dock_init {
            window.present();
        }

        Self {
            monitor_name,
            window,
            dock_canvas,
            context_popover,
            mon_dims,
            pill_style: pill_style_cell,
            mag_state,
            last_key: String::new(),
            ipc,
            favorites: favorites_rc,
            base_icon_size,
            eff_icon_size: init_metrics.icon_size,
            eff_pill_h: init_pill_h,
            dock_visible,
            dock_fixed,
            dock_magnify: eff_zoom,
            effective_magnify: eff_zoom,
            enable_animations,
            autohide_state,
            last_exclusive_zone: Cell::new(init_exclusive_zone),
            last_trash_full: Cell::new(cached_trash_non_empty()),
            last_trash_check: Cell::new(std::time::Instant::now()),
        }
    }

    fn sync_exclusive_zone(&self, zone: i32) {
        if self.last_exclusive_zone.replace(zone) != zone {
            self.window.set_exclusive_zone(zone);
        }
    }

    pub fn set_pill_style(&self, pill_style: DockPillStyle) {
        if self.pill_style.replace(pill_style) != pill_style {
            self.dock_canvas.queue_draw();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_settings(
        &mut self,
        favorites: Vec<String>,
        base_icon_size: i32,
        dock_visible: bool,
        dock_fixed: bool,
        dock_magnify: f64,
        enable_animations: bool,
        pill_style: DockPillStyle,
    ) {
        let eff_zoom = if dock_magnify.is_finite() && dock_magnify > DOCK_MAGNIFY_THRESHOLD {
            dock_magnify.clamp(1.0, 3.0)
        } else {
            1.0
        };
        let zoom_changed = (self.dock_magnify - eff_zoom).abs() > 0.005;
        let changed = *self.favorites.borrow() != favorites
            || self.base_icon_size != base_icon_size
            || zoom_changed;
        let fixed_changed = self.dock_fixed != dock_fixed;
        let size_changed = self.base_icon_size != base_icon_size;

        *self.favorites.borrow_mut() = favorites;
        self.base_icon_size = base_icon_size;
        self.dock_visible = dock_visible;
        self.dock_magnify = eff_zoom;
        self.dock_fixed = dock_fixed;
        self.enable_animations = enable_animations;
        self.pill_style.set(pill_style);

        {
            let mut st = self.mag_state.borrow_mut();
            st.enable_animations = enable_animations;
            if eff_zoom <= DOCK_MAGNIFY_THRESHOLD {
                self.effective_magnify = 1.0;
                st.zoom = 1.0;
                st.reset_to_rest();
                sync_input_region(&self.window, &mut st, false);
            } else {
                st.zoom = self.effective_magnify.min(eff_zoom);
                st.targets_dirty = true;
            }
        }

        if fixed_changed || (dock_fixed && size_changed) {
            if dock_fixed {
                {
                    let mut ah = self.autohide_state.borrow_mut();
                    cancel_hide_timer(&mut ah);
                    ah.dock_fixed = true;
                    ah.hidden = false;
                }
                self.dock_canvas.set_opacity(1.0);
                // Match `update()`'s effective pill height so changing Dock settings does not
                // momentarily flash a larger exclusive zone and trigger redundant workarea refits.
                let expected_pill_h = if size_changed {
                    let expected_icon = self
                        .eff_icon_size
                        .min(base_icon_size.clamp(MIN_PROPORTIONAL_ICON_SIZE, MAX_BASE_ICON_SIZE));
                    DockFitMetrics::for_icon_size(expected_icon)
                        .rest_pill_h
                        .ceil() as i32
                } else {
                    self.eff_pill_h
                };
                self.sync_exclusive_zone(dock_exclusive_zone_for_pill(expected_pill_h));
            } else {
                self.autohide_state.borrow_mut().dock_fixed = false;
                self.sync_exclusive_zone(0);
            }
        }
        if changed {
            self.last_key.clear();
        }
        self.dock_canvas.queue_draw();
    }

    pub fn refresh_backdrop(&self) {
        self.dock_canvas.queue_draw();
    }

    pub fn set_edge_hovered(&self, active: bool) {
        if active {
            let should_reveal = {
                let mut ah = self.autohide_state.borrow_mut();
                ah.edge_hovered = true;
                cancel_hide_timer(&mut ah);
                ah.dock_allowed && !ah.dock_fixed && ah.hidden
            };
            if should_reveal {
                reveal_dock(&self.window, &self.dock_canvas, &self.autohide_state);
            }
        } else {
            self.autohide_state.borrow_mut().edge_hovered = false;
            schedule_autohide_hide(&self.window, &self.mag_state, &self.autohide_state);
        }
    }

    fn apply_autohide_visibility(&self, dock_allowed: bool) {
        let action = {
            let mut ah = self.autohide_state.borrow_mut();
            ah.dock_allowed = dock_allowed;
            ah.dock_fixed = self.dock_fixed;
            let (pointer_inside, hold_open) = {
                let st = self.mag_state.borrow();
                (st.pointer_inside, st.popover_open_count > 0 || st.is_dragging())
            };
            evaluate_dock_autohide(
                dock_allowed,
                self.dock_fixed,
                pointer_inside,
                ah.edge_hovered,
                hold_open,
            )
        };
        match action {
            DockAutohideAction::HideSuppressed => {
                {
                    let mut ah = self.autohide_state.borrow_mut();
                    cancel_hide_timer(&mut ah);
                    ah.hidden = !self.dock_fixed;
                }
                {
                    let mut st = self.mag_state.borrow_mut();
                    st.drag = None;
                    st.pressed_index = None;
                }
                self.dock_canvas.set_cursor_from_name(None);
                if self.window.is_visible() {
                    self.window.set_visible(false);
                }
            }
            DockAutohideAction::ShowFixed => {
                {
                    let mut ah = self.autohide_state.borrow_mut();
                    cancel_hide_timer(&mut ah);
                    ah.hidden = false;
                }
                if (self.dock_canvas.opacity() - 1.0).abs() > 1e-4 {
                    self.dock_canvas.set_opacity(1.0);
                }
                if !self.window.is_visible() {
                    self.window.set_visible(true);
                }
            }
            DockAutohideAction::RevealAutohide => {
                reveal_dock(&self.window, &self.dock_canvas, &self.autohide_state);
            }
            DockAutohideAction::HideAutohide => {
                let (should_hide_now, already_hidden) = {
                    let ah = self.autohide_state.borrow();
                    (!ah.hidden && ah.hide_timer.is_none(), ah.hidden)
                };
                if should_hide_now {
                    hide_dock_now(&self.window, &self.mag_state, &self.autohide_state);
                } else if already_hidden && self.window.is_visible() {
                    self.window.set_visible(false);
                }
            }
        }
    }

    pub fn sync_visibility_without_monitor(&self, overview_active: bool) {
        self.apply_autohide_visibility(self.dock_visible && !overview_active);
    }

    pub fn update(&mut self, mon: &MonitorSnapshot, windows: &[WindowSnapshot], overview_active: bool) {
        let new_dims = (mon.width.max(1) as f64, mon.height.max(1) as f64);
        if self.mon_dims.get() != new_dims {
            self.mon_dims.set(new_dims);
            self.dock_canvas.queue_draw();
        }

        let dock_allowed = self.dock_visible && !mon.fullscreen && !mon.vm_blocked && !overview_active;
        self.apply_autohide_visibility(dock_allowed);

        if self.mag_state.borrow().is_dragging() {
            self.sync_focused_in_place(windows);
            return;
        }

        let favorites = self.favorites.borrow().clone();
        let (pinned_slots, unpinned_slots) = plan_dock_groups(
            &favorites,
            windows,
            |w| app_resolver::resolve_window_record(w, &favorites).map(|r| r.desktop_id),
            app_resolver::canonical_desktop_id,
        );

        let minimized_wins: Vec<&WindowSnapshot> = windows.iter().filter(|w| w.minimized).collect();
        let trash_full = if self.last_trash_check.get().elapsed() >= std::time::Duration::from_secs(5) {
            self.last_trash_check.set(std::time::Instant::now());
            let full = cached_trash_non_empty();
            self.last_trash_full.set(full);
            full
        } else {
            self.last_trash_full.get()
        };

        let resolver_gen = app_resolver::resolver_generation();
        let icon_cache_gen = app_resolver::icon_cache_generation();
        let icon_theme_name = app_resolver::active_icon_theme_name();
        let pixel_art_icons =
            icon_theme_name.starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX);

        // Exclude `w.focused` so Alt-Tab / clicking windows updates indicator dots in-place.
        let zoom_key = (self.dock_magnify * 100.0).round() as i32;
        let key = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            mon.width,
            self.base_icon_size,
            zoom_key,
            trash_full,
            resolver_gen,
            icon_cache_gen,
            icon_theme_name,
            pinned_slots
                .iter()
                .map(|s| s.key.as_str())
                .collect::<Vec<_>>()
                .join(","),
            unpinned_slots
                .iter()
                .map(|s| s.key.as_str())
                .collect::<Vec<_>>()
                .join(","),
            windows
                .iter()
                .map(|w| format!(
                    "{}:{}:{}:{}:{}:{}",
                    w.id,
                    w.app_id,
                    w.wm_class,
                    w.wm_class_instance,
                    w.gtk_application_id.as_deref().unwrap_or(""),
                    w.minimized
                ))
                .collect::<Vec<_>>()
                .join(";")
        );
        if key == self.last_key {
            self.sync_focused_in_place(windows);
            return;
        }
        self.last_key = key;

        let min_shown = minimized_wins.len().min(6);
        let total_items = pinned_slots.len() + unpinned_slots.len() + min_shown + 1;
        let sep_count = 1
            + usize::from(!unpinned_slots.is_empty())
            + usize::from(min_shown > 0);
        let left_inset = dock_left_inset(mon.width);
        let avail_w = dock_available_width(mon.width);
        let metrics = fit_dock_metrics(avail_w, self.base_icon_size, total_items, sep_count);
        let eff_size = metrics.icon_size;
        self.eff_icon_size = eff_size;
        self.eff_pill_h = metrics.rest_pill_h.ceil() as i32;

        if self.dock_fixed {
            self.sync_exclusive_zone(dock_exclusive_zone_for_pill(self.eff_pill_h));
        }

        let item_w = metrics.item_w;
        let item_w_i32 = item_w.round() as i32;
        let scale_factor = self.window.scale_factor().max(1);
        let gsk_renderer = self.window.renderer();

        // Precompute exact horizontal slot sequence so canvas size & resting positions are exact.
        let mut slots: Vec<(f64, bool)> = Vec::with_capacity(total_items + sep_count);
        for _ in &pinned_slots {
            slots.push((item_w, true));
        }
        if !unpinned_slots.is_empty() {
            slots.push((metrics.sep_slot_w, false));
            for _ in &unpinned_slots {
                slots.push((item_w, true));
            }
        }
        if min_shown > 0 {
            slots.push((metrics.sep_slot_w, false));
            for _ in 0..min_shown {
                slots.push((item_w, true));
            }
        }
        slots.push((metrics.sep_slot_w, false));
        slots.push((item_w, true)); // Trash

        let layout = compute_dock_canvas_layout(avail_w, metrics, self.dock_magnify, &slots);
        self.effective_magnify = layout.effective_zoom;

        let win_screen_x = mon.x + left_inset + ((avail_w / 2) - (layout.canvas_w / 2)).max(0);
        let win_screen_y = mon.y + mon.height - layout.canvas_h;
        let icon_rest_y = layout.rest_pill_y + metrics.pill_pad_top;
        let dot_rest_y = icon_rest_y + item_w + metrics.dot_gap;
        let sep_h = metrics.sep_h;
        let sep_rest_y = icon_rest_y + (item_w - sep_h as f64) * 0.5;

        let mut cursor_x = layout.row_start_x;
        let mut icon_rects = HashMap::new();
        let mut entries: Vec<MagEntry> = Vec::with_capacity(slots.len());

        let push_separator = |entries: &mut Vec<MagEntry>, cx: &mut f64| {
            let center_x = *cx + metrics.sep_slot_w * 0.5;
            entries.push(MagEntry {
                kind: DockEntryKind::Separator,
                texture: None,
                rest_x: center_x - 0.5,
                rest_y: sep_rest_y,
                dot_rest_y,
                width: metrics.sep_slot_w,
                height: sep_h as f64,
                rest_center_x: center_x,
                magnifies: false,
                level: 0.0,
                tx: 0.0,
                press_scale: 1.0,
                drop_ty: 0.0,
                drop_scale: 1.0,
                bounce_start_us: None,
                bounce_ty: 0.0,
                bounce_scale: 1.0,
            });
            *cx += metrics.sep_slot_w + metrics.spacing;
        };

        let all_groups: [&[DockSlot<'_>]; 2] = [&pinned_slots, &unpinned_slots];
        for (group_idx, group) in all_groups.iter().enumerate() {
            if group_idx == 1 && !group.is_empty() {
                push_separator(&mut entries, &mut cursor_x);
            }
            for slot in *group {
                let matching_wins = &slot.windows;
                let match_ids: Vec<u64> = matching_wins.iter().map(|w| w.id).collect();
                let quit_app_id: Option<String> = matching_wins.first().and_then(|first| {
                    let aid = first.app_id.trim();
                    if !aid.is_empty()
                        && matching_wins
                            .iter()
                            .all(|w| w.app_id.trim().eq_ignore_ascii_case(aid))
                    {
                        Some(aid.to_string())
                    } else {
                        None
                    }
                });
                let running = !matching_wins.is_empty();
                let is_focused = matching_wins.iter().any(|w| w.focused);
                let is_pinned = slot.is_pinned;
                let desktop_id = slot.desktop_id.as_deref();
                let rec = desktop_id.and_then(app_resolver::desktop_record);

                let display_name = rec
                    .as_ref()
                    .map(|r| r.name.clone())
                    .filter(|n| !n.is_empty())
                    .or_else(|| desktop_id.map(app_resolver::resolve_desktop_display_name))
                    .or_else(|| {
                        matching_wins
                            .first()
                            .map(|w| app_resolver::resolve_window_display_name(w))
                    })
                    .unwrap_or_else(|| strip_desktop_suffix(&slot.key).to_string());

                let texture = app_resolver::resolve_icon_texture(
                    rec.as_ref(),
                    desktop_id,
                    matching_wins,
                    "application-x-executable",
                    eff_size,
                    layout.effective_zoom,
                    scale_factor,
                    gsk_renderer.as_ref(),
                );

                let win_states: Vec<(u64, bool, bool)> = matching_wins
                    .iter()
                    .map(|w| (w.id, w.minimized, w.focused))
                    .collect();
                let menu_windows: Vec<(u64, String, bool, bool)> = matching_wins
                    .iter()
                    .take(6)
                    .map(|w| {
                        let title = if w.title.is_empty() {
                            display_name.clone()
                        } else {
                            w.title.clone()
                        };
                        (w.id, title, w.minimized, w.focused)
                    })
                    .collect();

                let center_x = cursor_x + item_w * 0.5;
                let rect = RectI32::new(
                    win_screen_x + cursor_x.round() as i32 + metrics.item_pad,
                    win_screen_y + icon_rest_y.round() as i32 + metrics.item_pad,
                    eff_size,
                    eff_size,
                );
                let mut insert_rect = |k: &str| {
                    let t = k.trim();
                    if !t.is_empty() {
                        icon_rects.insert(t.to_string(), rect);
                    }
                };
                insert_rect(&slot.key);
                insert_rect(strip_desktop_suffix(&slot.key));
                if let Some(did) = desktop_id {
                    insert_rect(did);
                    insert_rect(strip_desktop_suffix(did));
                }
                if let Some(wm) = rec.as_ref().and_then(|r| r.startup_wm_class.as_deref()) {
                    insert_rect(wm);
                }
                for w in matching_wins {
                    insert_rect(&w.app_id);
                    insert_rect(&w.wm_class);
                    insert_rect(&w.wm_class_instance);
                }

                entries.push(MagEntry {
                    kind: DockEntryKind::App {
                        slot_key: slot.key.clone(),
                        desktop_id: desktop_id.map(str::to_string),
                        display_name,
                        is_pinned,
                        running,
                        focused: is_focused,
                        match_ids,
                        quit_app_id,
                        win_states,
                        menu_windows,
                    },
                    texture,
                    rest_x: cursor_x,
                    rest_y: icon_rest_y,
                    dot_rest_y,
                    width: item_w,
                    height: item_w,
                    rest_center_x: center_x,
                    magnifies: true,
                    level: 0.0,
                    tx: 0.0,
                    press_scale: 1.0,
                    drop_ty: 0.0,
                    drop_scale: 1.0,
                    bounce_start_us: None,
                    bounce_ty: 0.0,
                    bounce_scale: 1.0,
                });
                cursor_x += item_w + metrics.spacing;
            }
        }

        // Minimized Windows section (authentic macOS genie dock tiles).
        if !minimized_wins.is_empty() {
            push_separator(&mut entries, &mut cursor_x);

            for w in minimized_wins.iter().take(6) {
                let rec = app_resolver::resolve_window_record(w, &favorites);
                let min_icon_sz = (item_w_i32 - 8).clamp(8, eff_size);
                let texture = app_resolver::resolve_icon_texture(
                    rec.as_ref(),
                    rec.as_ref().map(|r| r.desktop_id.as_str()),
                    std::slice::from_ref(w),
                    "window-restore-symbolic",
                    min_icon_sz,
                    layout.effective_zoom,
                    scale_factor,
                    gsk_renderer.as_ref(),
                );
                let tooltip = if w.title.is_empty() {
                    w.app_id.clone()
                } else {
                    format!("最小化: {}", w.title)
                };
                let center_x = cursor_x + item_w * 0.5;
                icon_rects.insert(
                    w.app_id.clone(),
                    RectI32::new(
                        win_screen_x + cursor_x.round() as i32 + metrics.item_pad,
                        win_screen_y + icon_rest_y.round() as i32 + metrics.item_pad,
                        eff_size,
                        eff_size,
                    ),
                );
                entries.push(MagEntry {
                    kind: DockEntryKind::Minimized {
                        win_id: w.id,
                        tooltip,
                        min_icon_size: min_icon_sz as f64,
                    },
                    texture,
                    rest_x: cursor_x,
                    rest_y: icon_rest_y,
                    dot_rest_y,
                    width: item_w,
                    height: item_w,
                    rest_center_x: center_x,
                    magnifies: true,
                    level: 0.0,
                    tx: 0.0,
                    press_scale: 1.0,
                    drop_ty: 0.0,
                    drop_scale: 1.0,
                    bounce_start_us: None,
                    bounce_ty: 0.0,
                    bounce_scale: 1.0,
                });
                cursor_x += item_w + metrics.spacing;
            }
        }

        // macOS separator + Live Trash at the right end of the Dock.
        push_separator(&mut entries, &mut cursor_x);

        let trash_icon_name = if trash_full {
            "user-trash-full"
        } else {
            "user-trash"
        };
        let trash_hi_px = ((eff_size as f64) * layout.effective_zoom.clamp(1.0, 3.0))
            .ceil()
            .clamp(eff_size as f64, 192.0) as i32;
        let trash_tex = app_resolver::resolve_icon_texture(
            None,
            None,
            &[],
            trash_icon_name,
            eff_size,
            layout.effective_zoom,
            scale_factor,
            gsk_renderer.as_ref(),
        );
        let trash_center_x = cursor_x + item_w * 0.5;
        entries.push(MagEntry {
            kind: DockEntryKind::Trash {
                full: trash_full,
                tooltip: if trash_full {
                    "ゴミ箱 (項目あり)".to_string()
                } else {
                    "ゴミ箱".to_string()
                },
                trash_hi_px,
                scale_factor,
            },
            texture: trash_tex,
            rest_x: cursor_x,
            rest_y: icon_rest_y,
            dot_rest_y,
            width: item_w,
            height: item_w,
            rest_center_x: trash_center_x,
            magnifies: true,
            level: 0.0,
            tx: 0.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        });

        let should_resume_tick = {
            let mut st = self.mag_state.borrow_mut();
            let old_canvas_w = st.canvas_w;
            let old_canvas_h = st.canvas_h;
            let mut saved_anims: Vec<SavedEntryAnim> = st
                .entries
                .iter()
                .map(|old| {
                    (
                        entry_anim_key(&old.kind),
                        old.rest_center_x,
                        old.level,
                        old.tx,
                        old.press_scale,
                        old.drop_ty,
                        old.drop_scale,
                        old.bounce_start_us,
                        old.bounce_ty,
                        old.bounce_scale,
                        false,
                    )
                })
                .collect();
            let mut entries = entries;
            restore_entries_anim_from_saved(&mut entries, &mut saved_anims);
            st.entries = entries;
            st.eff_size = eff_size as f64;
            st.item_w = item_w;
            st.item_pad = metrics.item_pad as f64;
            st.spacing = metrics.spacing;
            st.pill_pad_x = metrics.pill_pad_x;
            st.border_radius = layout.border_radius;
            st.hover_edge_margin = layout.hover_edge_margin;
            st.dot_size = metrics.dot_size as f64;
            st.dot_wrap_h = metrics.dot_wrap_h;
            st.zoom = layout.effective_zoom;
            st.enable_animations = self.enable_animations;
            st.pixel_art_icons = pixel_art_icons;
            st.canvas_w = layout.canvas_w as f64;
            st.canvas_h = layout.canvas_h as f64;
            if st.pointer_inside {
                let (nx, ny) = adjust_pointer_for_dock_resize(
                    st.pointer_x,
                    st.pointer_y,
                    old_canvas_w,
                    old_canvas_h,
                    st.canvas_w,
                    st.canvas_h,
                );
                st.pointer_x = nx;
                st.pointer_y = ny;
            }
            st.rest_pill = (
                layout.rest_pill_x,
                layout.rest_pill_y,
                layout.rest_pill_w,
                layout.rest_pill_h,
            );
            st.live_pill = st.rest_pill;
            st.work_start = layout.work_start;
            st.work_end = layout.work_end;
            st.pressed_index = None;
            if st.drag.as_ref().is_some_and(|d| !d.started) {
                st.drag = None;
            }
            st.last_frame_us = 0;
            st.rebuild_target_inputs();
            st.targets_dirty = true;
            st.recompute_live_pill();
            let resume = st.pointer_inside
                && !self.autohide_state.borrow().hidden
                && st.popover_open_count == 0
                && st.magnification_enabled()
                && st.is_pointer_in_zone(st.pointer_x, st.pointer_y);
            st.mag_active = resume;
            sync_input_region(&self.window, &mut st, true);
            resume || st.has_displaced()
        };

        self.dock_canvas.set_size_request(layout.canvas_w, layout.canvas_h);
        self.window.set_default_size(layout.canvas_w, layout.canvas_h);
        self.dock_canvas.queue_resize();
        self.dock_canvas.queue_draw();

        if should_resume_tick {
            ensure_mag_tick(&self.dock_canvas, &self.window, &self.mag_state);
        }

        self.ipc.send(CompositorCommand::SetDockIconRects {
            monitor: self.monitor_name.clone(),
            rects: icon_rects,
        });
    }

    fn sync_focused_in_place(&self, windows: &[WindowSnapshot]) {
        let focused_id = windows.iter().find(|w| w.focused).map(|w| w.id);
        let mut changed = false;
        {
            let mut st = self.mag_state.borrow_mut();
            for entry in &mut st.entries {
                if let DockEntryKind::App {
                    match_ids,
                    focused,
                    menu_windows,
                    ..
                } = &mut entry.kind
                {
                    let is_foc = focused_id.is_some_and(|fid| match_ids.contains(&fid));
                    if *focused != is_foc {
                        *focused = is_foc;
                        changed = true;
                    }
                    for mw in menu_windows {
                        let wf = focused_id == Some(mw.0);
                        if mw.3 != wf {
                            mw.3 = wf;
                        }
                    }
                }
            }
        }
        if changed {
            self.dock_canvas.queue_draw();
        }
    }
}

impl Drop for DockWindow {
    fn drop(&mut self) {
        cancel_hide_timer(&mut self.autohide_state.borrow_mut());
        self.context_popover.unparent();
    }
}

static TRASH_NON_EMPTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRASH_WATCHER_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn ensure_trash_watcher() {
    if TRASH_WATCHER_STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("ringo-trash-watch".to_string())
        .spawn(|| {
            loop {
                TRASH_NON_EMPTY.store(
                    is_trash_non_empty(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                let mult = ringo_ipc::PressureLevel::from_u8(
                    crate::sysinfo::current_pressure_level_u8(),
                )
                .poll_multiplier() as u64;
                std::thread::sleep(std::time::Duration::from_secs(10 * mult));
            }
        });
}

fn cached_trash_non_empty() -> bool {
    ensure_trash_watcher();
    TRASH_NON_EMPTY.load(std::sync::atomic::Ordering::Relaxed)
}

fn is_trash_non_empty() -> bool {
    let trash = gio::File::for_uri("trash:///");
    trash
        .enumerate_children(
            "standard::name",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|e| e.next_file(gio::Cancellable::NONE).ok())
        .flatten()
        .is_some()
}

fn empty_trash_blocking() {
    let trash = gio::File::for_uri("trash:///");
    if let Ok(enumerator) = trash.enumerate_children(
        "standard::name",
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    ) {
        while let Ok(Some(info)) = enumerator.next_file(gio::Cancellable::NONE) {
            let child = trash.child(info.name());
            let _ = child.delete(gio::Cancellable::NONE);
        }
    }
}

pub(crate) fn parse_favorite_apps_gvariant(raw: &str) -> Vec<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Vec::new();
    }
    if let Some(rest) = s.strip_prefix("@as") {
        s = rest.trim_start();
    }
    let Some(inner) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c.is_whitespace() || c == ',' {
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            let mut item = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        match esc {
                            '\\' => item.push('\\'),
                            '\'' => item.push('\''),
                            '"' => item.push('"'),
                            other => {
                                item.push('\\');
                                item.push(other);
                            }
                        }
                    } else {
                        item.push('\\');
                    }
                } else if ch == quote {
                    break;
                } else {
                    item.push(ch);
                }
            }
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

pub(crate) fn format_favorite_apps_gvariant(apps: &[String]) -> String {
    if apps.is_empty() {
        return "@as []".to_string();
    }
    let inner = apps
        .iter()
        .map(|a| format!("'{}'", a.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

pub(crate) fn read_favorite_apps_dconf() -> Vec<String> {
    let Ok(out) = Command::new("dconf")
        .args(["read", "/org/gnome/shell/favorite-apps"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(raw) = String::from_utf8(out.stdout) else {
        return Vec::new();
    };
    parse_favorite_apps_gvariant(&raw)
}

pub(crate) fn write_favorite_apps_dconf(apps: &[String]) {
    let val = format_favorite_apps_gvariant(apps);
    let mut cmd = Command::new("dconf");
    cmd.args(["write", "/org/gnome/shell/favorite-apps", &val]);
    crate::sysinfo::spawn_and_reap(cmd);
}

pub(crate) fn count_cairo_nodes(node: &gtk::gsk::RenderNode) -> usize {
    use gtk::gsk;
    if node.node_type() == gsk::RenderNodeType::CairoNode {
        return 1;
    }
    if let Some(c) = node.downcast_ref::<gsk::ContainerNode>() {
        return (0..c.n_children())
            .map(|i| count_cairo_nodes(&c.child(i)))
            .sum();
    }
    if let Some(n) = node.downcast_ref::<gsk::RoundedClipNode>() {
        return count_cairo_nodes(&n.child());
    }
    if let Some(n) = node.downcast_ref::<gsk::ClipNode>() {
        return count_cairo_nodes(&n.child());
    }
    if let Some(n) = node.downcast_ref::<gsk::OpacityNode>() {
        return count_cairo_nodes(&n.child());
    }
    if let Some(n) = node.downcast_ref::<gsk::TransformNode>() {
        return count_cairo_nodes(&n.child());
    }
    if let Some(n) = node.downcast_ref::<gsk::ShadowNode>() {
        return count_cairo_nodes(&n.child());
    }
    0
}

/// Runtime GTK4 smoke verification invoked by `--desktop-smoke-test`:
/// ensures user `~/.config/gtk-4.0/gtk.css` button rules cannot inflate `.ringo-dock-item`
/// widths (even below 24px with high-resolution paintables), fixed separators stay 1px wide,
/// and `DockGpuCanvas` renders a magnified frame with ZERO `GskCairoNode`s.
pub fn run_dock_gtk_smoke_check() {
    for &(icon_sz, expected_item_w) in &[(48, 50), (24, 26), (14, 14)] {
        let (icon_widget, _) = app_resolver::build_icon_widget(
            None,
            None,
            &[],
            "application-x-executable",
            icon_sz,
            2.5,
            1,
        );
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-dock-item");
        btn.set_has_frame(false);
        btn.set_size_request(expected_item_w, expected_item_w);
        btn.set_child(Some(&icon_widget));
        let (min_w, _, _, _) = btn.measure(gtk::Orientation::Horizontal, -1);
        let (min_h, _, _, _) = btn.measure(gtk::Orientation::Vertical, -1);
        assert_eq!(
            min_w, expected_item_w,
            "dock button min_w={min_w} diverged from expected item_w={expected_item_w} (icon={icon_sz})"
        );
        assert_eq!(
            min_h, expected_item_w,
            "dock button min_h={min_h} diverged from expected item_h={expected_item_w} (icon={icon_sz})"
        );
    }

    let sep = gtk::Separator::new(gtk::Orientation::Vertical);
    sep.add_css_class("ringo-dock-sep");
    sep.add_css_class("ringo-dock-sep-fixed");
    sep.set_size_request(1, 20);
    let (sep_min_w, _, _, _) = sep.measure(gtk::Orientation::Horizontal, -1);
    assert_eq!(sep_min_w, 1, "fixed dock separator min_w={sep_min_w} must stay 1px");

    // Verify DockGpuCanvas produces a 100% GPU GSK render tree (zero CairoNodes) while magnified.
    let px_bytes = vec![255u8; 16 * 16 * 4];
    let dummy_tex: gdk::Texture = gdk::MemoryTexture::new(
        16,
        16,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &glib::Bytes::from_owned(px_bytes),
        16 * 4,
    )
    .upcast();
    let sample_entries = vec![
        MagEntry {
            kind: DockEntryKind::App {
                slot_key: "org.ringo.FilesRs.desktop".to_string(),
                desktop_id: Some("org.ringo.FilesRs.desktop".to_string()),
                display_name: "Files(RS)".to_string(),
                is_pinned: true,
                running: true,
                focused: true,
                match_ids: vec![1],
                quit_app_id: None,
                win_states: vec![(1, false, true)],
                menu_windows: vec![(1, "Files(RS)".to_string(), false, true)],
            },
            texture: Some(dummy_tex.clone()),
            rest_x: 100.0,
            rest_y: 80.0,
            dot_rest_y: 125.0,
            width: 44.0,
            height: 44.0,
            rest_center_x: 122.0,
            magnifies: true,
            level: 0.85,
            tx: 0.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        },
        MagEntry {
            kind: DockEntryKind::Separator,
            texture: None,
            rest_x: 155.0,
            rest_y: 86.0,
            dot_rest_y: 125.0,
            width: 11.0,
            height: 32.0,
            rest_center_x: 160.5,
            magnifies: false,
            level: 0.0,
            tx: 12.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        },
        MagEntry {
            kind: DockEntryKind::Minimized {
                win_id: 2,
                tooltip: "Minimized".to_string(),
                min_icon_size: 36.0,
            },
            texture: Some(dummy_tex.clone()),
            rest_x: 172.0,
            rest_y: 80.0,
            dot_rest_y: 125.0,
            width: 44.0,
            height: 44.0,
            rest_center_x: 194.0,
            magnifies: true,
            level: 0.4,
            tx: 16.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        },
        MagEntry {
            kind: DockEntryKind::Trash {
                full: true,
                tooltip: "ゴミ箱".to_string(),
                trash_hi_px: 128,
                scale_factor: 1,
            },
            texture: Some(dummy_tex),
            rest_x: 222.0,
            rest_y: 80.0,
            dot_rest_y: 125.0,
            width: 44.0,
            height: 44.0,
            rest_center_x: 244.0,
            magnifies: true,
            level: 0.1,
            tx: 18.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        },
    ];
    let mut st = MagAnimState {
        entries: sample_entries,
        zoom: 2.22,
        canvas_w: 420.0,
        canvas_h: 144.0,
        rest_pill: (80.0, 74.0, 210.0, 64.0),
        live_pill: (60.0, 74.0, 250.0, 64.0),
        ..MagAnimState::default()
    };
    st.recompute_live_pill();
    let mag_rc = Rc::new(RefCell::new(st));
    let dims_rc = Rc::new(Cell::new((1920.0, 1080.0)));
    let style_rc = Rc::new(Cell::new(DockPillStyle {
        bg: [0.2, 0.22, 0.26, 0.72],
        border: [1.0, 1.0, 1.0, 0.22],
        rim_top: [1.0, 1.0, 1.0, 0.36],
        rim_bottom: [0.0, 0.0, 0.0, 0.24],
        dot: [1.0, 1.0, 1.0, 0.82],
        dot_focused: [0.04, 0.52, 1.0, 1.0],
        sep: [1.0, 1.0, 1.0, 0.28],
        tile_bg: [1.0, 1.0, 1.0, 0.14],
        tile_border: [1.0, 1.0, 1.0, 0.22],
    }));
    let canvas = DockGpuCanvas::new(
        Rc::clone(&mag_rc),
        dims_rc,
        style_rc,
        GlassBackdropCache::new(),
        |_| {},
    );
    let snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&snap);
    let node = snap.to_node().expect("DockGpuCanvas must emit a GSK RenderNode");
    let cairo_count = count_cairo_nodes(&node);
    assert_eq!(
        cairo_count, 0,
        "DockGpuCanvas render tree must contain ZERO CairoNodes, found {cairo_count}"
    );

    // Also verify floating dragged icon with GPU ShadowNode emits ZERO CairoNodes.
    mag_rc.borrow_mut().drag = Some(DockDragState {
        mode: DockDragMode::ReorderPinned {
            source_idx: 0,
            target_idx: 0,
        },
        slot_key: "org.ringo.FilesRs.desktop".to_string(),
        desktop_id: Some("org.ringo.FilesRs.desktop".to_string()),
        start_x: 122.0,
        start_y: 102.0,
        pointer_x: 158.0,
        pointer_y: 96.0,
        grab_offset_x: 0.0,
        started: true,
        lift_progress: 1.0,
    });
    let drag_snap = gtk::Snapshot::new();
    canvas.imp().snapshot(&drag_snap);
    let drag_node = drag_snap
        .to_node()
        .expect("DockGpuCanvas must emit a GSK RenderNode while dragging");
    let drag_cairo_count = count_cairo_nodes(&drag_node);
    assert_eq!(
        drag_cairo_count, 0,
        "DockGpuCanvas render tree while dragging must contain ZERO CairoNodes, found {drag_cairo_count}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_exclusive_zone_clears_pill_with_macos_window_gap() {
        // Default 48px icon: bottom pad = 5px, pill height = 48 + 16 = 64px, window gap = 8px.
        assert_eq!(dock_exclusive_zone(48), 77);
        assert_eq!(dock_total_reserve(48), 77);
        let pill_top_from_bottom = EDGE_DISTANCE + 48 + DOCK_PILL_CHROME_H;
        assert_eq!(dock_total_reserve(48) - pill_top_from_bottom, DOCK_WINDOW_GAP);
        // Upper clamp (64 -> 56) preserves proportional chrome + window gap; smaller icons shrink pill chrome proportionally.
        let m56 = DockFitMetrics::for_icon_size(56);
        assert_eq!(
            dock_exclusive_zone(64),
            EDGE_DISTANCE + m56.rest_pill_h.ceil() as i32 + DOCK_WINDOW_GAP
        );
        let m16 = DockFitMetrics::for_icon_size(16);
        assert_eq!(
            dock_exclusive_zone(16),
            EDGE_DISTANCE + m16.rest_pill_h.ceil() as i32 + DOCK_WINDOW_GAP
        );
        assert!(dock_exclusive_zone(16) < dock_exclusive_zone(48));
    }

    #[test]
    fn dock_canvas_layout_fast_extremal_sampling_matches_full_scan() {
        for &mon_w in &[800, 1280, 1920, 2560] {
            for &count in &[1usize, 5, 12, 24] {
                for &zoom in &[1.0_f64, 1.5, 2.2, 3.0] {
                    let metrics = DockFitMetrics::for_icon_size(48);
                    let slots: Vec<(f64, bool)> = (0..count)
                        .map(|i| {
                            if count > 4 && i == count - 2 {
                                (1.0, false) // divider
                            } else {
                                (metrics.item_w, true)
                            }
                        })
                        .collect();
                    let fast = compute_dock_canvas_layout(mon_w, metrics, zoom, &slots);

                    // Reference O(N^2) all-slot scan
                    let icon_f = metrics.icon_size.max(MIN_EXTREME_ICON_SIZE) as f64;
                    let rest_content_w: f64 = slots.iter().map(|(w, _)| *w).sum::<f64>()
                        + (slots.len().saturating_sub(1) as f64) * metrics.spacing;
                    let inner_pad = metrics.inner_pad();
                    let rest_pill_w = rest_content_w + 2.0 * inner_pad;
                    let hover_edge_margin = metrics.hover_edge_margin().min(mon_w as f64 * 0.25);
                    let mut rel_inputs = Vec::with_capacity(slots.len());
                    let mut cx = 0.0_f64;
                    for &(sw, magnifies) in &slots {
                        rel_inputs.push(MagnifyItemInput {
                            center: cx + sw * 0.5,
                            length: sw,
                            magnifies,
                        });
                        cx += sw + metrics.spacing;
                    }
                    let max_work_span = (mon_w as f64 - 2.0 * (hover_edge_margin + inner_pad)).max(0.0);
                    let mut eff_zoom = if zoom > DOCK_MAGNIFY_THRESHOLD { zoom } else { 1.0 };
                    if eff_zoom > DOCK_MAGNIFY_THRESHOLD {
                        let mut max_unit = 0.0_f64;
                        for c in rel_inputs.iter().filter(|i| i.magnifies) {
                            let out = compute_pulsar_magnification(
                                &rel_inputs,
                                c.center,
                                icon_f,
                                2.0,
                                PULSAR_MAGNIFY_EXTENT,
                                PULSAR_MAGNIFY_CONVEXITY,
                                f64::NEG_INFINITY,
                                f64::INFINITY,
                            );
                            let mut min_l = f64::INFINITY;
                            let mut max_r = f64::NEG_INFINITY;
                            for (inp, o) in rel_inputs.iter().zip(out.iter()) {
                                let sc = if inp.magnifies { 1.0 + o.level } else { 1.0 };
                                let half = inp.length * sc * 0.5;
                                min_l = min_l.min(inp.center + o.translation - half);
                                max_r = max_r.max(inp.center + o.translation + half);
                            }
                            max_unit = max_unit.max((max_r - min_l) - rest_content_w);
                        }
                        if max_unit > 1e-6 {
                            eff_zoom = (1.0 + (max_work_span - rest_content_w).max(0.0) / max_unit)
                                .clamp(1.0, zoom);
                        }
                        if eff_zoom <= DOCK_MAGNIFY_THRESHOLD {
                            eff_zoom = 1.0;
                        }
                    }
                    let mut side_extra = 0.0_f64;
                    if eff_zoom > DOCK_MAGNIFY_THRESHOLD {
                        for c in rel_inputs.iter().filter(|i| i.magnifies) {
                            let out = compute_pulsar_magnification(
                                &rel_inputs,
                                c.center,
                                icon_f,
                                eff_zoom,
                                PULSAR_MAGNIFY_EXTENT,
                                PULSAR_MAGNIFY_CONVEXITY,
                                f64::NEG_INFINITY,
                                f64::INFINITY,
                            );
                            for (inp, o) in rel_inputs.iter().zip(out.iter()) {
                                let sc = if inp.magnifies {
                                    1.0 + (eff_zoom - 1.0) * o.level
                                } else {
                                    1.0
                                };
                                let half = inp.length * sc * 0.5;
                                side_extra = side_extra
                                    .max(-(inp.center + o.translation - half))
                                    .max((inp.center + o.translation + half) - rest_content_w);
                            }
                        }
                        if side_extra > 0.0 {
                            side_extra = side_extra.ceil() + 4.0;
                        }
                    }
                    let ref_w = (rest_pill_w + 2.0 * (metrics.shadow_pad_x + side_extra))
                        .ceil() as i32;
                    let min_w = (rest_pill_w + 2.0 * hover_edge_margin).ceil() as i32;
                    let ref_canvas_w = ref_w.min(mon_w.max(320)).max(min_w.min(mon_w.max(320)));
                    assert!(
                        (fast.effective_zoom - eff_zoom).abs() < 0.02,
                        "mon_w={mon_w} count={count} zoom={zoom}: fast={} ref={}",
                        fast.effective_zoom,
                        eff_zoom
                    );
                    assert!(
                        (fast.canvas_w - ref_canvas_w).abs() <= 4,
                        "mon_w={mon_w} count={count} zoom={zoom}: fast_w={} ref_w={}",
                        fast.canvas_w,
                        ref_canvas_w
                    );
                }
            }
        }
    }

    #[test]
    fn dock_fit_shrinks_entire_dock_proportionally_and_never_overflows() {
        for &mon_w in &[800, 1080, 1280, 1920, 2560] {
            for &sep_count in &[1usize, 2, 3] {
                let mut prev_icon = MAX_BASE_ICON_SIZE;
                let mut prev_pill_h = f64::INFINITY;
                for item_count in [1usize, 8, 20, 34, 38, 45, 60, 80] {
                    let m = fit_dock_metrics(mon_w, 48, item_count, sep_count);
                    assert!(
                        m.icon_size <= prev_icon,
                        "mon={mon_w} seps={sep_count} items={item_count}: icon {} > prev {prev_icon}",
                        m.icon_size
                    );
                    assert!(
                        m.rest_pill_h <= prev_pill_h + 1e-6,
                        "mon={mon_w} seps={sep_count} items={item_count}: pill_h {} > prev {prev_pill_h}",
                        m.rest_pill_h
                    );
                    assert!(
                        m.total_footprint_width(item_count, sep_count) <= mon_w as f64 + 1e-6,
                        "mon={mon_w} seps={sep_count} items={item_count}: total footprint {} exceeded monitor width!",
                        m.total_footprint_width(item_count, sep_count)
                    );
                    assert!(m.border_radius <= m.rest_pill_h * 0.5 + 1e-6);
                    prev_icon = m.icon_size;
                    prev_pill_h = m.rest_pill_h;
                }
            }
        }

        // Exact user scenarios: 38 items + 2 separators on 1920px landscape and 1080px portrait.
        let m1920 = fit_dock_metrics(1920, 48, 38, 2);
        assert!(m1920.icon_size >= 40 && m1920.icon_size < 48);
        assert!(m1920.rest_pill_width(38, 2) < 1920.0);
        assert!(m1920.total_footprint_width(38, 2) <= 1920.0);

        let m1080 = fit_dock_metrics(1080, 48, 38, 2);
        assert!(m1080.icon_size >= 16 && m1080.icon_size < 28);
        assert!(m1080.spacing < DOCK_ITEM_SPACING);
        assert!(m1080.pill_pad_x < DOCK_PILL_PAD_X);
        assert!(m1080.border_radius < DOCK_BORDER_RADIUS);
        assert!(m1080.total_footprint_width(38, 2) <= 1080.0);
    }

    #[test]
    fn canvas_layout_scales_headroom_and_side_expansion_with_magnification() {
        let m = DockFitMetrics::proportional(48);
        let slots: Vec<(f64, bool)> = (0..10)
            .map(|_| (m.item_w, true))
            .chain(std::iter::once((m.sep_slot_w, false)))
            .chain(std::iter::once((m.item_w, true)))
            .collect();

        let off = compute_dock_canvas_layout(1920, m, 1.0, &slots);
        let mid = compute_dock_canvas_layout(1920, m, 1.8, &slots);
        let max = compute_dock_canvas_layout(1920, m, 3.0, &slots);

        // Disabled magnification keeps compact resting canvas with 20px bounce headroom.
        assert_eq!(off.rest_pill_y, 20.0);
        assert!(mid.rest_pill_y > off.rest_pill_y);
        assert!(max.rest_pill_y > mid.rest_pill_y);
        // At 3.00x magnification (44 * 2.0 = 88px growth), top headroom clears full magnified icon + lift.
        assert!(max.rest_pill_y >= 110.0, "max headroom={} too tight", max.rest_pill_y);
        // Horizontal canvas widens smoothly for expansion and stays clamped inside monitor width.
        assert!(max.canvas_w > mid.canvas_w);
        assert!(mid.canvas_w > off.canvas_w);
        assert!(max.canvas_w <= 1920);
        // Resting pill stays horizontally centered in canvas and floats EDGE_DISTANCE above canvas bottom.
        assert!(((max.rest_pill_x * 2.0 + max.rest_pill_w) - max.canvas_w as f64).abs() < 1e-6);
        assert!(((max.rest_pill_y + max.rest_pill_h + EDGE_DISTANCE as f64) - max.canvas_h as f64).abs() < 1e-6);
    }

    #[test]
    fn magnification_never_clips_left_or_right_edge_on_dense_docks() {
        for &(mon_w, item_count, sep_count, zoom) in &[
            (1920, 38usize, 2usize, 2.22),
            (1920, 38, 2, 3.0),
            (1080, 38, 2, 2.5),
            (1080, 60, 3, 2.5),
            (1280, 45, 2, 3.0),
        ] {
            let m = fit_dock_metrics(mon_w, 48, item_count, sep_count);
            let mut slots = Vec::with_capacity(item_count + sep_count);
            for i in 0..item_count {
                if i == item_count - 1 && sep_count >= 1 {
                    slots.push((m.sep_slot_w, false));
                }
                if i == item_count.saturating_sub(5) && sep_count >= 2 {
                    slots.push((m.sep_slot_w, false));
                }
                if i == item_count.saturating_sub(9) && sep_count >= 3 {
                    slots.push((m.sep_slot_w, false));
                }
                slots.push((m.item_w, true));
            }
            let layout = compute_dock_canvas_layout(mon_w, m, zoom, &slots);
            assert!(
                layout.canvas_w <= mon_w,
                "canvas_w={} exceeded mon_w={mon_w}",
                layout.canvas_w
            );
            assert!(
                layout.rest_pill_x >= 0.0 && layout.rest_pill_x + layout.rest_pill_w <= layout.canvas_w as f64 + 1e-6,
                "resting pill clipped: x={}, w={}, canvas_w={}",
                layout.rest_pill_x,
                layout.rest_pill_w,
                layout.canvas_w
            );

            let mut inputs = Vec::with_capacity(slots.len());
            let mut cx = layout.row_start_x;
            for &(sw, magnifies) in &slots {
                inputs.push(MagnifyItemInput {
                    center: cx + sw * 0.5,
                    length: sw,
                    magnifies,
                });
                cx += sw + m.spacing;
            }
            let inner_pad = m.inner_pad();
            for inp_cursor in inputs.iter().filter(|i| i.magnifies) {
                let out = compute_pulsar_magnification(
                    &inputs,
                    inp_cursor.center,
                    m.icon_size as f64,
                    layout.effective_zoom,
                    PULSAR_MAGNIFY_EXTENT,
                    PULSAR_MAGNIFY_CONVEXITY,
                    layout.work_start,
                    layout.work_end,
                );
                let mut min_left = f64::INFINITY;
                let mut max_right = f64::NEG_INFINITY;
                for (inp, o) in inputs.iter().zip(out.iter()) {
                    let scale = if inp.magnifies {
                        1.0 + (layout.effective_zoom - 1.0) * o.level
                    } else {
                        1.0
                    };
                    let half = (inp.length * scale) * 0.5;
                    min_left = min_left.min(inp.center + o.translation - half);
                    max_right = max_right.max(inp.center + o.translation + half);
                }
                assert!(
                    min_left - inner_pad >= layout.hover_edge_margin - 0.5,
                    "LEFT CLIP mon={mon_w} items={item_count} zoom={zoom} eff_zoom={}: pill_left={} < edge={}",
                    layout.effective_zoom,
                    min_left - inner_pad,
                    layout.hover_edge_margin
                );
                assert!(
                    max_right + inner_pad <= layout.canvas_w as f64 - layout.hover_edge_margin + 0.5,
                    "RIGHT CLIP mon={mon_w} items={item_count} zoom={zoom} eff_zoom={}: pill_right={} > max={}",
                    layout.effective_zoom,
                    max_right + inner_pad,
                    layout.canvas_w as f64 - layout.hover_edge_margin
                );
            }
        }
    }

    #[test]
    fn input_region_stays_strictly_bounded_to_pill_when_idle() {
        let st = MagAnimState {
            eff_size: 40.0,
            zoom: 3.0,
            canvas_w: 960.0,
            canvas_h: 180.0,
            rest_pill: (200.0, 116.0, 560.0, 64.0),
            live_pill: (140.0, 116.0, 680.0, 64.0),
            mag_active: false,
            ..MagAnimState::default()
        };
        assert_eq!(st.desired_input_rect(), (200, 116, 560, 64));
        // Even with zoom=3.0, hovering above the resting pill must not activate magnification.
        assert!(!st.is_pointer_in_zone(400.0, 40.0));
        assert!(st.is_pointer_in_zone(400.0, 140.0));
    }

    #[test]
    fn input_region_extends_through_bottom_edge_padding() {
        let st = MagAnimState {
            eff_size: 48.0,
            zoom: 2.0,
            canvas_w: 960.0,
            canvas_h: 185.0,
            rest_pill: (200.0, 116.0, 560.0, 64.0),
            live_pill: (180.0, 116.0, 600.0, 64.0),
            mag_active: false,
            ..MagAnimState::default()
        };
        // Transparent top headroom stays click-through while bottom 5px gap stays interactive.
        assert_eq!(st.desired_input_rect(), (200, 116, 560, 69));
        assert!(!st.is_pointer_in_zone(400.0, 80.0));
        assert!(st.is_pointer_in_zone(400.0, 184.0));
    }

    #[test]
    fn autohide_decision_covers_fixed_suppressed_idle_and_reveal_states() {
        // Suppressed (hidden setting / fullscreen / VM / overview) always hides regardless of hover.
        assert_eq!(
            evaluate_dock_autohide(false, true, true, true, true),
            DockAutohideAction::HideSuppressed
        );
        assert_eq!(
            evaluate_dock_autohide(false, false, false, false, false),
            DockAutohideAction::HideSuppressed
        );
        // Fixed mode stays shown whenever allowed.
        assert_eq!(
            evaluate_dock_autohide(true, true, false, false, false),
            DockAutohideAction::ShowFixed
        );
        // Auto-hide hides even on an empty desktop when pointer/strip/popover are inactive.
        assert_eq!(
            evaluate_dock_autohide(true, false, false, false, false),
            DockAutohideAction::HideAutohide
        );
        // Any active interaction keeps the auto-hidden Dock revealed.
        assert_eq!(
            evaluate_dock_autohide(true, false, true, false, false),
            DockAutohideAction::RevealAutohide
        );
        assert_eq!(
            evaluate_dock_autohide(true, false, false, true, false),
            DockAutohideAction::RevealAutohide
        );
        assert_eq!(
            evaluate_dock_autohide(true, false, false, false, true),
            DockAutohideAction::RevealAutohide
        );
    }

    fn make_win(id: u64, app_id: &str) -> WindowSnapshot {
        WindowSnapshot {
            id,
            app_id: app_id.to_string(),
            title: app_id.to_string(),
            wm_class: app_id.to_string(),
            wm_class_instance: app_id.to_string(),
            pid: None,
            workspace: 0,
            monitor: "DP-2".to_string(),
            rect: RectI32::new(0, 0, 800, 600),
            focused: false,
            minimized: false,
            fullscreen: false,
            tiled: ringo_ipc::TiledState::None,
            is_x11: false,
            is_steam_game: false,
            is_vm: false,
            gtk_application_id: None,
            gtk_app_menu_object_path: None,
            gtk_menubar_object_path: None,
            gtk_window_object_path: None,
            gtk_unique_bus_name: None,
        }
    }

    fn sample_resolver(w: &WindowSnapshot) -> Option<String> {
        match w.app_id.as_str() {
            "antigravity" => Some("antigravity-hub.desktop".to_string()),
            "chrome-www.youtube.com__-Default" => {
                Some("org.nixos.YouTubeDesktop.desktop".to_string())
            }
            "google-chrome" => Some("com.google.Chrome.desktop".to_string()),
            _ => None,
        }
    }

    #[test]
    fn plan_dock_groups_matches_pinned_entries_without_duplicates() {
        let favs = vec![
            "org.ringo.FilesRs.desktop".to_string(),
            "antigravity-hub.desktop".to_string(),
            "org.nixos.YouTubeDesktop.desktop".to_string(),
        ];
        let wins = vec![
            make_win(1, "antigravity"),
            make_win(2, "chrome-www.youtube.com__-Default"),
        ];
        let (pinned, unpinned) = plan_dock_groups(&favs, &wins, sample_resolver, |s| {
            Some(s.to_string())
        });
        assert!(unpinned.is_empty(), "expected no duplicate unpinned icons");
        assert_eq!(pinned[1].key, "antigravity-hub.desktop");
        assert_eq!(pinned[1].windows.len(), 1);
        assert_eq!(pinned[2].key, "org.nixos.YouTubeDesktop.desktop");
        assert_eq!(pinned[2].windows.len(), 1);
    }

    #[test]
    fn plan_dock_groups_uses_resolved_desktop_id_and_merges_unpinned_windows() {
        let favs = vec!["org.ringo.FilesRs.desktop".to_string()];
        let wins = vec![
            make_win(10, "antigravity"),
            make_win(11, "antigravity"),
            make_win(12, "unknown-mystery-app"),
        ];
        let (_pinned, unpinned) = plan_dock_groups(&favs, &wins, sample_resolver, |s| {
            Some(s.to_string())
        });
        assert_eq!(unpinned.len(), 2);
        let ag = unpinned
            .iter()
            .find(|s| s.desktop_id.as_deref() == Some("antigravity-hub.desktop"))
            .expect("antigravity should resolve to antigravity-hub.desktop");
        assert_eq!(ag.windows.len(), 2);
        let unk = unpinned
            .iter()
            .find(|s| s.key == "unknown-mystery-app")
            .expect("unknown app should stay grouped by raw id");
        assert_eq!(unk.desktop_id, None);
        assert_eq!(unk.windows.len(), 1);
    }

    #[test]
    fn plan_dock_groups_ignores_shell_ui_toplevel_windows() {
        let favs = vec!["org.ringo.FilesRs.desktop".to_string()];
        let wins = vec![
            make_win(20, "org.ringo.ShellUI"),
            make_win(21, "org.ringo.ShellUISmoke"),
            make_win(22, "org.ringo.Terminal"),
        ];
        let (_pinned, unpinned) = plan_dock_groups(&favs, &wins, sample_resolver, |s| {
            Some(s.to_string())
        });
        assert_eq!(unpinned.len(), 1);
        assert_eq!(unpinned[0].key, "org.ringo.Terminal");
    }

    fn make_test_mag_state(zoom: f64) -> MagAnimState {
        let m = DockFitMetrics::proportional(48);
        let slots: Vec<(f64, bool)> = (0..5).map(|_| (m.item_w, true)).collect();
        let layout = compute_dock_canvas_layout(1920, m, zoom, &slots);
        let icon_rest_y = layout.rest_pill_y + m.pill_pad_top;
        let dot_rest_y = icon_rest_y + m.item_w + m.dot_gap;
        let mut cx = layout.row_start_x;
        let mut entries = Vec::new();
        for i in 0..5 {
            let center_x = cx + m.item_w * 0.5;
            entries.push(MagEntry {
                kind: DockEntryKind::App {
                    slot_key: format!("app-{i}.desktop"),
                    desktop_id: Some(format!("app-{i}.desktop")),
                    display_name: format!("App {i}"),
                    is_pinned: true,
                    running: i == 0,
                    focused: i == 0,
                    match_ids: Vec::new(),
                    quit_app_id: None,
                    win_states: Vec::new(),
                    menu_windows: Vec::new(),
                },
                texture: None,
                rest_x: cx,
                rest_y: icon_rest_y,
                dot_rest_y,
                width: m.item_w,
                height: m.item_w,
                rest_center_x: center_x,
                magnifies: true,
                level: 0.0,
                tx: 0.0,
                press_scale: 1.0,
                drop_ty: 0.0,
                drop_scale: 1.0,
                bounce_start_us: None,
                bounce_ty: 0.0,
                bounce_scale: 1.0,
            });
            cx += m.item_w + m.spacing;
        }
        let mut st = MagAnimState {
            entries,
            eff_size: m.icon_size as f64,
            item_w: m.item_w,
            item_pad: m.item_pad as f64,
            spacing: m.spacing,
            pill_pad_x: m.pill_pad_x,
            border_radius: layout.border_radius,
            hover_edge_margin: layout.hover_edge_margin,
            dot_size: m.dot_size as f64,
            dot_wrap_h: m.dot_wrap_h,
            zoom: layout.effective_zoom,
            enable_animations: true,
            canvas_w: layout.canvas_w as f64,
            canvas_h: layout.canvas_h as f64,
            rest_pill: (
                layout.rest_pill_x,
                layout.rest_pill_y,
                layout.rest_pill_w,
                layout.rest_pill_h,
            ),
            live_pill: (
                layout.rest_pill_x,
                layout.rest_pill_y,
                layout.rest_pill_w,
                layout.rest_pill_h,
            ),
            work_start: layout.work_start,
            work_end: layout.work_end,
            ..MagAnimState::default()
        };
        st.rebuild_target_inputs();
        st
    }

    #[test]
    fn stationary_hover_converges_and_stops_tick_callback() {
        let mut st = make_test_mag_state(2.22);
        let center_x = st.entries[2].rest_center_x;
        let center_y = st.entries[2].rest_y + st.entries[2].height * 0.5;
        st.pointer_inside = true;
        st.pointer_x = center_x;
        st.pointer_y = center_y;
        st.mag_active = true;

        let mut settled = false;
        let mut frames = 0;
        for f in 1..=120 {
            let (_changed, all_settled) = st.step_animation(16_667, f * 16_667);
            frames = f;
            if all_settled {
                settled = true;
                break;
            }
        }
        assert!(
            settled,
            "stationary hover must settle and stop ticking (stopped at frame {frames})"
        );
        assert!(
            st.entries[2].level > 0.95,
            "hovered icon must remain magnified after settling, got {}",
            st.entries[2].level
        );
        // Next frame while still stationary must report no visual change and stay settled.
        let (changed, all_settled) = st.step_animation(16_667, (frames + 1) * 16_667);
        assert!(!changed && all_settled);
    }

    #[test]
    fn entry_index_at_hits_correctly_at_rest_and_magnified() {
        let mut st = make_test_mag_state(2.22);
        for i in 0..5 {
            let e = &st.entries[i];
            let x = e.rest_center_x;
            let y = e.rest_y + e.height * 0.5;
            assert_eq!(st.entry_index_at(x, y), Some(i), "rest hit miss for slot {i}");
        }
        assert_eq!(st.entry_index_at(0.0, 0.0), None);

        // Magnify over slot 2 and verify live bounds hit-test tracks the grown icon top.
        st.pointer_inside = true;
        st.pointer_x = st.entries[2].rest_center_x;
        st.pointer_y = st.entries[2].rest_y + st.entries[2].height * 0.5;
        st.mag_active = true;
        for f in 1..=120 {
            if st.step_animation(16_667, f * 16_667).1 {
                break;
            }
        }
        let (rx, ry, rw, rh) = st.entry_live_rect(&st.entries[2]);
        assert!(rh > st.entries[2].height * 1.8);
        assert_eq!(st.entry_index_at(rx + rw * 0.5, ry + 4.0), Some(2));
        // Neighboring icon stays hit-testable at its shifted live position.
        let (nx, ny, nw, nh) = st.entry_live_rect(&st.entries[0]);
        assert_eq!(st.entry_index_at(nx + nw * 0.5, ny + nh * 0.5), Some(0));
    }

    fn make_mixed_test_mag_state(zoom: f64) -> (MagAnimState, Vec<String>) {
        let m = DockFitMetrics::proportional(48);
        // 3 pinned, 1 separator, 2 unpinned, 1 separator, 1 trash
        let slots: Vec<(f64, bool)> = vec![
            (m.item_w, true),
            (m.item_w, true),
            (m.item_w, true),
            (m.sep_slot_w, false),
            (m.item_w, true),
            (m.item_w, true),
            (m.sep_slot_w, false),
            (m.item_w, true),
        ];
        let layout = compute_dock_canvas_layout(1920, m, zoom, &slots);
        let icon_rest_y = layout.rest_pill_y + m.pill_pad_top;
        let dot_rest_y = icon_rest_y + m.item_w + m.dot_gap;
        let sep_rest_y = icon_rest_y + (m.item_w - m.sep_h as f64) * 0.5;
        let mut cx = layout.row_start_x;
        let mut entries = Vec::new();
        let make_app = |key: &str, is_pinned: bool, rest_x: f64, width: f64| MagEntry {
            kind: DockEntryKind::App {
                slot_key: key.to_string(),
                desktop_id: Some(key.to_string()),
                display_name: key.to_string(),
                is_pinned,
                running: !is_pinned,
                focused: false,
                match_ids: Vec::new(),
                quit_app_id: None,
                win_states: Vec::new(),
                menu_windows: Vec::new(),
            },
            texture: None,
            rest_x,
            rest_y: icon_rest_y,
            dot_rest_y,
            width,
            height: width,
            rest_center_x: rest_x + width * 0.5,
            magnifies: true,
            level: 0.0,
            tx: 0.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        };
        let make_sep = |cur_x: f64| MagEntry {
            kind: DockEntryKind::Separator,
            texture: None,
            rest_x: cur_x + m.sep_slot_w * 0.5 - 0.5,
            rest_y: sep_rest_y,
            dot_rest_y,
            width: m.sep_slot_w,
            height: m.sep_h as f64,
            rest_center_x: cur_x + m.sep_slot_w * 0.5,
            magnifies: false,
            level: 0.0,
            tx: 0.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        };
        let favs = vec![
            "pin-0.desktop".to_string(),
            "pin-1.desktop".to_string(),
            "pin-2.desktop".to_string(),
        ];
        for f in &favs {
            entries.push(make_app(f, true, cx, m.item_w));
            cx += m.item_w + m.spacing;
        }
        entries.push(make_sep(cx));
        cx += m.sep_slot_w + m.spacing;
        for key in ["run-0.desktop", "run-1.desktop"] {
            entries.push(make_app(key, false, cx, m.item_w));
            cx += m.item_w + m.spacing;
        }
        entries.push(make_sep(cx));
        cx += m.sep_slot_w + m.spacing;
        entries.push(MagEntry {
            kind: DockEntryKind::Trash {
                full: false,
                tooltip: "ゴミ箱".to_string(),
                trash_hi_px: 80,
                scale_factor: 1,
            },
            texture: None,
            rest_x: cx,
            rest_y: icon_rest_y,
            dot_rest_y,
            width: m.item_w,
            height: m.item_w,
            rest_center_x: cx + m.item_w * 0.5,
            magnifies: true,
            level: 0.0,
            tx: 0.0,
            press_scale: 1.0,
            drop_ty: 0.0,
            drop_scale: 1.0,
            bounce_start_us: None,
            bounce_ty: 0.0,
            bounce_scale: 1.0,
        });

        let mut st = MagAnimState {
            entries,
            eff_size: m.icon_size as f64,
            item_w: m.item_w,
            item_pad: m.item_pad as f64,
            spacing: m.spacing,
            pill_pad_x: m.pill_pad_x,
            border_radius: layout.border_radius,
            hover_edge_margin: layout.hover_edge_margin,
            dot_size: m.dot_size as f64,
            dot_wrap_h: m.dot_wrap_h,
            zoom: layout.effective_zoom,
            enable_animations: true,
            canvas_w: layout.canvas_w as f64,
            canvas_h: layout.canvas_h as f64,
            rest_pill: (
                layout.rest_pill_x,
                layout.rest_pill_y,
                layout.rest_pill_w,
                layout.rest_pill_h,
            ),
            live_pill: (
                layout.rest_pill_x,
                layout.rest_pill_y,
                layout.rest_pill_w,
                layout.rest_pill_h,
            ),
            work_start: layout.work_start,
            work_end: layout.work_end,
            ..MagAnimState::default()
        };
        st.rebuild_target_inputs();
        (st, favs)
    }

    #[test]
    fn reorder_pinned_favorites_moves_forward_backward_and_handles_edge_cases() {
        let favs = vec![
            "a.desktop".to_string(),
            "b.desktop".to_string(),
            "c.desktop".to_string(),
            "d.desktop".to_string(),
        ];
        assert_eq!(
            reorder_pinned_favorites(&favs, "a.desktop", 2),
            Some(vec![
                "b.desktop".to_string(),
                "c.desktop".to_string(),
                "a.desktop".to_string(),
                "d.desktop".to_string(),
            ])
        );
        assert_eq!(
            reorder_pinned_favorites(&favs, "d.desktop", 1),
            Some(vec![
                "a.desktop".to_string(),
                "d.desktop".to_string(),
                "b.desktop".to_string(),
                "c.desktop".to_string(),
            ])
        );
        // Same slot, unknown key, single item, or case-insensitive duplicate input.
        assert_eq!(reorder_pinned_favorites(&favs, "b.desktop", 1), None);
        assert_eq!(reorder_pinned_favorites(&favs, "missing.desktop", 0), None);
        assert_eq!(reorder_pinned_favorites(&["only.desktop".to_string()], "only.desktop", 0), None);
        assert_eq!(
            reorder_pinned_favorites(&favs, "A.DESKTOP", 99),
            Some(vec![
                "b.desktop".to_string(),
                "c.desktop".to_string(),
                "d.desktop".to_string(),
                "a.desktop".to_string(),
            ])
        );
        let with_dups = vec![
            " a.desktop ".to_string(),
            "A.desktop".to_string(),
            "".to_string(),
            "b.desktop".to_string(),
        ];
        assert_eq!(
            reorder_pinned_favorites(&with_dups, "a.desktop", 1),
            Some(vec!["b.desktop".to_string(), "a.desktop".to_string()])
        );
    }

    #[test]
    fn insert_pinned_favorite_inserts_at_index_and_avoids_duplicates() {
        let favs = vec!["a.desktop".to_string(), "b.desktop".to_string()];
        assert_eq!(
            insert_pinned_favorite(&favs, "c.desktop", 1),
            Some(vec![
                "a.desktop".to_string(),
                "c.desktop".to_string(),
                "b.desktop".to_string(),
            ])
        );
        assert_eq!(insert_pinned_favorite(&favs, "A.desktop", 0), None);
        assert_eq!(insert_pinned_favorite(&favs, "  ", 0), None);
        assert_eq!(
            insert_pinned_favorite(&favs, "d.desktop", 99),
            Some(vec![
                "a.desktop".to_string(),
                "b.desktop".to_string(),
                "d.desktop".to_string(),
            ])
        );
        let mut expected_from_empty = vec!["new.desktop".to_string()];
        expected_from_empty.extend(DEFAULT_FAVORITE_APPS.iter().map(|s| (*s).to_string()));
        assert_eq!(
            insert_pinned_favorite(&[], "new.desktop", 0),
            Some(expected_from_empty)
        );
        let (default_pinned, _) = plan_dock_groups(&[], &[], |_| None, |s| Some(s.to_string()));
        let default_keys: Vec<&str> = default_pinned.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(default_keys, DEFAULT_FAVORITE_APPS);
    }

    #[test]
    fn drag_reorder_shifts_neighbors_commits_in_place_without_jump_and_settles() {
        let mut st = make_test_mag_state(2.0);
        let mut favs: Vec<String> = (0..5).map(|i| format!("app-{i}.desktop")).collect();
        let start_x = st.entries[0].rest_center_x;
        let start_y = st.entries[0].rest_y + st.entries[0].height * 0.5;
        let target_x = st.entries[3].rest_center_x;
        let slot_pitch = st.entries[1].rest_center_x - st.entries[0].rest_center_x;

        st.begin_drag_candidate(0, start_x, start_y);
        assert!(!st.is_dragging());
        let (just_started, _) = st.update_drag_pointer(start_x + 4.0, start_y);
        assert!(!just_started && !st.is_dragging(), "must ignore jitter below threshold");

        let (just_started, needs_draw) = st.update_drag_pointer(target_x, start_y);
        assert!(just_started && needs_draw && st.is_dragging());
        assert_eq!(st.desired_input_rect(), (0, 0, st.canvas_w as i32, st.canvas_h as i32));
        assert_eq!(st.live_pill, st.rest_pill);

        for f in 1..=120 {
            let (_changed, settled) = st.step_animation(16_667, f * 16_667);
            if settled {
                break;
            }
        }
        // Neighbors 1..=3 shifted left by one slot while dragging slot 0 -> 3.
        assert!((st.entries[1].tx + slot_pitch).abs() < 0.1);
        assert!((st.entries[2].tx + slot_pitch).abs() < 0.1);
        assert!((st.entries[3].tx + slot_pitch).abs() < 0.1);
        assert!(st.entries[4].tx.abs() < 0.1);

        let before_vis_1 = st.entries[1].rest_center_x + st.entries[1].tx;
        let before_vis_3 = st.entries[3].rest_center_x + st.entries[3].tx;
        let persisted = st.finish_drag(&mut favs).expect("reorder should persist");
        assert_eq!(
            persisted,
            vec![
                "app-1.desktop",
                "app-2.desktop",
                "app-3.desktop",
                "app-0.desktop",
                "app-4.desktop",
            ]
        );
        assert!(!st.is_dragging());
        // Neighbors must keep their exact visual positions right at drop (zero flash).
        let after_vis_1 = st.entries[0].rest_center_x + st.entries[0].tx;
        let after_vis_3 = st.entries[2].rest_center_x + st.entries[2].tx;
        assert!((after_vis_1 - before_vis_1).abs() < 0.01);
        assert!((after_vis_3 - before_vis_3).abs() < 0.01);

        // Dropping settles cleanly back to rest.
        let mut settled = false;
        for f in 1..=120 {
            if st.step_animation(16_667, f * 16_667).1 {
                settled = true;
                break;
            }
        }
        assert!(settled);
        for e in &st.entries {
            assert!(e.tx.abs() < 0.01 && e.drop_ty.abs() < 0.01 && (e.drop_scale - 1.0).abs() < 0.001);
        }
    }

    #[test]
    fn drag_unpinned_app_into_pinned_zone_shifts_separator_and_pins_at_slot() {
        let (mut st, mut favs) = make_mixed_test_mag_state(1.0);
        // Entry layout: [pin-0(0), pin-1(1), pin-2(2), sep(3), run-0(4), run-1(5), sep(6), trash(7)]
        let start_x = st.entries[5].rest_center_x;
        let start_y = st.entries[5].rest_y + st.entries[5].height * 0.5;
        let target_x = st.entries[1].rest_center_x - 4.0; // Before pin-1 -> index 1
        let shift = st.item_w + st.spacing;

        st.begin_drag_candidate(5, start_x, start_y);
        let (just_started, _) = st.update_drag_pointer(target_x, start_y);
        assert!(just_started && st.is_dragging());
        assert_eq!(
            st.drag.as_ref().map(|d| d.mode),
            Some(DockDragMode::PinUnpinned {
                source_idx: 5,
                target_pinned_idx: Some(1),
            })
        );

        for f in 1..=120 {
            if st.step_animation(16_667, f * 16_667).1 {
                break;
            }
        }
        // Entries 1..5 (pin-1, pin-2, sep, run-0) must shift right by one icon slot.
        assert!(st.entries[0].tx.abs() < 0.1);
        for i in 1..5 {
            assert!(
                (st.entries[i].tx - shift).abs() < 0.1,
                "entry {i} expected shift {shift}, got {}",
                st.entries[i].tx
            );
        }

        let sep_vis_before = st.entries[3].rest_center_x + st.entries[3].tx;
        let persisted = st.finish_drag(&mut favs).expect("pin should persist");
        assert_eq!(
            persisted,
            vec!["pin-0.desktop", "run-1.desktop", "pin-1.desktop", "pin-2.desktop"]
        );
        // Separator moved from idx 3 to idx 4 with zero visual jump.
        let sep_vis_after = st.entries[4].rest_center_x + st.entries[4].tx;
        assert!((sep_vis_after - sep_vis_before).abs() < 0.01);
        assert!(matches!(
            st.entries[1].kind,
            DockEntryKind::App {
                is_pinned: true,
                ref slot_key,
                ..
            } if slot_key == "run-1.desktop"
        ));
    }

    #[test]
    fn drag_cancel_and_same_slot_drop_preserve_order_and_settle_cleanly() {
        let mut st = make_test_mag_state(1.5);
        let mut favs: Vec<String> = (0..5).map(|i| format!("app-{i}.desktop")).collect();
        let orig_favs = favs.clone();

        // Cancel after moving to slot 4.
        let sx = st.entries[1].rest_center_x;
        let sy = st.entries[1].rest_y + st.entries[1].height * 0.5;
        st.begin_drag_candidate(1, sx, sy);
        st.update_drag_pointer(st.entries[4].rest_center_x, sy);
        assert!(st.cancel_drag());
        assert!(!st.is_dragging());
        assert_eq!(favs, orig_favs);
        for f in 1..=120 {
            if st.step_animation(16_667, f * 16_667).1 {
                break;
            }
        }
        assert!(st.entries.iter().all(|e| e.tx.abs() < 0.01 && e.drop_ty.abs() < 0.01));

        // Dragging away and dropping back on the original slot must not write favorites.
        st.begin_drag_candidate(1, sx, sy);
        st.update_drag_pointer(st.entries[3].rest_center_x, sy);
        st.update_drag_pointer(sx + 10.0, sy);
        assert_eq!(st.finish_drag(&mut favs), None);
        assert_eq!(favs, orig_favs);
        let mut settled = false;
        for f in 1..=120 {
            if st.step_animation(16_667, f * 16_667).1 {
                settled = true;
                break;
            }
        }
        assert!(settled);
        assert!(st.entries.iter().all(|e| e.tx.abs() < 0.01 && e.drop_ty.abs() < 0.01));
    }

    #[test]
    fn dock_workarea_sizing_never_overlaps_left_bar_even_when_magnified() {
        for &mon_w in &[800, 1080, 1280, 1920, 2560] {
            let left_inset = dock_left_inset(mon_w);
            let avail_w = dock_available_width(mon_w);
            assert_eq!(left_inset, crate::panel::LEFT_BAR_WIDTH);
            assert_eq!(avail_w, mon_w - crate::panel::LEFT_BAR_WIDTH);

            for &(item_count, sep_count, zoom) in &[
                (31usize, 1usize, 2.5),
                (34, 2, 2.5),
                (38, 2, 3.0),
                (60, 3, 2.5),
            ] {
                let m = fit_dock_metrics(avail_w, 48, item_count, sep_count);
                let mut slots = Vec::with_capacity(item_count + sep_count);
                for i in 0..item_count {
                    if i == item_count - 1 && sep_count >= 1 {
                        slots.push((m.sep_slot_w, false));
                    }
                    if i == item_count.saturating_sub(5) && sep_count >= 2 {
                        slots.push((m.sep_slot_w, false));
                    }
                    if i == item_count.saturating_sub(9) && sep_count >= 3 {
                        slots.push((m.sep_slot_w, false));
                    }
                    slots.push((m.item_w, true));
                }

                let layout = compute_dock_canvas_layout(avail_w, m, zoom, &slots);
                assert!(
                    layout.canvas_w <= avail_w,
                    "mon={mon_w} items={item_count}: canvas_w={} > avail_w={avail_w}",
                    layout.canvas_w
                );

                let dock_x = left_inset + ((avail_w / 2) - (layout.canvas_w / 2));
                assert!(
                    dock_x >= crate::panel::LEFT_BAR_WIDTH,
                    "mon={mon_w}: dock_x={dock_x} overlaps left bar"
                );
                assert!(
                    dock_x + layout.canvas_w <= mon_w,
                    "mon={mon_w}: dock right={} exceeds mon_w",
                    dock_x + layout.canvas_w
                );

                let mut inputs = Vec::with_capacity(slots.len());
                let mut cx = layout.row_start_x;
                for &(sw, magnifies) in &slots {
                    inputs.push(MagnifyItemInput {
                        center: cx + sw * 0.5,
                        length: sw,
                        magnifies,
                    });
                    cx += sw + m.spacing;
                }
                let inner_pad = m.inner_pad();
                for inp_cursor in inputs.iter().filter(|i| i.magnifies) {
                    let out = compute_pulsar_magnification(
                        &inputs,
                        inp_cursor.center,
                        m.icon_size as f64,
                        layout.effective_zoom,
                        PULSAR_MAGNIFY_EXTENT,
                        PULSAR_MAGNIFY_CONVEXITY,
                        layout.work_start,
                        layout.work_end,
                    );
                    let mut min_left = f64::INFINITY;
                    let mut max_right = f64::NEG_INFINITY;
                    for (inp, o) in inputs.iter().zip(out.iter()) {
                        let scale = if inp.magnifies {
                            1.0 + (layout.effective_zoom - 1.0) * o.level
                        } else {
                            1.0
                        };
                        let half = (inp.length * scale) * 0.5;
                        min_left = min_left.min(inp.center + o.translation - half);
                        max_right = max_right.max(inp.center + o.translation + half);
                    }
                    let screen_left = dock_x as f64 + (min_left - inner_pad);
                    let screen_right = dock_x as f64 + (max_right + inner_pad);
                    assert!(
                        screen_left >= crate::panel::LEFT_BAR_WIDTH as f64 + layout.hover_edge_margin - 0.5,
                        "mon={mon_w} items={item_count} zoom={zoom}: screen_left={screen_left} < {}",
                        crate::panel::LEFT_BAR_WIDTH as f64 + layout.hover_edge_margin
                    );
                    assert!(
                        screen_right <= mon_w as f64 - layout.hover_edge_margin + 0.5,
                        "mon={mon_w} items={item_count} zoom={zoom}: screen_right={screen_right} > {}",
                        mon_w as f64 - layout.hover_edge_margin
                    );
                }
            }
        }
    }

    #[test]
    fn is_pinned_favorite_matches_suffix_case_and_defaults() {
        let favs = vec![
            "org.ringo.Terminal.desktop".to_string(),
            "ai.opencode.desktop.desktop".to_string(),
            "日本語アプリ.desktop".to_string(),
        ];
        assert!(is_pinned_favorite(&favs, "org.ringo.Terminal.desktop"));
        assert!(is_pinned_favorite(&favs, "ORG.RINGO.TERMINAL.DESKTOP"));
        assert!(is_pinned_favorite(&favs, "org.ringo.Terminal"));
        assert!(is_pinned_favorite(&favs, "ai.opencode.desktop.desktop"));
        assert!(is_pinned_favorite(&favs, "ai.opencode.desktop"));
        assert!(!is_pinned_favorite(&favs, "ai.opencode"));
        assert!(is_pinned_favorite(&favs, "日本語アプリ"));
        assert!(!is_pinned_favorite(&favs, "日本語"));
        assert!(!is_pinned_favorite(&favs, "com.google.Chrome.desktop"));
        assert!(!is_pinned_favorite(&favs, "   "));

        // Empty slice falls back to DEFAULT_FAVORITE_APPS.
        assert!(is_pinned_favorite(&[], "org.nixos.Spotlight.desktop"));
        assert!(is_pinned_favorite(&[], "org.ringo.FilesRs"));
        assert!(!is_pinned_favorite(&[], "com.google.Chrome.desktop"));
    }

    #[test]
    fn append_and_remove_pinned_favorite_preserve_defaults_and_deduplicate() {
        let favs = vec![
            "a.desktop".to_string(),
            "ai.opencode.desktop.desktop".to_string(),
        ];
        assert_eq!(append_pinned_favorite(&favs, "A.desktop"), None);
        assert_eq!(append_pinned_favorite(&favs, "a"), None);
        assert_eq!(append_pinned_favorite(&favs, "ai.opencode.desktop"), None);
        assert_eq!(append_pinned_favorite(&favs, "  "), None);
        assert_eq!(
            append_pinned_favorite(&favs, "b.desktop"),
            Some(vec![
                "a.desktop".to_string(),
                "ai.opencode.desktop.desktop".to_string(),
                "b.desktop".to_string(),
            ])
        );

        let mut expected_append_empty: Vec<String> = DEFAULT_FAVORITE_APPS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        expected_append_empty.push("com.google.Chrome.desktop".to_string());
        assert_eq!(
            append_pinned_favorite(&[], "com.google.Chrome.desktop"),
            Some(expected_append_empty)
        );
        assert_eq!(append_pinned_favorite(&[], "org.ringo.Terminal"), None);

        assert_eq!(remove_pinned_favorite(&favs, "missing.desktop"), None);
        assert_eq!(remove_pinned_favorite(&favs, "  "), None);
        assert_eq!(
            remove_pinned_favorite(&favs, "ai.opencode.desktop"),
            Some(vec!["a.desktop".to_string()])
        );
        assert_eq!(
            remove_pinned_favorite(&favs, "A"),
            Some(vec!["ai.opencode.desktop.desktop".to_string()])
        );

        let expected_remove_empty: Vec<String> = DEFAULT_FAVORITE_APPS
            .iter()
            .filter(|&&s| s != "org.ringo.Terminal.desktop")
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            remove_pinned_favorite(&[], "org.ringo.Terminal.desktop"),
            Some(expected_remove_empty)
        );
    }

    #[test]
    fn favorite_apps_gvariant_roundtrip_handles_empty_prefix_and_escapes() {
        assert_eq!(format_favorite_apps_gvariant(&[]), "@as []");
        assert_eq!(parse_favorite_apps_gvariant("@as []"), Vec::<String>::new());
        assert_eq!(parse_favorite_apps_gvariant("[]"), Vec::<String>::new());
        assert_eq!(parse_favorite_apps_gvariant(""), Vec::<String>::new());

        let apps = vec![
            "org.nixos.Spotlight.desktop".to_string(),
            "it's\\quoted.desktop".to_string(),
            "has,comma.desktop".to_string(),
        ];
        let formatted = format_favorite_apps_gvariant(&apps);
        assert_eq!(parse_favorite_apps_gvariant(&formatted), apps);
        assert_eq!(
            parse_favorite_apps_gvariant(&format!("@as {formatted}")),
            apps
        );
    }

    #[test]
    fn plan_dock_groups_matches_double_desktop_suffix_without_overstripping() {
        let favs = vec!["ai.opencode.desktop.desktop".to_string()];
        let win_resolved = make_win(1, "opencode-win");
        let win_unresolved_stem = make_win(2, "ai.opencode.desktop");
        let win_other = make_win(3, "ai.opencode");
        let wins = [win_resolved, win_unresolved_stem, win_other];

        let (pinned, unpinned) = plan_dock_groups(
            &favs,
            &wins,
            |w| {
                if w.id == 1 {
                    Some("ai.opencode.desktop.desktop".to_string())
                } else {
                    None
                }
            },
            |s| Some(s.to_string()),
        );

        assert_eq!(pinned.len(), 1);
        let pinned_ids: Vec<u64> = pinned[0].windows.iter().map(|w| w.id).collect();
        assert_eq!(pinned_ids, vec![1, 2]);
        assert_eq!(unpinned.len(), 1);
        assert_eq!(unpinned[0].key, "ai.opencode");
    }

    #[test]
    fn dock_resize_adjusts_pointer_and_preserves_shifted_entry_animation() {
        let (nx, ny) = adjust_pointer_for_dock_resize(360.0, 110.0, 720.0, 160.0, 910.0, 180.0);
        assert!((nx - 455.0).abs() < 1e-6);
        assert!((ny - 130.0).abs() < 1e-6);
        assert_eq!(
            adjust_pointer_for_dock_resize(10.0, 20.0, 0.0, 160.0, 910.0, 180.0),
            (10.0, 20.0)
        );

        let mut st = make_test_mag_state(2.22);
        let target_key = entry_anim_key(&st.entries[1].kind);
        let mut saved: Vec<SavedEntryAnim> = vec![(
            target_key,
            st.entries[1].rest_center_x,
            0.85,
            -12.5,
            0.96,
            0.0,
            1.0,
            Some(42_000),
            -4.0,
            1.04,
            false,
        )];
        // Shift entry rest_center_x by >0.5px as happens when a new Dock icon grows the canvas.
        st.entries[1].rest_center_x += 32.0;
        restore_entries_anim_from_saved(&mut st.entries, &mut saved);
        assert!((st.entries[1].level - 0.85).abs() < 1e-6);
        assert!((st.entries[1].tx - (-12.5)).abs() < 1e-6);
        assert_eq!(st.entries[1].bounce_start_us, Some(42_000));
        assert!(saved[0].10);
    }
}
