//! Dynamic 2D Spaces manager: vertical workspace rows (niri-style) × horizontal spaces per row
//! (`used + 1` trailing empty desktop + dedicated Fullscreen Spaces per row).

use ringo_ipc::WorkspaceSnapshot;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct SpaceState {
    pub uid: u64,
    pub name: String,
    pub is_fullscreen_space: bool,
    pub owner_window_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceRow {
    pub spaces: Vec<SpaceState>,
    pub active_col: usize,
    /// Preserves an explicitly created empty row until it receives at least one window.
    pub keep_while_empty: bool,
}

/// Maps flat workspace indices from before a mutation to their post-mutation flat indices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceRemap {
    pub old_to_new: Vec<Option<usize>>,
    pub removed_old: Vec<usize>,
}

impl WorkspaceRemap {
    pub fn identity(len: usize) -> Self {
        Self {
            old_to_new: (0..len).map(Some).collect(),
            removed_old: Vec::new(),
        }
    }

    pub fn is_identity(&self) -> bool {
        self.removed_old.is_empty()
            && self
                .old_to_new
                .iter()
                .enumerate()
                .all(|(i, m)| *m == Some(i))
    }

    pub fn map_index(&self, old: usize, fallback: usize) -> usize {
        self.old_to_new
            .get(old)
            .copied()
            .flatten()
            .unwrap_or(fallback)
    }

    pub fn map_opt(&self, old: usize) -> Option<usize> {
        self.old_to_new.get(old).copied().flatten()
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceManager {
    rows: Vec<WorkspaceRow>,
    active_row: usize,
    previous_active: Option<(usize, usize)>,
    next_uid: u64,
}

impl Default for WorkspaceManager {
    fn default() -> Self {
        Self::new()
    }
}

pub const INITIAL_ROW_COUNT: usize = 2;

impl WorkspaceManager {
    pub fn new() -> Self {
        Self {
            rows: vec![
                WorkspaceRow {
                    spaces: vec![SpaceState {
                        uid: 1,
                        name: "Desktop 1-1".to_string(),
                        is_fullscreen_space: false,
                        owner_window_id: None,
                    }],
                    active_col: 0,
                    keep_while_empty: true,
                },
                WorkspaceRow {
                    spaces: vec![SpaceState {
                        uid: 2,
                        name: "Desktop 2-1".to_string(),
                        is_fullscreen_space: false,
                        owner_window_id: None,
                    }],
                    active_col: 0,
                    keep_while_empty: true,
                },
            ],
            active_row: 0,
            previous_active: None,
            next_uid: 3,
        }
    }

    fn alloc_uid(&mut self) -> u64 {
        let uid = self.next_uid;
        self.next_uid = self.next_uid.saturating_add(1);
        uid
    }

    fn all_uids(&self) -> Vec<u64> {
        self.rows
            .iter()
            .flat_map(|r| r.spaces.iter().map(|s| s.uid))
            .collect()
    }

    fn coords_by_uid(&self, uid: u64) -> Option<(usize, usize)> {
        for (r, row) in self.rows.iter().enumerate() {
            for (c, sp) in row.spaces.iter().enumerate() {
                if sp.uid == uid {
                    return Some((r, c));
                }
            }
        }
        None
    }

    fn build_remap(&self, old_uids: &[u64]) -> WorkspaceRemap {
        let mut uid_to_new: HashMap<u64, usize> = HashMap::new();
        let mut flat = 0usize;
        for row in &self.rows {
            for sp in &row.spaces {
                uid_to_new.insert(sp.uid, flat);
                flat += 1;
            }
        }
        let mut old_to_new = Vec::with_capacity(old_uids.len());
        let mut removed_old = Vec::new();
        for (old_idx, uid) in old_uids.iter().enumerate() {
            let mapped = uid_to_new.get(uid).copied();
            if mapped.is_none() {
                removed_old.push(old_idx);
            }
            old_to_new.push(mapped);
        }
        WorkspaceRemap {
            old_to_new,
            removed_old,
        }
    }

    fn renumber_names(&mut self) {
        let multi_row = self.rows.len() > 1;
        for (row_idx, row) in self.rows.iter_mut().enumerate() {
            let mut desktop_num = 1usize;
            for s in &mut row.spaces {
                if !s.is_fullscreen_space {
                    s.name = if multi_row {
                        format!("Desktop {}-{}", row_idx + 1, desktop_num)
                    } else {
                        format!("Desktop {desktop_num}")
                    };
                    desktop_num += 1;
                }
            }
        }
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn active_row(&self) -> usize {
        self.active_row
    }

    pub fn active_col(&self) -> usize {
        self.rows
            .get(self.active_row)
            .map(|r| r.active_col)
            .unwrap_or(0)
    }

    pub fn row_active_col(&self, row: usize) -> usize {
        self.rows.get(row).map(|r| r.active_col).unwrap_or(0)
    }

    pub fn active(&self) -> usize {
        self.flat_index_clamped(self.active_row, self.active_col())
    }

    pub fn len(&self) -> usize {
        self.rows.iter().map(|r| r.spaces.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn row_len(&self, row: usize) -> usize {
        self.rows.get(row).map(|r| r.spaces.len()).unwrap_or(0)
    }

    pub fn active_row_len(&self) -> usize {
        self.row_len(self.active_row)
    }

    pub fn row_start_flat(&self, row: usize) -> usize {
        self.rows
            .iter()
            .take(row)
            .map(|r| r.spaces.len())
            .sum()
    }

    pub fn flat_index(&self, row: usize, col: usize) -> Option<usize> {
        let r = self.rows.get(row)?;
        if col < r.spaces.len() {
            Some(self.row_start_flat(row) + col)
        } else {
            None
        }
    }

    pub fn flat_index_clamped(&self, row: usize, col: usize) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let r = row.min(self.rows.len() - 1);
        let len = self.rows[r].spaces.len();
        if len == 0 {
            return self.row_start_flat(r);
        }
        self.row_start_flat(r) + col.min(len - 1)
    }

    pub fn coords_of(&self, flat: usize) -> Option<(usize, usize)> {
        let mut offset = 0usize;
        for (r, row) in self.rows.iter().enumerate() {
            let len = row.spaces.len();
            if flat < offset + len {
                return Some((r, flat - offset));
            }
            offset += len;
        }
        None
    }

    pub fn row_active_flat(&self, row: usize) -> usize {
        let col = self.row_active_col(row);
        self.flat_index_clamped(row, col)
    }

    pub fn get(&self, idx: usize) -> Option<&SpaceState> {
        let (r, c) = self.coords_of(idx)?;
        self.rows.get(r).and_then(|row| row.spaces.get(c))
    }

    pub fn get_rc(&self, row: usize, col: usize) -> Option<&SpaceState> {
        self.rows.get(row).and_then(|r| r.spaces.get(col))
    }

    /// Computes the viewport start flat index within `target_ws`'s own row so `target_ws`
    /// becomes visible on a `visible_count`-monitor setup without ever crossing row boundaries.
    pub fn viewport_for_workspace(&self, target_ws: usize, visible_count: usize) -> Option<usize> {
        let (target_row, target_col) = self.coords_of(target_ws)?;
        let vis = visible_count.max(1);
        let row_len = self.rows[target_row].spaces.len();
        let max_vp_col = row_len.saturating_sub(vis);
        let cur_row = self.active_row;
        let cur_col = self.rows[cur_row].active_col;

        let desired_col = if target_row == cur_row {
            if target_col >= cur_col && target_col < cur_col + vis {
                cur_col
            } else if target_col < cur_col {
                target_col
            } else {
                target_col.saturating_sub(vis.saturating_sub(1))
            }
        } else {
            let remembered = self.rows[target_row].active_col.min(max_vp_col);
            if target_col >= remembered && target_col < remembered + vis {
                remembered
            } else if target_col < remembered {
                target_col
            } else {
                target_col.saturating_sub(vis.saturating_sub(1))
            }
        };
        self.flat_index(target_row, desired_col.min(max_vp_col))
    }

    /// Returns the monitor slot index `(0..visible_count)` displaying `ws`, if currently visible
    /// in the active row's viewport (strictly respecting row boundaries).
    pub fn visible_slot_of(&self, ws: usize, visible_count: usize) -> Option<usize> {
        let (r, c) = self.coords_of(ws)?;
        let vis = visible_count.max(1);
        let active_col = self.active_col();
        if r == self.active_row && c >= active_col && c < active_col + vis {
            Some(c - active_col)
        } else {
            None
        }
    }

    pub fn is_in_active_viewport(&self, ws: usize, visible_count: usize) -> bool {
        self.visible_slot_of(ws, visible_count).is_some()
    }

    pub fn flat_for_visible_slot(&self, slot: usize) -> usize {
        self.flat_index_clamped(self.active_row, self.active_col().saturating_add(slot))
    }

    pub fn switch_to(&mut self, index: usize) -> bool {
        self.switch_to_for_monitors(index, 1)
    }

    pub fn switch_to_for_monitors(&mut self, index: usize, visible_count: usize) -> bool {
        let Some((target_row, raw_col)) = self.coords_of(index) else {
            return false;
        };
        let vis = visible_count.max(1);
        let max_vp_col = self.rows[target_row].spaces.len().saturating_sub(vis);
        let target_col = raw_col.min(max_vp_col);
        let cur_row = self.active_row;
        let cur_col = self.rows[cur_row].active_col;
        if target_row == cur_row && target_col == cur_col {
            return false;
        }
        self.previous_active = Some((cur_row, cur_col));
        self.active_row = target_row;
        self.rows[target_row].active_col = target_col;
        true
    }

    pub fn switch_to_row(&mut self, row: usize, visible_count: usize) -> bool {
        if row >= self.rows.len() || row == self.active_row {
            return false;
        }
        let vis = visible_count.max(1);
        let cur_row = self.active_row;
        let cur_col = self.rows[cur_row].active_col;
        self.previous_active = Some((cur_row, cur_col));
        self.active_row = row;
        let max_vp_col = self.rows[row].spaces.len().saturating_sub(vis);
        self.rows[row].active_col = self.rows[row].active_col.min(max_vp_col);
        true
    }

    pub fn step_row(&mut self, delta: i32, visible_count: usize) -> bool {
        if self.rows.is_empty() || delta == 0 {
            return false;
        }
        let target_row = if delta > 0 {
            self.active_row
                .saturating_add(delta as usize)
                .min(self.rows.len().saturating_sub(1))
        } else {
            self.active_row.saturating_sub(delta.unsigned_abs() as usize)
        };
        self.switch_to_row(target_row, visible_count)
    }

    pub fn switch_to_former(&mut self) -> bool {
        self.switch_to_former_for_monitors(1)
    }

    pub fn switch_to_former_for_monitors(&mut self, visible_count: usize) -> bool {
        let Some((prev_row, prev_col)) = self.previous_active else {
            return false;
        };
        let Some(prev_flat) = self.flat_index(prev_row, prev_col) else {
            return false;
        };
        self.switch_to_for_monitors(prev_flat, visible_count)
    }

    fn switch_in_active_row(&mut self, target_col: usize) -> bool {
        let cur_col = self.rows[self.active_row].active_col;
        if target_col < self.rows[self.active_row].spaces.len() && target_col != cur_col {
            self.previous_active = Some((self.active_row, cur_col));
            self.rows[self.active_row].active_col = target_col;
            true
        } else {
            false
        }
    }

    pub fn step(&mut self, delta: i32) -> bool {
        self.step_for_monitors(delta, 1, false)
    }

    pub fn step_for_monitors(
        &mut self,
        delta: i32,
        visible_count: usize,
        has_visible_window: bool,
    ) -> bool {
        self.step_for_monitors_remapped(delta, visible_count, has_visible_window)
            .0
    }

    pub fn step_for_monitors_remapped(
        &mut self,
        delta: i32,
        visible_count: usize,
        has_visible_window: bool,
    ) -> (bool, WorkspaceRemap) {
        let vis = visible_count.max(1);
        let old_uids = self.all_uids();
        let row_len = self.active_row_len();
        if row_len == 0 || delta == 0 {
            return (false, WorkspaceRemap::identity(old_uids.len()));
        }
        let cur_col = self.rows[self.active_row].active_col;
        if delta > 0 {
            let desired_col = cur_col.saturating_add(delta as usize);
            let max_vp_col = row_len.saturating_sub(vis);
            if delta == 1 && desired_col > max_vp_col && cur_col == max_vp_col && has_visible_window {
                let (_, remap) = self.create_desktop_space_in_row(self.active_row);
                let new_row_len = self.active_row_len();
                let target_col = desired_col.min(new_row_len.saturating_sub(vis));
                let changed = self.switch_in_active_row(target_col);
                return (changed, remap);
            }
            let target_col = desired_col.min(max_vp_col);
            let changed = self.switch_in_active_row(target_col);
            (changed, WorkspaceRemap::identity(old_uids.len()))
        } else {
            let target_col = cur_col
                .saturating_sub(delta.unsigned_abs() as usize)
                .min(row_len.saturating_sub(vis));
            let changed = self.switch_in_active_row(target_col);
            (changed, WorkspaceRemap::identity(old_uids.len()))
        }
    }

    pub fn create_desktop_space(&mut self) -> usize {
        self.create_desktop_space_in_row(self.active_row).0
    }

    pub fn create_desktop_space_in_row(&mut self, row: usize) -> (usize, WorkspaceRemap) {
        let old_uids = self.all_uids();
        let target_row = row.min(self.rows.len().saturating_sub(1));
        let uid = self.alloc_uid();
        self.rows[target_row].spaces.push(SpaceState {
            uid,
            name: String::new(),
            is_fullscreen_space: false,
            owner_window_id: None,
        });
        self.renumber_names();
        let col = self.rows[target_row].spaces.len() - 1;
        let flat = self.flat_index(target_row, col).unwrap_or(0);
        let remap = self.build_remap(&old_uids);
        (flat, remap)
    }

    /// Appends a new virtual desktop row at the bottom with `visible_count.max(1)` empty spaces.
    /// Returns `(new_row_idx, first_flat_idx, remap)`.
    pub fn create_row_below(&mut self, visible_count: usize) -> (usize, usize, WorkspaceRemap) {
        let old_uids = self.all_uids();
        let count = visible_count.max(1);
        let mut spaces = Vec::with_capacity(count);
        for _ in 0..count {
            let uid = self.alloc_uid();
            spaces.push(SpaceState {
                uid,
                name: String::new(),
                is_fullscreen_space: false,
                owner_window_id: None,
            });
        }
        self.rows.push(WorkspaceRow {
            spaces,
            active_col: 0,
            keep_while_empty: true,
        });
        self.renumber_names();
        let new_row = self.rows.len() - 1;
        let first_flat = self.flat_index(new_row, 0).unwrap_or(0);
        let remap = self.build_remap(&old_uids);
        (new_row, first_flat, remap)
    }

    /// Returns `true` if `flat_index` is a non-fullscreen desktop space and at least
    /// one other non-fullscreen desktop space remains across all rows.
    pub fn can_remove_workspace(&self, flat_index: usize) -> bool {
        let Some(sp) = self.get(flat_index) else {
            return false;
        };
        if sp.is_fullscreen_space {
            return false;
        }
        let non_fs_total = self
            .rows
            .iter()
            .flat_map(|r| r.spaces.iter())
            .filter(|s| !s.is_fullscreen_space)
            .count();
        non_fs_total > 1
    }

    /// Removes the virtual desktop at `flat_index` (evacuating windows to an adjacent
    /// non-fullscreen desktop without closing them), removing the row itself if it
    /// becomes empty. Returns `(evacuation_target_new_flat, WorkspaceRemap)`.
    pub fn remove_workspace(
        &mut self,
        flat_index: usize,
        visible_count: usize,
    ) -> Option<(usize, WorkspaceRemap)> {
        if !self.can_remove_workspace(flat_index) {
            return None;
        }
        let (r, c) = self.coords_of(flat_index)?;
        let old_uids = self.all_uids();
        let prev_uid = self
            .previous_active
            .and_then(|(pr, pc)| self.get_rc(pr, pc))
            .map(|s| s.uid);

        let same_row_target = (0..c)
            .rev()
            .chain((c + 1)..self.rows[r].spaces.len())
            .find(|&col| !self.rows[r].spaces[col].is_fullscreen_space)
            .map(|col| self.rows[r].spaces[col].uid);

        let target_uid = same_row_target.or_else(|| {
            let preferred = if r > 0 { r - 1 } else { r + 1 };
            std::iter::once(preferred)
                .chain((0..self.rows.len()).filter(|&rr| rr != r && rr != preferred))
                .find_map(|rr| {
                    let row = self.rows.get(rr)?;
                    row.spaces
                        .get(row.active_col)
                        .filter(|s| !s.is_fullscreen_space)
                        .or_else(|| row.spaces.iter().find(|s| !s.is_fullscreen_space))
                        .map(|s| s.uid)
                })
        })?;

        self.rows[r].spaces.remove(c);
        if self.rows[r].spaces.is_empty() {
            self.rows.remove(r);
            if self.active_row == r {
                self.active_row = r.saturating_sub(1).min(self.rows.len().saturating_sub(1));
            } else if self.active_row > r {
                self.active_row -= 1;
            }
        } else {
            let len = self.rows[r].spaces.len();
            if self.rows[r].active_col == c {
                self.rows[r].active_col = self.rows[r]
                    .spaces
                    .iter()
                    .position(|s| s.uid == target_uid)
                    .unwrap_or_else(|| c.min(len - 1));
            } else if self.rows[r].active_col > c {
                self.rows[r].active_col -= 1;
            } else if self.rows[r].active_col >= len {
                self.rows[r].active_col = len - 1;
            }
            let max_vp = len.saturating_sub(visible_count.max(1));
            self.rows[r].active_col = self.rows[r].active_col.min(max_vp);
        }

        self.renumber_names();
        let active_uid = self.get(self.active()).map(|s| s.uid);
        self.previous_active = prev_uid.and_then(|u| {
            if Some(u) == active_uid {
                None
            } else {
                self.coords_by_uid(u)
            }
        });
        let remap = self.build_remap(&old_uids);
        let target_new_flat = self
            .coords_by_uid(target_uid)
            .and_then(|(tr, tc)| self.flat_index(tr, tc))
            .unwrap_or_else(|| self.active());
        Some((target_new_flat, remap))
    }

    /// Removes `row` if `rows.len() > 1` and no window resides on `row`.
    pub fn remove_empty_row(
        &mut self,
        row: usize,
        window_workspaces: &[usize],
    ) -> Option<WorkspaceRemap> {
        if self.rows.len() <= 1 || row >= self.rows.len() {
            return None;
        }
        let has_windows = window_workspaces
            .iter()
            .any(|&w| self.coords_of(w).is_some_and(|(r, _)| r == row));
        if has_windows {
            return None;
        }
        let old_uids = self.all_uids();
        let prev_uid = self
            .previous_active
            .and_then(|(r, c)| self.get_rc(r, c))
            .map(|s| s.uid);

        self.rows.remove(row);
        if self.active_row >= self.rows.len() {
            self.active_row = self.rows.len() - 1;
        } else if self.active_row > row {
            self.active_row -= 1;
        }
        let active_uid = self.get(self.active()).map(|s| s.uid);
        self.previous_active = prev_uid.and_then(|u| {
            if Some(u) == active_uid {
                None
            } else {
                self.coords_by_uid(u)
            }
        });
        self.renumber_names();
        Some(self.build_remap(&old_uids))
    }

    /// Creates a dedicated Fullscreen Space immediately after the active space in the active row.
    pub fn create_fullscreen_space(&mut self, window_id: u64, title: &str) -> usize {
        self.create_fullscreen_space_remapped(window_id, title).0
    }

    pub fn create_fullscreen_space_remapped(
        &mut self,
        window_id: u64,
        title: &str,
    ) -> (usize, WorkspaceRemap) {
        let old_uids = self.all_uids();
        let row = self.active_row;
        let cur_col = self.rows[row].active_col;
        let insert_col = (cur_col + 1).min(self.rows[row].spaces.len());
        let name = if title.is_empty() {
            "Fullscreen".to_string()
        } else {
            title.chars().take(24).collect()
        };
        let uid = self.alloc_uid();
        self.rows[row].spaces.insert(
            insert_col,
            SpaceState {
                uid,
                name,
                is_fullscreen_space: true,
                owner_window_id: Some(window_id),
            },
        );
        self.previous_active = Some((row, cur_col));
        self.rows[row].active_col = insert_col;
        let flat = self.flat_index(row, insert_col).unwrap_or(0);
        let remap = self.build_remap(&old_uids);
        (flat, remap)
    }

    /// Removes the dedicated Fullscreen Space owned by `window_id`, returning its old flat index.
    pub fn remove_fullscreen_space(&mut self, window_id: u64) -> Option<usize> {
        self.remove_fullscreen_space_remapped(window_id)
            .map(|(old_idx, _)| old_idx)
    }

    pub fn remove_fullscreen_space_remapped(
        &mut self,
        window_id: u64,
    ) -> Option<(usize, WorkspaceRemap)> {
        let mut found = None;
        for (r, row) in self.rows.iter().enumerate() {
            if let Some(c) = row
                .spaces
                .iter()
                .position(|s| s.is_fullscreen_space && s.owner_window_id == Some(window_id))
            {
                found = Some((r, c));
                break;
            }
        }
        let (r, c) = found?;
        let old_uids = self.all_uids();
        let old_flat = self.flat_index(r, c)?;
        let prev_uid = self
            .previous_active
            .and_then(|(pr, pc)| self.get_rc(pr, pc))
            .map(|s| s.uid);

        self.rows[r].spaces.remove(c);
        if self.rows[r].spaces.is_empty() {
            let uid = self.alloc_uid();
            self.rows[r].spaces.push(SpaceState {
                uid,
                name: String::new(),
                is_fullscreen_space: false,
                owner_window_id: None,
            });
            self.rows[r].active_col = 0;
        } else if self.rows[r].active_col >= self.rows[r].spaces.len() {
            self.rows[r].active_col = self.rows[r].spaces.len() - 1;
        } else if self.rows[r].active_col > c {
            self.rows[r].active_col -= 1;
        }
        self.renumber_names();
        let active_uid = self.get(self.active()).map(|s| s.uid);
        self.previous_active = prev_uid.and_then(|u| {
            if Some(u) == active_uid {
                None
            } else {
                self.coords_by_uid(u)
            }
        });
        let remap = self.build_remap(&old_uids);
        Some((old_flat, remap))
    }

    /// Maintains macOS dynamic spaces invariant across 1 monitor, returning removed flat indices.
    pub fn reconcile(&mut self, window_workspaces: &[usize]) -> Vec<usize> {
        self.reconcile_for_monitors(window_workspaces, 1)
    }

    /// Maintains dynamic spaces invariant across a sliding `visible_count`-monitor viewport,
    /// returning removed old flat indices.
    pub fn reconcile_for_monitors(
        &mut self,
        window_workspaces: &[usize],
        visible_count: usize,
    ) -> Vec<usize> {
        self.reconcile_for_monitors_remapped(window_workspaces, visible_count)
            .removed_old
    }

    /// Maintains 2D dynamic spaces invariant per row & across rows:
    /// - Keeps one trailing empty desktop per row when its last desktop has windows.
    /// - Removes empty intermediate desktop spaces & empty non-active rows (unless `keep_while_empty`).
    /// - Returns a complete `WorkspaceRemap` (`old_flat -> Option<new_flat>`) so callers can
    ///   remap every window, animation, and drag index safely across row insertions/removals.
    pub fn reconcile_for_monitors_remapped(
        &mut self,
        window_workspaces: &[usize],
        visible_count: usize,
    ) -> WorkspaceRemap {
        let vis = visible_count.max(1);
        let old_uids = self.all_uids();
        let occupied_uids: HashSet<u64> = window_workspaces
            .iter()
            .filter_map(|&w| old_uids.get(w).copied())
            .collect();
        let prev_uid = self
            .previous_active
            .and_then(|(r, c)| self.get_rc(r, c))
            .map(|s| s.uid);

        if self.rows.is_empty() {
            let uid = self.alloc_uid();
            self.rows.push(WorkspaceRow {
                spaces: vec![SpaceState {
                    uid,
                    name: "Desktop 1".to_string(),
                    is_fullscreen_space: false,
                    owner_window_id: None,
                }],
                active_col: 0,
                keep_while_empty: false,
            });
            self.active_row = 0;
        }
        if self.active_row >= self.rows.len() {
            self.active_row = self.rows.len() - 1;
        }

        for row_idx in 0..self.rows.len() {
            let is_active_row = row_idx == self.active_row;
            if self.rows[row_idx]
                .spaces
                .iter()
                .any(|s| occupied_uids.contains(&s.uid))
            {
                self.rows[row_idx].keep_while_empty = false;
            }

            let mut col_idx = 0usize;
            while col_idx < self.rows[row_idx].spaces.len() {
                let s = &self.rows[row_idx].spaces[col_idx];
                let has_windows = occupied_uids.contains(&s.uid);
                let in_viewport = is_active_row
                    && col_idx >= self.rows[row_idx].active_col
                    && col_idx < self.rows[row_idx].active_col + vis;
                let is_last_desktop = !s.is_fullscreen_space
                    && self.rows[row_idx].spaces[col_idx + 1..]
                        .iter()
                        .all(|later| later.is_fullscreen_space);

                if s.is_fullscreen_space && !has_windows {
                    self.rows[row_idx].spaces.remove(col_idx);
                    if self.rows[row_idx].active_col > col_idx {
                        self.rows[row_idx].active_col -= 1;
                    }
                    continue;
                }
                if !s.is_fullscreen_space
                    && !has_windows
                    && !in_viewport
                    && !is_last_desktop
                    && self.rows[row_idx].spaces.len() > vis
                {
                    self.rows[row_idx].spaces.remove(col_idx);
                    if self.rows[row_idx].active_col > col_idx {
                        self.rows[row_idx].active_col -= 1;
                    }
                    continue;
                }
                col_idx += 1;
            }

            // Collapse redundant trailing empty desktops when both the last and
            // second-to-last non-fullscreen desktops are empty (keeping active viewport & min count).
            loop {
                if self.rows[row_idx].spaces.len() <= vis {
                    break;
                }
                let desktop_indices: Vec<usize> = self.rows[row_idx]
                    .spaces
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| (!s.is_fullscreen_space).then_some(i))
                    .collect();
                if desktop_indices.len() < 2 {
                    break;
                }
                let last = desktop_indices[desktop_indices.len() - 1];
                let prev = desktop_indices[desktop_indices.len() - 2];
                let last_empty = !occupied_uids.contains(&self.rows[row_idx].spaces[last].uid);
                let prev_empty = !occupied_uids.contains(&self.rows[row_idx].spaces[prev].uid);
                let last_in_vp = is_active_row
                    && last >= self.rows[row_idx].active_col
                    && last < self.rows[row_idx].active_col + vis;
                if last_empty && prev_empty && !last_in_vp {
                    self.rows[row_idx].spaces.remove(last);
                    if self.rows[row_idx].active_col > last {
                        self.rows[row_idx].active_col -= 1;
                    }
                } else {
                    break;
                }
            }

            // Ensure trailing empty desktop space if the last desktop contains windows.
            let last_desktop = self.rows[row_idx]
                .spaces
                .iter()
                .rposition(|s| !s.is_fullscreen_space);
            match last_desktop {
                None => {
                    let uid = self.alloc_uid();
                    self.rows[row_idx].spaces.push(SpaceState {
                        uid,
                        name: String::new(),
                        is_fullscreen_space: false,
                        owner_window_id: None,
                    });
                }
                Some(ld) => {
                    if occupied_uids.contains(&self.rows[row_idx].spaces[ld].uid) {
                        let uid = self.alloc_uid();
                        self.rows[row_idx].spaces.push(SpaceState {
                            uid,
                            name: String::new(),
                            is_fullscreen_space: false,
                            owner_window_id: None,
                        });
                    }
                }
            }

            while self.rows[row_idx].spaces.len() < vis {
                let uid = self.alloc_uid();
                self.rows[row_idx].spaces.push(SpaceState {
                    uid,
                    name: String::new(),
                    is_fullscreen_space: false,
                    owner_window_id: None,
                });
            }

            let max_vp = self.rows[row_idx].spaces.len().saturating_sub(vis);
            if self.rows[row_idx].active_col > max_vp {
                self.rows[row_idx].active_col = max_vp;
            }
        }

        // Auto-prune non-active empty rows that have already been populated once (`!keep_while_empty`),
        // always keeping at least the initial startup rows (`INITIAL_ROW_COUNT`).
        let mut r_idx = 0usize;
        while r_idx < self.rows.len() {
            if self.rows.len() <= INITIAL_ROW_COUNT {
                break;
            }
            let row_has_windows = self.rows[r_idx]
                .spaces
                .iter()
                .any(|s| occupied_uids.contains(&s.uid));
            if r_idx != self.active_row && !row_has_windows && !self.rows[r_idx].keep_while_empty {
                self.rows.remove(r_idx);
                if self.active_row > r_idx {
                    self.active_row -= 1;
                }
                continue;
            }
            r_idx += 1;
        }
        if self.active_row >= self.rows.len() {
            self.active_row = self.rows.len().saturating_sub(1);
        }

        self.renumber_names();
        let active_uid = self.get(self.active()).map(|s| s.uid);
        self.previous_active = prev_uid.and_then(|u| {
            if Some(u) == active_uid {
                None
            } else {
                self.coords_by_uid(u)
            }
        });
        self.build_remap(&old_uids)
    }

    pub fn snapshots(&self, window_workspaces: &[usize]) -> Vec<WorkspaceSnapshot> {
        let mut out = Vec::with_capacity(self.len());
        let mut flat = 0usize;
        for (r, row) in self.rows.iter().enumerate() {
            for (c, s) in row.spaces.iter().enumerate() {
                out.push(WorkspaceSnapshot {
                    index: flat,
                    row: r,
                    col: c,
                    name: s.name.clone(),
                    is_fullscreen_space: s.is_fullscreen_space,
                    window_count: window_workspaces.iter().filter(|&&w| w == flat).count(),
                });
                flat += 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_spaces_maintain_trailing_empty_desktop() {
        let mut wm = WorkspaceManager::new();
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        assert_eq!(wm.len(), 2);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1-1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 2-1");

        wm.reconcile(&[0]);
        assert_eq!(wm.row_len(0), 2);
        assert_eq!(wm.row_len(1), 1);
        assert_eq!(wm.len(), 3);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1-1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 1-2");
        assert_eq!(wm.get(2).unwrap().name, "Desktop 2-1");

        // Emptying space 0 collapses trailing empty space 1 back to 1 space in Row 0 while keeping Row 1.
        let removed = wm.reconcile(&[]);
        assert_eq!(removed, vec![1]);
        assert_eq!(wm.row_len(0), 1);
        assert_eq!(wm.row_len(1), 1);
        assert_eq!(wm.len(), 2);

        // If active is space 1 when both spaces in Row 0 are empty, space 0 is removed instead.
        wm.reconcile(&[0]);
        assert_eq!(wm.len(), 3);
        assert!(wm.switch_to(1));
        let removed = wm.reconcile(&[]);
        assert_eq!(removed, vec![0]);
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.row_len(0), 1);
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        assert_eq!(wm.len(), 2);
    }

    #[test]
    fn fullscreen_space_insert_and_remove() {
        let mut wm = WorkspaceManager::new();
        let fs_idx = wm.create_fullscreen_space(42, "Firefox");
        assert_eq!(fs_idx, 1);
        assert_eq!(wm.active(), 1);
        assert!(wm.get(1).unwrap().is_fullscreen_space);

        let removed = wm.remove_fullscreen_space(42);
        assert_eq!(removed, Some(1));
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.row_len(0), 1);
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        assert_eq!(wm.len(), 2);
    }

    #[test]
    fn switch_to_former_toggles_between_last_two_spaces() {
        let mut wm = WorkspaceManager::new();
        wm.create_desktop_space();
        wm.create_desktop_space();
        assert!(!wm.switch_to_former());
        assert!(wm.switch_to(2));
        assert_eq!(wm.active(), 2);
        assert!(wm.switch_to_former());
        assert_eq!(wm.active(), 0);
        assert!(wm.switch_to_former());
        assert_eq!(wm.active(), 2);

        // Removing the remembered workspace clears previous_active safely.
        wm.reconcile(&[0, 1]);
        assert!(wm
            .previous_active
            .is_none_or(|(r, c)| wm.flat_index(r, c).is_some()));
    }

    #[test]
    fn dual_monitor_sliding_viewport_keeps_right_space_on_left_and_steps_one_screen() {
        let mut wm = WorkspaceManager::new();
        // Startup guarantees 2 spaces in Row 0 for a 2-monitor viewport, plus Row 1.
        wm.reconcile_for_monitors(&[], 2);
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        assert_eq!(wm.row_len(0), 2);
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1-1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 1-2");

        // Opening a window on space 1 (right/primary monitor) appends Desktop 1-3 without removing Desktop 1-1.
        let removed = wm.reconcile_for_monitors(&[1], 2);
        assert!(removed.is_empty());
        assert_eq!(wm.row_len(0), 3);
        assert_eq!(wm.active(), 0);

        // Step +1: viewport shifts 0 -> 1 (space 1 is now on left slot, space 2 on right slot).
        assert!(wm.step_for_monitors(1, 2, true));
        assert_eq!(wm.active(), 1);
        assert_eq!(wm.row_len(0), 3);

        // Step +1 again while space 1 is still visible on the left slot: appends Desktop 1-4 and shifts 1 -> 2.
        assert!(wm.step_for_monitors(1, 2, true));
        assert_eq!(wm.active(), 2);
        assert_eq!(wm.row_len(0), 4);

        // Step +1 on empty pair (2, 3) returns false (does not grow endlessly).
        assert!(!wm.step_for_monitors(1, 2, false));
        assert_eq!(wm.active(), 2);
        assert_eq!(wm.row_len(0), 4);

        // Step -1 shifts smoothly back to 1 then 0.
        assert!(wm.step_for_monitors(-1, 2, false));
        assert_eq!(wm.active(), 1);
        assert!(wm.step_for_monitors(-1, 2, true));
        assert_eq!(wm.active(), 0);
        assert!(!wm.step_for_monitors(-1, 2, true));
    }

    #[test]
    fn two_dimensional_rows_preserve_active_cols_and_remap_indices() {
        let mut wm = WorkspaceManager::new();
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        // Row 0: [Col 0, Col 1] with active_col = 1.
        wm.create_desktop_space_in_row(0);
        assert!(wm.switch_to(1));
        assert_eq!(wm.active_row(), 0);
        assert_eq!(wm.active_col(), 1);

        // Switch to startup Row 1 and add horizontal spaces in Row 1 -> active_col moves independently.
        assert!(wm.switch_to_row(1, 1));
        assert_eq!(wm.active(), 2);
        let (r1_c1, _) = wm.create_desktop_space_in_row(1);
        let (r1_c2, _) = wm.create_desktop_space_in_row(1);
        assert_eq!(r1_c1, 3);
        assert_eq!(r1_c2, 4);
        assert!(wm.switch_to(4));
        assert_eq!(wm.active_row(), 1);
        assert_eq!(wm.active_col(), 2);

        // Switching back to Row 0 restores Row 0's remembered active_col (1).
        assert!(wm.switch_to_row(0, 1));
        assert_eq!(wm.active_row(), 0);
        assert_eq!(wm.active_col(), 1);
        assert_eq!(wm.active(), 1);

        // Inserting a space in Row 0 shifts Row 1's flat indices by +1 in the returned remap!
        let (new_r0_col, remap) = wm.create_desktop_space_in_row(0);
        assert_eq!(new_r0_col, 2);
        assert!(!remap.is_identity());
        assert_eq!(remap.map_opt(0), Some(0));
        assert_eq!(remap.map_opt(1), Some(1));
        assert_eq!(remap.map_opt(2), Some(3));
        assert_eq!(remap.map_opt(3), Some(4));
        assert_eq!(remap.map_opt(4), Some(5));

        // Multi-row naming uses Desktop {row+1}-{col+1}.
        let snaps = wm.snapshots(&[1, 5]);
        assert_eq!(snaps[0].name, "Desktop 1-1");
        assert_eq!(snaps[0].row, 0);
        assert_eq!(snaps[0].col, 0);
        assert_eq!(snaps[5].name, "Desktop 2-3");
        assert_eq!(snaps[5].row, 1);
        assert_eq!(snaps[5].col, 2);

        // Creating an additional row below appends Row 2.
        let (r2, r2_flat, _) = wm.create_row_below(1);
        assert_eq!(r2, 2);
        assert_eq!(r2_flat, 6);
        assert_eq!(wm.row_count(), 3);
    }

    #[test]
    fn empty_row_persists_until_populated_then_auto_prunes_when_emptied() {
        let mut wm = WorkspaceManager::new();
        assert_eq!(wm.row_count(), INITIAL_ROW_COUNT);
        let (r2, r2_flat, _) = wm.create_row_below(1);
        assert_eq!(r2, 2);

        // Startup Row 1 and added Row 2 are keep_while_empty=true, so reconciling while on Row 0 keeps all 3 rows.
        let remap1 = wm.reconcile_for_monitors_remapped(&[0], 1);
        assert_eq!(wm.row_count(), 3);
        let r2_new = remap1.map_opt(r2_flat).unwrap();

        // Populate Row 2 -> keep_while_empty clears, trailing empty space added in Row 2.
        let remap2 = wm.reconcile_for_monitors_remapped(&[0, r2_new], 1);
        assert_eq!(wm.row_count(), 3);
        assert_eq!(wm.row_len(2), 2);
        assert!(!wm.rows[2].keep_while_empty);
        let _ = remap2;

        // While Row 2 is active and emptied, Row 2 remains visible.
        assert!(wm.switch_to_row(2, 1));
        wm.reconcile_for_monitors_remapped(&[0], 1);
        assert_eq!(wm.row_count(), 3);

        // Once user switches back to Row 0, emptied Row 2 auto-prunes cleanly back down to INITIAL_ROW_COUNT (2).
        assert!(wm.switch_to_row(0, 1));
        let remap3 = wm.reconcile_for_monitors_remapped(&[0], 1);
        assert_eq!(wm.row_count(), 2);
        assert_eq!(wm.row_len(0), 2);
        assert_eq!(wm.row_len(1), 1);
        assert!(!remap3.removed_old.is_empty());
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1-1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 1-2");
        assert_eq!(wm.get(2).unwrap().name, "Desktop 2-1");
    }

    #[test]
    fn dual_monitor_viewport_stays_strictly_within_target_row() {
        let mut wm = WorkspaceManager::new();
        wm.reconcile_for_monitors_remapped(&[], 2);
        let (r2, r2_start, _) = wm.create_row_below(2);
        assert_eq!(r2, 2);
        assert_eq!(wm.row_len(0), 2);
        assert_eq!(wm.row_len(2), 2);

        // viewport_for_workspace(r2_start, 2) must stay at Row 2 Col 0, never earlier row!
        assert_eq!(wm.viewport_for_workspace(r2_start, 2), Some(r2_start));
        assert_eq!(wm.viewport_for_workspace(r2_start + 1, 2), Some(r2_start));

        // Even while Row 0 is active at flat 0, spaces in Row 2 are NOT visible on Row 0's monitors.
        assert!(wm.is_in_active_viewport(0, 2));
        assert!(wm.is_in_active_viewport(1, 2));
        assert!(!wm.is_in_active_viewport(r2_start, 2));
        assert!(!wm.is_in_active_viewport(r2_start + 1, 2));
    }

    #[test]
    fn remove_workspace_evacuates_safely_renumbers_and_protects_last_and_fullscreen() {
        let mut wm = WorkspaceManager::new();
        // Row 0: [Desktop 1-1, Desktop 1-2, Desktop 1-3], Row 1: [Desktop 2-1]
        wm.create_desktop_space_in_row(0);
        wm.create_desktop_space_in_row(0);
        assert_eq!(wm.len(), 4);
        assert!(wm.can_remove_workspace(1));
        assert!(wm.switch_to(1));

        // Remove middle active space (1 -> Desktop 1-2): evacuates to previous space (0 -> Desktop 1-1).
        let (target, remap) = wm.remove_workspace(1, 1).expect("remove middle space");
        assert_eq!(target, 0);
        assert_eq!(remap.map_opt(0), Some(0));
        assert_eq!(remap.map_opt(1), None);
        assert_eq!(remap.map_opt(2), Some(1));
        assert_eq!(remap.map_opt(3), Some(2));
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.get(1).unwrap().name, "Desktop 1-2");
        assert_eq!(wm.get(2).unwrap().name, "Desktop 2-1");

        // Fullscreen space cannot be closed via remove_workspace.
        let fs_idx = wm.create_fullscreen_space(99, "Viewer");
        assert!(!wm.can_remove_workspace(fs_idx));
        assert!(wm.remove_workspace(fs_idx, 1).is_none());
        wm.remove_fullscreen_space(99);
        assert!(wm.switch_to(0));

        // Removing the sole space in Row 1 removes Row 1 and reverts Row 0 names to single-row `Desktop N`.
        let r1_idx = wm.flat_index(1, 0).unwrap();
        let (target_r1, _) = wm.remove_workspace(r1_idx, 1).expect("remove sole space in row 1");
        assert_eq!(wm.row_count(), 1);
        assert_eq!(target_r1, 0);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 2");

        // Remove Desktop 2 -> only Desktop 1 remains; last desktop cannot be removed.
        let (target_last, _) = wm.remove_workspace(1, 1).expect("remove Desktop 2");
        assert_eq!(target_last, 0);
        assert_eq!(wm.len(), 1);
        assert!(!wm.can_remove_workspace(0));
        assert!(wm.remove_workspace(0, 1).is_none());
    }
}
