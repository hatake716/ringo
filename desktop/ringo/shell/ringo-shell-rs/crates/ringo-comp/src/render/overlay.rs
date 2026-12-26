//! Compositor-native overlays rasterized on demand with `tiny-skia` + `cosmic-text`:
//! - Mission Control Overview (Spaces strip + spread windows)
//! - App Grid (`Super+A`, top page indicators matching `03-app-grid-page-indicators-top.patch`)
//! - Window Switcher (`Super+Tab` / `Alt+Tab`)
//! - Tile Assistant Overlays (multi-monitor local coordinate aware):
//!   - Liquid Glass Tile Preview + Ctrl Adaptive partner split previews
//!   - Windows 11 Snap Assist (Tiling Popup) centered in free space with Shift/Alt half-split
//!   - Windows 11 Snap Layouts Picker (top-center drag bar & `Super+Z` modal)
//!   - Optional Focus Hint outline (`focus-hint` != 0)
//! - Lock Screen (`Super+L` / `ext-session-lock-v1`) with async PAM authentication thread
//!
//! Textures are cached per output only when state changes and freed immediately when overlays close.

use chrono::{Datelike, Weekday};
use cosmic_text::{Attrs, Buffer, Color as TextColor, FontSystem, Metrics, Shaping, SwashCache};
use ringo_ipc::{AppearanceMode, OverviewMode, RectI32, WindowSnapshot, WorkspaceSnapshot};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::mpsc::{self, Receiver, Sender};
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LineCap, LinearGradient, Paint, PathBuilder,
    Pixmap, Point, Rect, SpreadMode, Stroke, Transform,
};

use crate::wm::{
    compute_snap_layout_bar_geometry, compute_tiling_popup_geometry, TilingPopupCandidate,
    SNAP_LAYOUTS,
};

/// Shared Mission Control Spaces strip constants (single source of truth for `overlay.rs`, `scene.rs`, and `input.rs`).
pub const OVERVIEW_BAR_Y: f32 = 48.0;
pub const OVERVIEW_PILL_W: f32 = 152.0;
pub const OVERVIEW_PILL_H: f32 = 84.0;
pub const OVERVIEW_PILL_GAP: f32 = 16.0;
pub const OVERVIEW_ADD_W: f32 = 56.0;
pub const OVERVIEW_DRAG_THRESHOLD_PX: f64 = 8.0;

/// Permanent 32px left workspace bar reserved width (matches `ringo-ui::panel::LEFT_BAR_WIDTH`).
pub const OVERVIEW_LEFT_BAR_W: f32 = 32.0;

/// Left-edge vertical row strip constants for Standard Mission Control Overview.
pub const OVERVIEW_VSTRIP_X: f32 = OVERVIEW_LEFT_BAR_W + 24.0;
pub const OVERVIEW_VSTRIP_W: f32 = 132.0;
pub const OVERVIEW_VSTRIP_PILL_H: f32 = 72.0;
pub const OVERVIEW_VSTRIP_GAP: f32 = 14.0;
pub const OVERVIEW_VSTRIP_ADD_H: f32 = 42.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewStripHit {
    Space(usize),
    CloseSpace(usize),
    AddSpace,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewSpacesStripGeometry {
    pub start_x: f32,
    pub bar_y: f32,
    pub pill_w: f32,
    pub pill_h: f32,
    pub gap: f32,
    pub add_x: f32,
    pub add_w: f32,
    pub count: usize,
}

impl OverviewSpacesStripGeometry {
    pub fn pill_rect(&self, index: usize) -> (f32, f32, f32, f32) {
        let px = self.start_x + index as f32 * (self.pill_w + self.gap);
        (px, self.bar_y, self.pill_w, self.pill_h)
    }

    pub fn close_center(&self, index: usize) -> (f32, f32) {
        let (px, py, _, _) = self.pill_rect(index);
        (px + 2.0, py + 2.0)
    }

    pub fn add_rect(&self) -> (f32, f32, f32, f32) {
        (self.add_x, self.bar_y, self.add_w, self.pill_h)
    }

    pub fn hit_test_click(&self, rx: f32, ry: f32) -> Option<OverviewStripHit> {
        self.hit_test_click_with_close(rx, ry, &[])
    }

    pub fn hit_test_click_with_close(
        &self,
        rx: f32,
        ry: f32,
        col_can_close: &[bool],
    ) -> Option<OverviewStripHit> {
        for i in 0..self.count {
            if col_can_close.get(i).copied().unwrap_or(false) {
                let (cx, cy) = self.close_center(i);
                if (rx - cx).hypot(ry - cy) <= 12.0 {
                    return Some(OverviewStripHit::CloseSpace(i));
                }
            }
        }
        if ry >= self.bar_y && ry <= self.bar_y + self.pill_h {
            for i in 0..self.count {
                let (px, _, pw, _) = self.pill_rect(i);
                if rx >= px && rx <= px + pw {
                    return Some(OverviewStripHit::Space(i));
                }
            }
            if rx >= self.add_x && rx <= self.add_x + self.add_w {
                return Some(OverviewStripHit::AddSpace);
            }
        }
        None
    }

    pub fn hit_test_drop(&self, rx: f32, ry: f32) -> Option<OverviewStripHit> {
        if ry >= self.bar_y - 8.0 && ry <= self.bar_y + self.pill_h + 26.0 {
            for i in 0..self.count {
                let (px, _, pw, _) = self.pill_rect(i);
                if rx >= px - 6.0 && rx <= px + pw + 6.0 {
                    return Some(OverviewStripHit::Space(i));
                }
            }
            if rx >= self.add_x - 6.0 && rx <= self.add_x + self.add_w + 6.0 {
                return Some(OverviewStripHit::AddSpace);
            }
        }
        None
    }

    pub fn contains_scroll_area(&self, rx: f32, ry: f32) -> bool {
        let right = self.add_x + self.add_w + 16.0;
        rx >= (self.start_x - 16.0).max(OVERVIEW_LEFT_BAR_W)
            && rx <= right
            && ry >= self.bar_y - 8.0
            && ry <= self.bar_y + self.pill_h + 28.0
    }
}

pub fn compute_overview_spaces_strip(
    out_w: f32,
    workspace_count: usize,
) -> OverviewSpacesStripGeometry {
    let mut pill_w = OVERVIEW_PILL_W;
    let pill_h = OVERVIEW_PILL_H;
    let mut gap = OVERVIEW_PILL_GAP;
    let add_w = OVERVIEW_ADD_W;
    let count = workspace_count.max(1);
    let left_edge = OVERVIEW_LEFT_BAR_W;
    let usable_w = (out_w - left_edge).max(248.0);
    let max_w = (usable_w - 48.0).max(200.0);
    let mut total_w = count as f32 * pill_w + count as f32 * gap + add_w;
    if total_w > max_w {
        gap = 10.0;
        let avail = (max_w - add_w - count as f32 * gap).max(count as f32 * 72.0);
        pill_w = (avail / count as f32).clamp(72.0, OVERVIEW_PILL_W);
        total_w = count as f32 * pill_w + count as f32 * gap + add_w;
    }
    let start_x = left_edge + ((usable_w - total_w) * 0.5).max(24.0);
    let bar_y = OVERVIEW_BAR_Y;
    let add_x = start_x + count as f32 * (pill_w + gap);
    OverviewSpacesStripGeometry {
        start_x,
        bar_y,
        pill_w,
        pill_h,
        gap,
        add_x,
        add_w,
        count,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewVerticalStripHit {
    Row(usize),
    CloseRow(usize),
    AddRow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewVerticalStripGeometry {
    pub x: f32,
    pub start_y: f32,
    pub pill_w: f32,
    pub pill_h: f32,
    pub gap: f32,
    pub add_y: f32,
    pub add_h: f32,
    pub count: usize,
}

impl OverviewVerticalStripGeometry {
    pub fn pill_rect(&self, row: usize) -> (f32, f32, f32, f32) {
        let py = self.start_y + row as f32 * (self.pill_h + self.gap);
        (self.x, py, self.pill_w, self.pill_h)
    }

    pub fn close_center(&self, row: usize) -> (f32, f32) {
        let (px, py, pw, _) = self.pill_rect(row);
        (px + pw - 10.0, py + 10.0)
    }

    pub fn add_rect(&self) -> (f32, f32, f32, f32) {
        (self.x, self.add_y, self.pill_w, self.add_h)
    }

    pub fn hit_test_click(&self, rx: f32, ry: f32, row_can_close: &[bool]) -> Option<OverviewVerticalStripHit> {
        for r in 0..self.count {
            if row_can_close.get(r).copied().unwrap_or(false) {
                let (cx, cy) = self.close_center(r);
                if (rx - cx).hypot(ry - cy) <= 10.0 {
                    return Some(OverviewVerticalStripHit::CloseRow(r));
                }
            }
            let (px, py, pw, ph) = self.pill_rect(r);
            if rx >= px && rx <= px + pw && ry >= py && ry <= py + ph {
                return Some(OverviewVerticalStripHit::Row(r));
            }
        }
        let (ax, ay, aw, ah) = self.add_rect();
        if rx >= ax && rx <= ax + aw && ry >= ay && ry <= ay + ah {
            return Some(OverviewVerticalStripHit::AddRow);
        }
        None
    }

    pub fn hit_test_drop(&self, rx: f32, ry: f32) -> Option<OverviewVerticalStripHit> {
        if rx < self.x - 10.0 || rx > self.x + self.pill_w + 18.0 {
            return None;
        }
        for r in 0..self.count {
            let (_, py, _, ph) = self.pill_rect(r);
            if ry >= py - 5.0 && ry <= py + ph + 5.0 {
                return Some(OverviewVerticalStripHit::Row(r));
            }
        }
        let (_, ay, _, ah) = self.add_rect();
        if ry >= ay - 5.0 && ry <= ay + ah + 8.0 {
            return Some(OverviewVerticalStripHit::AddRow);
        }
        None
    }

    pub fn contains_scroll_area(&self, rx: f32, ry: f32) -> bool {
        rx >= (self.x - 16.0).max(OVERVIEW_LEFT_BAR_W)
            && rx <= self.x + self.pill_w + 20.0
            && ry >= self.start_y - 16.0
            && ry <= self.add_y + self.add_h + 24.0
    }
}

pub fn compute_overview_vertical_strip(
    out_h: f32,
    row_count: usize,
) -> OverviewVerticalStripGeometry {
    let min_y = OVERVIEW_BAR_Y + OVERVIEW_PILL_H + 44.0;
    let max_bottom = (out_h - 44.0).max(min_y + 140.0);
    let avail_h = (max_bottom - min_y).max(140.0);
    let count = row_count.max(1);

    let mut pill_h = OVERVIEW_VSTRIP_PILL_H;
    let mut gap = OVERVIEW_VSTRIP_GAP;
    let mut add_h = OVERVIEW_VSTRIP_ADD_H;
    let mut total_h = count as f32 * pill_h + count as f32 * gap + add_h;
    if total_h > avail_h {
        gap = (OVERVIEW_VSTRIP_GAP * 0.6).max(6.0);
        add_h = 34.0_f32.min(avail_h * 0.16).max(26.0);
        pill_h = ((avail_h - add_h - count as f32 * gap) / count as f32).clamp(36.0, OVERVIEW_VSTRIP_PILL_H);
        total_h = count as f32 * pill_h + count as f32 * gap + add_h;
    }

    let start_y = min_y + ((avail_h - total_h) * 0.5).max(0.0);
    let add_y = start_y + count as f32 * (pill_h + gap);
    OverviewVerticalStripGeometry {
        x: OVERVIEW_VSTRIP_X,
        start_y,
        pill_w: OVERVIEW_VSTRIP_W,
        pill_h,
        gap,
        add_y,
        add_h,
        count,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewDropTarget {
    Workspace {
        output_name: String,
        workspace: usize,
    },
    NewWorkspace {
        output_name: String,
    },
    NewWorkspaceInRow {
        output_name: String,
        row: usize,
    },
    NewWorkspaceRow {
        output_name: String,
    },
    MonitorWorkspace {
        output_name: String,
        workspace: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHoverTarget {
    AllCloseOverview,
    AllCell(usize),
    AllCloseWorkspace(usize),
    AllCloseRow(usize),
    AllAddInRow(usize),
    AllAddRow,
    StripSpace(usize),
    StripCloseSpace(usize),
    StripAddSpace,
    VStripRow(usize),
    VStripCloseRow(usize),
    VStripAddRow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AllWorkspacesCell {
    pub row: usize,
    pub col: usize,
    pub flat_index: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl AllWorkspacesCell {
    pub fn close_center(&self) -> (f32, f32) {
        (self.x + 2.0, self.y + 2.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllWorkspacesHit {
    CloseOverview,
    CloseWorkspace(usize),
    CloseRow(usize),
    Cell(usize),
    AddInRow(usize),
    AddRow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AllWorkspacesGridGeometry {
    pub cells: Vec<AllWorkspacesCell>,
    pub row_add_buttons: Vec<(usize, f32, f32, f32, f32)>,
    pub row_labels: Vec<(usize, f32, f32)>,
    pub row_close_buttons: Vec<(usize, f32, f32, f32)>,
    pub close_button: (f32, f32, f32, f32),
    pub add_row_button: (f32, f32, f32, f32),
    pub card_w: f32,
    pub card_h: f32,
}

impl AllWorkspacesGridGeometry {
    pub fn cell_for_workspace(&self, flat_index: usize) -> Option<&AllWorkspacesCell> {
        self.cells.iter().find(|c| c.flat_index == flat_index)
    }

    pub fn hit_test_click(
        &self,
        rx: f32,
        ry: f32,
        closable_workspaces: &[usize],
        closable_rows: &[usize],
    ) -> Option<AllWorkspacesHit> {
        let (cx, cy, cw, ch) = self.close_button;
        if rx >= cx && rx <= cx + cw && ry >= cy && ry <= cy + ch {
            return Some(AllWorkspacesHit::CloseOverview);
        }
        for cell in &self.cells {
            if closable_workspaces.contains(&cell.flat_index) {
                let (bx, by) = cell.close_center();
                if (rx - bx).hypot(ry - by) <= 15.0 {
                    return Some(AllWorkspacesHit::CloseWorkspace(cell.flat_index));
                }
            }
        }
        for &(row, rcx, rcy, rr) in &self.row_close_buttons {
            if closable_rows.contains(&row) && (rx - rcx).hypot(ry - rcy) <= rr + 4.0 {
                return Some(AllWorkspacesHit::CloseRow(row));
            }
        }
        for cell in &self.cells {
            if rx >= cell.x && rx <= cell.x + cell.w && ry >= cell.y && ry <= cell.y + cell.h {
                return Some(AllWorkspacesHit::Cell(cell.flat_index));
            }
        }
        for &(row, ax, ay, aw, ah) in &self.row_add_buttons {
            if rx >= ax && rx <= ax + aw && ry >= ay && ry <= ay + ah {
                return Some(AllWorkspacesHit::AddInRow(row));
            }
        }
        let (bx, by, bw, bh) = self.add_row_button;
        if rx >= bx && rx <= bx + bw && ry >= by && ry <= by + bh {
            return Some(AllWorkspacesHit::AddRow);
        }
        None
    }

    pub fn hit_test_drop(&self, rx: f32, ry: f32) -> Option<AllWorkspacesHit> {
        for cell in &self.cells {
            if rx >= cell.x - 6.0
                && rx <= cell.x + cell.w + 6.0
                && ry >= cell.y - 6.0
                && ry <= cell.y + cell.h + 24.0
            {
                return Some(AllWorkspacesHit::Cell(cell.flat_index));
            }
        }
        for &(row, ax, ay, aw, ah) in &self.row_add_buttons {
            if rx >= ax - 6.0 && rx <= ax + aw + 6.0 && ry >= ay - 6.0 && ry <= ay + ah + 6.0 {
                return Some(AllWorkspacesHit::AddInRow(row));
            }
        }
        let (bx, by, bw, bh) = self.add_row_button;
        if rx >= bx - 8.0 && rx <= bx + bw + 8.0 && ry >= by - 6.0 && ry <= by + bh + 8.0 {
            return Some(AllWorkspacesHit::AddRow);
        }
        None
    }
}

pub fn compute_all_workspaces_grid(
    out_w: f32,
    out_h: f32,
    workspaces: &[WorkspaceSnapshot],
) -> AllWorkspacesGridGeometry {
    let row_count = workspaces.iter().map(|w| w.row + 1).max().unwrap_or(1);
    let mut rows: Vec<Vec<&WorkspaceSnapshot>> = vec![Vec::new(); row_count];
    for ws in workspaces {
        if ws.row < rows.len() {
            rows[ws.row].push(ws);
        }
    }
    for row in &mut rows {
        row.sort_by_key(|w| w.col);
    }
    let max_cols = rows.iter().map(|r| r.len().max(1)).max().unwrap_or(1);

    let header_bottom = 92.0_f32;
    let bottom_pad = 24.0_f32;
    let add_row_h = 40.0_f32;
    let add_row_gap = 18.0_f32;
    let label_col_w = 78.0_f32;
    let left_pad = OVERVIEW_LEFT_BAR_W + 28.0_f32;
    let right_pad = 28.0_f32;
    let row_add_w = 48.0_f32;
    let col_gap = 20.0_f32;
    let row_gap = 34.0_f32;

    let avail_w = (out_w - left_pad - label_col_w - col_gap - row_add_w - right_pad).max(160.0);
    let avail_h = (out_h - header_bottom - add_row_gap - add_row_h - bottom_pad).max(120.0);

    let max_cw = ((avail_w - max_cols.saturating_sub(1) as f32 * col_gap) / max_cols as f32).max(40.0);
    let max_ch =
        ((avail_h - row_count.saturating_sub(1) as f32 * row_gap - 28.0) / row_count as f32).max(32.0);
    let scale = (max_cw / out_w.max(1.0))
        .min(max_ch / out_h.max(1.0))
        .min(0.56)
        .max(0.06);
    let card_w = out_w.max(1.0) * scale;
    let card_h = out_h.max(1.0) * scale;

    let cards_span_w = max_cols as f32 * card_w + max_cols.saturating_sub(1) as f32 * col_gap;
    let block_w = label_col_w + cards_span_w + col_gap + row_add_w;
    let block_x = left_pad + (((out_w - left_pad - right_pad) - block_w) * 0.5).max(0.0);
    let cards_start_x = block_x + label_col_w;

    let matrix_h = row_count as f32 * card_h + row_count.saturating_sub(1) as f32 * row_gap + 28.0;
    let total_v = matrix_h + add_row_gap + add_row_h;
    let avail_v = (out_h - header_bottom - bottom_pad).max(total_v);
    let start_y = header_bottom + ((avail_v - total_v) * 0.5).max(0.0);

    let mut cells = Vec::with_capacity(workspaces.len());
    let mut row_add_buttons = Vec::with_capacity(row_count);
    let mut row_labels = Vec::with_capacity(row_count);
    let mut row_close_buttons = Vec::with_capacity(row_count);

    for (r, row) in rows.iter().enumerate() {
        let ry = start_y + r as f32 * (card_h + row_gap);
        let ly = ry + card_h * 0.5 - 12.0;
        row_labels.push((r, block_x, ly));
        row_close_buttons.push((r, block_x + 29.0, (ly + 40.0).min(ry + card_h - 10.0), 10.0));
        for (c, ws) in row.iter().enumerate() {
            let cx = cards_start_x + c as f32 * (card_w + col_gap);
            cells.push(AllWorkspacesCell {
                row: r,
                col: ws.col,
                flat_index: ws.index,
                x: cx,
                y: ry,
                w: card_w,
                h: card_h,
            });
        }
        let add_x = cards_start_x + row.len() as f32 * (card_w + col_gap);
        row_add_buttons.push((r, add_x, ry, row_add_w, card_h));
    }

    let add_row_y = start_y + matrix_h + add_row_gap;
    let add_row_w = cards_span_w.clamp(190.0, 320.0);
    let add_row_x = cards_start_x + ((cards_span_w - add_row_w) * 0.5).max(0.0);

    let close_w = 94.0_f32;
    let close_h = 30.0_f32;
    let close_x = (out_w - right_pad - close_w).max(OVERVIEW_LEFT_BAR_W + 24.0);
    let close_y = 44.0_f32;

    AllWorkspacesGridGeometry {
        cells,
        row_add_buttons,
        row_labels,
        row_close_buttons,
        close_button: (close_x, close_y, close_w, close_h),
        add_row_button: (add_row_x, add_row_y, add_row_w, add_row_h),
        card_w,
        card_h,
    }
}

pub fn compute_window_rect_in_cell(
    cell: &AllWorkspacesCell,
    win_rect_abs: RectI32,
    win_mon_geo: RectI32,
) -> (f32, f32, f32, f32, f32) {
    let inner_pad = 3.0_f32;
    let inner_x = cell.x + inner_pad;
    let inner_y = cell.y + inner_pad;
    let inner_w = (cell.w - inner_pad * 2.0).max(8.0);
    let inner_h = (cell.h - inner_pad * 2.0).max(8.0);
    let mon_w = win_mon_geo.width.max(1) as f32;
    let mon_h = win_mon_geo.height.max(1) as f32;
    let scale = (inner_w / mon_w).min(inner_h / mon_h).clamp(0.02, 0.75);

    let rel_x = (win_rect_abs.x - win_mon_geo.x) as f32;
    let rel_y = (win_rect_abs.y - win_mon_geo.y) as f32;
    let win_w = (win_rect_abs.width.max(32) as f32 * scale).min(inner_w);
    let win_h = (win_rect_abs.height.max(32) as f32 * scale).min(inner_h);
    let px = (inner_x + rel_x * scale).clamp(inner_x, (inner_x + inner_w - win_w).max(inner_x));
    let py = (inner_y + rel_y * scale).clamp(inner_y, (inner_y + inner_h - win_h).max(inner_y));
    (px, py, win_w, win_h, scale)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverviewDragState {
    pub window_id: u64,
    pub source_output: String,
    pub source_workspace: usize,
    pub start_pointer: (f64, f64),
    pub current_pointer: (f64, f64),
    pub grab_offset: (f64, f64),
    pub base_scale: f32,
    pub dragging: bool,
    pub hovered_target: Option<OverviewDropTarget>,
}

/// Computes `(center_local_x, center_local_y, eff_scale, alpha)` for an actively dragged
/// window in Mission Control Overview.
pub fn compute_overview_drag_transform(
    drag: &OverviewDragState,
    out_geo: RectI32,
    outer_w: f32,
    outer_h: f32,
    over_strip: bool,
) -> (f32, f32, f32, f32) {
    let normal_scale = (drag.base_scale * 0.92).clamp(0.10, 0.85);
    let strip_scale = ((OVERVIEW_PILL_W * 0.88) / outer_w.max(64.0))
        .min((OVERVIEW_PILL_H * 0.88) / outer_h.max(64.0))
        .clamp(0.06, normal_scale);
    let eff_scale = if over_strip {
        strip_scale
    } else {
        normal_scale
    };
    let offset_ratio = (eff_scale / drag.base_scale.max(0.01)).clamp(0.0, 1.0);
    let center_global_x = drag.current_pointer.0 + drag.grab_offset.0 * offset_ratio as f64;
    let center_global_y = drag.current_pointer.1 + drag.grab_offset.1 * offset_ratio as f64;
    let center_local_x = center_global_x as f32 - out_geo.x as f32;
    let center_local_y = center_global_y as f32 - out_geo.y as f32;
    let alpha = if over_strip { 0.82 } else { 0.90 };
    (center_local_x, center_local_y, eff_scale, alpha)
}

#[derive(Debug, Clone, Copy)]
pub struct OverviewWindowSlot {
    pub cx: f32,
    pub cy: f32,
    pub cw: f32,
    pub ch: f32,
    pub px: f32,
    pub py: f32,
    pub pw: f32,
    pub ph: f32,
    pub scale: f32,
    pub close_x: f32,
    pub close_y: f32,
}

/// Computes the exact Mission Control slot, aspect-preserving live preview rectangle, and
/// preview-anchored close badge center — shared identically by `overlay.rs`, `scene.rs`, and `input.rs`.
pub fn compute_overview_window_slot(
    out_w: f32,
    out_h: f32,
    idx: usize,
    total: usize,
    win_w: f32,
    win_h: f32,
) -> OverviewWindowSlot {
    let count = total.max(1);
    let cols = (count as f32).sqrt().ceil() as usize;
    let rows = (count + cols - 1) / cols;
    let left_margin = OVERVIEW_VSTRIP_X + OVERVIEW_VSTRIP_W + 36.0;
    let area_y = OVERVIEW_BAR_Y + OVERVIEW_PILL_H + 52.0;
    let area_h = (out_h - area_y - 72.0).max(160.0);
    let area_w = (out_w - left_margin - 60.0).max(200.0);
    let cell_w = area_w / cols as f32;
    let cell_h = area_h / rows as f32;
    let col = idx % cols;
    let row = idx / cols;
    let cx = left_margin + col as f32 * cell_w + 18.0;
    let cy = area_y + row as f32 * cell_h + 18.0;
    let cw = (cell_w - 36.0).max(80.0);
    let ch = (cell_h - 48.0).max(60.0);

    let rw = win_w.max(64.0);
    let rh = win_h.max(64.0);
    let scale = (cw / rw).min(ch / rh).clamp(0.12, 1.0);
    let pw = (rw * scale).min(cw);
    let ph = (rh * scale).min(ch);
    let px = cx + (cw - pw) * 0.5;
    let py = cy + (ch - ph) * 0.5;

    let close_x = (px + pw - 2.0).clamp(16.0, (out_w - 16.0).max(16.0));
    let close_y = (py + 2.0).clamp(area_y + 14.0, (out_h - 16.0).max(area_y + 14.0));

    OverviewWindowSlot {
        cx,
        cy,
        cw,
        ch,
        px,
        py,
        pw,
        ph,
        scale,
        close_x,
        close_y,
    }
}

#[derive(Debug)]
pub struct RasterSurface {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TilePreviewOverlay {
    pub monitor_name: String,
    pub rect: RectI32,
    pub partner_rects: Vec<RectI32>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DragLayoutPickerOverlay {
    pub monitor_name: String,
    pub workarea: RectI32,
    pub expanded: bool,
    pub hovered: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapLayoutModalOverlay {
    pub monitor_name: String,
    pub workarea: RectI32,
    pub selected_layout: usize,
    pub selected_zone: usize,
    pub preview_rect: RectI32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TilingPopupOverlay {
    pub monitor_name: String,
    pub workarea: RectI32,
    pub free_rect: RectI32,
    pub target_rect: RectI32,
    pub candidates: Vec<TilingPopupCandidate>,
    pub selected_index: usize,
    pub shift_held: bool,
    pub alt_held: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FocusHintOverlay {
    pub monitor_name: String,
    pub rect: RectI32,
    pub color: [u8; 3],
    pub outline_size: i32,
    pub border_radius: i32,
    pub alpha: u8,
}

#[derive(Debug, Default)]
pub struct OverlayState {
    pub overview_active: bool,
    pub overview_mode: OverviewMode,
    pub render_overview_mode: OverviewMode,
    pub overview_drag: Option<OverviewDragState>,
    pub overview_hover: Option<OverviewHoverTarget>,
    pub app_grid_active: bool,
    pub app_grid_page: usize,
    pub switcher_active: bool,
    pub switcher_index: usize,
    pub locked: bool,
    pub lock_password: String,
    pub lock_error: Option<String>,
    pub lock_verifying: bool,
    pub tile_preview_overlay: Option<TilePreviewOverlay>,
    pub drag_layout_picker: Option<DragLayoutPickerOverlay>,
    pub snap_layout_modal: Option<SnapLayoutModalOverlay>,
    pub tiling_popup: Option<TilingPopupOverlay>,
    pub focus_hint: Option<FocusHintOverlay>,
    version: u64,
    raster_serial: u64,
    pam_tx: Option<Receiver<bool>>,
    cached_surfaces: HashMap<String, (String, RasterSurface)>,
}

impl OverlayState {
    pub fn bump(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    pub fn clear_overview_drag(&mut self) -> bool {
        if let Some(drag) = self.overview_drag.take() {
            self.bump();
            drag.dragging
        } else {
            false
        }
    }

    pub fn set_overview_hover(&mut self, next: Option<OverviewHoverTarget>) -> bool {
        if self.overview_hover != next {
            self.overview_hover = next;
            self.bump();
            true
        } else {
            false
        }
    }

    pub fn set_overview_mode(&mut self, mode: OverviewMode) -> bool {
        let prev_mode = self.overview_mode;
        self.overview_mode = mode;
        self.overview_active = mode != OverviewMode::Closed;
        if mode != OverviewMode::Closed {
            self.render_overview_mode = mode;
        }
        if prev_mode != mode {
            self.overview_hover = None;
        }
        let cleared_drag = if !self.overview_active {
            self.overview_hover = None;
            self.clear_overview_drag()
        } else {
            if let Some(d) = self.overview_drag.as_mut() {
                d.hovered_target = None;
            }
            false
        };
        self.bump();
        cleared_drag
    }

    pub fn effective_overview_mode(&self) -> OverviewMode {
        if self.overview_active {
            match self.overview_mode {
                OverviewMode::Closed => OverviewMode::Standard,
                other => other,
            }
        } else {
            match self.render_overview_mode {
                OverviewMode::Closed => OverviewMode::Standard,
                other => other,
            }
        }
    }

    pub fn any_active(&self) -> bool {
        self.overview_active
            || self.app_grid_active
            || self.switcher_active
            || self.locked
            || self.tile_preview_overlay.is_some()
            || self.drag_layout_picker.is_some()
            || self.snap_layout_modal.is_some()
            || self.tiling_popup.is_some()
            || self.focus_hint.is_some()
    }

    pub fn has_active_for_output(&self, output_name: &str) -> bool {
        if self.overview_active || self.app_grid_active || self.switcher_active || self.locked {
            return true;
        }
        self.tile_preview_overlay
            .as_ref()
            .is_some_and(|p| p.monitor_name == output_name)
            || self
                .drag_layout_picker
                .as_ref()
                .is_some_and(|p| p.monitor_name == output_name)
            || self
                .snap_layout_modal
                .as_ref()
                .is_some_and(|m| m.monitor_name == output_name)
            || self
                .tiling_popup
                .as_ref()
                .is_some_and(|p| p.monitor_name == output_name)
            || self
                .focus_hint
                .as_ref()
                .is_some_and(|h| h.monitor_name == output_name)
    }

    pub fn is_instant_overlay_for_output(&self, output_name: &str) -> bool {
        if self.overview_active
            || self.app_grid_active
            || self.switcher_active
            || self.locked
            || self.tiling_popup.is_some()
            || self.snap_layout_modal.is_some()
        {
            return false;
        }
        self.tile_preview_overlay
            .as_ref()
            .is_some_and(|p| p.monitor_name == output_name)
            || self
                .drag_layout_picker
                .as_ref()
                .is_some_and(|p| p.monitor_name == output_name)
            || self
                .focus_hint
                .as_ref()
                .is_some_and(|h| h.monitor_name == output_name)
    }

    pub fn remove_output(&mut self, output_name: &str) {
        self.cached_surfaces.remove(output_name);
    }

    pub fn clear_cache_if_idle(&mut self) {
        if !self.any_active() {
            self.cached_surfaces.clear();
        }
    }

    pub fn begin_lock(&mut self) {
        self.locked = true;
        self.overview_active = false;
        self.overview_mode = OverviewMode::Closed;
        self.overview_drag = None;
        self.overview_hover = None;
        self.app_grid_active = false;
        self.switcher_active = false;
        self.tile_preview_overlay = None;
        self.drag_layout_picker = None;
        self.snap_layout_modal = None;
        self.tiling_popup = None;
        self.focus_hint = None;
        self.lock_password.clear();
        self.lock_error = None;
        self.lock_verifying = false;
        self.pam_tx = None;
        self.bump();
    }

    pub fn submit_lock_password(&mut self) {
        if self.lock_verifying || self.lock_password.is_empty() {
            return;
        }
        let user = std::env::var("USER").unwrap_or_else(|_| "takeshi".to_string());
        let password = std::mem::take(&mut self.lock_password);
        let (tx, rx): (Sender<bool>, Receiver<bool>) = mpsc::channel();
        self.lock_verifying = true;
        self.lock_error = None;
        self.pam_tx = Some(rx);
        self.bump();
        std::thread::spawn(move || {
            let ok = verify_pam_password(&user, &password);
            let _ = tx.send(ok);
        });
    }

    /// Polls async PAM result; returns `true` if screen just unlocked.
    pub fn poll_pam(&mut self) -> bool {
        if let Some(rx) = &self.pam_tx {
            match rx.try_recv() {
                Ok(true) => {
                    self.pam_tx = None;
                    self.lock_verifying = false;
                    self.locked = false;
                    self.lock_error = None;
                    self.lock_password.clear();
                    self.cached_surfaces.clear();
                    self.bump();
                    return true;
                }
                Ok(false) => {
                    self.pam_tx = None;
                    self.lock_verifying = false;
                    self.lock_error = Some("パスワードが違います".to_string());
                    self.bump();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pam_tx = None;
                    self.lock_verifying = false;
                    self.lock_error = Some("認証エラー".to_string());
                    self.bump();
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        false
    }

    /// Rasterizes the active overlay for `output_name` (translating global coordinates via `out_geo`).
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_rasterized(
        &mut self,
        output_name: &str,
        out_geo: RectI32,
        appearance: AppearanceMode,
        workspaces: &[WorkspaceSnapshot],
        active_ws: usize,
        windows: &[WindowSnapshot],
        accent_hex: &str,
        font_sys: &mut FontSystem,
        swash: &mut SwashCache,
    ) -> Option<&RasterSurface> {
        let output_w = out_geo.width.max(0) as u32;
        let output_h = out_geo.height.max(0) as u32;
        if !self.has_active_for_output(output_name) || output_w == 0 || output_h == 0 {
            self.cached_surfaces.remove(output_name);
            return None;
        }
        let lock_minute = if self.locked {
            chrono::Local::now().format("%Y%m%d%H%M").to_string()
        } else {
            String::new()
        };
        let effective_ov_mode = self.effective_overview_mode();
        let active_row = workspaces
            .iter()
            .find(|w| w.index == active_ws)
            .map(|w| w.row)
            .unwrap_or(0);
        let ov_key = if self.overview_active {
            let mut s = format!("|ovm={effective_ov_mode:?}|orow={active_row}|ows={active_ws}|ws=[");
            for ws in workspaces {
                s.push_str(&format!(
                    "{}:{}:{}:{}:{}:{},",
                    ws.index, ws.row, ws.col, ws.name, ws.is_fullscreen_space as u8, ws.window_count
                ));
            }
            s.push_str("]|win=[");
            for win in windows {
                let include = if effective_ov_mode == OverviewMode::AllWorkspaces {
                    !win.minimized && !crate::wm::is_desktop_icons_window(&win.app_id)
                } else {
                    win.workspace == active_ws
                        && !win.minimized
                        && !crate::wm::is_desktop_icons_window(&win.app_id)
                        && (win.monitor.is_empty() || win.monitor == output_name)
                };
                if include {
                    s.push_str(&format!(
                        "{}:{}:{}:{}x{}:{},",
                        win.id,
                        win.workspace,
                        win.focused as u8,
                        win.rect.width,
                        win.rect.height,
                        win.title.len()
                    ));
                }
            }
            s.push_str("]|drag=");
            if let Some(d) = self.overview_drag.as_ref().filter(|d| d.dragging) {
                s.push_str(&format!("{}:{:?}", d.window_id, d.hovered_target));
            } else {
                s.push_str("none");
            }
            s.push_str(&format!("|hov={:?}", self.overview_hover));
            s
        } else {
            String::new()
        };
        let key = format!(
            "{}:{}x{}@{},{}:v{}:{:?}:{}:lock={}:{}:ov={}:ag={}:sw={}:si={}:err={:?}:pw={}{}",
            output_name,
            output_w,
            output_h,
            out_geo.x,
            out_geo.y,
            self.version,
            appearance,
            accent_hex,
            self.locked,
            lock_minute,
            self.overview_active,
            self.app_grid_active,
            self.switcher_active,
            self.switcher_index,
            self.lock_error,
            self.lock_password.len(),
            ov_key
        );
        if self
            .cached_surfaces
            .get(output_name)
            .is_some_and(|(k, _)| *k == key)
        {
            return self.cached_surfaces.get(output_name).map(|(_, s)| s);
        }

        let mut pixmap = Pixmap::new(output_w, output_h)?;
        let accent = ringo_common::color::parse_hex_rgb(accent_hex).unwrap_or([10, 132, 255]);

        if self.locked {
            draw_lock_screen(&mut pixmap, self, accent, font_sys, swash);
        } else if self.overview_active {
            if effective_ov_mode == OverviewMode::AllWorkspaces {
                draw_all_workspaces_overview(
                    &mut pixmap,
                    output_name,
                    workspaces,
                    active_ws,
                    windows,
                    self.overview_drag.as_ref(),
                    self.overview_hover,
                    appearance,
                    accent,
                    font_sys,
                    swash,
                );
            } else {
                draw_overview(
                    &mut pixmap,
                    output_name,
                    workspaces,
                    active_ws,
                    windows,
                    self.overview_drag.as_ref(),
                    self.overview_hover,
                    accent,
                    font_sys,
                    swash,
                );
            }
        } else if self.app_grid_active {
            draw_app_grid(&mut pixmap, self.app_grid_page, accent, font_sys, swash);
        } else if self.switcher_active {
            draw_switcher(&mut pixmap, windows, self.switcher_index, accent, font_sys, swash);
        } else {
            // Focus hint (drawn underneath previews/modals).
            if let Some(fh) = &self.focus_hint {
                if fh.monitor_name == output_name {
                    draw_focus_hint(&mut pixmap, fh, out_geo);
                }
            }
            // Tile preview (edge snap / adaptive Ctrl split / layout hover).
            if let Some(tp) = &self.tile_preview_overlay {
                if tp.monitor_name == output_name {
                    draw_tile_preview(&mut pixmap, tp, out_geo, accent, font_sys, swash);
                }
            }
            // Top-center drag Snap Layout Picker bar (`enable-layout-picker`).
            if let Some(dp) = &self.drag_layout_picker {
                if dp.monitor_name == output_name {
                    draw_drag_layout_picker(&mut pixmap, dp, out_geo, appearance, accent, font_sys, swash);
                }
            }
            // `Super+Z` Windows 11 Snap Layouts modal.
            if let Some(sm) = &self.snap_layout_modal {
                if sm.monitor_name == output_name {
                    draw_snap_layout_modal(&mut pixmap, sm, out_geo, appearance, accent, font_sys, swash);
                }
            }
            // Windows 11 Snap Assist (Tiling Popup).
            if let Some(tp) = &self.tiling_popup {
                if tp.monitor_name == output_name {
                    draw_tiling_popup(&mut pixmap, tp, out_geo, appearance, accent, font_sys, swash);
                }
            }
        }

        self.raster_serial = self.raster_serial.wrapping_add(1).max(1);
        let surf = RasterSurface {
            width: output_w,
            height: output_h,
            rgba: pixmap.take(),
            version: self.raster_serial,
        };
        self.cached_surfaces.insert(output_name.to_string(), (key, surf));
        self.cached_surfaces.get(output_name).map(|(_, s)| s)
    }
}

fn to_local(r: RectI32, out_geo: RectI32) -> (f32, f32, f32, f32) {
    (
        (r.x - out_geo.x) as f32,
        (r.y - out_geo.y) as f32,
        r.width.max(0) as f32,
        r.height.max(0) as f32,
    )
}

fn draw_focus_hint(pixmap: &mut Pixmap, fh: &FocusHintOverlay, out_geo: RectI32) {
    let s = fh.outline_size.max(1) as f32;
    let (x, y, w, h) = to_local(fh.rect, out_geo);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    draw_rounded_rect(
        pixmap,
        x - s * 0.5,
        y - s * 0.5,
        w + s,
        h + s,
        (fh.border_radius.max(0) as f32).max(10.0),
        Color::from_rgba8(0, 0, 0, 0),
        Some((Color::from_rgba8(fh.color[0], fh.color[1], fh.color[2], fh.alpha), s)),
    );
}

fn draw_tile_preview(
    pixmap: &mut Pixmap,
    tp: &TilePreviewOverlay,
    out_geo: RectI32,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    // Draw partner split previews (Ctrl Adaptive Tiling) in softer secondary tint first.
    for &pr in &tp.partner_rects {
        let (px, py, pw, ph) = to_local(pr, out_geo);
        if pw <= 2.0 || ph <= 2.0 {
            continue;
        }
        draw_rounded_rect(
            pixmap,
            px,
            py,
            pw,
            ph,
            14.0,
            Color::from_rgba8(255, 255, 255, 34),
            Some((Color::from_rgba8(255, 255, 255, 160), 2.0)),
        );
    }

    let (x, y, w, h) = to_local(tp.rect, out_geo);
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    // Outer translucent accent glass fill + crisp highlight stroke.
    draw_rounded_rect(
        pixmap,
        x,
        y,
        w,
        h,
        16.0,
        Color::from_rgba8(accent[0], accent[1], accent[2], 62),
        Some((Color::from_rgba8(accent[0], accent[1], accent[2], 235), 2.5)),
    );
    if w > 12.0 && h > 12.0 {
        draw_rounded_rect(
            pixmap,
            x + 3.0,
            y + 3.0,
            w - 6.0,
            h - 6.0,
            13.0,
            Color::from_rgba8(255, 255, 255, 18),
            Some((Color::from_rgba8(255, 255, 255, 75), 1.0)),
        );
    }

    if let Some(lbl) = &tp.label {
        let pill_w = 148.0_f32.min(w - 16.0);
        let pill_h = 28.0_f32;
        if pill_w > 60.0 && h > 60.0 {
            let px = x + (w - pill_w) * 0.5;
            let py = y + 14.0;
            draw_rounded_rect(
                pixmap,
                px,
                py,
                pill_w,
                pill_h,
                14.0,
                Color::from_rgba8(20, 24, 32, 200),
                Some((Color::from_rgba8(255, 255, 255, 90), 1.0)),
            );
            draw_text(
                pixmap,
                lbl,
                px + 14.0,
                py + 6.0,
                13.0,
                [248, 250, 255, 245],
                font_sys,
                swash,
            );
        }
    }
}

fn draw_snap_layout_cards(
    pixmap: &mut Pixmap,
    out_geo: RectI32,
    workarea: RectI32,
    modal: bool,
    selected: Option<(usize, usize)>,
    appearance: AppearanceMode,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let geom = compute_snap_layout_bar_geometry(workarea, modal);
    let (bx, by, bw, bh) = to_local(geom.container, out_geo);
    let is_dark = appearance == AppearanceMode::Dark;
    let panel_bg = if is_dark {
        Color::from_rgba8(28, 31, 39, 232)
    } else {
        Color::from_rgba8(246, 247, 250, 238)
    };
    let panel_border = if is_dark {
        Color::from_rgba8(255, 255, 255, 58)
    } else {
        Color::from_rgba8(0, 0, 0, 38)
    };
    let card_bg = if is_dark {
        Color::from_rgba8(255, 255, 255, 16)
    } else {
        Color::from_rgba8(0, 0, 0, 14)
    };
    let zone_idle = if is_dark {
        Color::from_rgba8(255, 255, 255, 42)
    } else {
        Color::from_rgba8(20, 26, 38, 36)
    };
    let zone_border = if is_dark {
        Color::from_rgba8(255, 255, 255, 95)
    } else {
        Color::from_rgba8(20, 26, 38, 70)
    };
    let fg = if is_dark {
        [248, 249, 252, 242]
    } else {
        [18, 22, 30, 235]
    };
    let fg_muted = if is_dark {
        [205, 212, 226, 185]
    } else {
        [68, 76, 92, 185]
    };

    draw_rounded_rect(
        pixmap,
        bx,
        by,
        bw,
        bh,
        20.0,
        panel_bg,
        Some((panel_border, 1.2)),
    );

    if modal {
        let active_label = selected
            .and_then(|(li, _)| SNAP_LAYOUTS.get(li))
            .map(|l| format!("スナップレイアウト — {}", l.label))
            .unwrap_or_else(|| "スナップレイアウト (Super+Z)".to_string());
        draw_text(pixmap, &active_label, bx + 20.0, by + 13.0, 14.0, fg, font_sys, swash);
    }

    for &(li, card_rect) in &geom.layout_cards {
        let (cx, cy, cw, ch) = to_local(card_rect, out_geo);
        let active_card = selected.is_some_and(|(sli, _)| sli == li);
        let border = if active_card {
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 190), 1.5))
        } else {
            Some((panel_border, 1.0))
        };
        draw_rounded_rect(pixmap, cx, cy, cw, ch, 10.0, card_bg, border);
    }

    for &(li, zi, zrect) in &geom.zone_rects {
        let (zx, zy, zw, zh) = to_local(zrect, out_geo);
        let is_selected = selected == Some((li, zi));
        let (fill, stroke) = if is_selected {
            (
                Color::from_rgba8(accent[0], accent[1], accent[2], 225),
                Some((Color::from_rgba8(255, 255, 255, 230), 1.5)),
            )
        } else {
            (zone_idle, Some((zone_border, 1.0)))
        };
        draw_rounded_rect(pixmap, zx, zy, zw, zh, 5.0, fill, stroke);
    }

    if modal {
        draw_text(
            pixmap,
            "←→ / クリック 選択  •  1-6 レイアウト  •  Enter 配置  •  Esc 閉じる",
            bx + 20.0,
            by + bh - 24.0,
            11.5,
            fg_muted,
            font_sys,
            swash,
        );
    }
}

fn draw_drag_layout_picker(
    pixmap: &mut Pixmap,
    dp: &DragLayoutPickerOverlay,
    out_geo: RectI32,
    appearance: AppearanceMode,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    if !dp.expanded {
        let pill_w = 136.0_f32;
        let pill_h = 18.0_f32;
        let px = (dp.workarea.x - out_geo.x) as f32 + (dp.workarea.width as f32 - pill_w) * 0.5;
        let py = (dp.workarea.y - out_geo.y) as f32 + 4.0;
        let is_dark = appearance == AppearanceMode::Dark;
        let bg = if is_dark {
            Color::from_rgba8(32, 36, 46, 210)
        } else {
            Color::from_rgba8(245, 246, 250, 220)
        };
        let border = if is_dark {
            Color::from_rgba8(255, 255, 255, 80)
        } else {
            Color::from_rgba8(0, 0, 0, 50)
        };
        draw_rounded_rect(pixmap, px, py, pill_w, pill_h, 9.0, bg, Some((border, 1.0)));
        // Center grip indicator inside peek pill.
        draw_rounded_rect(
            pixmap,
            px + pill_w * 0.5 - 22.0,
            py + 7.0,
            44.0,
            4.0,
            2.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 210),
            None,
        );
        return;
    }

    draw_snap_layout_cards(
        pixmap,
        out_geo,
        dp.workarea,
        false,
        dp.hovered,
        appearance,
        accent,
        font_sys,
        swash,
    );
}

fn draw_snap_layout_modal(
    pixmap: &mut Pixmap,
    sm: &SnapLayoutModalOverlay,
    out_geo: RectI32,
    appearance: AppearanceMode,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    // Live zone preview behind the modal picker.
    let tp = TilePreviewOverlay {
        monitor_name: sm.monitor_name.clone(),
        rect: sm.preview_rect,
        partner_rects: Vec::new(),
        label: None,
    };
    draw_tile_preview(pixmap, &tp, out_geo, accent, font_sys, swash);

    draw_snap_layout_cards(
        pixmap,
        out_geo,
        sm.workarea,
        true,
        Some((sm.selected_layout, sm.selected_zone)),
        appearance,
        accent,
        font_sys,
        swash,
    );
}

fn draw_tiling_popup(
    pixmap: &mut Pixmap,
    popup: &TilingPopupOverlay,
    out_geo: RectI32,
    appearance: AppearanceMode,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let is_dark = appearance == AppearanceMode::Dark;

    // 1. Shade ONLY the unambiguous free area (already-tiled windows stay crisp and uncovered!).
    let (fx, fy, fw, fh) = to_local(popup.free_rect, out_geo);
    let scrim = if is_dark {
        Color::from_rgba8(12, 14, 20, 145)
    } else {
        Color::from_rgba8(220, 225, 235, 138)
    };
    draw_rounded_rect(pixmap, fx + 4.0, fy + 4.0, (fw - 8.0).max(1.0), (fh - 8.0).max(1.0), 16.0, scrim, None);

    // 2. Highlight exact target rect (shows Shift=Top/Left half or Alt=Bottom/Right half live!).
    let (tx, ty, tw, th) = to_local(popup.target_rect, out_geo);
    if popup.shift_held || popup.alt_held {
        draw_rounded_rect(
            pixmap,
            tx,
            ty,
            tw,
            th,
            16.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 52),
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 235), 2.5)),
        );
    } else {
        draw_rounded_rect(
            pixmap,
            tx,
            ty,
            tw,
            th,
            16.0,
            Color::from_rgba8(0, 0, 0, 0),
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 140), 1.8)),
        );
    }

    // 3. Centered Liquid Glass Snap Assist panel.
    let geom = compute_tiling_popup_geometry(popup.free_rect, popup.candidates.len());
    let (px, py, pw, ph) = to_local(geom.panel, out_geo);

    let panel_bg = if is_dark {
        Color::from_rgba8(28, 31, 39, 232)
    } else {
        Color::from_rgba8(248, 249, 252, 238)
    };
    let panel_border = if is_dark {
        Color::from_rgba8(255, 255, 255, 58)
    } else {
        Color::from_rgba8(0, 0, 0, 38)
    };
    let card_bg = if is_dark {
        Color::from_rgba8(44, 48, 59, 225)
    } else {
        Color::from_rgba8(255, 255, 255, 235)
    };
    let card_border = if is_dark {
        Color::from_rgba8(255, 255, 255, 48)
    } else {
        Color::from_rgba8(0, 0, 0, 30)
    };
    let fg = if is_dark {
        [248, 249, 253, 245]
    } else {
        [18, 22, 30, 240]
    };
    let fg_muted = if is_dark {
        [195, 202, 218, 195]
    } else {
        [75, 84, 100, 195]
    };

    draw_rounded_rect(pixmap, px, py, pw, ph, 20.0, panel_bg, Some((panel_border, 1.2)));

    let header = if popup.shift_held {
        "スナップアシスト — 左 / 上半分に配置"
    } else if popup.alt_held {
        "スナップアシスト — 右 / 下半分に配置"
    } else {
        "スナップアシスト — 配置するウィンドウを選択"
    };
    draw_text(pixmap, header, px + 18.0, py + 15.0, 13.5, fg, font_sys, swash);

    // 4. Candidate window preview cards.
    for (idx, (cand, &crect)) in popup.candidates.iter().zip(geom.card_rects.iter()).enumerate() {
        let (cx, cy, cw, ch) = to_local(crect, out_geo);
        let selected = idx == popup.selected_index;
        let fill = if selected {
            if is_dark {
                Color::from_rgba8(accent[0], accent[1], accent[2], 78)
            } else {
                Color::from_rgba8(accent[0], accent[1], accent[2], 42)
            }
        } else {
            card_bg
        };
        let stroke = if selected {
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 245), 2.5))
        } else {
            Some((card_border, 1.0))
        };
        draw_rounded_rect(pixmap, cx, cy, cw, ch, 12.0, fill, stroke);

        // Mini window mockup frame inside the card.
        let thumb_h = (ch - 34.0).max(32.0);
        let thumb_w = (thumb_h * cand.aspect_ratio).clamp(48.0, cw - 16.0);
        let tx0 = cx + (cw - thumb_w) * 0.5;
        let ty0 = cy + 8.0;
        let thumb_bg = if is_dark {
            Color::from_rgba8(24, 27, 34, 235)
        } else {
            Color::from_rgba8(236, 240, 247, 240)
        };
        draw_rounded_rect(
            pixmap,
            tx0,
            ty0,
            thumb_w,
            thumb_h,
            7.0,
            thumb_bg,
            Some((card_border, 1.0)),
        );
        // Tiny macOS traffic-light dots on mini window titlebar.
        draw_rounded_rect(pixmap, tx0 + 6.0, ty0 + 5.0, 4.5, 4.5, 2.25, Color::from_rgba8(255, 95, 86, 220), None);
        draw_rounded_rect(pixmap, tx0 + 13.0, ty0 + 5.0, 4.5, 4.5, 2.25, Color::from_rgba8(255, 189, 46, 220), None);
        draw_rounded_rect(pixmap, tx0 + 20.0, ty0 + 5.0, 4.5, 4.5, 2.25, Color::from_rgba8(39, 201, 63, 220), None);

        // Centered app badge monogram.
        let app_short = short_app_name(&cand.app_id, &cand.title);
        let badge_char: String = app_short.chars().next().unwrap_or('W').to_uppercase().collect();
        let badge_sz = 24.0_f32.min(thumb_h - 14.0).max(16.0);
        let bx0 = tx0 + (thumb_w - badge_sz) * 0.5;
        let by0 = ty0 + 12.0 + ((thumb_h - 12.0) - badge_sz) * 0.5;
        let badge_color = app_badge_color(&cand.app_id, accent);
        draw_rounded_rect(
            pixmap,
            bx0,
            by0,
            badge_sz,
            badge_sz,
            6.0,
            Color::from_rgba8(badge_color[0], badge_color[1], badge_color[2], 225),
            None,
        );
        draw_text(
            pixmap,
            &badge_char,
            bx0 + badge_sz * 0.30,
            by0 + badge_sz * 0.14,
            13.0,
            [255, 255, 255, 250],
            font_sys,
            swash,
        );

        // Window title label at bottom of card.
        let max_chars = ((cw - 16.0) / 8.5).max(8.0) as usize;
        let raw_label = if cand.title.is_empty() {
            app_short
        } else {
            cand.title.clone()
        };
        let label = if cand.minimized {
            format!("{} (最小化)", truncate_chars(&raw_label, max_chars.saturating_sub(5)))
        } else {
            truncate_chars(&raw_label, max_chars)
        };
        draw_text(
            pixmap,
            &label,
            cx + 8.0,
            cy + ch - 22.0,
            11.5,
            fg,
            font_sys,
            swash,
        );
    }

    // 5. Footer hint bar.
    let footer = if pw >= 440.0 {
        "←↑↓→ 選択  •  Enter / クリック 配置  •  Shift / Alt 半分  •  Esc 閉じる"
    } else {
        "Enter / クリック 配置  •  Shift/Alt 半分  •  Esc"
    };
    draw_text(
        pixmap,
        footer,
        px + 18.0,
        py + ph - 22.0,
        11.0,
        fg_muted,
        font_sys,
        swash,
    );
}

fn short_app_name(app_id: &str, title: &str) -> String {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return title.trim().to_string();
    }
    trimmed
        .trim_end_matches(".desktop")
        .rsplit('.')
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars <= 1 {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn app_badge_color(app_id: &str, fallback: [u8; 3]) -> [u8; 3] {
    if app_id.is_empty() {
        return fallback;
    }
    let palette: &[[u8; 3]] = &[
        [10, 132, 255],
        [48, 209, 88],
        [255, 159, 10],
        [191, 90, 242],
        [255, 69, 58],
        [100, 210, 255],
        [94, 92, 230],
    ];
    let hash = app_id.bytes().fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    palette[hash % palette.len()]
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    let k = 0.5522848 * r;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn draw_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    fill: Color,
    stroke: Option<(Color, f32)>,
) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        if fill.alpha() > 0.0 {
            paint.set_color(fill);
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some((sc, sw)) = stroke {
            paint.set_color(sc);
            let mut st = Stroke::default();
            st.width = sw;
            pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
        }
    }
}

fn clear_transparent_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.blend_mode = BlendMode::Clear;
        paint.set_color(Color::from_rgba8(0, 0, 0, 0));
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_soft_shadow(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    accent_glow: Option<[u8; 3]>,
) {
    for &(spread, dy, alpha) in &[(10.0_f32, 6.0_f32, 26_u8), (5.0, 3.0, 44), (2.0, 1.5, 64)] {
        draw_rounded_rect(
            pixmap,
            x - spread,
            y - spread + dy,
            w + spread * 2.0,
            h + spread * 2.0,
            r + spread * 0.65,
            Color::from_rgba8(0, 0, 0, alpha),
            None,
        );
    }
    if let Some(ac) = accent_glow {
        for &(spread, alpha) in &[(6.0_f32, 36_u8), (2.5, 76)] {
            draw_rounded_rect(
                pixmap,
                x - spread,
                y - spread,
                w + spread * 2.0,
                h + spread * 2.0,
                r + spread * 0.65,
                Color::from_rgba8(ac[0], ac[1], ac[2], alpha),
                None,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glass_surface(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    fill: Color,
    border: Option<(Color, f32)>,
    specular_alpha: u8,
) {
    draw_rounded_rect(pixmap, x, y, w, h, r, fill, border);
    if specular_alpha > 0 && w > 18.0 && h > 6.0 {
        let inset = r.clamp(6.0, w * 0.35);
        let mut pb = PathBuilder::new();
        pb.move_to(x + inset, y + 1.0);
        pb.line_to(x + w - inset, y + 1.0);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            paint.set_color(Color::from_rgba8(255, 255, 255, specular_alpha));
            let mut st = Stroke::default();
            st.width = 1.0;
            st.line_cap = LineCap::Round;
            pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
        }
    }
}

fn draw_vector_close_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    half: f32,
    stroke_w: f32,
    color: Color,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half, cy - half);
    pb.line_to(cx + half, cy + half);
    pb.move_to(cx + half, cy - half);
    pb.line_to(cx - half, cy + half);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        let mut st = Stroke::default();
        st.width = stroke_w;
        st.line_cap = LineCap::Round;
        pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
    }
}

fn draw_vector_plus_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    half: f32,
    stroke_w: f32,
    color: Color,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half, cy);
    pb.line_to(cx + half, cy);
    pb.move_to(cx, cy - half);
    pb.line_to(cx, cy + half);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        let mut st = Stroke::default();
        st.width = stroke_w;
        st.line_cap = LineCap::Round;
        pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
    }
}

fn draw_close_badge(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    hovered: bool,
    parent_hovered: bool,
) {
    draw_rounded_rect(
        pixmap,
        cx - radius - 1.0,
        cy - radius + 0.5,
        (radius + 1.0) * 2.0,
        (radius + 1.0) * 2.0,
        radius + 1.0,
        Color::from_rgba8(0, 0, 0, 92),
        None,
    );
    let (fill, border_alpha) = if hovered {
        (Color::from_rgba8(255, 69, 58, 246), 220_u8)
    } else if parent_hovered {
        (Color::from_rgba8(44, 48, 60, 244), 196_u8)
    } else {
        (Color::from_rgba8(30, 34, 44, 224), 148_u8)
    };
    draw_rounded_rect(
        pixmap,
        cx - radius,
        cy - radius,
        radius * 2.0,
        radius * 2.0,
        radius,
        fill,
        Some((Color::from_rgba8(255, 255, 255, border_alpha), 1.15)),
    );
    draw_vector_close_icon(
        pixmap,
        cx,
        cy,
        radius * 0.36,
        (radius * 0.16).clamp(1.4, 2.0),
        Color::from_rgba8(255, 255, 255, 248),
    );
}

fn measure_text_width(text: &str, font_size: f32, font_sys: &mut FontSystem) -> f32 {
    if text.is_empty() || font_sys.db().is_empty() || font_sys.get_font_matches(Attrs::new()).is_empty() {
        return text.chars().count() as f32 * font_size * 0.55;
    }
    let mut buffer = Buffer::new(font_sys, Metrics::new(font_size, font_size * 1.25));
    buffer.set_size(font_sys, Some(4096.0), Some(font_size * 2.0));
    buffer.set_text(font_sys, text, Attrs::new(), Shaping::Advanced);
    buffer.shape_until_scroll(font_sys, false);
    buffer
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0.0_f32, f32::max)
}

#[allow(clippy::too_many_arguments)]
fn draw_text_centered(
    pixmap: &mut Pixmap,
    text: &str,
    center_x: f32,
    y: f32,
    font_size: f32,
    color: [u8; 4],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let tw = measure_text_width(text, font_size, font_sys);
    draw_text(pixmap, text, center_x - tw * 0.5, y, font_size, color, font_sys, swash);
}

fn draw_text(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    font_size: f32,
    color: [u8; 4],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    if text.is_empty() || font_sys.db().is_empty() || font_sys.get_font_matches(Attrs::new()).is_empty() {
        return;
    }
    let mut buffer = Buffer::new(font_sys, Metrics::new(font_size, font_size * 1.25));
    buffer.set_size(font_sys, Some(pixmap.width() as f32), Some(pixmap.height() as f32));
    buffer.set_text(font_sys, text, Attrs::new(), Shaping::Advanced);
    buffer.shape_until_scroll(font_sys, false);

    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let tc = TextColor::rgba(color[0], color[1], color[2], color[3]);

    buffer.draw(font_sys, swash, tc, |gx, gy, _gw, _gh, col| {
        let px = gx + x as i32;
        let py = gy + y as i32;
        if px < 0 || py < 0 || px >= w || py >= h {
            return;
        }
        let a = col.a() as f32 / 255.0;
        let idx = ((py * w + px) * 4) as usize;
        if idx + 3 < data.len() {
            let inv = 1.0 - a;
            data[idx] = (col.r() as f32 * a + data[idx] as f32 * inv) as u8;
            data[idx + 1] = (col.g() as f32 * a + data[idx + 1] as f32 * inv) as u8;
            data[idx + 2] = (col.b() as f32 * a + data[idx + 2] as f32 * inv) as u8;
            data[idx + 3] = (255.0 * (a + (data[idx + 3] as f32 / 255.0) * inv)).min(255.0) as u8;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_overview(
    pixmap: &mut Pixmap,
    output_name: &str,
    workspaces: &[WorkspaceSnapshot],
    active_ws: usize,
    windows: &[WindowSnapshot],
    overview_drag: Option<&OverviewDragState>,
    overview_hover: Option<OverviewHoverTarget>,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    // Translucent dark scrim around Spaces bar & margins; live windows punch cleanly through cutouts!
    pixmap.fill(Color::from_rgba8(12, 14, 20, 142));

    let active_drag = overview_drag.filter(|d| d.dragging);
    let active_row = workspaces
        .iter()
        .find(|ws| ws.index == active_ws)
        .map(|ws| ws.row)
        .unwrap_or(0);
    let row_count = workspaces.iter().map(|ws| ws.row + 1).max().unwrap_or(1);
    let non_fs_total = workspaces.iter().filter(|ws| !ws.is_fullscreen_space).count();
    let mut row_spaces: Vec<&WorkspaceSnapshot> = workspaces
        .iter()
        .filter(|ws| ws.row == active_row)
        .collect();
    row_spaces.sort_by_key(|ws| ws.col);

    // Top Spaces bar (active row horizontal desktops) + trailing "+" New Space button.
    let strip = compute_overview_spaces_strip(w, row_spaces.len());
    let pill_w = strip.pill_w;
    let pill_h = strip.pill_h;
    let add_w = strip.add_w;
    let bar_y = strip.bar_y;

    for (col_idx, ws) in row_spaces.iter().enumerate() {
        let (px, _, _, _) = strip.pill_rect(col_idx);
        let flat_i = ws.index;
        let active = flat_i == active_ws;
        let pill_hov = overview_hover == Some(OverviewHoverTarget::StripSpace(col_idx));
        let close_hov = overview_hover == Some(OverviewHoverTarget::StripCloseSpace(col_idx));
        let is_drop_target = active_drag.is_some_and(|d| {
            matches!(
                &d.hovered_target,
                Some(OverviewDropTarget::Workspace {
                    output_name: o,
                    workspace
                }) | Some(OverviewDropTarget::MonitorWorkspace {
                    output_name: o,
                    workspace
                }) if o == output_name && *workspace == flat_i
            )
        });
        let is_valid_target =
            active_drag.is_some_and(|d| !ws.is_fullscreen_space && d.source_workspace != flat_i);
        let (fill, stroke) = if is_drop_target {
            (
                Color::from_rgba8(38, 42, 54, 232),
                Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.5)),
            )
        } else if active {
            (
                Color::from_rgba8(40, 44, 56, 226),
                Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 2.8)),
            )
        } else if pill_hov || close_hov {
            (
                Color::from_rgba8(48, 52, 66, 228),
                Some((Color::from_rgba8(255, 255, 255, 195), 1.6)),
            )
        } else if is_valid_target {
            (
                Color::from_rgba8(38, 41, 50, 224),
                Some((Color::from_rgba8(255, 255, 255, 145), 1.5)),
            )
        } else {
            (
                Color::from_rgba8(36, 40, 50, 214),
                Some((Color::from_rgba8(255, 255, 255, 92), 1.0)),
            )
        };
        draw_glass_surface(pixmap, px, bar_y, pill_w, pill_h, 11.0, fill, stroke, 46);
        if is_drop_target {
            draw_rounded_rect(
                pixmap,
                px,
                bar_y,
                pill_w,
                pill_h,
                11.0,
                Color::from_rgba8(accent[0], accent[1], accent[2], 96),
                None,
            );
            draw_text_centered(
                pixmap,
                "移動",
                px + pill_w * 0.5,
                bar_y + pill_h * 0.5 - 7.0,
                13.0,
                [255, 255, 255, 248],
                font_sys,
                swash,
            );
        }
        // Subtle mini window-count pills inside each Space thumbnail.
        let win_count = windows
            .iter()
            .filter(|win| win.workspace == flat_i && !win.minimized)
            .count();
        if win_count > 0 {
            let badge = format!("{win_count}");
            draw_rounded_rect(
                pixmap,
                px + pill_w - 30.0,
                bar_y + 8.0,
                22.0,
                20.0,
                10.0,
                Color::from_rgba8(255, 255, 255, 38),
                None,
            );
            draw_text_centered(
                pixmap,
                &badge,
                px + pill_w - 19.0,
                bar_y + 11.0,
                11.0,
                [245, 245, 248, 235],
                font_sys,
                swash,
            );
        }
        if !ws.is_fullscreen_space && non_fs_total > 1 {
            let (ccx, ccy) = strip.close_center(col_idx);
            draw_close_badge(pixmap, ccx, ccy, 9.5, close_hov, pill_hov);
        }
        draw_text_centered(
            pixmap,
            &ws.name,
            px + pill_w * 0.5,
            bar_y + pill_h + 7.0,
            13.0,
            [245, 245, 248, 235],
            font_sys,
            swash,
        );
    }

    // Trailing "+" Add Space pill.
    let (add_x, _, _, _) = strip.add_rect();
    let is_add_hov = overview_hover == Some(OverviewHoverTarget::StripAddSpace);
    let is_add_drop_target = active_drag.is_some_and(|d| {
        matches!(
            &d.hovered_target,
            Some(OverviewDropTarget::NewWorkspace { output_name: o }) if o == output_name
        )
    });
    let add_fill = if is_add_hov {
        Color::from_rgba8(58, 63, 76, 224)
    } else {
        Color::from_rgba8(42, 46, 56, 200)
    };
    let add_stroke = if is_add_drop_target {
        Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.5))
    } else if is_add_hov {
        Some((Color::from_rgba8(255, 255, 255, 195), 1.5))
    } else if active_drag.is_some() {
        Some((Color::from_rgba8(255, 255, 255, 145), 1.5))
    } else {
        Some((Color::from_rgba8(255, 255, 255, 90), 1.0))
    };
    draw_glass_surface(pixmap, add_x, bar_y, add_w, pill_h, 11.0, add_fill, add_stroke, 42);
    if is_add_drop_target {
        draw_rounded_rect(
            pixmap,
            add_x,
            bar_y,
            add_w,
            pill_h,
            11.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 108),
            None,
        );
    }
    draw_vector_plus_icon(
        pixmap,
        add_x + add_w * 0.5,
        bar_y + pill_h * 0.5,
        8.5,
        2.0,
        Color::from_rgba8(248, 250, 255, 238),
    );

    // Left-edge vertical row strip (shows all rows vertically + downward "+" button).
    let vstrip = compute_overview_vertical_strip(h, row_count);
    for r in 0..row_count {
        let (vx, vy, vw, vh) = vstrip.pill_rect(r);
        let mut r_spaces: Vec<&WorkspaceSnapshot> =
            workspaces.iter().filter(|ws| ws.row == r).collect();
        r_spaces.sort_by_key(|ws| ws.col);
        let row_win_count: usize = r_spaces
            .iter()
            .map(|rs| {
                windows
                    .iter()
                    .filter(|win| win.workspace == rs.index && !win.minimized)
                    .count()
                    .max(rs.window_count)
            })
            .sum();
        let active_r = r == active_row;
        let v_hov = overview_hover == Some(OverviewHoverTarget::VStripRow(r));
        let v_close_hov = overview_hover == Some(OverviewHoverTarget::VStripCloseRow(r));
        let is_row_drop_target = !active_r
            && active_drag.is_some_and(|d| {
                matches!(
                    &d.hovered_target,
                    Some(OverviewDropTarget::Workspace {
                        output_name: o,
                        workspace
                    }) if o == output_name && r_spaces.iter().any(|rs| rs.index == *workspace)
                )
            });
        let (r_fill, r_stroke) = if is_row_drop_target {
            (
                Color::from_rgba8(38, 41, 50, 236),
                Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.0)),
            )
        } else if active_r {
            (
                Color::from_rgba8(40, 44, 56, 228),
                Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 2.8)),
            )
        } else if v_hov || v_close_hov {
            (
                Color::from_rgba8(46, 50, 64, 228),
                Some((Color::from_rgba8(255, 255, 255, 190), 1.5)),
            )
        } else if active_drag.is_some() {
            (
                Color::from_rgba8(34, 37, 46, 214),
                Some((Color::from_rgba8(255, 255, 255, 135), 1.4)),
            )
        } else {
            (
                Color::from_rgba8(32, 35, 44, 212),
                Some((Color::from_rgba8(255, 255, 255, 84), 1.0)),
            )
        };
        draw_glass_surface(pixmap, vx, vy, vw, vh, 11.0, r_fill, r_stroke, 40);

        let row_lbl = format!("段 {}", r + 1);
        draw_text(
            pixmap,
            &row_lbl,
            vx + 10.0,
            vy + 7.0,
            11.5,
            [245, 245, 248, 238],
            font_sys,
            swash,
        );

        let can_close = row_count > 1 && row_win_count == 0;
        if can_close {
            let (cx, cy) = vstrip.close_center(r);
            draw_close_badge(pixmap, cx, cy, 8.0, v_close_hov, v_hov);
        } else if row_win_count > 0 {
            let badge = format!("{row_win_count}");
            draw_rounded_rect(
                pixmap,
                vx + vw - 26.0,
                vy + 5.0,
                18.0,
                16.0,
                8.0,
                Color::from_rgba8(255, 255, 255, 36),
                None,
            );
            draw_text_centered(
                pixmap,
                &badge,
                vx + vw - 17.0,
                vy + 6.5,
                10.0,
                [245, 245, 248, 230],
                font_sys,
                swash,
            );
        }

        // Miniature horizontal column bars showing the spaces belonging to row `r`.
        let bar_area_y = vy + (vh * 0.44).max(24.0);
        let bar_area_h = (vh - (bar_area_y - vy) - 8.0).clamp(10.0, 24.0);
        let mini_count = r_spaces.len().max(1).min(5);
        let mini_gap = 4.0_f32;
        let mini_w = ((vw - 20.0 - (mini_count.saturating_sub(1)) as f32 * mini_gap)
            / mini_count as f32)
            .clamp(8.0, 26.0);
        for (mi, rs) in r_spaces.iter().take(5).enumerate() {
            let mx = vx + 10.0 + mi as f32 * (mini_w + mini_gap);
            let is_col_active = active_r && rs.index == active_ws;
            let mf = if is_col_active {
                Color::from_rgba8(accent[0], accent[1], accent[2], 215)
            } else if rs.window_count > 0 {
                Color::from_rgba8(255, 255, 255, 110)
            } else {
                Color::from_rgba8(255, 255, 255, 42)
            };
            draw_rounded_rect(pixmap, mx, bar_area_y, mini_w, bar_area_h, 3.5, mf, None);
        }

        if is_row_drop_target {
            draw_rounded_rect(
                pixmap,
                vx,
                vy,
                vw,
                vh,
                11.0,
                Color::from_rgba8(accent[0], accent[1], accent[2], 92),
                None,
            );
            draw_text_centered(
                pixmap,
                "移動",
                vx + vw * 0.5,
                vy + vh * 0.5 - 6.0,
                12.0,
                [255, 255, 255, 250],
                font_sys,
                swash,
            );
        }
    }

    // Downward "+" button below the last row card.
    let (vax, vay, vaw, vah) = vstrip.add_rect();
    let is_vadd_hov = overview_hover == Some(OverviewHoverTarget::VStripAddRow);
    let is_vadd_drop = active_drag.is_some_and(|d| {
        matches!(
            &d.hovered_target,
            Some(OverviewDropTarget::NewWorkspaceRow { output_name: o }) if o == output_name
        )
    });
    let vadd_fill = if is_vadd_hov {
        Color::from_rgba8(58, 63, 76, 224)
    } else {
        Color::from_rgba8(42, 46, 56, 200)
    };
    let vadd_stroke = if is_vadd_drop {
        Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.0))
    } else if is_vadd_hov {
        Some((Color::from_rgba8(255, 255, 255, 195), 1.4))
    } else if active_drag.is_some() {
        Some((Color::from_rgba8(255, 255, 255, 140), 1.4))
    } else {
        Some((Color::from_rgba8(255, 255, 255, 85), 1.0))
    };
    draw_glass_surface(pixmap, vax, vay, vaw, vah, 11.0, vadd_fill, vadd_stroke, 42);
    if is_vadd_drop {
        draw_rounded_rect(
            pixmap,
            vax,
            vay,
            vaw,
            vah,
            11.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 108),
            None,
        );
    }
    draw_vector_plus_icon(
        pixmap,
        vax + vaw * 0.5,
        vay + vah * 0.5,
        7.0,
        1.9,
        Color::from_rgba8(248, 250, 255, 238),
    );

    // Multi-monitor Overview area drop zone highlight (clears left vertical strip).
    let left_margin = OVERVIEW_VSTRIP_X + OVERVIEW_VSTRIP_W + 36.0;
    if active_drag.is_some_and(|d| {
        matches!(
            &d.hovered_target,
            Some(OverviewDropTarget::MonitorWorkspace { output_name: o, .. }) if o == output_name
        )
    }) {
        let drop_x = OVERVIEW_VSTRIP_X + OVERVIEW_VSTRIP_W + 24.0;
        let drop_y = OVERVIEW_BAR_Y + OVERVIEW_PILL_H + 40.0;
        let drop_w = (w - drop_x - 36.0).max(80.0);
        let drop_h = (h - drop_y - 36.0).max(80.0);
        draw_rounded_rect(
            pixmap,
            drop_x,
            drop_y,
            drop_w,
            drop_h,
            18.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 22),
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 210), 2.5)),
        );
    }

    // Per-monitor spread window tiles for active workspace (cutout exposes real live windows behind).
    let visible: Vec<&WindowSnapshot> = windows
        .iter()
        .filter(|win| {
            win.workspace == active_ws
                && !win.minimized
                && !crate::wm::is_desktop_icons_window(&win.app_id)
                && (win.monitor.is_empty() || win.monitor == output_name)
        })
        .collect();
    if visible.is_empty() {
        let center_x = left_margin + (w - left_margin - 60.0).max(160.0) * 0.5;
        draw_text_centered(
            pixmap,
            "開いているウィンドウはありません",
            center_x,
            h * 0.5,
            18.0,
            [230, 230, 235, 200],
            font_sys,
            swash,
        );
        return;
    }

    let total_visible = visible.len();
    for (idx, win) in visible.iter().enumerate() {
        let slot = compute_overview_window_slot(
            w,
            h,
            idx,
            total_visible,
            win.rect.width.max(64) as f32,
            win.rect.height.max(64) as f32,
        );

        if active_drag.is_some_and(|d| d.window_id == win.id) {
            // Keep slot reserved with a muted placeholder while the live preview floats above the overlay.
            draw_rounded_rect(
                pixmap,
                slot.px,
                slot.py,
                slot.pw,
                slot.ph,
                10.0,
                Color::from_rgba8(255, 255, 255, 16),
                Some((Color::from_rgba8(255, 255, 255, 78), 1.5)),
            );
            continue;
        }

        // Clear rounded window aperture so the real GPU window renders cleanly underneath.
        clear_transparent_rounded_rect(pixmap, slot.px + 1.0, slot.py + 1.0, (slot.pw - 2.0).max(2.0), (slot.ph - 2.0).max(2.0), 10.0);

        let border = if win.focused {
            (Color::from_rgba8(accent[0], accent[1], accent[2], 245), 2.5)
        } else {
            (Color::from_rgba8(255, 255, 255, 115), 1.2)
        };
        draw_rounded_rect(
            pixmap,
            slot.px,
            slot.py,
            slot.pw,
            slot.ph,
            10.5,
            Color::from_rgba8(0, 0, 0, 0),
            Some(border),
        );

        // Close circle badge anchored directly to the top-right corner of the scaled window preview.
        draw_close_badge(pixmap, slot.close_x, slot.close_y, 12.0, false, false);

        // Caption pill centered directly beneath the scaled live preview.
        let label = if win.title.is_empty() {
            &win.app_id
        } else {
            &win.title
        };
        let short: String = label.chars().take(30).collect();
        let text_w = measure_text_width(&short, 12.5, font_sys);
        let cap_w = (text_w + 24.0).clamp(90.0, slot.cw);
        let cap_x = slot.px + (slot.pw - cap_w) * 0.5;
        let cap_y = (slot.py + slot.ph + 8.0).min(slot.cy + slot.ch + 6.0);
        draw_rounded_rect(
            pixmap,
            cap_x,
            cap_y,
            cap_w,
            24.0,
            10.0,
            Color::from_rgba8(26, 28, 36, 215),
            Some((Color::from_rgba8(255, 255, 255, 55), 1.0)),
        );
        draw_text_centered(
            pixmap,
            &short,
            cap_x + cap_w * 0.5,
            cap_y + 4.0,
            12.5,
            [248, 248, 250, 240],
            font_sys,
            swash,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_all_workspaces_overview(
    pixmap: &mut Pixmap,
    output_name: &str,
    workspaces: &[WorkspaceSnapshot],
    active_ws: usize,
    windows: &[WindowSnapshot],
    overview_drag: Option<&OverviewDragState>,
    overview_hover: Option<OverviewHoverTarget>,
    appearance: AppearanceMode,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;

    // macOS Mission Control / macOS 26 Liquid Glass vertical gradient backdrop scrim.
    let (top_scrim, bot_scrim) = match appearance {
        AppearanceMode::Light => (
            Color::from_rgba8(26, 30, 42, 142),
            Color::from_rgba8(16, 20, 30, 168),
        ),
        AppearanceMode::Dark => (
            Color::from_rgba8(16, 19, 28, 178),
            Color::from_rgba8(10, 12, 19, 206),
        ),
    };
    if let (Some(full_rect), Some(grad)) = (
        Rect::from_xywh(0.0, 0.0, w, h),
        LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, top_scrim),
                GradientStop::new(1.0, bot_scrim),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ),
    ) {
        let mut paint = Paint::default();
        paint.shader = grad;
        pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
    } else {
        pixmap.fill(bot_scrim);
    }

    // Subtle Liquid Glass header shelf right beneath the 32px Menu Bar.
    let shelf_tint = match appearance {
        AppearanceMode::Light => Color::from_rgba8(255, 255, 255, 16),
        AppearanceMode::Dark => Color::from_rgba8(18, 21, 30, 110),
    };
    if let Some(shelf_rect) = Rect::from_xywh(
        OVERVIEW_LEFT_BAR_W,
        32.0,
        (w - OVERVIEW_LEFT_BAR_W).max(1.0),
        56.0,
    ) {
        let mut paint = Paint::default();
        paint.set_color(shelf_tint);
        pixmap.fill_rect(shelf_rect, &paint, Transform::identity(), None);
    }
    if let Some(hairline) = Rect::from_xywh(
        OVERVIEW_LEFT_BAR_W,
        88.0,
        (w - OVERVIEW_LEFT_BAR_W).max(1.0),
        1.0,
    ) {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(255, 255, 255, 34));
        pixmap.fill_rect(hairline, &paint, Transform::identity(), None);
    }

    let header_center_x = OVERVIEW_LEFT_BAR_W + (w - OVERVIEW_LEFT_BAR_W) * 0.5;
    draw_text_centered(
        pixmap,
        "仮想デスクトップ",
        header_center_x,
        39.0,
        15.5,
        [248, 250, 255, 246],
        font_sys,
        swash,
    );
    draw_text_centered(
        pixmap,
        "クリックで切替  •  ドラッグでウィンドウ移動  •  × で閉じる  •  Esc で終了",
        header_center_x,
        62.0,
        11.5,
        [216, 222, 236, 192],
        font_sys,
        swash,
    );

    let active_drag = overview_drag.filter(|d| d.dragging);
    let grid = compute_all_workspaces_grid(w, h, workspaces);

    // Top-right macOS Liquid Glass "× 閉じる" capsule button.
    let (cbx, cby, cbw, cbh) = grid.close_button;
    let close_ov_hov = overview_hover == Some(OverviewHoverTarget::AllCloseOverview);
    let cb_fill = if close_ov_hov {
        Color::from_rgba8(255, 255, 255, 68)
    } else {
        Color::from_rgba8(255, 255, 255, 36)
    };
    let cb_border = if close_ov_hov {
        Some((Color::from_rgba8(255, 255, 255, 196), 1.3))
    } else {
        Some((Color::from_rgba8(255, 255, 255, 108), 1.0))
    };
    draw_glass_surface(
        pixmap,
        cbx,
        cby,
        cbw,
        cbh,
        cbh * 0.5,
        cb_fill,
        cb_border,
        if close_ov_hov { 112 } else { 72 },
    );
    draw_vector_close_icon(
        pixmap,
        cbx + 21.0,
        cby + cbh * 0.5,
        4.3,
        1.7,
        Color::from_rgba8(250, 252, 255, 245),
    );
    draw_text(
        pixmap,
        "閉じる",
        cbx + 34.0,
        cby + 7.5,
        12.5,
        [250, 252, 255, 246],
        font_sys,
        swash,
    );

    let row_count = workspaces.iter().map(|ws| ws.row + 1).max().unwrap_or(1);
    let active_row = workspaces
        .iter()
        .find(|ws| ws.index == active_ws)
        .map(|ws| ws.row)
        .unwrap_or(0);
    let non_fs_total = workspaces.iter().filter(|ws| !ws.is_fullscreen_space).count();

    for &(row, lx, ly) in &grid.row_labels {
        let is_active_row = row == active_row;
        let pill_w = 58.0_f32;
        let pill_h = 26.0_f32;
        let row_fill = if is_active_row {
            Color::from_rgba8(255, 255, 255, 44)
        } else {
            Color::from_rgba8(255, 255, 255, 22)
        };
        let row_border = if is_active_row {
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 210), 1.2))
        } else {
            Some((Color::from_rgba8(255, 255, 255, 74), 1.0))
        };
        draw_glass_surface(pixmap, lx, ly, pill_w, pill_h, 13.0, row_fill, row_border, 62);
        if is_active_row {
            draw_rounded_rect(
                pixmap,
                lx + 6.0,
                ly + 7.0,
                3.0,
                12.0,
                1.5,
                Color::from_rgba8(accent[0], accent[1], accent[2], 255),
                None,
            );
        }
        let lbl = format!("段 {}", row + 1);
        draw_text(
            pixmap,
            &lbl,
            lx + 15.0,
            ly + 5.5,
            12.5,
            [244, 247, 255, if is_active_row { 248 } else { 216 }],
            font_sys,
            swash,
        );
    }

    // Empty multi-space row close button below the row pill (single-space rows close via cell "×").
    for &(row, rcx, rcy, rr) in &grid.row_close_buttons {
        let row_spaces: Vec<&WorkspaceSnapshot> =
            workspaces.iter().filter(|ws| ws.row == row).collect();
        let row_win_count: usize = row_spaces
            .iter()
            .map(|rs| {
                windows
                    .iter()
                    .filter(|win| win.workspace == rs.index && !win.minimized)
                    .count()
                    .max(rs.window_count)
            })
            .sum();
        if row_count > 1 && row_spaces.len() >= 2 && row_win_count == 0 {
            let r_hov = overview_hover == Some(OverviewHoverTarget::AllCloseRow(row));
            draw_close_badge(pixmap, rcx, rcy, rr, r_hov, false);
        }
    }

    for cell in &grid.cells {
        let ws_opt = workspaces.iter().find(|ws| ws.index == cell.flat_index);
        let is_fs = ws_opt.is_some_and(|ws| ws.is_fullscreen_space);
        let ws_name = ws_opt.map(|ws| ws.name.as_str()).unwrap_or("Desktop");
        let active = cell.flat_index == active_ws;
        let cell_hov = overview_hover == Some(OverviewHoverTarget::AllCell(cell.flat_index));
        let close_hov =
            overview_hover == Some(OverviewHoverTarget::AllCloseWorkspace(cell.flat_index));
        let is_drop_target = active_drag.is_some_and(|d| {
            matches!(
                &d.hovered_target,
                Some(OverviewDropTarget::Workspace {
                    output_name: o,
                    workspace
                }) if o == output_name && *workspace == cell.flat_index
            )
        });
        let is_valid_target =
            active_drag.is_some_and(|d| !is_fs && d.source_workspace != cell.flat_index);

        // Multi-layer macOS soft drop shadow + optional accent glow.
        draw_soft_shadow(
            pixmap,
            cell.x,
            cell.y,
            cell.w,
            cell.h,
            13.5,
            (active || is_drop_target).then_some(accent),
        );

        // Anti-aliased rounded cutout so wallpaper & live scaled windows render cleanly inside the frame.
        clear_transparent_rounded_rect(
            pixmap,
            cell.x + 1.5,
            cell.y + 1.5,
            (cell.w - 3.0).max(4.0),
            (cell.h - 3.0).max(4.0),
            12.5,
        );

        let stroke = if is_drop_target {
            (Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.2)
        } else if active {
            (Color::from_rgba8(accent[0], accent[1], accent[2], 255), 2.6)
        } else if cell_hov || close_hov {
            (Color::from_rgba8(255, 255, 255, 208), 1.8)
        } else if is_valid_target {
            (Color::from_rgba8(255, 255, 255, 165), 1.6)
        } else {
            (Color::from_rgba8(255, 255, 255, 96), 1.2)
        };
        draw_rounded_rect(
            pixmap,
            cell.x,
            cell.y,
            cell.w,
            cell.h,
            13.5,
            Color::from_rgba8(0, 0, 0, 0),
            Some(stroke),
        );
        if active && !is_drop_target && cell.w > 16.0 && cell.h > 16.0 {
            draw_rounded_rect(
                pixmap,
                cell.x + 2.5,
                cell.y + 2.5,
                cell.w - 5.0,
                cell.h - 5.0,
                11.5,
                Color::from_rgba8(0, 0, 0, 0),
                Some((Color::from_rgba8(255, 255, 255, 92), 1.0)),
            );
        }

        // Placeholder if the user is dragging a window belonging to this workspace.
        if let Some(drag) = active_drag.filter(|d| d.source_workspace == cell.flat_index) {
            if let Some(win) = windows.iter().find(|w| w.id == drag.window_id) {
                let mon_geo = RectI32::new(0, 0, w.round() as i32, h.round() as i32);
                let (px, py, pw, ph, _) = compute_window_rect_in_cell(cell, win.rect, mon_geo);
                draw_rounded_rect(
                    pixmap,
                    px,
                    py,
                    pw,
                    ph,
                    5.0,
                    Color::from_rgba8(255, 255, 255, 28),
                    Some((Color::from_rgba8(255, 255, 255, 110), 1.2)),
                );
            }
        }

        if is_drop_target {
            draw_rounded_rect(
                pixmap,
                cell.x,
                cell.y,
                cell.w,
                cell.h,
                13.5,
                Color::from_rgba8(accent[0], accent[1], accent[2], 78),
                None,
            );
            draw_glass_surface(
                pixmap,
                cell.x + cell.w * 0.5 - 32.0,
                cell.y + cell.h * 0.5 - 14.0,
                64.0,
                28.0,
                14.0,
                Color::from_rgba8(22, 26, 36, 210),
                Some((Color::from_rgba8(255, 255, 255, 140), 1.0)),
                80,
            );
            draw_text_centered(
                pixmap,
                "移動",
                cell.x + cell.w * 0.5,
                cell.y + cell.h * 0.5 - 7.0,
                13.0,
                [255, 255, 255, 250],
                font_sys,
                swash,
            );
        }

        // macOS Mission Control close badge on top-left corner of each closable desktop card.
        if !is_fs && non_fs_total > 1 {
            let (ccx, ccy) = cell.close_center();
            draw_close_badge(pixmap, ccx, ccy, 11.0, close_hov, cell_hov);
        }

        let win_count = windows
            .iter()
            .filter(|win| {
                win.workspace == cell.flat_index
                    && !win.minimized
                    && !crate::wm::is_desktop_icons_window(&win.app_id)
            })
            .count();
        if win_count > 0 {
            let badge = format!("{win_count}");
            draw_rounded_rect(
                pixmap,
                cell.x + cell.w - 30.0,
                cell.y + 8.0,
                22.0,
                19.0,
                9.5,
                Color::from_rgba8(20, 24, 34, 206),
                Some((Color::from_rgba8(255, 255, 255, 96), 0.9)),
            );
            draw_text_centered(
                pixmap,
                &badge,
                cell.x + cell.w - 19.0,
                cell.y + 10.0,
                10.5,
                [248, 250, 255, 242],
                font_sys,
                swash,
            );
        }

        if active {
            let tw = measure_text_width(ws_name, 12.0, font_sys);
            let lw = (tw + 22.0).clamp(64.0, cell.w);
            let lx0 = cell.x + (cell.w - lw) * 0.5;
            let ly0 = cell.y + cell.h + 5.0;
            draw_glass_surface(
                pixmap,
                lx0,
                ly0,
                lw,
                22.0,
                11.0,
                Color::from_rgba8(accent[0], accent[1], accent[2], 125),
                Some((Color::from_rgba8(255, 255, 255, 148), 1.0)),
                84,
            );
            draw_text_centered(
                pixmap,
                ws_name,
                cell.x + cell.w * 0.5,
                ly0 + 4.0,
                12.0,
                [255, 255, 255, 250],
                font_sys,
                swash,
            );
        } else {
            draw_text_centered(
                pixmap,
                ws_name,
                cell.x + cell.w * 0.5,
                cell.y + cell.h + 8.0,
                12.0,
                [238, 242, 252, if cell_hov { 248 } else { 222 }],
                font_sys,
                swash,
            );
        }
    }

    // Per-row right "+" buttons (Liquid Glass capsule card).
    for &(row, ax, ay, aw, ah) in &grid.row_add_buttons {
        let is_drag_hover = active_drag.is_some_and(|d| {
            matches!(
                &d.hovered_target,
                Some(OverviewDropTarget::NewWorkspaceInRow {
                    output_name: o,
                    row: r
                }) if o == output_name && *r == row
            )
        });
        let is_hov = overview_hover == Some(OverviewHoverTarget::AllAddInRow(row));
        let fill = if is_hov {
            Color::from_rgba8(255, 255, 255, 52)
        } else {
            Color::from_rgba8(255, 255, 255, 26)
        };
        let stroke = if is_drag_hover {
            Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.0))
        } else if is_hov {
            Some((Color::from_rgba8(255, 255, 255, 196), 1.5))
        } else if active_drag.is_some() {
            Some((Color::from_rgba8(255, 255, 255, 145), 1.4))
        } else {
            Some((Color::from_rgba8(255, 255, 255, 92), 1.0))
        };
        draw_glass_surface(
            pixmap,
            ax,
            ay,
            aw,
            ah,
            13.5,
            fill,
            stroke,
            if is_hov { 96 } else { 54 },
        );
        if is_drag_hover {
            draw_rounded_rect(
                pixmap,
                ax,
                ay,
                aw,
                ah,
                13.5,
                Color::from_rgba8(accent[0], accent[1], accent[2], 96),
                None,
            );
        }
        draw_vector_plus_icon(
            pixmap,
            ax + aw * 0.5,
            ay + ah * 0.5,
            8.5,
            2.1,
            Color::from_rgba8(248, 250, 255, 240),
        );
    }

    // Bottom downward "+" row button (Liquid Glass pill).
    let (bx, by, bw, bh) = grid.add_row_button;
    let is_add_row_drag = active_drag.is_some_and(|d| {
        matches!(
            &d.hovered_target,
            Some(OverviewDropTarget::NewWorkspaceRow { output_name: o }) if o == output_name
        )
    });
    let is_add_row_hov = overview_hover == Some(OverviewHoverTarget::AllAddRow);
    let add_row_fill = if is_add_row_hov {
        Color::from_rgba8(255, 255, 255, 56)
    } else {
        Color::from_rgba8(255, 255, 255, 30)
    };
    let add_row_stroke = if is_add_row_drag {
        Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 3.0))
    } else if is_add_row_hov {
        Some((Color::from_rgba8(255, 255, 255, 196), 1.4))
    } else if active_drag.is_some() {
        Some((Color::from_rgba8(255, 255, 255, 145), 1.4))
    } else {
        Some((Color::from_rgba8(255, 255, 255, 96), 1.0))
    };
    draw_glass_surface(
        pixmap,
        bx,
        by,
        bw,
        bh,
        14.0,
        add_row_fill,
        add_row_stroke,
        if is_add_row_hov { 104 } else { 64 },
    );
    if is_add_row_drag {
        draw_rounded_rect(
            pixmap,
            bx,
            by,
            bw,
            bh,
            14.0,
            Color::from_rgba8(accent[0], accent[1], accent[2], 96),
            None,
        );
    }
    let add_row_lbl = "下に新しい段を追加";
    let lbl_w = measure_text_width(add_row_lbl, 13.0, font_sys);
    let total_inner_w = 18.0 + lbl_w;
    let inner_x0 = bx + (bw - total_inner_w) * 0.5;
    draw_vector_plus_icon(
        pixmap,
        inner_x0 + 5.5,
        by + bh * 0.5,
        5.0,
        1.8,
        Color::from_rgba8(248, 250, 255, 242),
    );
    draw_text(
        pixmap,
        add_row_lbl,
        inner_x0 + 18.0,
        by + (bh - 15.0) * 0.5 - 1.0,
        13.0,
        [248, 250, 255, 242],
        font_sys,
        swash,
    );
}

fn draw_app_grid(
    pixmap: &mut Pixmap,
    page: usize,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let w = pixmap.width() as f32;
    pixmap.fill(Color::from_rgba8(14, 16, 22, 185));

    // Page indicators at top below 32px Menu Bar (matching 03-app-grid-page-indicators-top.patch).
    let dot_count = 3;
    let total_w = dot_count as f32 * 22.0 - 12.0;
    let sx = (w - total_w) * 0.5;
    for i in 0..dot_count {
        let color = if i == page % dot_count {
            Color::from_rgba8(accent[0], accent[1], accent[2], 255)
        } else {
            Color::from_rgba8(255, 255, 255, 110)
        };
        draw_rounded_rect(pixmap, sx + i as f32 * 22.0, 52.0, 10.0, 10.0, 5.0, color, None);
    }
    draw_text_centered(
        pixmap,
        "アプリケーション (Esc で閉じる / Super+Space で検索)",
        w * 0.5,
        84.0,
        16.0,
        [240, 242, 248, 230],
        font_sys,
        swash,
    );
}

fn draw_switcher(
    pixmap: &mut Pixmap,
    windows: &[WindowSnapshot],
    selected: usize,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    if windows.is_empty() {
        return;
    }
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let max_shown = 8usize;
    let active = selected % windows.len();
    let window_start = if windows.len() <= max_shown {
        0
    } else if active < max_shown / 2 {
        0
    } else if active + (max_shown - max_shown / 2) >= windows.len() {
        windows.len() - max_shown
    } else {
        active - max_shown / 2
    };
    let slice = &windows[window_start..(window_start + max_shown).min(windows.len())];
    let shown = slice.len();
    let item_w = 136.0_f32;
    let item_h = 104.0_f32;
    let pad = 20.0_f32;
    let box_w = shown as f32 * item_w + pad * 2.0;
    let box_h = item_h + pad * 2.0 + 18.0;
    let bx = (w - box_w) * 0.5;
    let by = (h - box_h) * 0.5;

    draw_rounded_rect(
        pixmap,
        bx,
        by,
        box_w,
        box_h,
        24.0,
        Color::from_rgba8(32, 35, 43, 232),
        Some((Color::from_rgba8(255, 255, 255, 75), 1.0)),
    );
    for (local_i, win) in slice.iter().enumerate() {
        let abs_i = window_start + local_i;
        let ix = bx + pad + local_i as f32 * item_w + 6.0;
        let iy = by + pad;
        let iw = item_w - 12.0;
        if abs_i == active {
            draw_rounded_rect(
                pixmap,
                ix,
                iy,
                iw,
                item_h,
                14.0,
                Color::from_rgba8(accent[0], accent[1], accent[2], 95),
                Some((Color::from_rgba8(accent[0], accent[1], accent[2], 255), 2.0)),
            );
        }
        // App monogram icon badge (macOS App Switcher card style).
        let badge_sz = 44.0_f32;
        let badge_x = ix + (iw - badge_sz) * 0.5;
        let badge_y = iy + 12.0;
        draw_rounded_rect(
            pixmap,
            badge_x,
            badge_y,
            badge_sz,
            badge_sz,
            12.0,
            Color::from_rgba8(255, 255, 255, 28),
            Some((Color::from_rgba8(255, 255, 255, 60), 1.0)),
        );
        let raw_name = if win.app_id.is_empty() {
            win.title.as_str()
        } else {
            win.app_id.rsplit('.').next().unwrap_or(&win.app_id)
        };
        let mono: String = raw_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "A".to_string());
        draw_text_centered(
            pixmap,
            &mono,
            badge_x + badge_sz * 0.5,
            badge_y + 9.0,
            20.0,
            [248, 248, 252, 245],
            font_sys,
            swash,
        );

        let name: String = if win.title.is_empty() {
            raw_name.chars().take(12).collect()
        } else {
            win.title.chars().take(12).collect()
        };
        draw_text_centered(
            pixmap,
            &name,
            ix + iw * 0.5,
            iy + 68.0,
            12.5,
            [248, 248, 252, 245],
            font_sys,
            swash,
        );
    }
    if windows.len() > max_shown {
        let footer = format!("{} / {}", active + 1, windows.len());
        draw_text_centered(
            pixmap,
            &footer,
            bx + box_w * 0.5,
            by + box_h - 20.0,
            11.5,
            [220, 224, 232, 195],
            font_sys,
            swash,
        );
    }
}

fn weekday_ja_lock(w: Weekday) -> &'static str {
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

fn draw_lock_screen(
    pixmap: &mut Pixmap,
    state: &OverlayState,
    accent: [u8; 3],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    pixmap.fill(Color::from_rgba8(14, 16, 22, 212));

    // macOS 26/27 Lock Screen: Date ABOVE large Clock near top-center, keeping center wallpaper clear.
    let now = chrono::Local::now();
    let date = format!(
        "{}月{}日 {}",
        now.month(),
        now.day(),
        weekday_ja_lock(now.weekday())
    );
    let clock = now.format("%H:%M").to_string();

    let date_y = (h * 0.11).clamp(56.0, 140.0);
    let clock_y = date_y + 30.0;
    draw_text_centered(
        pixmap,
        &date,
        w * 0.5,
        date_y,
        22.0,
        [242, 244, 250, 230],
        font_sys,
        swash,
    );
    draw_text_centered(
        pixmap,
        &clock,
        w * 0.5,
        clock_y,
        92.0,
        [255, 255, 255, 252],
        font_sys,
        swash,
    );

    // Bottom-center macOS login cluster: Avatar + User Name + Password Pill.
    let user = std::env::var("USER").unwrap_or_else(|_| "takeshi".to_string());
    let initial: String = user
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "R".to_string());

    let avatar_sz = 52.0_f32;
    let avatar_x = (w - avatar_sz) * 0.5;
    let avatar_y = (h * 0.72).min(h - 196.0).max(clock_y + 130.0);
    draw_rounded_rect(
        pixmap,
        avatar_x,
        avatar_y,
        avatar_sz,
        avatar_sz,
        avatar_sz * 0.5,
        Color::from_rgba8(255, 255, 255, 42),
        Some((Color::from_rgba8(255, 255, 255, 110), 1.2)),
    );
    draw_text_centered(
        pixmap,
        &initial,
        w * 0.5,
        avatar_y + 12.0,
        22.0,
        [255, 255, 255, 245],
        font_sys,
        swash,
    );
    draw_text_centered(
        pixmap,
        &user,
        w * 0.5,
        avatar_y + avatar_sz + 8.0,
        15.0,
        [248, 248, 252, 238],
        font_sys,
        swash,
    );

    let pw_w = 260.0_f32;
    let pw_h = 40.0_f32;
    let pw_x = (w - pw_w) * 0.5;
    let pw_y = avatar_y + avatar_sz + 36.0;
    draw_rounded_rect(
        pixmap,
        pw_x,
        pw_y,
        pw_w,
        pw_h,
        20.0,
        Color::from_rgba8(255, 255, 255, 42),
        Some((Color::from_rgba8(accent[0], accent[1], accent[2], 195), 1.5)),
    );
    let dots = if state.lock_verifying {
        "認証中…".to_string()
    } else if state.lock_password.is_empty() {
        "パスワードを入力".to_string()
    } else {
        "●".repeat(state.lock_password.chars().count().min(20))
    };
    draw_text_centered(
        pixmap,
        &dots,
        w * 0.5,
        pw_y + 11.0,
        14.5,
        [255, 255, 255, 235],
        font_sys,
        swash,
    );

    if let Some(err) = &state.lock_error {
        draw_text_centered(
            pixmap,
            err,
            w * 0.5,
            pw_y + pw_h + 10.0,
            13.5,
            [255, 110, 110, 245],
            font_sys,
            swash,
        );
    }

    // Keep unused Rect warning suppressed cleanly.
    let _ = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);
}

// --- Minimal libpam FFI for Lock Screen verification ---
#[repr(C)]
struct PamHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = extern "C" fn(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: PamConvFn,
    appdata_ptr: *mut c_void,
}

const PAM_SUCCESS: c_int = 0;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;

#[link(name = "pam")]
extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
}

extern "C" fn pam_conv_cb(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || resp.is_null() {
        return 19; // PAM_CONV_ERR
    }
    unsafe {
        let replies = libc::calloc(num_msg as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if replies.is_null() {
            return 19;
        }
        let pw_cstr = CStr::from_ptr(appdata_ptr as *const c_char);
        for i in 0..num_msg as isize {
            let m = *msg.offset(i);
            if !m.is_null() && ((*m).msg_style == PAM_PROMPT_ECHO_OFF || (*m).msg_style == PAM_PROMPT_ECHO_ON) {
                (*replies.offset(i)).resp = libc::strdup(pw_cstr.as_ptr());
            }
        }
        *resp = replies;
    }
    PAM_SUCCESS
}

pub fn verify_pam_password(user: &str, password: &str) -> bool {
    let Ok(c_user) = CString::new(user) else {
        return false;
    };
    let Ok(c_pw) = CString::new(password) else {
        return false;
    };
    for service in ["login"] {
        let Ok(c_svc) = CString::new(service) else {
            continue;
        };
        let conv = PamConv {
            conv: pam_conv_cb,
            appdata_ptr: c_pw.as_ptr() as *mut c_void,
        };
        let mut pamh: *mut PamHandle = std::ptr::null_mut();
        unsafe {
            if pam_start(c_svc.as_ptr(), c_user.as_ptr(), &conv, &mut pamh) != PAM_SUCCESS {
                continue;
            }
            let auth = pam_authenticate(pamh, 0);
            pam_end(pamh, auth);
            if auth == PAM_SUCCESS {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_snap_assist_and_snap_layouts_with_output_offset() {
        let mut ov = OverlayState::default();
        let out_geo = RectI32::new(1920, 0, 1920, 1080);
        let wa = RectI32::new(1920, 28, 1920, 972);
        let right = RectI32::new(2880, 28, 960, 972);
        ov.tiling_popup = Some(TilingPopupOverlay {
            monitor_name: "DP-2".into(),
            workarea: wa,
            free_rect: right,
            target_rect: right,
            candidates: vec![
                TilingPopupCandidate {
                    window_id: 10,
                    app_id: "org.ringo.FilesRs".into(),
                    title: "ホーム".into(),
                    workspace: 0,
                    minimized: false,
                    aspect_ratio: 1.5,
                },
                TilingPopupCandidate {
                    window_id: 11,
                    app_id: "org.gnome.Console".into(),
                    title: "端末".into(),
                    workspace: 0,
                    minimized: false,
                    aspect_ratio: 1.4,
                },
            ],
            selected_index: 0,
            shift_held: false,
            alt_held: false,
        });
        ov.bump();

        let mut font_sys = FontSystem::new();
        let mut swash = SwashCache::new();

        // Secondary monitor should NOT render DP-2's Snap Assist popup.
        let other = ov.ensure_rasterized(
            "HDMI-A-1",
            RectI32::new(0, 0, 1920, 1080),
            AppearanceMode::Dark,
            &[],
            0,
            &[],
            "#0a84ff",
            &mut font_sys,
            &mut swash,
        );
        assert!(other.is_none());

        // Primary monitor DP-2 (at x=1920) should rasterize non-empty pixels in its right half!
        let surf = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &[],
                0,
                &[],
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("DP-2 popup surface");
        let v1 = surf.version;
        let right_half_non_zero = surf
            .rgba
            .chunks_exact(4)
            .enumerate()
            .any(|(i, px)| (i as u32 % surf.width) >= 960 && px[3] > 0);
        assert!(right_half_non_zero, "Snap Assist should draw inside DP-2 local right half");

        // Second call with unchanged state must hit cache without bumping version!
        let surf2 = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &[],
                0,
                &[],
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("cached DP-2 surface");
        assert_eq!(surf2.version, v1);

        // Clearing popup immediately frees cached pixmap.
        ov.tiling_popup = None;
        ov.clear_cache_if_idle();
        assert!(!ov.any_active());
    }

    #[test]
    fn overview_slot_anchors_close_badge_to_scaled_preview_and_clears_menu_bar() {
        let slot = compute_overview_window_slot(1920.0, 1080.0, 0, 2, 1200.0, 800.0);
        assert!(OVERVIEW_BAR_Y >= 48.0, "Spaces strip must clear 32px Menu Bar");
        assert!(slot.cy > OVERVIEW_BAR_Y + OVERVIEW_PILL_H);
        assert!(slot.px >= slot.cx && slot.px + slot.pw <= slot.cx + slot.cw + 0.5);
        assert!(slot.py >= slot.cy && slot.py + slot.ph <= slot.cy + slot.ch + 0.5);
        assert!((slot.close_x - (slot.px + slot.pw - 2.0)).abs() <= 1.0);
        assert!((slot.close_y - (slot.py + 2.0)).abs() <= 1.0);
    }

    #[test]
    fn overview_spaces_strip_hit_testing_covers_pills_labels_and_add_button() {
        let strip = compute_overview_spaces_strip(1920.0, 2);
        let (p0x, p0y, p0w, p0h) = strip.pill_rect(0);
        let (p1x, p1y, p1w, p1h) = strip.pill_rect(1);
        let (ax, ay, aw, ah) = strip.add_rect();

        // Click hits exact pills and "+" button.
        assert_eq!(
            strip.hit_test_click(p0x + p0w * 0.5, p0y + p0h * 0.5),
            Some(OverviewStripHit::Space(0))
        );
        assert_eq!(
            strip.hit_test_click(p1x + p1w * 0.5, p1y + p1h * 0.5),
            Some(OverviewStripHit::Space(1))
        );
        assert_eq!(
            strip.hit_test_click(ax + aw * 0.5, ay + ah * 0.5),
            Some(OverviewStripHit::AddSpace)
        );
        // Click below the pill label is a miss.
        assert_eq!(strip.hit_test_click(p0x + p0w * 0.5, p0y + p0h + 16.0), None);

        // Drop hit-testing forgives the label area below the pill and small horizontal margins.
        assert_eq!(
            strip.hit_test_drop(p0x + p0w * 0.5, p0y + p0h + 16.0),
            Some(OverviewStripHit::Space(0))
        );
        assert_eq!(
            strip.hit_test_drop(p1x - 4.0, p1y + p1h * 0.5),
            Some(OverviewStripHit::Space(1))
        );
        assert_eq!(
            strip.hit_test_drop(ax + aw + 4.0, ay + ah * 0.5),
            Some(OverviewStripHit::AddSpace)
        );
        assert_eq!(
            strip.hit_test_drop(p0x + p0w + 8.0, p0y + p0h * 0.5),
            None
        );

        let crowded = compute_overview_spaces_strip(1024.0, 12);
        assert!(
            crowded.start_x >= OVERVIEW_LEFT_BAR_W + 24.0,
            "Crowded top Spaces strip ({}) must clear 32px left bar and 20px corner fillet",
            crowded.start_x
        );
    }

    #[test]
    fn overview_drag_cache_invalidates_only_on_visual_state_changes() {
        let mut ov = OverlayState::default();
        ov.overview_active = true;
        let out_geo = RectI32::new(0, 0, 1920, 1080);
        let workspaces = vec![
            WorkspaceSnapshot {
                index: 0,
                row: 0,
                col: 0,
                name: "Desktop 1".into(),
                is_fullscreen_space: false,
                window_count: 1,
            },
            WorkspaceSnapshot {
                index: 1,
                row: 0,
                col: 1,
                name: "Desktop 2".into(),
                is_fullscreen_space: false,
                window_count: 0,
            },
        ];
        let win = WindowSnapshot {
            id: 42,
            app_id: "org.ringo.Terminal".into(),
            title: "Terminal".into(),
            wm_class: String::new(),
            wm_class_instance: String::new(),
            pid: None,
            workspace: 0,
            monitor: "DP-2".into(),
            rect: RectI32::new(100, 100, 1000, 700),
            focused: true,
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
        };
        let mut font_sys = FontSystem::new();
        let mut swash = SwashCache::new();

        // Baseline (not dragging): preview slot cutout must be transparent.
        let slot = compute_overview_window_slot(1920.0, 1080.0, 0, 1, 1000.0, 700.0);
        let cx = (slot.px + slot.pw * 0.5) as u32;
        let cy = (slot.py + slot.ph * 0.5) as u32;
        let s0 = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &workspaces,
                0,
                std::slice::from_ref(&win),
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("baseline overview surface");
        let v0 = s0.version;
        let center_idx = ((cy * s0.width + cx) * 4) as usize;
        assert_eq!(s0.rgba[center_idx + 3], 0, "idle overview slot must punch transparent cutout");

        // Actively dragging with pointer moving (no target change) must re-rasterize once, then HIT cache.
        ov.overview_drag = Some(OverviewDragState {
            window_id: 42,
            source_output: "DP-2".into(),
            source_workspace: 0,
            start_pointer: (500.0, 500.0),
            current_pointer: (520.0, 520.0),
            grab_offset: (0.0, 0.0),
            base_scale: slot.scale,
            dragging: true,
            hovered_target: None,
        });
        let s1 = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &workspaces,
                0,
                std::slice::from_ref(&win),
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("dragging overview surface");
        let v1 = s1.version;
        assert_ne!(v1, v0);
        assert!(
            s1.rgba[center_idx + 3] > 0,
            "dragged window slot must render placeholder instead of transparent cutout"
        );

        ov.overview_drag.as_mut().unwrap().current_pointer = (640.0, 380.0);
        let s2 = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &workspaces,
                0,
                std::slice::from_ref(&win),
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("cached dragging overview surface");
        assert_eq!(s2.version, v1, "pointer-only motion must hit overlay raster cache");

        // Changing hovered drop target must invalidate cache and highlight target pill.
        ov.overview_drag.as_mut().unwrap().hovered_target =
            Some(OverviewDropTarget::Workspace {
                output_name: "DP-2".into(),
                workspace: 1,
            });
        let s3 = ov
            .ensure_rasterized(
                "DP-2",
                out_geo,
                AppearanceMode::Dark,
                &workspaces,
                0,
                std::slice::from_ref(&win),
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("highlighted drop target surface");
        assert_ne!(s3.version, v1);
    }

    #[test]
    fn lock_screen_rasterizes_macos_top_clock_and_bottom_login_pill() {
        let mut ov = OverlayState::default();
        ov.locked = true;
        ov.bump();
        let mut font_sys = FontSystem::new();
        let mut swash = SwashCache::new();
        let surf = ov
            .ensure_rasterized(
                "DP-2",
                RectI32::new(0, 0, 1920, 1080),
                AppearanceMode::Dark,
                &[],
                0,
                &[],
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("lock screen surface");
        assert_eq!((surf.width, surf.height), (1920, 1080));
        // Password pill at bottom center (y ~= 0.72 * 1080 + 88 = 865) should have brighter pill pixels than scrim.
        let pill_idx = ((880 * 1920 + 960) * 4) as usize;
        assert!(surf.rgba[pill_idx] > 14);
    }

    #[test]
    fn overview_vertical_strip_clears_top_bar_and_hits_rows_close_and_add() {
        let vstrip = compute_overview_vertical_strip(1080.0, 2);
        assert!(
            vstrip.x >= OVERVIEW_LEFT_BAR_W + 24.0,
            "Vertical row strip (x={}) must clear 32px left bar and 20px corner fillet",
            vstrip.x
        );
        assert!(
            !vstrip.contains_scroll_area(16.0, vstrip.start_y + 20.0),
            "Left bar region (x < 32) must stay excluded from vstrip wheel scroll area"
        );
        assert!(vstrip.start_y >= OVERVIEW_BAR_Y + OVERVIEW_PILL_H + 40.0);
        let (r0x, r0y, r0w, r0h) = vstrip.pill_rect(0);
        let (r1x, r1y, r1w, r1h) = vstrip.pill_rect(1);
        let (ax, ay, aw, ah) = vstrip.add_rect();

        assert_eq!(
            vstrip.hit_test_click(r0x + r0w * 0.5, r0y + r0h * 0.5, &[false, true]),
            Some(OverviewVerticalStripHit::Row(0))
        );
        let (cx, cy) = vstrip.close_center(1);
        assert_eq!(
            vstrip.hit_test_click(cx, cy, &[false, true]),
            Some(OverviewVerticalStripHit::CloseRow(1))
        );
        assert_eq!(
            vstrip.hit_test_click(r1x + r1w * 0.4, r1y + r1h * 0.5, &[false, true]),
            Some(OverviewVerticalStripHit::Row(1))
        );
        assert_eq!(
            vstrip.hit_test_click(ax + aw * 0.5, ay + ah * 0.5, &[false, true]),
            Some(OverviewVerticalStripHit::AddRow)
        );
        assert_eq!(
            vstrip.hit_test_drop(r1x + r1w * 0.5, r1y + r1h * 0.5),
            Some(OverviewVerticalStripHit::Row(1))
        );
        assert_eq!(
            vstrip.hit_test_drop(ax + aw * 0.5, ay + ah * 0.5),
            Some(OverviewVerticalStripHit::AddRow)
        );
    }

    #[test]
    fn all_workspaces_grid_positions_rows_columns_and_punches_transparent_apertures() {
        let workspaces = vec![
            WorkspaceSnapshot {
                index: 0,
                row: 0,
                col: 0,
                name: "Desktop 1-1".into(),
                is_fullscreen_space: false,
                window_count: 1,
            },
            WorkspaceSnapshot {
                index: 1,
                row: 0,
                col: 1,
                name: "Desktop 1-2".into(),
                is_fullscreen_space: false,
                window_count: 0,
            },
            WorkspaceSnapshot {
                index: 2,
                row: 1,
                col: 0,
                name: "Desktop 2-1".into(),
                is_fullscreen_space: false,
                window_count: 0,
            },
        ];
        let grid = compute_all_workspaces_grid(1920.0, 1080.0, &workspaces);
        assert_eq!(grid.cells.len(), 3);
        assert_eq!(grid.row_add_buttons.len(), 2);
        for &(_, lx, _) in &grid.row_labels {
            assert!(
                lx >= OVERVIEW_LEFT_BAR_W + 24.0,
                "AllWorkspaces row label (lx={lx}) must clear 32px left bar"
            );
        }
        for cell in &grid.cells {
            assert!(
                cell.x >= OVERVIEW_LEFT_BAR_W + 24.0,
                "AllWorkspaces cell (x={}) must clear 32px left bar",
                cell.x
            );
        }
        let c0 = grid.cell_for_workspace(0).unwrap();
        let c1 = grid.cell_for_workspace(1).unwrap();
        let c2 = grid.cell_for_workspace(2).unwrap();
        assert!(c1.x > c0.x && (c1.y - c0.y).abs() < 0.5);
        assert!(c2.y > c0.y && (c2.x - c0.x).abs() < 0.5);

        assert_eq!(
            grid.hit_test_click(c2.x + c2.w * 0.5, c2.y + c2.h * 0.5, &[0, 1, 2], &[]),
            Some(AllWorkspacesHit::Cell(2))
        );
        let (cbx, cby, cbw, cbh) = grid.close_button;
        assert_eq!(
            grid.hit_test_click(cbx + cbw * 0.5, cby + cbh * 0.5, &[0, 1, 2], &[]),
            Some(AllWorkspacesHit::CloseOverview)
        );
        let (c1x, c1y) = c1.close_center();
        assert_eq!(
            grid.hit_test_click(c1x, c1y, &[0, 1, 2], &[]),
            Some(AllWorkspacesHit::CloseWorkspace(1))
        );
        let (rc_row, rcx, rcy, _) = grid.row_close_buttons[0];
        assert_eq!(rc_row, 0);
        assert_eq!(
            grid.hit_test_click(rcx, rcy, &[0, 1, 2], &[0]),
            Some(AllWorkspacesHit::CloseRow(0))
        );
        let (_, ax, ay, aw, ah) = grid.row_add_buttons[1];
        assert_eq!(
            grid.hit_test_click(ax + aw * 0.5, ay + ah * 0.5, &[0, 1, 2], &[]),
            Some(AllWorkspacesHit::AddInRow(1))
        );
        let (bx, by, bw, bh) = grid.add_row_button;
        assert_eq!(
            grid.hit_test_click(bx + bw * 0.5, by + bh * 0.5, &[0, 1, 2], &[]),
            Some(AllWorkspacesHit::AddRow)
        );

        let mut ov = OverlayState::default();
        ov.set_overview_mode(OverviewMode::AllWorkspaces);
        let mut font_sys = FontSystem::new();
        let mut swash = SwashCache::new();
        let surf = ov
            .ensure_rasterized(
                "DP-2",
                RectI32::new(0, 0, 1920, 1080),
                AppearanceMode::Dark,
                &workspaces,
                0,
                &[],
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("all workspaces surface");
        let base_version = surf.version;
        let cx = (c2.x + c2.w * 0.5) as u32;
        let cy = (c2.y + c2.h * 0.5) as u32;
        let center_idx = ((cy * surf.width + cx) * 4) as usize;
        assert_eq!(
            surf.rgba[center_idx + 3],
            0,
            "AllWorkspaces card interior must punch transparent aperture for wallpaper & live GPU windows"
        );
        // Hovering close button updates cache cleanly and paints red close badge.
        assert!(ov.set_overview_hover(Some(OverviewHoverTarget::AllCloseWorkspace(1))));
        let surf_hov = ov
            .ensure_rasterized(
                "DP-2",
                RectI32::new(0, 0, 1920, 1080),
                AppearanceMode::Dark,
                &workspaces,
                0,
                &[],
                "#0a84ff",
                &mut font_sys,
                &mut swash,
            )
            .expect("hovered all workspaces surface");
        assert_ne!(surf_hov.version, base_version);
    }
}
