//! Windows 11-style Tile Assistant engine modeled after `tiling@ringo.local` (Tiling Assistant v56):
//! - Arbitrary logical `tiled_rect` geometry & exact rectangle algebra (`minus`, `align`, `add_gaps`)
//! - Tile groups (raising together, non-overlapping group construction, proportional workarea refit)
//! - Adaptive edge & keyboard tiling (`get_tile_for`), plus Ctrl adaptive split/replace & Ctrl+Super span
//! - Top-edge hold timer (`toggle-maximize-tophalf-timer`) & multi-monitor switch grace period (150ms)
//! - Unambiguous free-screen detection for Snap Assist (Tiling Popup) with Shift/Alt half-splitting
//! - Windows 11 Snap Layouts (6 templates + maximize) for both `Super+Z` modal and optional top-bar drag
//! - Complementing tile-group resize across all 8 resize directions (with Ctrl individual-edge mode)
//! - Dynamic keybinding behaviors (Disabled, Focus, TilingState, TilingStateWindows)

use ringo_ipc::{RectI32, TiledState, TilingSettings};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const MIN_FREE_SPACE_DIM: i32 = 250;
pub const MIN_RESIZE_WIDTH: i32 = 180;
pub const MIN_RESIZE_HEIGHT: i32 = 140;
pub const MONITOR_GRACE_DURATION: Duration = Duration::from_millis(150);
pub const UNTAB_DRAG_DEADZONE_PX: f64 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// Splits width along X into vertical columns (Left / Right).
    Columns,
    /// Splits height along Y into horizontal rows (Top / Bottom).
    Rows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    North,
    South,
    West,
    East,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeSnapTarget {
    LeftHalf,
    RightHalf,
    TopHalf,
    BottomHalf,
    Maximize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl EdgeSnapTarget {
    pub fn to_tiled_state(self) -> TiledState {
        match self {
            Self::LeftHalf => TiledState::LeftHalf,
            Self::RightHalf => TiledState::RightHalf,
            Self::TopHalf => TiledState::TopHalf,
            Self::BottomHalf => TiledState::BottomHalf,
            Self::Maximize => TiledState::Maximized,
            Self::TopLeft => TiledState::TopLeft,
            Self::TopRight => TiledState::TopRight,
            Self::BottomLeft => TiledState::BottomLeft,
            Self::BottomRight => TiledState::BottomRight,
        }
    }

    pub fn to_tile_action(self) -> TileAction {
        match self {
            Self::LeftHalf => TileAction::LeftHalf,
            Self::RightHalf => TileAction::RightHalf,
            Self::TopHalf => TileAction::TopHalf,
            Self::BottomHalf => TileAction::BottomHalf,
            Self::Maximize => TileAction::Maximize,
            Self::TopLeft => TileAction::TopLeft,
            Self::TopRight => TileAction::TopRight,
            Self::BottomLeft => TileAction::BottomLeft,
            Self::BottomRight => TileAction::BottomRight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileAction {
    Maximize,
    MaximizeVertically,
    MaximizeHorizontally,
    Restore,
    Center,
    AutoTile,
    ToggleTilingPopup,
    OpenSnapLayouts,
    LeftHalf,
    RightHalf,
    TopHalf,
    BottomHalf,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    LeftHalfIgnoreTa,
    RightHalfIgnoreTa,
    TopHalfIgnoreTa,
    BottomHalfIgnoreTa,
    TopLeftIgnoreTa,
    TopRightIgnoreTa,
    BottomLeftIgnoreTa,
    BottomRightIgnoreTa,
}

impl TileAction {
    pub fn ignores_ta(self) -> bool {
        matches!(
            self,
            Self::LeftHalfIgnoreTa
                | Self::RightHalfIgnoreTa
                | Self::TopHalfIgnoreTa
                | Self::BottomHalfIgnoreTa
                | Self::TopLeftIgnoreTa
                | Self::TopRightIgnoreTa
                | Self::BottomLeftIgnoreTa
                | Self::BottomRightIgnoreTa
        )
    }

    pub fn from_tiled_state(state: TiledState) -> Self {
        match state {
            TiledState::None => Self::Restore,
            TiledState::LeftHalf => Self::LeftHalf,
            TiledState::RightHalf => Self::RightHalf,
            TiledState::TopHalf => Self::TopHalf,
            TiledState::BottomHalf => Self::BottomHalf,
            TiledState::TopLeft => Self::TopLeft,
            TiledState::TopRight => Self::TopRight,
            TiledState::BottomLeft => Self::BottomLeft,
            TiledState::BottomRight => Self::BottomRight,
            TiledState::Maximized | TiledState::Fullscreen => Self::Maximize,
            TiledState::Custom => Self::AutoTile,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileRatios {
    pub x: f64,
    pub y: f64,
    pub x2: f64,
    pub y2: f64,
}

impl TileRatios {
    pub fn from_rect(rect: RectI32, workarea: RectI32) -> Option<Self> {
        if workarea.width <= 0 || workarea.height <= 0 || rect.is_empty() {
            return None;
        }
        Some(Self {
            x: (rect.x - workarea.x) as f64 / workarea.width as f64,
            y: (rect.y - workarea.y) as f64 / workarea.height as f64,
            x2: (rect.x2() - workarea.x) as f64 / workarea.width as f64,
            y2: (rect.y2() - workarea.y) as f64 / workarea.height as f64,
        })
    }

    pub fn to_rect(self, workarea: RectI32) -> RectI32 {
        let x = workarea.x + (self.x * workarea.width as f64).round() as i32;
        let y = workarea.y + (self.y * workarea.height as f64).round() as i32;
        let x2 = workarea.x + (self.x2 * workarea.width as f64).round() as i32;
        let y2 = workarea.y + (self.y2 * workarea.height as f64).round() as i32;
        let mut r = RectI32::new(x, y, (x2 - x).max(64), (y2 - y).max(64));
        rect_try_align_with(&mut r, workarea, 2);
        r
    }
}

/// Snapshot of a window's logical tile geometry used by pure tiling queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TiledWindowInfo {
    pub id: u64,
    pub tiled_rect: RectI32,
}

/// Drag move mode (matching `MoveModes` in `tiling@ringo.local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMoveMode {
    EdgeTiling,
    AdaptiveTiling,
    IgnoreTa,
}

/// Modifier flags held during pointer/keyboard interactions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DragModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub rmb: bool,
}

impl DragModifiers {
    pub fn matches_setting(&self, setting: i32) -> bool {
        match setting {
            1 => self.ctrl,
            2 => self.alt,
            3 => self.rmb,
            4 => self.super_key,
            _ => false,
        }
    }
}

/// Normalized zone rectangle inside a Windows 11 Snap Layout template.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapZone {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct SnapLayoutTemplate {
    pub id: &'static str,
    pub label: &'static str,
    pub zones: &'static [SnapZone],
}

pub const SNAP_LAYOUTS: &[SnapLayoutTemplate] = &[
    SnapLayoutTemplate {
        id: "halves",
        label: "左右 2 分割",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 0.5, h: 1.0 },
            SnapZone { x: 0.5, y: 0.0, w: 0.5, h: 1.0 },
        ],
    },
    SnapLayoutTemplate {
        id: "wide_left",
        label: "2/3 + 1/3",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 0.66667, h: 1.0 },
            SnapZone { x: 0.66667, y: 0.0, w: 0.33333, h: 1.0 },
        ],
    },
    SnapLayoutTemplate {
        id: "thirds",
        label: "3 カラム",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 0.33333, h: 1.0 },
            SnapZone { x: 0.33333, y: 0.0, w: 0.33334, h: 1.0 },
            SnapZone { x: 0.66667, y: 0.0, w: 0.33333, h: 1.0 },
        ],
    },
    SnapLayoutTemplate {
        id: "left_two_right",
        label: "左半分 + 右上下",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 0.5, h: 1.0 },
            SnapZone { x: 0.5, y: 0.0, w: 0.5, h: 0.5 },
            SnapZone { x: 0.5, y: 0.5, w: 0.5, h: 0.5 },
        ],
    },
    SnapLayoutTemplate {
        id: "quarters",
        label: "4 分割",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 0.5, h: 0.5 },
            SnapZone { x: 0.5, y: 0.0, w: 0.5, h: 0.5 },
            SnapZone { x: 0.0, y: 0.5, w: 0.5, h: 0.5 },
            SnapZone { x: 0.5, y: 0.5, w: 0.5, h: 0.5 },
        ],
    },
    SnapLayoutTemplate {
        id: "top_bottom",
        label: "上下 2 分割",
        zones: &[
            SnapZone { x: 0.0, y: 0.0, w: 1.0, h: 0.5 },
            SnapZone { x: 0.0, y: 0.5, w: 1.0, h: 0.5 },
        ],
    },
];

pub fn snap_zone_to_rect(workarea: RectI32, zone: SnapZone) -> RectI32 {
    let x1 = workarea.x + (zone.x as f64 * workarea.width as f64).round() as i32;
    let y1 = workarea.y + (zone.y as f64 * workarea.height as f64).round() as i32;
    let x2 = workarea.x + ((zone.x + zone.w) as f64 * workarea.width as f64).round() as i32;
    let y2 = workarea.y + ((zone.y + zone.h) as f64 * workarea.height as f64).round() as i32;
    let mut r = RectI32::new(x1, y1, (x2 - x1).max(64), (y2 - y1).max(64));
    rect_try_align_with(&mut r, workarea, 2);
    r
}

/// Shared layout geometry for the Windows 11 Snap Layout Picker (both top-drag bar and `Super+Z` modal).
#[derive(Debug, Clone)]
pub struct SnapLayoutBarGeometry {
    pub container: RectI32,
    pub trigger_band: RectI32,
    /// `(layout_idx, zone_idx, global_rect)` for each interactive zone button.
    pub zone_rects: Vec<(usize, usize, RectI32)>,
    /// Outer card rect for each layout template.
    pub layout_cards: Vec<(usize, RectI32)>,
}

/// Computes exact screen coordinates for the Snap Layout Picker anchored at top-center of `workarea`.
pub fn compute_snap_layout_bar_geometry(workarea: RectI32, modal: bool) -> SnapLayoutBarGeometry {
    let cols = if modal { 3 } else { SNAP_LAYOUTS.len().min(6) };
    let rows = (SNAP_LAYOUTS.len() + cols - 1) / cols;
    let card_w = if modal { 116 } else { 92 };
    let card_h = if modal { 68 } else { 54 };
    let card_gap = 12;
    let pad_x = 18;
    let pad_top = if modal { 42 } else { 14 };
    let pad_bottom = if modal { 34 } else { 14 };

    let inner_w = cols as i32 * card_w + (cols.saturating_sub(1)) as i32 * card_gap;
    let inner_h = rows as i32 * card_h + (rows.saturating_sub(1)) as i32 * card_gap;
    let box_w = (inner_w + pad_x * 2).min((workarea.width - 24).max(200));
    let box_h = inner_h + pad_top + pad_bottom;

    let bx = workarea.x + (workarea.width - box_w) / 2;
    let by = if modal {
        workarea.y + ((workarea.height - box_h) / 3).max(20)
    } else {
        workarea.y + 8
    };
    let container = RectI32::new(bx, by, box_w, box_h);
    let trigger_band = RectI32::new(
        bx - 24,
        workarea.y.saturating_sub(48),
        box_w + 48,
        box_h + 72,
    );

    let mut layout_cards = Vec::with_capacity(SNAP_LAYOUTS.len());
    let mut zone_rects = Vec::new();
    let content_x = bx + (box_w - inner_w) / 2;
    for (li, layout) in SNAP_LAYOUTS.iter().enumerate() {
        let c = (li % cols) as i32;
        let r = (li / cols) as i32;
        let cx = content_x + c * (card_w + card_gap);
        let cy = by + pad_top + r * (card_h + card_gap);
        let card_rect = RectI32::new(cx, cy, card_w, card_h);
        layout_cards.push((li, card_rect));

        let inset = 4;
        let zx0 = cx + inset;
        let zy0 = cy + inset;
        let zw = (card_w - inset * 2).max(16);
        let zh = (card_h - inset * 2).max(12);
        let zgap = 3;
        for (zi, z) in layout.zones.iter().enumerate() {
            let rx1 = zx0 + (z.x * zw as f32).round() as i32;
            let ry1 = zy0 + (z.y * zh as f32).round() as i32;
            let rx2 = zx0 + ((z.x + z.w) * zw as f32).round() as i32;
            let ry2 = zy0 + ((z.y + z.h) * zh as f32).round() as i32;
            let gx1 = if z.x > 0.01 { rx1 + zgap / 2 } else { rx1 };
            let gy1 = if z.y > 0.01 { ry1 + zgap / 2 } else { ry1 };
            let gx2 = if z.x + z.w < 0.99 { rx2 - zgap / 2 } else { rx2 };
            let gy2 = if z.y + z.h < 0.99 { ry2 - zgap / 2 } else { ry2 };
            zone_rects.push((li, zi, RectI32::new(gx1, gy1, (gx2 - gx1).max(6), (gy2 - gy1).max(6))));
        }
    }

    SnapLayoutBarGeometry {
        container,
        trigger_band,
        zone_rects,
        layout_cards,
    }
}

/// Interactive `Super+Z` Snap Layouts modal state.
#[derive(Debug, Clone)]
pub struct SnapLayoutModalState {
    pub target_window_id: u64,
    pub monitor_name: String,
    pub workarea: RectI32,
    pub selected_layout: usize,
    pub selected_zone: usize,
}

impl SnapLayoutModalState {
    pub fn current_zone_rect(&self) -> RectI32 {
        let layout = &SNAP_LAYOUTS[self.selected_layout % SNAP_LAYOUTS.len()];
        let zone = layout.zones[self.selected_zone % layout.zones.len()];
        snap_zone_to_rect(self.workarea, zone)
    }

    pub fn step_zone(&mut self, delta: isize) {
        let mut flat: Vec<(usize, usize)> = Vec::new();
        for (li, l) in SNAP_LAYOUTS.iter().enumerate() {
            for zi in 0..l.zones.len() {
                flat.push((li, zi));
            }
        }
        let cur = flat
            .iter()
            .position(|&(l, z)| l == self.selected_layout && z == self.selected_zone)
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(flat.len() as isize) as usize;
        self.selected_layout = flat[next].0;
        self.selected_zone = flat[next].1;
    }

    pub fn step_layout(&mut self, delta: isize) {
        let len = SNAP_LAYOUTS.len() as isize;
        self.selected_layout = (self.selected_layout as isize + delta).rem_euclid(len) as usize;
        self.selected_zone = 0;
    }
}

/// Candidate window displayed inside the Windows 11 Snap Assist / Tiling Popup.
#[derive(Debug, Clone, PartialEq)]
pub struct TilingPopupCandidate {
    pub window_id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: usize,
    pub minimized: bool,
    pub aspect_ratio: f32,
}

/// Active Snap Assist (Tiling Popup) overlay state.
#[derive(Debug, Clone)]
pub struct TilingPopupState {
    pub monitor_name: String,
    pub workarea: RectI32,
    pub free_rect: RectI32,
    pub candidates: Vec<TilingPopupCandidate>,
    pub selected_index: usize,
    pub allow_consecutive: bool,
    pub shift_held: bool,
    pub alt_held: bool,
}

impl TilingPopupState {
    /// Returns the logical rect where the chosen window will be tiled, honoring Shift/Alt half-split
    /// (identical to `tilingPopup.js:290-299`).
    pub fn effective_target_rect(&self) -> RectI32 {
        if self.shift_held || self.alt_held {
            let prefer_columns = self.free_rect.width as f32 >= self.free_rect.height as f32 * 1.25;
            let (unit, axis) = if prefer_columns {
                (self.free_rect.width / 2, SplitAxis::Columns)
            } else {
                (self.free_rect.height / 2, SplitAxis::Rows)
            };
            let idx = if self.shift_held { 0 } else { 1 };
            rect_get_unit_at(self.free_rect, idx, unit.max(1), axis)
        } else {
            self.free_rect
        }
    }

    pub fn selected_window_id(&self) -> Option<u64> {
        self.candidates.get(self.selected_index).map(|c| c.window_id)
    }
}

#[derive(Debug, Clone)]
pub struct TilingPopupGeometry {
    pub panel: RectI32,
    pub cols: usize,
    pub rows: usize,
    pub card_rects: Vec<RectI32>,
}

/// Computes exact layout for the Snap Assist popup centered inside `free_rect`.
pub fn compute_tiling_popup_geometry(free_rect: RectI32, count: usize) -> TilingPopupGeometry {
    let shown = count.clamp(1, 12);
    let max_panel_w = (free_rect.width - 32).max(220);
    let max_panel_h = (free_rect.height - 32).max(180);

    let preferred_card_w = if max_panel_w >= 680 {
        176
    } else if max_panel_w >= 460 {
        152
    } else {
        128
    };
    let gap = 12;
    let pad = 18;
    let header_h = 34;
    let footer_h = 28;

    let max_cols = ((max_panel_w - pad * 2 + gap) / (preferred_card_w + gap)).clamp(1, 4) as usize;
    let cols = shown.min(max_cols).max(1);
    let rows = (shown + cols - 1) / cols;

    let card_w = ((max_panel_w - pad * 2 - (cols.saturating_sub(1)) as i32 * gap) / cols as i32)
        .min(preferred_card_w)
        .max(96);
    let avail_cards_h = (max_panel_h - pad * 2 - header_h - footer_h - (rows.saturating_sub(1)) as i32 * gap).max(76);
    let card_h = (avail_cards_h / rows as i32).clamp(76, 124);

    let panel_w = (cols as i32 * card_w + (cols.saturating_sub(1)) as i32 * gap + pad * 2).min(max_panel_w);
    let panel_h = (rows as i32 * card_h + (rows.saturating_sub(1)) as i32 * gap + header_h + footer_h + pad * 2).min(max_panel_h);
    let px = free_rect.x + (free_rect.width - panel_w) / 2;
    let py = free_rect.y + (free_rect.height - panel_h) / 2;

    let mut card_rects = Vec::with_capacity(shown);
    let grid_w = cols as i32 * card_w + (cols.saturating_sub(1)) as i32 * gap;
    let gx0 = px + (panel_w - grid_w) / 2;
    let gy0 = py + pad + header_h;

    for i in 0..shown {
        let c = (i % cols) as i32;
        let r = (i / cols) as i32;
        card_rects.push(RectI32::new(
            gx0 + c * (card_w + gap),
            gy0 + r * (card_h + gap),
            card_w,
            card_h,
        ));
    }

    TilingPopupGeometry {
        panel: RectI32::new(px, py, panel_w, panel_h),
        cols,
        rows,
        card_rects,
    }
}

/// Active move-drag state tracked by `TilingManager`.
#[derive(Debug, Clone)]
pub struct DragPreviewState {
    pub window_id: u64,
    pub monitor_name: String,
    pub last_pointer_monitor: String,
    pub monitor_grace_until: Option<Instant>,
    pub top_edge_hold_started: Option<Instant>,
    pub top_edge_toggled: bool,
    pub mode: DragMoveMode,
    pub anchor_rect: Option<RectI32>,
    pub preview_logical_rect: Option<RectI32>,
    pub preview_visual_rect: Option<RectI32>,
    pub partner_visual_rects: Vec<RectI32>,
    pub split_updates: Vec<(u64, RectI32)>,
    pub replace_group_ids: Option<Vec<u64>>,
    pub picker_visible: bool,
    pub picker_expanded: bool,
    pub picker_hovered: Option<(usize, usize)>,
    pub picker_workarea: RectI32,
    pub ignore_ta: bool,
    pub last_pointer: (i32, i32),
    pub origin_tiled_rect: Option<RectI32>,
    pub origin_monitor: String,
    pub swap_target_id: Option<u64>,
}

/// Passive resize relation for a partner tiled window (matching `resizeHandler.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PartnerResizeSide {
    pub same_h: bool,
    pub opposing_h: bool,
    pub same_v: bool,
    pub opposing_v: bool,
}

impl PartnerResizeSide {
    pub fn any(self) -> bool {
        self.same_h || self.opposing_h || self.same_v || self.opposing_v
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizePartner {
    pub window_id: u64,
    pub initial_tiled_rect: RectI32,
    pub side: PartnerResizeSide,
}

/// Live complementing resize session for a tiled window and its aligned tile-group partners.
#[derive(Debug, Clone)]
pub struct ResizeGroupSession {
    pub monitor_name: String,
    pub workarea: RectI32,
    pub window_id: u64,
    pub initial_tiled_rect: RectI32,
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
    pub partners: Vec<ResizePartner>,
}

impl ResizeGroupSession {
    /// Builds a complementing resize session for `window_id` from `top_tile_group`.
    pub fn start(
        monitor_name: String,
        workarea: RectI32,
        window_id: u64,
        initial_tiled_rect: RectI32,
        top_tile_group: &[TiledWindowInfo],
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
        ctrl_individual: bool,
    ) -> Self {
        const MARGIN: i32 = 5;
        let mut aligned: Vec<TiledWindowInfo> = top_tile_group
            .iter()
            .filter(|w| w.id != window_id)
            .map(|w| {
                let mut r = w.tiled_rect;
                rect_try_align_with(&mut r, initial_tiled_rect, MARGIN);
                TiledWindowInfo { id: w.id, tiled_rect: r }
            })
            .collect();

        let single_edge = [left, right, top, bottom].into_iter().filter(|&b| b).count() == 1;
        if ctrl_individual && single_edge {
            aligned = filter_individual_resize_partners(
                TiledWindowInfo {
                    id: window_id,
                    tiled_rect: initial_tiled_rect,
                },
                &aligned,
                left,
                right,
                top,
                bottom,
            );
        }

        let mut partners = Vec::new();
        for other in aligned {
            let r = other.tiled_rect;
            let mut side = PartnerResizeSide::default();
            if top {
                side.same_v = equal_approx(initial_tiled_rect.y, r.y, MARGIN);
                side.opposing_v = !side.same_v && equal_approx(initial_tiled_rect.y, r.y2(), MARGIN);
            } else if bottom {
                side.same_v = equal_approx(initial_tiled_rect.y2(), r.y2(), MARGIN);
                side.opposing_v = !side.same_v && equal_approx(initial_tiled_rect.y2(), r.y, MARGIN);
            }
            if left {
                side.same_h = equal_approx(initial_tiled_rect.x, r.x, MARGIN);
                side.opposing_h = !side.same_h && equal_approx(initial_tiled_rect.x, r.x2(), MARGIN);
            } else if right {
                side.same_h = equal_approx(initial_tiled_rect.x2(), r.x2(), MARGIN);
                side.opposing_h = !side.same_h && equal_approx(initial_tiled_rect.x2(), r.x, MARGIN);
            }
            if side.any() {
                partners.push(ResizePartner {
                    window_id: other.id,
                    initial_tiled_rect: r,
                    side,
                });
            }
        }

        Self {
            monitor_name,
            workarea,
            window_id,
            initial_tiled_rect,
            left,
            right,
            top,
            bottom,
            partners,
        }
    }

    /// Computes clamped logical rects for the dragged window and every complementing partner.
    pub fn compute_step(&self, raw_dx: i32, raw_dy: i32) -> (RectI32, Vec<(u64, RectI32)>) {
        let g = self.initial_tiled_rect;
        let wa = self.workarea;

        let mut min_dx = i32::MIN / 4;
        let mut max_dx = i32::MAX / 4;
        let mut min_dy = i32::MIN / 4;
        let mut max_dy = i32::MAX / 4;

        if self.left {
            min_dx = min_dx.max(wa.x - g.x);
            max_dx = max_dx.min(g.width - MIN_RESIZE_WIDTH);
        } else if self.right {
            min_dx = min_dx.max(MIN_RESIZE_WIDTH - g.width);
            max_dx = max_dx.min(wa.x2() - g.x2());
        } else {
            min_dx = 0;
            max_dx = 0;
        }

        if self.top {
            min_dy = min_dy.max(wa.y - g.y);
            max_dy = max_dy.min(g.height - MIN_RESIZE_HEIGHT);
        } else if self.bottom {
            min_dy = min_dy.max(MIN_RESIZE_HEIGHT - g.height);
            max_dy = max_dy.min(wa.y2() - g.y2());
        } else {
            min_dy = 0;
            max_dy = 0;
        }

        for p in &self.partners {
            let pr = p.initial_tiled_rect;
            if self.left {
                if p.side.same_h {
                    min_dx = min_dx.max(wa.x - pr.x);
                    max_dx = max_dx.min(pr.width - MIN_RESIZE_WIDTH);
                } else if p.side.opposing_h {
                    min_dx = min_dx.max(MIN_RESIZE_WIDTH - pr.width);
                }
            } else if self.right {
                if p.side.same_h {
                    min_dx = min_dx.max(MIN_RESIZE_WIDTH - pr.width);
                    max_dx = max_dx.min(wa.x2() - pr.x2());
                } else if p.side.opposing_h {
                    max_dx = max_dx.min(pr.width - MIN_RESIZE_WIDTH);
                }
            }
            if self.top {
                if p.side.same_v {
                    min_dy = min_dy.max(wa.y - pr.y);
                    max_dy = max_dy.min(pr.height - MIN_RESIZE_HEIGHT);
                } else if p.side.opposing_v {
                    min_dy = min_dy.max(MIN_RESIZE_HEIGHT - pr.height);
                }
            } else if self.bottom {
                if p.side.same_v {
                    min_dy = min_dy.max(MIN_RESIZE_HEIGHT - pr.height);
                    max_dy = max_dy.min(wa.y2() - pr.y2());
                } else if p.side.opposing_v {
                    max_dy = max_dy.min(pr.height - MIN_RESIZE_HEIGHT);
                }
            }
        }

        let dx = if min_dx <= max_dx { raw_dx.clamp(min_dx, max_dx) } else { 0 };
        let dy = if min_dy <= max_dy { raw_dy.clamp(min_dy, max_dy) } else { 0 };

        let mut new_g = g;
        if self.left {
            new_g.x += dx;
            new_g.width -= dx;
        } else if self.right {
            new_g.width += dx;
        }
        if self.top {
            new_g.y += dy;
            new_g.height -= dy;
        } else if self.bottom {
            new_g.height += dy;
        }

        let mut partner_rects = Vec::with_capacity(self.partners.len());
        for p in &self.partners {
            let mut nr = p.initial_tiled_rect;
            if self.left {
                if p.side.same_h {
                    nr.x += dx;
                    nr.width -= dx;
                } else if p.side.opposing_h {
                    nr.width += dx;
                }
            } else if self.right {
                if p.side.same_h {
                    nr.width += dx;
                } else if p.side.opposing_h {
                    nr.x += dx;
                    nr.width -= dx;
                }
            }
            if self.top {
                if p.side.same_v {
                    nr.y += dy;
                    nr.height -= dy;
                } else if p.side.opposing_v {
                    nr.height += dy;
                }
            } else if self.bottom {
                if p.side.same_v {
                    nr.height += dy;
                } else if p.side.opposing_v {
                    nr.y += dy;
                    nr.height -= dy;
                }
            }
            partner_rects.push((p.window_id, nr));
        }

        (new_g, partner_rects)
    }
}

fn filter_individual_resize_partners(
    grabbed: TiledWindowInfo,
    others: &[TiledWindowInfo],
    left: bool,
    _right: bool,
    top: bool,
    bottom: bool,
) -> Vec<TiledWindowInfo> {
    let horizontal_axis = !(top || bottom);
    let resize_is_n_or_w = top || left;

    let borders = |w1: TiledWindowInfo, w2: TiledWindowInfo, w1_after_w2: bool| -> bool {
        if horizontal_axis {
            let edge = if w1_after_w2 {
                w1.tiled_rect.x == w2.tiled_rect.x2()
            } else {
                w1.tiled_rect.x2() == w2.tiled_rect.x
            };
            edge && w1.tiled_rect.vert_overlap(w2.tiled_rect)
        } else {
            let edge = if w1_after_w2 {
                w1.tiled_rect.y == w2.tiled_rect.y2()
            } else {
                w1.tiled_rect.y2() == w2.tiled_rect.y
            };
            edge && w1.tiled_rect.horiz_overlap(w2.tiled_rect)
        }
    };

    let mut unchecked: Vec<TiledWindowInfo> = others.to_vec();
    let mut same_side = vec![grabbed];
    let mut opposite_side: Vec<TiledWindowInfo> = Vec::new();
    let mut check_from_same = true;
    let mut side_determinant = resize_is_n_or_w;

    loop {
        let mut newly_found = Vec::new();
        let sources = if check_from_same { &same_side } else { &opposite_side };
        unchecked.retain(|cand| {
            if sources.iter().any(|s| borders(*s, *cand, side_determinant)) {
                newly_found.push(*cand);
                false
            } else {
                true
            }
        });
        if newly_found.is_empty() {
            break;
        }
        if check_from_same {
            opposite_side.extend(newly_found);
        } else {
            same_side.extend(newly_found);
        }
        check_from_same = !check_from_same;
        side_determinant = !side_determinant;
    }

    same_side.retain(|w| w.id != grabbed.id);
    same_side.extend(opposite_side);
    same_side
}

/// Central Tile Assistant manager owned by `RingoState`.
#[derive(Debug, Clone)]
pub struct TilingManager {
    pub gap: i32,
    pub settings: TilingSettings,
    pub tile_groups: HashMap<u64, Vec<u64>>,
    pub preview_rect: Option<(RectI32, EdgeSnapTarget)>,
    pub drag: Option<DragPreviewState>,
    pub resize_session: Option<ResizeGroupSession>,
    pub popup: Option<TilingPopupState>,
    pub snap_layouts_modal: Option<SnapLayoutModalState>,
    pub last_workareas: HashMap<String, RectI32>,
    pub focus_hint_flash: Option<(u64, Instant)>,
}

impl Default for TilingManager {
    fn default() -> Self {
        Self::from_settings(TilingSettings::default())
    }
}

impl TilingManager {
    pub fn new(gap: i32) -> Self {
        let mut settings = TilingSettings::default();
        let g = gap.clamp(0, 64);
        settings.window_gap = g;
        settings.single_screen_gap = g;
        settings.screen_top_gap = g;
        settings.screen_left_gap = g;
        settings.screen_right_gap = g;
        settings.screen_bottom_gap = g;
        Self::from_settings(settings)
    }

    pub fn from_settings(settings: TilingSettings) -> Self {
        let gap = settings.window_gap.clamp(0, 64);
        Self {
            gap,
            settings,
            tile_groups: HashMap::new(),
            preview_rect: None,
            drag: None,
            resize_session: None,
            popup: None,
            snap_layouts_modal: None,
            last_workareas: HashMap::new(),
            focus_hint_flash: None,
        }
    }

    pub fn update_settings(&mut self, settings: TilingSettings) {
        self.gap = settings.window_gap.clamp(0, 64);
        self.settings = settings;
    }

    pub fn update_tile_group(&mut self, group_ids: &[u64]) {
        if group_ids.is_empty() {
            return;
        }
        let ids: Vec<u64> = group_ids.to_vec();
        for &id in &ids {
            self.tile_groups.insert(id, ids.clone());
        }
    }

    pub fn clear_window(&mut self, window_id: u64) {
        self.tile_groups.remove(&window_id);
        for grp in self.tile_groups.values_mut() {
            grp.retain(|&id| id != window_id);
        }
        self.tile_groups.retain(|_, grp| !grp.is_empty());
        if self.drag.as_ref().is_some_and(|d| d.window_id == window_id) {
            self.drag = None;
        }
        if self.resize_session.as_ref().is_some_and(|r| r.window_id == window_id) {
            self.resize_session = None;
        }
        if self.snap_layouts_modal.as_ref().is_some_and(|m| m.target_window_id == window_id) {
            self.snap_layouts_modal = None;
        }
        if let Some(p) = &mut self.popup {
            p.candidates.retain(|c| c.window_id != window_id);
            if p.candidates.is_empty() {
                self.popup = None;
            } else if p.selected_index >= p.candidates.len() {
                p.selected_index = p.candidates.len() - 1;
            }
        }
        if self.focus_hint_flash.is_some_and(|(id, _)| id == window_id) {
            self.focus_hint_flash = None;
        }
    }

    pub fn tile_group_for(&self, window_id: u64) -> Vec<u64> {
        self.tile_groups.get(&window_id).cloned().unwrap_or_default()
    }

    pub fn update_drag_preview(&mut self, px: i32, py: i32, workarea: RectI32) -> Option<RectI32> {
        let target = compute_snap_target(px, py, workarea);
        self.preview_rect = target.map(|t| (compute_tiled_rect(workarea, t.to_tiled_state(), self.gap), t));
        self.preview_rect.map(|(r, _)| r)
    }

    pub fn take_preview(&mut self) -> Option<(RectI32, EdgeSnapTarget)> {
        self.preview_rect.take()
    }

    pub fn clear_preview(&mut self) {
        self.preview_rect = None;
        self.drag = None;
    }

    pub fn begin_drag(&mut self, window_id: u64, monitor_name: String, workarea: RectI32, pointer: (i32, i32)) {
        let origin_monitor = monitor_name.clone();
        self.begin_drag_with_origin(window_id, monitor_name, workarea, pointer, None, origin_monitor);
    }

    pub fn begin_drag_with_origin(
        &mut self,
        window_id: u64,
        monitor_name: String,
        workarea: RectI32,
        pointer: (i32, i32),
        origin_tiled_rect: Option<RectI32>,
        origin_monitor: String,
    ) {
        self.drag = Some(DragPreviewState {
            window_id,
            monitor_name: monitor_name.clone(),
            last_pointer_monitor: monitor_name,
            monitor_grace_until: None,
            top_edge_hold_started: None,
            top_edge_toggled: false,
            mode: DragMoveMode::EdgeTiling,
            anchor_rect: None,
            preview_logical_rect: None,
            preview_visual_rect: None,
            partner_visual_rects: Vec::new(),
            split_updates: Vec::new(),
            replace_group_ids: None,
            picker_visible: self.settings.enable_layout_picker,
            picker_expanded: false,
            picker_hovered: None,
            picker_workarea: workarea,
            ignore_ta: false,
            last_pointer: pointer,
            origin_tiled_rect,
            origin_monitor,
            swap_target_id: None,
        });
    }

    /// Updates drag preview during pointer move (edge tiling, top-edge hold, grace period,
    /// Snap Layout bar, and Ctrl adaptive tiling). Returns `true` if overlay visuals changed.
    #[allow(clippy::too_many_arguments)]
    pub fn update_drag(
        &mut self,
        px: i32,
        py: i32,
        pointer_monitor: &str,
        monitor_geo: RectI32,
        workarea: RectI32,
        window_rect: RectI32,
        top_tile_group: &[TiledWindowInfo],
        mods: DragModifiers,
        now: Instant,
    ) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        let old_vis = drag.preview_visual_rect;
        let old_partners = drag.partner_visual_rects.clone();
        let old_picker = (drag.picker_visible, drag.picker_expanded, drag.picker_hovered);
        let old_swap = drag.swap_target_id;

        drag.last_pointer = (px, py);
        drag.swap_target_id = None;

        // Multi-monitor switch grace period (150ms).
        if self.settings.monitor_switch_grace_period {
            if drag.last_pointer_monitor != pointer_monitor {
                drag.last_pointer_monitor = pointer_monitor.to_string();
                drag.monitor_grace_until = Some(now + MONITOR_GRACE_DURATION);
            } else if let Some(deadline) = drag.monitor_grace_until {
                if now >= deadline {
                    drag.monitor_name = drag.last_pointer_monitor.clone();
                    drag.monitor_grace_until = None;
                }
            }
        } else {
            drag.monitor_name = pointer_monitor.to_string();
            drag.last_pointer_monitor = pointer_monitor.to_string();
            drag.monitor_grace_until = None;
        }
        drag.picker_workarea = workarea;

        // Determine active drag move mode from settings + modifiers (`moveHandler.js:402-425`).
        let adaptive_pressed = mods.matches_setting(self.settings.move_adaptive_tiling_mod);
        let ignore_pressed = mods.matches_setting(self.settings.ignore_ta_mod);
        let no_mod = !adaptive_pressed && !ignore_pressed;
        let use_adaptive = (self.settings.default_move_mode != 1 && adaptive_pressed)
            || (no_mod && self.settings.default_move_mode == 1);
        let use_ignore = (self.settings.default_move_mode != 3 && ignore_pressed)
            || (no_mod && self.settings.default_move_mode == 3);

        let new_mode = if use_adaptive {
            DragMoveMode::AdaptiveTiling
        } else if use_ignore {
            DragMoveMode::IgnoreTa
        } else {
            DragMoveMode::EdgeTiling
        };
        if drag.mode != new_mode {
            drag.anchor_rect = None;
            drag.split_updates.clear();
            drag.partner_visual_rects.clear();
            drag.replace_group_ids = None;
            drag.top_edge_hold_started = None;
            drag.top_edge_toggled = false;
            drag.mode = new_mode;
        }
        drag.ignore_ta = new_mode == DragMoveMode::IgnoreTa;

        // Snap Layout Picker bar at top-center during drag (if `enable_layout_picker == true`).
        drag.picker_visible = self.settings.enable_layout_picker && new_mode == DragMoveMode::EdgeTiling;
        if drag.picker_visible {
            let geom = compute_snap_layout_bar_geometry(workarea, false);
            if geom.trigger_band.contains_inclusive(px, py) {
                drag.picker_expanded = true;
                drag.picker_hovered = geom
                    .zone_rects
                    .iter()
                    .find(|(_, _, zr)| zr.contains_inclusive(px, py))
                    .map(|&(li, zi, _)| (li, zi));
            } else {
                drag.picker_expanded = false;
                drag.picker_hovered = None;
            }
        } else {
            drag.picker_expanded = false;
            drag.picker_hovered = None;
        }

        if let Some((li, zi)) = drag.picker_hovered {
            let layout = &SNAP_LAYOUTS[li];
            let logical = snap_zone_to_rect(workarea, layout.zones[zi]);
            drag.preview_logical_rect = Some(logical);
            drag.preview_visual_rect = Some(preview_visual_for(logical, workarea, &self.settings));
            drag.split_updates.clear();
            drag.partner_visual_rects.clear();
            drag.replace_group_ids = None;
            drag.top_edge_hold_started = None;
            drag.top_edge_toggled = false;
        } else if new_mode == DragMoveMode::AdaptiveTiling && !top_tile_group.is_empty() {
            drag.top_edge_hold_started = None;
            drag.top_edge_toggled = false;
            compute_adaptive_drag_preview(drag, px, py, workarea, top_tile_group, mods.super_key, &self.settings);
        } else {
            drag.split_updates.clear();
            drag.partner_visual_rects.clear();
            drag.replace_group_ids = None;
            drag.anchor_rect = None;
            compute_edge_drag_preview(
                drag,
                px,
                py,
                monitor_geo,
                workarea,
                window_rect,
                top_tile_group,
                &self.settings,
                now,
            );
        }

        // In Tiling Window Mode, dropping onto another tiled window swaps their slots cleanly.
        if self.settings.tiling_window_mode
            && drag.preview_logical_rect.is_none()
            && drag.mode == DragMoveMode::EdgeTiling
            && !drag.picker_expanded
        {
            if let Some(target) = top_tile_group
                .iter()
                .find(|w| w.id != drag.window_id && w.tiled_rect.contains_inclusive(px, py))
            {
                drag.swap_target_id = Some(target.id);
                drag.preview_logical_rect = Some(target.tiled_rect);
                drag.preview_visual_rect =
                    Some(preview_visual_for(target.tiled_rect, workarea, &self.settings));
                if drag.monitor_name == drag.origin_monitor {
                    if let Some(orig) = drag.origin_tiled_rect {
                        drag.partner_visual_rects =
                            vec![preview_visual_for(orig, workarea, &self.settings)];
                    }
                }
            }
        }

        drag.preview_visual_rect != old_vis
            || drag.partner_visual_rects != old_partners
            || drag.swap_target_id != old_swap
            || (drag.picker_visible, drag.picker_expanded, drag.picker_hovered) != old_picker
    }

    /// Checks drag timers (top-edge 600ms Maximize↔TopHalf hold + 150ms monitor switch grace).
    /// Returns `(preview_changed, grace_expired_monitor_name)`.
    pub fn tick_drag_timers(
        &mut self,
        now: Instant,
        monitor_geo: RectI32,
        workarea: RectI32,
        top_tile_group: &[TiledWindowInfo],
    ) -> (bool, bool) {
        let Some(drag) = &mut self.drag else {
            return (false, false);
        };
        let mut changed = false;
        let mut grace_expired = false;

        if let Some(deadline) = drag.monitor_grace_until {
            if now >= deadline {
                drag.monitor_name = drag.last_pointer_monitor.clone();
                drag.monitor_grace_until = None;
                grace_expired = true;
                changed = true;
            }
        }

        if let Some(started) = drag.top_edge_hold_started {
            if !drag.top_edge_toggled
                && !drag.picker_visible
                && now.saturating_duration_since(started)
                    >= Duration::from_millis(self.settings.toggle_maximize_tophalf_timer_ms)
            {
                drag.top_edge_toggled = true;
                let is_landscape = monitor_geo.width >= monitor_geo.height;
                let initial_is_max = (is_landscape && !self.settings.enable_hold_maximize_inverse_landscape)
                    || (!is_landscape && !self.settings.enable_hold_maximize_inverse_portrait);
                let occ: Vec<RectI32> = top_tile_group.iter().map(|w| w.tiled_rect).collect();
                let logical = if initial_is_max {
                    adaptive_tile_rect(TileAction::TopHalf, workarea, &occ, &self.settings)
                        .unwrap_or_else(|| default_tile_rect(TileAction::TopHalf, workarea).unwrap())
                } else {
                    workarea
                };
                drag.preview_logical_rect = Some(logical);
                drag.preview_visual_rect = Some(preview_visual_for(logical, workarea, &self.settings));
                changed = true;
            }
        }

        (changed, grace_expired)
    }

    pub fn finish_drag(&mut self) -> Option<DragPreviewState> {
        self.drag.take()
    }
}

fn preview_visual_for(logical: RectI32, workarea: RectI32, settings: &TilingSettings) -> RectI32 {
    if logical == workarea && !settings.maximize_with_gap {
        workarea
    } else {
        rect_add_gaps(logical, workarea, settings)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_edge_drag_preview(
    drag: &mut DragPreviewState,
    px: i32,
    py: i32,
    monitor_geo: RectI32,
    workarea: RectI32,
    window_rect: RectI32,
    top_tile_group: &[TiledWindowInfo],
    settings: &TilingSettings,
    now: Instant,
) {
    let v_det = settings.vertical_preview_area.max(4);
    let h_det = settings.horizontal_preview_area.max(4);

    // Allow triggering edge snap even if pointer moved slightly past edge onto top bar / adjacent monitor during grace.
    let edge_overshoot = 48;
    let pointer_at_top = py >= monitor_geo.y - edge_overshoot
        && py <= workarea.y + v_det
        && px >= workarea.x - 4
        && px <= workarea.x2() + 4;
    let pointer_at_bottom = py >= workarea.y2() - v_det
        && py <= monitor_geo.y2() + edge_overshoot
        && px >= workarea.x - 4
        && px <= workarea.x2() + 4;
    let pointer_at_left = px >= monitor_geo.x - edge_overshoot
        && px <= workarea.x + h_det
        && py >= monitor_geo.y - edge_overshoot
        && py <= monitor_geo.y2() + edge_overshoot;
    let pointer_at_right = px >= workarea.x2() - h_det
        && px <= monitor_geo.x2() + edge_overshoot
        && py >= monitor_geo.y - edge_overshoot
        && py <= monitor_geo.y2() + edge_overshoot;

    let corner_margin = 96;
    let in_top_corner = pointer_at_top || py <= workarea.y + corner_margin;
    let in_bottom_corner = pointer_at_bottom || py >= workarea.y2() - corner_margin || window_rect.y >= workarea.y2() - 75;

    let occ: Vec<RectI32> = top_tile_group.iter().map(|w| w.tiled_rect).collect();
    let resolve = |act: TileAction| -> RectI32 {
        if drag.ignore_ta {
            default_tile_rect(act, workarea).unwrap_or(workarea)
        } else {
            adaptive_tile_rect(act, workarea, &occ, settings)
                .unwrap_or_else(|| default_tile_rect(act, workarea).unwrap_or(workarea))
        }
    };

    if pointer_at_left && in_top_corner {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::TopLeft);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_right && in_top_corner {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::TopRight);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_left && in_bottom_corner {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::BottomLeft);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_right && in_bottom_corner {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::BottomRight);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_top {
        let is_landscape = monitor_geo.width >= monitor_geo.height;
        let should_max = (is_landscape && !settings.enable_hold_maximize_inverse_landscape)
            || (!is_landscape && !settings.enable_hold_maximize_inverse_portrait);
        let only_max = settings.enable_layout_picker;

        if drag.top_edge_hold_started.is_none() && !only_max {
            drag.top_edge_hold_started = Some(now);
            drag.top_edge_toggled = false;
        }
        let use_max = if only_max {
            true
        } else if drag.top_edge_toggled {
            !should_max
        } else {
            should_max
        };
        let r = if use_max {
            workarea
        } else {
            resolve(TileAction::TopHalf)
        };
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_bottom {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::BottomHalf);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_left {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::LeftHalf);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else if pointer_at_right {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        let r = resolve(TileAction::RightHalf);
        drag.preview_logical_rect = Some(r);
        drag.preview_visual_rect = Some(preview_visual_for(r, workarea, settings));
    } else {
        drag.top_edge_hold_started = None;
        drag.top_edge_toggled = false;
        drag.preview_logical_rect = None;
        drag.preview_visual_rect = None;
    }
}

/// Adaptive tiling preview when `Ctrl` is held during drag (`moveHandler.js:667-895`).
fn compute_adaptive_drag_preview(
    drag: &mut DragPreviewState,
    px: i32,
    py: i32,
    workarea: RectI32,
    top_tile_group: &[TiledWindowInfo],
    super_pressed: bool,
    settings: &TilingSettings,
) {
    let occ: Vec<RectI32> = top_tile_group.iter().map(|w| w.tiled_rect).collect();
    let free_rects = rect_minus_rects(workarea, &occ);
    let mut screen_rects = occ.clone();
    screen_rects.extend(free_rects);

    let Some(hovered_rect) = screen_rects.into_iter().find(|r| r.contains_inclusive(px, py)) else {
        drag.preview_logical_rect = None;
        drag.preview_visual_rect = None;
        drag.split_updates.clear();
        drag.partner_visual_rects.clear();
        drag.replace_group_ids = None;
        return;
    };

    if super_pressed {
        let anchor = *drag.anchor_rect.get_or_insert(hovered_rect);
        let target = hovered_rect.union(anchor);
        drag.preview_logical_rect = Some(target);
        drag.preview_visual_rect = Some(preview_visual_for(target, workarea, settings));
        drag.split_updates.clear();
        drag.partner_visual_rects.clear();
        let mut group = vec![drag.window_id];
        for w in top_tile_group {
            if !target.contains_rect(w.tiled_rect) {
                group.push(w.id);
            }
        }
        drag.replace_group_ids = Some(group);
        return;
    }

    drag.anchor_rect = None;
    let edge_radius = 50;
    let at_top_edge = py < hovered_rect.y + edge_radius;
    let at_bottom_edge = py > hovered_rect.y2() - edge_radius;
    let at_left_edge = px < hovered_rect.x + edge_radius;
    let at_right_edge = px > hovered_rect.x2() - edge_radius;

    if at_top_edge || at_bottom_edge || at_left_edge || at_right_edge {
        // Group edge split (`moveHandler.js:775-894`)
        let horizontal_strip = at_top_edge || at_bottom_edge;
        let smallest_dim = top_tile_group
            .iter()
            .filter(|w| {
                if at_top_edge {
                    w.tiled_rect.y == hovered_rect.y || w.tiled_rect.y2() == hovered_rect.y
                } else if at_bottom_edge {
                    w.tiled_rect.y == hovered_rect.y2() || w.tiled_rect.y2() == hovered_rect.y2()
                } else if at_left_edge {
                    w.tiled_rect.x == hovered_rect.x || w.tiled_rect.x2() == hovered_rect.x
                } else {
                    w.tiled_rect.x == hovered_rect.x2() || w.tiled_rect.x2() == hovered_rect.x2()
                }
            })
            .map(|w| if horizontal_strip { w.tiled_rect.height } else { w.tiled_rect.width })
            .min()
            .unwrap_or(if horizontal_strip { hovered_rect.height } else { hovered_rect.width });

        let factor = if (at_left_edge && hovered_rect.x == workarea.x)
            || (at_top_edge && hovered_rect.y == workarea.y)
            || (at_right_edge && hovered_rect.x2() == workarea.x2())
            || (at_bottom_edge && hovered_rect.y2() == workarea.y2())
        {
            1.0_f64 / 3.0
        } else {
            2.0_f64 / 3.0
        };

        let mut target = if horizontal_strip {
            let (mut x1, mut x2) = (hovered_rect.x, hovered_rect.x2());
            for w in top_tile_group {
                let aligns = if at_top_edge {
                    hovered_rect.y == w.tiled_rect.y || hovered_rect.y == w.tiled_rect.y2()
                } else {
                    hovered_rect.y2() == w.tiled_rect.y2() || hovered_rect.y2() == w.tiled_rect.y
                };
                if aligns {
                    x1 = x1.min(w.tiled_rect.x);
                    x2 = x2.max(w.tiled_rect.x2());
                }
            }
            let size = (smallest_dim as f64 * factor).ceil() as i32;
            let raw_y = if at_top_edge {
                hovered_rect.y - size / 2
            } else {
                hovered_rect.y2() - size / 2
            };
            let y = raw_y.max(workarea.y);
            let h = size.min(workarea.y2() - y).max(64);
            RectI32::new(x1, y, (x2 - x1).max(64), h)
        } else {
            let (mut y1, mut y2) = (hovered_rect.y, hovered_rect.y2());
            for w in top_tile_group {
                let aligns = if at_left_edge {
                    hovered_rect.x == w.tiled_rect.x || hovered_rect.x == w.tiled_rect.x2()
                } else {
                    hovered_rect.x2() == w.tiled_rect.x2() || hovered_rect.x2() == w.tiled_rect.x
                };
                if aligns {
                    y1 = y1.min(w.tiled_rect.y);
                    y2 = y2.max(w.tiled_rect.y2());
                }
            }
            let size = (smallest_dim as f64 * factor).ceil() as i32;
            let raw_x = if at_left_edge {
                hovered_rect.x - size / 2
            } else {
                hovered_rect.x2() - size / 2
            };
            let x = raw_x.max(workarea.x);
            let w = size.min(workarea.x2() - x).max(64);
            RectI32::new(x, y1, w, (y2 - y1).max(64))
        };
        rect_try_align_with(&mut target, workarea, 4);

        drag.split_updates.clear();
        drag.partner_visual_rects.clear();
        for w in top_tile_group {
            let leftover = rect_minus_rect(w.tiled_rect, target);
            if let Some(&split) = leftover.first() {
                if split != w.tiled_rect && split != target && !split.is_empty() {
                    drag.split_updates.push((w.id, split));
                    drag.partner_visual_rects
                        .push(preview_visual_for(split, workarea, settings));
                }
            }
        }
        drag.preview_logical_rect = Some(target);
        drag.preview_visual_rect = Some(preview_visual_for(target, workarea, settings));
        drag.replace_group_ids = None;
    } else {
        // Single-tile adaptive split or replacement (`moveHandler.js:723-761`)
        let at_top = (py as f64) < hovered_rect.y as f64 + hovered_rect.height as f64 * 0.25;
        let at_bottom = (py as f64) > hovered_rect.y as f64 + hovered_rect.height as f64 * 0.75;
        let at_right = (px as f64) > hovered_rect.x as f64 + hovered_rect.width as f64 * 0.75;
        let at_left = (px as f64) < hovered_rect.x as f64 + hovered_rect.width as f64 * 0.25;
        let split_v = at_top || at_bottom;
        let split_h = at_left || at_right;

        let target = if split_h || split_v {
            let idx = if (at_top && !at_right) || at_left { 0 } else { 1 };
            if split_h {
                rect_get_unit_at(hovered_rect, idx, (hovered_rect.width / 2).max(1), SplitAxis::Columns)
            } else {
                rect_get_unit_at(hovered_rect, idx, (hovered_rect.height / 2).max(1), SplitAxis::Rows)
            }
        } else {
            hovered_rect
        };

        drag.split_updates.clear();
        drag.partner_visual_rects.clear();
        drag.replace_group_ids = None;

        if let Some(hovered_win) = top_tile_group.iter().find(|w| w.tiled_rect.contains_inclusive(px, py)) {
            if hovered_win.tiled_rect == target {
                let mut group = vec![drag.window_id];
                for w in top_tile_group {
                    if !target.contains_rect(w.tiled_rect) {
                        group.push(w.id);
                    }
                }
                drag.replace_group_ids = Some(group);
            } else if let Some(&split) = rect_minus_rect(hovered_win.tiled_rect, target).first() {
                drag.split_updates.push((hovered_win.id, split));
                drag.partner_visual_rects
                    .push(preview_visual_for(split, workarea, settings));
            }
        }

        drag.preview_logical_rect = Some(target);
        drag.preview_visual_rect = Some(preview_visual_for(target, workarea, settings));
    }
}

// ============================================================================
// Pure Geometry & Rectangle Algebra (matching `tiling@ringo.local/utility.js`)
// ============================================================================

pub const fn equal_approx(a: i32, b: i32, margin: i32) -> bool {
    (a - b).abs() <= margin
}

/// Exact vertical-priority rectangle subtraction (`utility.js:737-773`).
pub fn rect_minus_rect(base: RectI32, cut: RectI32) -> Vec<RectI32> {
    if base.is_empty() {
        return Vec::new();
    }
    if cut.contains_rect(base) {
        return Vec::new();
    }
    if base.intersect(cut).is_none() {
        return vec![base];
    }

    let mut result = Vec::with_capacity(4);

    // Left strip (full height)
    let left_w = cut.x - base.x;
    if left_w > 0 && base.height > 0 {
        result.push(RectI32::new(base.x, base.y, left_w, base.height));
    }

    // Right strip (full height)
    let right_w = base.x2() - cut.x2();
    if right_w > 0 && base.height > 0 {
        result.push(RectI32::new(cut.x2(), base.y, right_w, base.height));
    }

    let vx1 = cut.x.max(base.x);
    let vx2 = cut.x2().min(base.x2());
    let vw = vx2 - vx1;

    // Top strip
    let top_h = cut.y - base.y;
    if top_h > 0 && vw > 0 {
        result.push(RectI32::new(vx1, base.y, vw, top_h));
    }

    // Bottom strip
    let bot_h = base.y2() - cut.y2();
    if bot_h > 0 && vw > 0 {
        result.push(RectI32::new(vx1, cut.y2(), vw, bot_h));
    }

    result
}

/// Subtracts a list of rectangles from `base` using strictly disjoint strip splitting
/// (`O(k^2)` worst case, zero overlapping fragments or `.contains()` linear dedup).
pub fn rect_minus_rects(base: RectI32, cuts: &[RectI32]) -> Vec<RectI32> {
    if base.is_empty() {
        return Vec::new();
    }
    let mut current = vec![base];
    let mut next = Vec::new();
    for &cut in cuts {
        if current.is_empty() {
            break;
        }
        if cut.is_empty() {
            continue;
        }
        next.clear();
        for r in current.drain(..) {
            if let Some(inter) = r.intersect(cut) {
                // Top strip (full width of r)
                let top_h = inter.y - r.y;
                if top_h > 0 {
                    next.push(RectI32::new(r.x, r.y, r.width, top_h));
                }
                // Bottom strip (full width of r)
                let bot_h = r.y2() - inter.y2();
                if bot_h > 0 {
                    next.push(RectI32::new(r.x, inter.y2(), r.width, bot_h));
                }
                // Left middle strip (height of intersection)
                let left_w = inter.x - r.x;
                if left_w > 0 && inter.height > 0 {
                    next.push(RectI32::new(r.x, inter.y, left_w, inter.height));
                }
                // Right middle strip (height of intersection)
                let right_w = r.x2() - inter.x2();
                if right_w > 0 && inter.height > 0 {
                    next.push(RectI32::new(inter.x2(), inter.y, right_w, inter.height));
                }
            } else {
                next.push(r);
            }
        }
        std::mem::swap(&mut current, &mut next);
    }
    current
}

/// Pixel-exact split of `base` into equal units (`utility.js:655-690`).
pub fn rect_get_unit_at(base: RectI32, index: usize, unit_size: i32, axis: SplitAxis) -> RectI32 {
    let unit = unit_size.max(1);
    let total = match axis {
        SplitAxis::Columns => base.width,
        SplitAxis::Rows => base.height,
    };
    let last_index = ((total as f64 / unit as f64).round() as isize - 1).max(0) as usize;
    if index >= last_index {
        let margin = unit.saturating_mul(index as i32);
        match axis {
            SplitAxis::Columns => RectI32::new(
                base.x + margin,
                base.y,
                (base.width - margin).max(1),
                base.height,
            ),
            SplitAxis::Rows => RectI32::new(
                base.x,
                base.y + margin,
                base.width,
                (base.height - margin).max(1),
            ),
        }
    } else {
        let margin = unit.saturating_mul(index as i32);
        match axis {
            SplitAxis::Columns => RectI32::new(base.x + margin, base.y, unit, base.height),
            SplitAxis::Rows => RectI32::new(base.x, base.y + margin, base.width, unit),
        }
    }
}

/// Snaps edges of `rect` that are within `margin` px of `target`'s edges (`utility.js:824-849`).
pub fn rect_try_align_with(rect: &mut RectI32, target: RectI32, margin: i32) {
    let old_x2 = rect.x2();
    let old_y2 = rect.y2();

    if equal_approx(target.x, rect.x, margin) {
        rect.x = target.x;
        rect.width = (old_x2 - rect.x).max(1);
    } else if equal_approx(target.x2(), rect.x, margin) {
        rect.x = target.x2();
        rect.width = (old_x2 - rect.x).max(1);
    }

    if equal_approx(target.y, rect.y, margin) {
        rect.y = target.y;
        rect.height = (old_y2 - rect.y).max(1);
    } else if equal_approx(target.y2(), rect.y, margin) {
        rect.y = target.y2();
        rect.height = (old_y2 - rect.y).max(1);
    }

    if equal_approx(target.x, rect.x2(), margin) {
        rect.width = (target.x - rect.x).max(1);
    } else if equal_approx(target.x2(), rect.x2(), margin) {
        rect.width = (target.x2() - rect.x).max(1);
    }

    if equal_approx(target.y, rect.y2(), margin) {
        rect.height = (target.y - rect.y).max(1);
    } else if equal_approx(target.y2(), rect.y2(), margin) {
        rect.height = (target.y2() - rect.y).max(1);
    }
}

/// Applies outer screen gaps and half interior window gaps (`utility.js:449-503`).
pub fn rect_add_gaps(logical: RectI32, workarea: RectI32, settings: &TilingSettings) -> RectI32 {
    let (left_gap, right_gap, top_gap, bottom_gap) = settings.effective_screen_gaps();
    let win_gap = settings.even_window_gap();
    let half_gap = win_gap / 2;

    let mut x = logical.x;
    let mut w = logical.width;
    let mut y = logical.y;
    let mut h = logical.height;

    if logical.x == workarea.x {
        x += left_gap;
        w -= left_gap;
    } else {
        x += half_gap;
        w -= half_gap;
    }
    if logical.x2() == workarea.x2() {
        w -= right_gap;
    } else {
        w -= half_gap;
    }

    if logical.y == workarea.y {
        y += top_gap;
        h -= top_gap;
    } else {
        y += half_gap;
        h -= half_gap;
    }
    if logical.y2() == workarea.y2() {
        h -= bottom_gap;
    } else {
        h -= half_gap;
    }

    RectI32::new(x, y, w.max(64), h.max(64))
}

/// Finds the nearest neighbor rectangle in direction `dir` (`utility.js:579-638`).
pub fn rect_get_neighbor(
    curr: RectI32,
    rects: &[RectI32],
    dir: Direction,
    wrap: bool,
) -> Option<RectI32> {
    let start_prop = |r: RectI32| match dir {
        Direction::North => r.y,
        Direction::South => r.y2(),
        Direction::West => r.x,
        Direction::East => r.x2(),
    };
    let cmpr_prop = |r: RectI32| match dir {
        Direction::North => r.y2(),
        Direction::South => r.y,
        Direction::West => r.x2(),
        Direction::East => r.x,
    };
    let non_cmpr_prop = |r: RectI32| match dir {
        Direction::North | Direction::South => r.x,
        Direction::West | Direction::East => r.y,
    };

    let mut pos_map: HashMap<i32, Vec<RectI32>> = HashMap::new();
    for &r in rects {
        if r == curr {
            continue;
        }
        pos_map.entry(cmpr_prop(r)).or_default().push(r);
    }
    if pos_map.is_empty() {
        return None;
    }

    let go_forward = matches!(dir, Direction::South | Direction::East);
    let mut sorted: Vec<i32> = pos_map.keys().copied().collect();
    sorted.sort_unstable();
    if !go_forward {
        sorted.reverse();
    }

    let s = start_prop(curr);
    let found_pos = if go_forward {
        sorted.iter().copied().find(|&p| p >= s)
    } else {
        sorted.iter().copied().find(|&p| p <= s)
    };

    let chosen_pos = match found_pos {
        Some(p) => p,
        None if wrap => sorted[0],
        None => return None,
    };

    let base_non = non_cmpr_prop(curr);
    pos_map
        .get(&chosen_pos)?
        .iter()
        .copied()
        .min_by_key(|&r| (non_cmpr_prop(r) - base_non).abs())
}

/// Returns the unambiguous free screen rectangle after subtracting `occupied` from `workarea`
/// (`tilingWindowManager.js:712-738`). Returns `None` if free space is fragmented or `< 250x250`.
pub fn get_free_screen(occupied: &[RectI32], workarea: RectI32) -> Option<RectI32> {
    let free_rects = rect_minus_rects(workarea, occupied);
    if free_rects.is_empty() {
        return None;
    }

    let mut checksum: i64 = 0;
    let mut combined = free_rects[0];
    for &r in &free_rects {
        checksum += r.area();
        combined = combined.union(r);
    }
    if combined.area() != checksum {
        return None;
    }
    if combined.width < MIN_FREE_SPACE_DIM || combined.height < MIN_FREE_SPACE_DIM {
        return None;
    }
    Some(combined)
}

/// Returns the best available free screen rectangle for `AutoTile` (`tilingWindowManager.js:754-871`).
pub fn get_best_free_rect(occupied: &[RectI32], workarea: RectI32, curr_rect: Option<RectI32>) -> RectI32 {
    if let Some(unambiguous) = get_free_screen(occupied, workarea) {
        if curr_rect.is_none() {
            return unambiguous;
        }
    }
    let free_rects = rect_minus_rects(workarea, occupied);
    if free_rects.is_empty() {
        return curr_rect.unwrap_or(workarea);
    }

    if let Some(curr) = curr_rect {
        let mut expanded = expand_rect_in_free(curr, &free_rects, true);
        let mut next_occ: Vec<RectI32> = occupied.iter().copied().filter(|&r| r != curr).collect();
        next_occ.push(expanded);
        let free_after = rect_minus_rects(workarea, &next_occ);
        expanded = expanded.union(expand_rect_in_free(expanded, &free_after, false));
        expanded
    } else {
        let biggest = free_rects
            .iter()
            .copied()
            .max_by_key(|r| r.area())
            .unwrap_or(workarea);
        let mut next_occ = occupied.to_vec();
        next_occ.push(biggest);
        get_best_free_rect(&next_occ, workarea, Some(biggest))
    }
}

fn expand_rect_in_free(curr: RectI32, free_rects: &[RectI32], vertical: bool) -> RectI32 {
    let mut before: Vec<RectI32> = Vec::new();
    let mut after: Vec<RectI32> = Vec::new();
    for &r in free_rects {
        if vertical {
            if curr.horiz_overlap(r) {
                if curr.y == r.y2() {
                    before.push(r);
                } else if curr.y2() == r.y {
                    after.push(r);
                }
            }
        } else if curr.vert_overlap(r) {
            if curr.x == r.x2() {
                before.push(r);
            } else if curr.x2() == r.x {
                after.push(r);
            }
        }
    }

    let covers_span = |mut list: Vec<RectI32>, target_start: i32, target_end: i32| -> bool {
        if list.is_empty() {
            return false;
        }
        list.sort_by_key(|r| if vertical { r.x } else { r.y });
        let mut cur_start = if vertical { list[0].x } else { list[0].y };
        let mut cur_end = if vertical { list[0].x2() } else { list[0].y2() };
        for r in list.into_iter().skip(1) {
            let s = if vertical { r.x } else { r.y };
            let e = if vertical { r.x2() } else { r.y2() };
            if s <= cur_end {
                cur_end = cur_end.max(e);
            } else if cur_start <= target_start && cur_end >= target_end {
                return true;
            } else {
                cur_start = s;
                cur_end = e;
            }
        }
        cur_start <= target_start && cur_end >= target_end
    };

    let mut out = curr;
    let (span_s, span_e) = if vertical { (curr.x, curr.x2()) } else { (curr.y, curr.y2()) };

    if covers_span(before.clone(), span_s, span_e) {
        if vertical {
            let new_y = before.iter().map(|r| r.y).max().unwrap_or(curr.y);
            out.height += out.y - new_y;
            out.y = new_y;
        } else {
            let new_x = before.iter().map(|r| r.x).max().unwrap_or(curr.x);
            out.width += out.x - new_x;
            out.x = new_x;
        }
    }
    if covers_span(after.clone(), span_s, span_e) {
        if vertical {
            let new_y2 = after.iter().map(|r| r.y2()).min().unwrap_or(out.y2());
            out.height = (new_y2 - out.y).max(1);
        } else {
            let new_x2 = after.iter().map(|r| r.x2()).min().unwrap_or(out.x2());
            out.width = (new_x2 - out.x).max(1);
        }
    }
    out
}

/// Default 50%/25%/100% logical tile rectangle for standard actions (`tilingWindowManager.js:1019-1048`).
pub fn default_tile_rect(action: TileAction, workarea: RectI32) -> Option<RectI32> {
    let half_w = (workarea.width / 2).max(1);
    let half_h = (workarea.height / 2).max(1);
    match action {
        TileAction::Maximize => Some(workarea),
        TileAction::LeftHalf | TileAction::LeftHalfIgnoreTa => {
            Some(rect_get_unit_at(workarea, 0, half_w, SplitAxis::Columns))
        }
        TileAction::RightHalf | TileAction::RightHalfIgnoreTa => {
            Some(rect_get_unit_at(workarea, 1, half_w, SplitAxis::Columns))
        }
        TileAction::TopHalf | TileAction::TopHalfIgnoreTa => {
            Some(rect_get_unit_at(workarea, 0, half_h, SplitAxis::Rows))
        }
        TileAction::BottomHalf | TileAction::BottomHalfIgnoreTa => {
            Some(rect_get_unit_at(workarea, 1, half_h, SplitAxis::Rows))
        }
        TileAction::TopLeft | TileAction::TopLeftIgnoreTa => Some(rect_get_unit_at(
            rect_get_unit_at(workarea, 0, half_w, SplitAxis::Columns),
            0,
            half_h,
            SplitAxis::Rows,
        )),
        TileAction::TopRight | TileAction::TopRightIgnoreTa => Some(rect_get_unit_at(
            rect_get_unit_at(workarea, 1, half_w, SplitAxis::Columns),
            0,
            half_h,
            SplitAxis::Rows,
        )),
        TileAction::BottomLeft | TileAction::BottomLeftIgnoreTa => Some(rect_get_unit_at(
            rect_get_unit_at(workarea, 0, half_w, SplitAxis::Columns),
            1,
            half_h,
            SplitAxis::Rows,
        )),
        TileAction::BottomRight | TileAction::BottomRightIgnoreTa => Some(rect_get_unit_at(
            rect_get_unit_at(workarea, 1, half_w, SplitAxis::Columns),
            1,
            half_h,
            SplitAxis::Rows,
        )),
        _ => None,
    }
}

/// Adaptive tile rect matching existing resized tiles on the monitor (`tilingWindowManager.js:921-1012`).
pub fn adaptive_tile_rect(
    action: TileAction,
    workarea: RectI32,
    occupied: &[RectI32],
    settings: &TilingSettings,
) -> Option<RectI32> {
    let default_rect = default_tile_rect(action, workarea)?;
    if action == TileAction::Maximize || action.ignores_ta() || settings.disable_tile_groups || occupied.is_empty() {
        return Some(default_rect);
    }

    let mut screen_rects: Vec<RectI32> = occupied.to_vec();
    screen_rects.extend(rect_minus_rects(workarea, occupied));

    let half_w = (workarea.width / 2).max(1);
    let half_h = (workarea.height / 2).max(1);
    let left_w = screen_rects
        .iter()
        .find(|r| r.x == workarea.x && r.width != workarea.width)
        .map(|r| r.width)
        .unwrap_or_else(|| rect_get_unit_at(workarea, 0, half_w, SplitAxis::Columns).width);
    let right_w = screen_rects
        .iter()
        .find(|r| r.x2() == workarea.x2() && r.width != workarea.width)
        .map(|r| r.width)
        .unwrap_or_else(|| rect_get_unit_at(workarea, 1, half_w, SplitAxis::Columns).width);
    let top_h = screen_rects
        .iter()
        .find(|r| r.y == workarea.y && r.height != workarea.height)
        .map(|r| r.height)
        .unwrap_or_else(|| rect_get_unit_at(workarea, 0, half_h, SplitAxis::Rows).height);
    let bottom_h = screen_rects
        .iter()
        .find(|r| r.y2() == workarea.y2() && r.height != workarea.height)
        .map(|r| r.height)
        .unwrap_or_else(|| rect_get_unit_at(workarea, 1, half_h, SplitAxis::Rows).height);

    let candidate = match action {
        TileAction::LeftHalf => RectI32::new(workarea.x, workarea.y, left_w, workarea.height),
        TileAction::RightHalf => RectI32::new(workarea.x2() - right_w, workarea.y, right_w, workarea.height),
        TileAction::TopHalf => RectI32::new(workarea.x, workarea.y, workarea.width, top_h),
        TileAction::BottomHalf => RectI32::new(workarea.x, workarea.y2() - bottom_h, workarea.width, bottom_h),
        TileAction::TopLeft => RectI32::new(workarea.x, workarea.y, left_w, top_h),
        TileAction::TopRight => RectI32::new(workarea.x2() - right_w, workarea.y, right_w, top_h),
        TileAction::BottomLeft => RectI32::new(workarea.x, workarea.y2() - bottom_h, left_w, bottom_h),
        TileAction::BottomRight => RectI32::new(workarea.x2() - right_w, workarea.y2() - bottom_h, right_w, bottom_h),
        _ => return Some(default_rect),
    };

    let too_small = candidate.width < default_rect.width / 2 || candidate.height < default_rect.height / 2;
    let overlaps = occupied.iter().any(|&r| r.overlap(candidate));
    if overlaps || too_small {
        Some(default_rect)
    } else {
        Some(candidate)
    }
}

/// Classifies a logical tile rectangle into a coarse `TiledState` for snapshots/UI.
pub fn classify_tiled_state(logical: RectI32, workarea: RectI32) -> TiledState {
    if equal_approx(logical.x, workarea.x, 2)
        && equal_approx(logical.y, workarea.y, 2)
        && equal_approx(logical.x2(), workarea.x2(), 2)
        && equal_approx(logical.y2(), workarea.y2(), 2)
    {
        return TiledState::Maximized;
    }
    let at_l = equal_approx(logical.x, workarea.x, 2);
    let at_r = equal_approx(logical.x2(), workarea.x2(), 2);
    let at_t = equal_approx(logical.y, workarea.y, 2);
    let at_b = equal_approx(logical.y2(), workarea.y2(), 2);

    match (at_l, at_r, at_t, at_b) {
        (true, false, true, true) => TiledState::LeftHalf,
        (false, true, true, true) => TiledState::RightHalf,
        (true, true, true, false) => TiledState::TopHalf,
        (true, true, false, true) => TiledState::BottomHalf,
        (true, false, true, false) => TiledState::TopLeft,
        (false, true, true, false) => TiledState::TopRight,
        (true, false, false, true) => TiledState::BottomLeft,
        (false, true, false, true) => TiledState::BottomRight,
        _ => TiledState::Custom,
    }
}

/// Resolves Windows-style / Tiling-State dynamic keybinding transitions (`keybindingHandler.js:337-541`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicTileDecision {
    ToggleAction(TileAction),
    TileActionNoAnim(TileAction),
    Untile,
    Minimize,
}

pub fn resolve_dynamic_tiling_state(
    is_tiled: bool,
    is_maximized: bool,
    current_tiled_rect: Option<RectI32>,
    workarea: RectI32,
    action: TileAction,
    windows_style: bool,
) -> DynamicTileDecision {
    if is_maximized {
        return match action {
            TileAction::Maximize | TileAction::TopHalf => DynamicTileDecision::TileActionNoAnim(TileAction::TopHalf),
            TileAction::BottomHalf => DynamicTileDecision::Untile,
            other => DynamicTileDecision::ToggleAction(other),
        };
    }
    if !is_tiled {
        if action == TileAction::BottomHalf && windows_style {
            return DynamicTileDecision::Minimize;
        }
        return DynamicTileDecision::ToggleAction(action);
    }

    let Some(r) = current_tiled_rect else {
        return DynamicTileDecision::ToggleAction(action);
    };
    let state = classify_tiled_state(r, workarea);
    match state {
        TiledState::LeftHalf => match action {
            TileAction::TopHalf | TileAction::Maximize => DynamicTileDecision::ToggleAction(TileAction::TopLeft),
            TileAction::BottomHalf => DynamicTileDecision::ToggleAction(TileAction::BottomLeft),
            TileAction::RightHalf => DynamicTileDecision::Untile,
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::RightHalf => match action {
            TileAction::TopHalf | TileAction::Maximize => DynamicTileDecision::ToggleAction(TileAction::TopRight),
            TileAction::BottomHalf => DynamicTileDecision::ToggleAction(TileAction::BottomRight),
            TileAction::LeftHalf => DynamicTileDecision::Untile,
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::TopHalf => match action {
            TileAction::TopHalf => DynamicTileDecision::ToggleAction(TileAction::Maximize),
            TileAction::LeftHalf => DynamicTileDecision::ToggleAction(TileAction::TopLeft),
            TileAction::RightHalf => DynamicTileDecision::ToggleAction(TileAction::TopRight),
            TileAction::BottomHalf => DynamicTileDecision::Untile,
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::BottomHalf => match action {
            TileAction::LeftHalf => DynamicTileDecision::ToggleAction(TileAction::BottomLeft),
            TileAction::RightHalf => DynamicTileDecision::ToggleAction(TileAction::BottomRight),
            TileAction::TopHalf | TileAction::Maximize => DynamicTileDecision::Untile,
            TileAction::BottomHalf if windows_style => DynamicTileDecision::Minimize,
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::TopLeft => match action {
            TileAction::RightHalf => DynamicTileDecision::ToggleAction(TileAction::TopHalf),
            TileAction::BottomHalf => DynamicTileDecision::ToggleAction(TileAction::LeftHalf),
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::TopRight => match action {
            TileAction::LeftHalf => DynamicTileDecision::ToggleAction(TileAction::TopHalf),
            TileAction::BottomHalf => DynamicTileDecision::ToggleAction(TileAction::RightHalf),
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::BottomLeft => match action {
            TileAction::TopHalf | TileAction::Maximize => DynamicTileDecision::ToggleAction(TileAction::LeftHalf),
            TileAction::RightHalf => DynamicTileDecision::ToggleAction(TileAction::BottomHalf),
            TileAction::BottomHalf if windows_style => DynamicTileDecision::Minimize,
            other => DynamicTileDecision::ToggleAction(other),
        },
        TiledState::BottomRight => match action {
            TileAction::TopHalf | TileAction::Maximize => DynamicTileDecision::ToggleAction(TileAction::RightHalf),
            TileAction::LeftHalf => DynamicTileDecision::ToggleAction(TileAction::BottomHalf),
            TileAction::BottomHalf if windows_style => DynamicTileDecision::Minimize,
            other => DynamicTileDecision::ToggleAction(other),
        },
        _ => DynamicTileDecision::ToggleAction(action),
    }
}

/// Computes the exact gapped rectangle inside `workarea` for a coarse `TiledState` with uniform `gap`.
/// Kept public for backward compatibility with `main.rs --self-check` and tests.
pub fn compute_tiled_rect(workarea: RectI32, state: TiledState, gap: i32) -> RectI32 {
    let mut settings = TilingSettings::default();
    let g = gap.max(0);
    settings.window_gap = g;
    settings.single_screen_gap = g;
    settings.screen_top_gap = g;
    settings.screen_left_gap = g;
    settings.screen_right_gap = g;
    settings.screen_bottom_gap = g;
    settings.maximize_with_gap = true;

    match state {
        TiledState::None | TiledState::Fullscreen | TiledState::Custom => workarea,
        _ => {
            let logical = default_tile_rect(TileAction::from_tiled_state(state), workarea)
                .unwrap_or(workarea);
            rect_add_gaps(logical, workarea, &settings)
        }
    }
}

/// Detects snap targets when dragging a window to the edge/corner of a monitor's workarea.
pub fn compute_snap_target(px: i32, py: i32, workarea: RectI32) -> Option<EdgeSnapTarget> {
    if !workarea.contains(px, py) {
        return None;
    }
    const EDGE: i32 = 24;
    const CORNER: i32 = 96;
    let near_left = px - workarea.x < EDGE;
    let near_right = (workarea.x + workarea.width) - px <= EDGE;
    let near_top = py - workarea.y < EDGE;
    let near_bottom = (workarea.y + workarea.height) - py <= EDGE;
    let in_top = py - workarea.y < CORNER;
    let in_bottom = (workarea.y + workarea.height) - py <= CORNER;

    if near_left {
        if in_top {
            Some(EdgeSnapTarget::TopLeft)
        } else if in_bottom {
            Some(EdgeSnapTarget::BottomLeft)
        } else {
            Some(EdgeSnapTarget::LeftHalf)
        }
    } else if near_right {
        if in_top {
            Some(EdgeSnapTarget::TopRight)
        } else if in_bottom {
            Some(EdgeSnapTarget::BottomRight)
        } else {
            Some(EdgeSnapTarget::RightHalf)
        }
    } else if near_top {
        Some(EdgeSnapTarget::Maximize)
    } else if near_bottom {
        Some(EdgeSnapTarget::BottomHalf)
    } else {
        None
    }
}

// ============================================================================
// Forced Tiling Window Mode Layout Engine
// ============================================================================

/// Returns `true` when `rects` form a non-empty, pairwise non-overlapping full cover of `workarea`.
pub fn is_valid_full_partition(workarea: RectI32, rects: &[RectI32]) -> bool {
    if workarea.is_empty() || rects.is_empty() {
        return false;
    }
    let mut sum_area: i64 = 0;
    for (i, &r) in rects.iter().enumerate() {
        if r.is_empty() || !workarea.contains_rect(r) {
            return false;
        }
        for &other in &rects[i + 1..] {
            if r.overlap(other) {
                return false;
            }
        }
        sum_area += r.area();
    }
    sum_area == workarea.area()
}

/// Computes an exact non-overlapping Tile Assistant partition of `workarea` for `count` windows.
///
/// - `1` → `[workarea]` (maximized inside workarea, never fullscreen)
/// - `2` → left/right halves (or top/bottom on portrait)
/// - `3` → `left_two_right` (or `top_two_bottom` on portrait)
/// - `4` → quarters
/// - `N >= 5` → iterative binary split of the largest tile along its longer axis
pub fn compute_tiling_mode_partition(workarea: RectI32, count: usize) -> Vec<RectI32> {
    if count == 0 || workarea.is_empty() {
        return Vec::new();
    }
    if count == 1 {
        return vec![workarea];
    }

    let landscape = workarea.width >= workarea.height;
    if count == 2 {
        return if landscape {
            vec![
                default_tile_rect(TileAction::LeftHalf, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::RightHalf, workarea).unwrap_or(workarea),
            ]
        } else {
            vec![
                default_tile_rect(TileAction::TopHalf, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::BottomHalf, workarea).unwrap_or(workarea),
            ]
        };
    }

    if count == 3 {
        return if landscape {
            vec![
                default_tile_rect(TileAction::LeftHalf, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::TopRight, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::BottomRight, workarea).unwrap_or(workarea),
            ]
        } else {
            vec![
                default_tile_rect(TileAction::TopHalf, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::BottomLeft, workarea).unwrap_or(workarea),
                default_tile_rect(TileAction::BottomRight, workarea).unwrap_or(workarea),
            ]
        };
    }

    let mut rects = vec![
        default_tile_rect(TileAction::TopLeft, workarea).unwrap_or(workarea),
        default_tile_rect(TileAction::BottomLeft, workarea).unwrap_or(workarea),
        default_tile_rect(TileAction::TopRight, workarea).unwrap_or(workarea),
        default_tile_rect(TileAction::BottomRight, workarea).unwrap_or(workarea),
    ];

    while rects.len() < count {
        // Pick the largest tile, breaking ties toward the rightmost/bottommost slot.
        let mut best_idx = 0usize;
        for (i, r) in rects.iter().enumerate().skip(1) {
            let best = rects[best_idx];
            if r.area() > best.area()
                || (r.area() == best.area() && (r.x, r.y) >= (best.x, best.y))
            {
                best_idx = i;
            }
        }
        let target = rects[best_idx];
        let (a, b) = split_rect_in_half(target);
        rects[best_idx] = a;
        rects.push(b);
    }

    rects
}

fn split_rect_in_half(rect: RectI32) -> (RectI32, RectI32) {
    let split_cols = (rect.width as f64) >= (rect.height as f64) * 1.15;
    let (unit, axis) = if split_cols {
        ((rect.width / 2).max(1), SplitAxis::Columns)
    } else {
        ((rect.height / 2).max(1), SplitAxis::Rows)
    };
    (
        rect_get_unit_at(rect, 0, unit, axis),
        rect_get_unit_at(rect, 1, unit, axis),
    )
}

/// Computes non-overlapping tile assignments when inserting a new window into `existing`.
/// Returns `(updates_for_existing_windows, rect_for_new_window)`.
pub fn compute_tiling_mode_insert(
    workarea: RectI32,
    existing: &[TiledWindowInfo],
    preferred_split_id: Option<u64>,
) -> (Vec<(u64, RectI32)>, RectI32) {
    if existing.is_empty() {
        return (Vec::new(), workarea);
    }
    if existing.len() == 1 {
        let slots = compute_tiling_mode_partition(workarea, 2);
        return (vec![(existing[0].id, slots[0])], slots[1]);
    }

    let occupied: Vec<RectI32> = existing.iter().map(|w| w.tiled_rect).collect();
    if let Some(free) = get_free_screen(&occupied, workarea) {
        return (Vec::new(), free);
    }

    if is_valid_full_partition(workarea, &occupied) {
        let max_area = existing.iter().map(|w| w.tiled_rect.area()).max().unwrap_or(0);
        let split_idx = preferred_split_id
            .and_then(|pid| {
                existing
                    .iter()
                    .position(|w| w.id == pid && w.tiled_rect.area() == max_area)
            })
            .or_else(|| existing.iter().rposition(|w| w.tiled_rect.area() == max_area))
            .unwrap_or(existing.len() - 1);
        let victim = existing[split_idx];
        let (first, second) = split_rect_in_half(victim.tiled_rect);
        return (vec![(victim.id, first)], second);
    }

    let slots = compute_tiling_mode_partition(workarea, existing.len() + 1);
    let mut updates = Vec::with_capacity(existing.len());
    for (w, &slot) in existing.iter().zip(slots.iter()) {
        updates.push((w.id, slot));
    }
    (updates, slots[existing.len()])
}

/// Reclaims vacated space after a window leaves a `(workspace, monitor)` in Tiling Window Mode.
/// When only 1 window remains, it returns to full workarea maximization.
pub fn compute_tiling_mode_reclaim(
    workarea: RectI32,
    remaining: &[TiledWindowInfo],
    freed_rect: Option<RectI32>,
) -> Vec<(u64, RectI32)> {
    if remaining.is_empty() {
        return Vec::new();
    }
    if remaining.len() == 1 {
        return vec![(remaining[0].id, workarea)];
    }

    if let Some(freed) = freed_rect {
        if !freed.is_empty() && workarea.contains_rect(freed) {
            let rem_non_overlapping = remaining.iter().enumerate().all(|(i, a)| {
                !a.tiled_rect.is_empty()
                    && workarea.contains_rect(a.tiled_rect)
                    && remaining[i + 1..].iter().all(|b| !a.tiled_rect.overlap(b.tiled_rect))
            });
            if rem_non_overlapping {
                if let Some(merged) = try_merge_freed_rect(workarea, remaining, freed) {
                    return merged;
                }
            }
        }
    }

    let mut sorted = remaining.to_vec();
    sorted.sort_by_key(|w| (w.tiled_rect.x, w.tiled_rect.y, w.id));
    let slots = compute_tiling_mode_partition(workarea, sorted.len());
    sorted
        .into_iter()
        .zip(slots)
        .map(|(w, rect)| (w.id, rect))
        .collect()
}

fn try_merge_freed_rect(
    workarea: RectI32,
    remaining: &[TiledWindowInfo],
    freed: RectI32,
) -> Option<Vec<(u64, RectI32)>> {
    const TOL: i32 = 4;

    let covers_span = |mut spans: Vec<(i32, i32)>, start: i32, end: i32| -> bool {
        if spans.is_empty() {
            return false;
        }
        spans.sort_unstable_by_key(|&(s, _)| s);
        if (spans[0].0 - start).abs() > TOL {
            return false;
        }
        let mut cur_end = spans[0].1;
        for (s, e) in spans.into_iter().skip(1) {
            if (s - cur_end).abs() > TOL && s > cur_end {
                return false;
            }
            cur_end = cur_end.max(e);
        }
        (cur_end - end).abs() <= TOL
    };

    let mut best: Option<(usize, Vec<(u64, RectI32)>)> = None;

    for side in [Direction::West, Direction::East, Direction::North, Direction::South] {
        let mut candidates: Vec<(usize, RectI32)> = Vec::new();
        let mut spans: Vec<(i32, i32)> = Vec::new();

        for (idx, w) in remaining.iter().enumerate() {
            let r = w.tiled_rect;
            let matches = match side {
                Direction::West => {
                    equal_approx(r.x2(), freed.x, TOL)
                        && r.y >= freed.y - TOL
                        && r.y2() <= freed.y2() + TOL
                }
                Direction::East => {
                    equal_approx(r.x, freed.x2(), TOL)
                        && r.y >= freed.y - TOL
                        && r.y2() <= freed.y2() + TOL
                }
                Direction::North => {
                    equal_approx(r.y2(), freed.y, TOL)
                        && r.x >= freed.x - TOL
                        && r.x2() <= freed.x2() + TOL
                }
                Direction::South => {
                    equal_approx(r.y, freed.y2(), TOL)
                        && r.x >= freed.x - TOL
                        && r.x2() <= freed.x2() + TOL
                }
            };
            if matches {
                let mut expanded = r;
                match side {
                    Direction::West => {
                        expanded.width = (freed.x2() - expanded.x).max(1);
                    }
                    Direction::East => {
                        let old_x2 = expanded.x2();
                        expanded.x = freed.x;
                        expanded.width = (old_x2 - expanded.x).max(1);
                    }
                    Direction::North => {
                        expanded.height = (freed.y2() - expanded.y).max(1);
                    }
                    Direction::South => {
                        let old_y2 = expanded.y2();
                        expanded.y = freed.y;
                        expanded.height = (old_y2 - expanded.y).max(1);
                    }
                }
                rect_try_align_with(&mut expanded, workarea, 2);
                candidates.push((idx, expanded));
                match side {
                    Direction::West | Direction::East => spans.push((r.y, r.y2())),
                    Direction::North | Direction::South => spans.push((r.x, r.x2())),
                }
            }
        }

        let covered = match side {
            Direction::West | Direction::East => covers_span(spans, freed.y, freed.y2()),
            Direction::North | Direction::South => covers_span(spans, freed.x, freed.x2()),
        };
        if !covered {
            continue;
        }

        let mut proposal: Vec<(u64, RectI32)> =
            remaining.iter().map(|w| (w.id, w.tiled_rect)).collect();
        for &(idx, expanded) in &candidates {
            proposal[idx].1 = expanded;
        }
        let rects: Vec<RectI32> = proposal.iter().map(|&(_, r)| r).collect();
        if is_valid_full_partition(workarea, &rects) {
            let score = candidates.len();
            if best.as_ref().is_none_or(|(b, _)| score < *b) {
                best = Some((score, proposal));
            }
        }
    }

    best.map(|(_, proposal)| proposal)
}

/// Assigns `target_id` to `chosen_zone_idx` within `SNAP_LAYOUTS[layout_idx]` and packs all
/// `other_ids` into the remaining space with zero overlap and full workarea coverage.
pub fn compute_snap_layout_assignments(
    workarea: RectI32,
    layout_idx: usize,
    chosen_zone_idx: usize,
    target_id: u64,
    other_ids: &[u64],
) -> Vec<(u64, RectI32)> {
    if other_ids.is_empty() {
        return vec![(target_id, workarea)];
    }

    let layout = &SNAP_LAYOUTS[layout_idx % SNAP_LAYOUTS.len()];
    let z_idx = chosen_zone_idx % layout.zones.len();
    let zones: Vec<RectI32> = layout
        .zones
        .iter()
        .map(|&z| snap_zone_to_rect(workarea, z))
        .collect();

    let mut assigned: Vec<(u64, RectI32)> = vec![(target_id, zones[z_idx])];
    let mut unused_zones: Vec<RectI32> = zones
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != z_idx)
        .map(|(_, &r)| r)
        .collect();

    let mut remaining_others = other_ids.iter().copied();
    while !unused_zones.is_empty() {
        if let Some(oid) = remaining_others.next() {
            let z = unused_zones.remove(0);
            assigned.push((oid, z));
        } else {
            break;
        }
    }

    // Absorb any leftover empty zones into neighboring assigned windows (never leaving dead gaps).
    for unused in unused_zones {
        let info: Vec<TiledWindowInfo> = assigned
            .iter()
            .map(|&(id, rect)| TiledWindowInfo { id, tiled_rect: rect })
            .collect();
        assigned = compute_tiling_mode_reclaim(workarea, &info, Some(unused));
    }

    // If there are more windows than template zones, recursively split the largest non-target tile.
    for oid in remaining_others {
        let max_other_area = assigned
            .iter()
            .filter(|&&(id, _)| id != target_id)
            .map(|&(_, r)| r.area())
            .max();
        let split_pos = if let Some(ma) = max_other_area {
            assigned
                .iter()
                .position(|&(id, r)| id != target_id && r.area() == ma)
                .unwrap_or(0)
        } else {
            0
        };
        let (sid, srect) = assigned[split_pos];
        let (a, b) = split_rect_in_half(srect);
        assigned[split_pos] = (sid, a);
        assigned.push((oid, b));
    }

    assigned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_with_8px_gaps_respecting_workarea() {
        let wa = RectI32::new(1920, 28, 1920, 972);
        let left = compute_tiled_rect(wa, TiledState::LeftHalf, 8);
        let right = compute_tiled_rect(wa, TiledState::RightHalf, 8);
        let max = compute_tiled_rect(wa, TiledState::Maximized, 8);

        assert_eq!(left.x, 1928);
        assert_eq!(left.y, 36);
        assert_eq!(right.x - (left.x + left.width), 8);
        assert_eq!(right.x + right.width, 1920 + 1920 - 8);
        assert_eq!(max, RectI32::new(1928, 36, 1904, 956));
    }

    #[test]
    fn detects_edge_and_corner_snap_targets() {
        let wa = RectI32::new(0, 28, 1920, 1052);
        assert_eq!(compute_snap_target(5, 500, wa), Some(EdgeSnapTarget::LeftHalf));
        assert_eq!(compute_snap_target(1915, 500, wa), Some(EdgeSnapTarget::RightHalf));
        assert_eq!(compute_snap_target(960, 32, wa), Some(EdgeSnapTarget::Maximize));
        assert_eq!(compute_snap_target(960, 1070, wa), Some(EdgeSnapTarget::BottomHalf));
        assert_eq!(compute_snap_target(5, 40, wa), Some(EdgeSnapTarget::TopLeft));
        assert_eq!(compute_snap_target(960, 500, wa), None);
    }

    #[test]
    fn free_screen_detection_handles_unambiguous_and_fragmented() {
        let wa = RectI32::new(1920, 28, 1920, 972);
        let left = default_tile_rect(TileAction::LeftHalf, wa).unwrap();
        let right = default_tile_rect(TileAction::RightHalf, wa).unwrap();
        // Left half occupied -> unambiguous right half free!
        assert_eq!(get_free_screen(&[left], wa), Some(right));

        // Left half + Top-Right quarter -> unambiguous Bottom-Right quarter free!
        let tr = default_tile_rect(TileAction::TopRight, wa).unwrap();
        let br = default_tile_rect(TileAction::BottomRight, wa).unwrap();
        assert_eq!(get_free_screen(&[left, tr], wa), Some(br));

        // Diagonally opposing quarters (TopLeft + BottomRight) -> fragmented -> None!
        let tl = default_tile_rect(TileAction::TopLeft, wa).unwrap();
        assert_eq!(get_free_screen(&[tl, br], wa), None);

        // Full screen occupied -> None!
        assert_eq!(get_free_screen(&[left, right], wa), None);
    }

    #[test]
    fn adaptive_tiling_matches_resized_partner_width() {
        let wa = RectI32::new(0, 28, 1920, 1052);
        let wide_left = RectI32::new(0, 28, 1280, 1052);
        let settings = TilingSettings::default();
        let right = adaptive_tile_rect(TileAction::RightHalf, wa, &[wide_left], &settings).unwrap();
        assert_eq!(right, RectI32::new(1280, 28, 640, 1052));
    }

    #[test]
    fn complementing_resize_updates_partner_with_clamping() {
        let wa = RectI32::new(0, 28, 1920, 1052);
        let left = RectI32::new(0, 28, 960, 1052);
        let right = RectI32::new(960, 28, 960, 1052);
        let group = vec![
            TiledWindowInfo { id: 1, tiled_rect: left },
            TiledWindowInfo { id: 2, tiled_rect: right },
        ];
        let session = ResizeGroupSession::start(
            "DP-2".into(),
            wa,
            1,
            left,
            &group,
            false,
            true,
            false,
            false,
            false,
        );
        assert_eq!(session.partners.len(), 1);
        assert!(session.partners[0].side.opposing_h);

        let (new_left, partners) = session.compute_step(200, 0);
        assert_eq!(new_left, RectI32::new(0, 28, 1160, 1052));
        assert_eq!(partners[0], (2, RectI32::new(1160, 28, 760, 1052)));

        // Extreme drag respects MIN_RESIZE_WIDTH on opposing partner.
        let (clamped_left, clamped_partners) = session.compute_step(2000, 0);
        assert_eq!(clamped_partners[0].1.width, MIN_RESIZE_WIDTH);
        assert_eq!(clamped_left.width + clamped_partners[0].1.width, wa.width);
    }

    #[test]
    fn top_edge_hold_timer_toggles_maximize_to_top_half() {
        let wa = RectI32::new(1920, 28, 1920, 972);
        let mon_geo = RectI32::new(1920, 0, 1920, 1080);
        let mut mgr = TilingManager::from_settings(TilingSettings::default());
        let t0 = Instant::now();
        mgr.begin_drag(1, "DP-2".into(), wa, (2500, 32));
        mgr.update_drag(
            2500,
            32,
            "DP-2",
            mon_geo,
            wa,
            RectI32::new(2200, 32, 800, 600),
            &[],
            DragModifiers::default(),
            t0,
        );
        assert_eq!(mgr.drag.as_ref().unwrap().preview_logical_rect, Some(wa));

        let (changed, _) = mgr.tick_drag_timers(t0 + Duration::from_millis(650), mon_geo, wa, &[]);
        assert!(changed);
        let expected_top = default_tile_rect(TileAction::TopHalf, wa).unwrap();
        assert_eq!(mgr.drag.as_ref().unwrap().preview_logical_rect, Some(expected_top));
    }

    #[test]
    fn popup_shift_alt_splits_free_rect() {
        let wa = RectI32::new(0, 28, 1920, 1052);
        let right = default_tile_rect(TileAction::RightHalf, wa).unwrap();
        let mut popup = TilingPopupState {
            monitor_name: "DP-2".into(),
            workarea: wa,
            free_rect: right,
            candidates: vec![],
            selected_index: 0,
            allow_consecutive: true,
            shift_held: false,
            alt_held: false,
        };
        assert_eq!(popup.effective_target_rect(), right);
        popup.shift_held = true;
        assert_eq!(popup.effective_target_rect(), default_tile_rect(TileAction::TopRight, wa).unwrap());
        popup.shift_held = false;
        popup.alt_held = true;
        assert_eq!(popup.effective_target_rect(), default_tile_rect(TileAction::BottomRight, wa).unwrap());
    }

    #[test]
    fn ratios_refit_cleanly_when_workarea_shrinks_for_dock() {
        let old_wa = RectI32::new(1920, 28, 1920, 1052);
        let new_wa = RectI32::new(1920, 28, 1920, 972);
        let left = default_tile_rect(TileAction::LeftHalf, old_wa).unwrap();
        let ratios = TileRatios::from_rect(left, old_wa).unwrap();
        let refitted = ratios.to_rect(new_wa);
        assert_eq!(refitted, default_tile_rect(TileAction::LeftHalf, new_wa).unwrap());
    }

    #[test]
    fn dynamic_tiling_state_windows_steps_quarters() {
        let wa = RectI32::new(0, 28, 1920, 1052);
        let left = default_tile_rect(TileAction::LeftHalf, wa).unwrap();
        assert_eq!(
            resolve_dynamic_tiling_state(true, false, Some(left), wa, TileAction::Maximize, true),
            DynamicTileDecision::ToggleAction(TileAction::TopLeft)
        );
        assert_eq!(
            resolve_dynamic_tiling_state(false, false, None, wa, TileAction::BottomHalf, true),
            DynamicTileDecision::Minimize
        );
    }

    #[test]
    fn snap_layout_bar_zones_stay_inside_container() {
        let wa = RectI32::new(1920, 28, 1920, 972);
        let bar = compute_snap_layout_bar_geometry(wa, false);
        assert!(!bar.zone_rects.is_empty());
        for (_, _, zr) in &bar.zone_rects {
            assert!(bar.container.contains_rect(*zr));
        }
    }

    #[test]
    fn tiling_mode_partition_covers_workarea_without_overlap() {
        let landscape = RectI32::new(0, 32, 1920, 972);
        let portrait = RectI32::new(0, 32, 1080, 1800);

        for count in 1..=6 {
            let ls = compute_tiling_mode_partition(landscape, count);
            assert_eq!(ls.len(), count);
            assert!(is_valid_full_partition(landscape, &ls), "landscape count={count} invalid: {ls:?}");

            let pt = compute_tiling_mode_partition(portrait, count);
            assert_eq!(pt.len(), count);
            assert!(is_valid_full_partition(portrait, &pt), "portrait count={count} invalid: {pt:?}");
        }

        // Single window is maximized inside workarea.
        assert_eq!(compute_tiling_mode_partition(landscape, 1), vec![landscape]);

        // Two windows split horizontally on landscape and vertically on portrait.
        let ls2 = compute_tiling_mode_partition(landscape, 2);
        assert_eq!(ls2[0].height, landscape.height);
        let pt2 = compute_tiling_mode_partition(portrait, 2);
        assert_eq!(pt2[0].width, portrait.width);
    }

    #[test]
    fn tiling_mode_insert_and_reclaim_preserve_full_partition() {
        let wa = RectI32::new(1920, 32, 1920, 972);

        // 0 -> 1: Maximized
        let (u1, r1) = compute_tiling_mode_insert(wa, &[], None);
        assert!(u1.is_empty());
        assert_eq!(r1, wa);
        let mut live = vec![TiledWindowInfo { id: 1, tiled_rect: r1 }];

        // 1 -> 2, 2 -> 3, 3 -> 4, 4 -> 5
        for next_id in 2..=5 {
            let (updates, new_rect) = compute_tiling_mode_insert(wa, &live, Some(next_id - 1));
            for (uid, urect) in updates {
                live.iter_mut().find(|w| w.id == uid).unwrap().tiled_rect = urect;
            }
            live.push(TiledWindowInfo { id: next_id, tiled_rect: new_rect });
            let rects: Vec<RectI32> = live.iter().map(|w| w.tiled_rect).collect();
            assert!(is_valid_full_partition(wa, &rects), "after insert {next_id}: {rects:?}");
        }

        // Reclaiming windows one by one keeps valid full partition and maximizes the last survivor.
        while live.len() > 1 {
            let removed = live.pop().unwrap();
            let updates = compute_tiling_mode_reclaim(wa, &live, Some(removed.tiled_rect));
            for (uid, urect) in updates {
                live.iter_mut().find(|w| w.id == uid).unwrap().tiled_rect = urect;
            }
            let rects: Vec<RectI32> = live.iter().map(|w| w.tiled_rect).collect();
            assert!(is_valid_full_partition(wa, &rects), "after remove {}: {rects:?}", removed.id);
        }
        assert_eq!(live[0].tiled_rect, wa);
    }

    #[test]
    fn reclaim_merges_sibling_cleanly() {
        let wa = RectI32::new(0, 32, 1920, 1000);
        let left = default_tile_rect(TileAction::LeftHalf, wa).unwrap();
        let tr = default_tile_rect(TileAction::TopRight, wa).unwrap();
        let br = default_tile_rect(TileAction::BottomRight, wa).unwrap();
        let remaining = vec![
            TiledWindowInfo { id: 1, tiled_rect: left },
            TiledWindowInfo { id: 2, tiled_rect: tr },
        ];
        let merged = compute_tiling_mode_reclaim(wa, &remaining, Some(br));
        let right = default_tile_rect(TileAction::RightHalf, wa).unwrap();
        assert_eq!(merged, vec![(1, left), (2, right)]);
    }

    #[test]
    fn snap_layout_assignments_handle_fewer_and_more_windows() {
        let wa = RectI32::new(0, 32, 1920, 1000);
        // Single window always maximizes.
        assert_eq!(compute_snap_layout_assignments(wa, 3, 0, 10, &[]), vec![(10, wa)]);

        // 2 windows in a 3-zone layout (left_two_right) absorbs the unused zone cleanly.
        let a2 = compute_snap_layout_assignments(wa, 3, 0, 10, &[20]);
        let r2: Vec<RectI32> = a2.iter().map(|&(_, r)| r).collect();
        assert_eq!(a2.len(), 2);
        assert!(is_valid_full_partition(wa, &r2), "2 in 3-zone: {a2:?}");

        // 5 windows in a 3-zone layout splits non-target zones with zero overlap.
        let a5 = compute_snap_layout_assignments(wa, 3, 0, 10, &[20, 30, 40, 50]);
        let r5: Vec<RectI32> = a5.iter().map(|&(_, r)| r).collect();
        assert_eq!(a5.len(), 5);
        assert!(is_valid_full_partition(wa, &r5), "5 in 3-zone: {a5:?}");
        assert_eq!(a5[0].0, 10);
        assert_eq!(a5[0].1, default_tile_rect(TileAction::LeftHalf, wa).unwrap());
    }

    #[test]
    fn tiling_mode_drag_over_partner_sets_swap_preview() {
        let wa = RectI32::new(0, 32, 1920, 1000);
        let mon_geo = RectI32::new(0, 0, 1920, 1080);
        let left = default_tile_rect(TileAction::LeftHalf, wa).unwrap();
        let right = default_tile_rect(TileAction::RightHalf, wa).unwrap();
        let mut settings = TilingSettings::default();
        settings.tiling_window_mode = true;
        let mut mgr = TilingManager::from_settings(settings);
        mgr.begin_drag_with_origin(1, "DP-2".into(), wa, (400, 500), Some(left), "DP-2".into());
        let group = vec![
            TiledWindowInfo { id: 1, tiled_rect: left },
            TiledWindowInfo { id: 2, tiled_rect: right },
        ];
        let changed = mgr.update_drag(
            1400,
            500,
            "DP-2",
            mon_geo,
            wa,
            left,
            &group,
            DragModifiers::default(),
            Instant::now(),
        );
        assert!(changed);
        let d = mgr.drag.as_ref().unwrap();
        assert_eq!(d.swap_target_id, Some(2));
        assert_eq!(d.preview_logical_rect, Some(right));
        assert_eq!(d.partner_visual_rects.len(), 1);
    }
}
