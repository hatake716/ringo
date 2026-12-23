//! Dynamic macOS-style Spaces manager (`used + 1` trailing empty desktop + dedicated Fullscreen Spaces).

use ringo_ipc::WorkspaceSnapshot;

#[derive(Debug, Clone)]
pub struct SpaceState {
    pub name: String,
    pub is_fullscreen_space: bool,
    pub owner_window_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceManager {
    spaces: Vec<SpaceState>,
    active: usize,
    previous_active: Option<usize>,
}

impl Default for WorkspaceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceManager {
    pub fn new() -> Self {
        Self {
            spaces: vec![SpaceState {
                name: "Desktop 1".to_string(),
                is_fullscreen_space: false,
                owner_window_id: None,
            }],
            active: 0,
            previous_active: None,
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn len(&self) -> usize {
        self.spaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spaces.is_empty()
    }

    pub fn get(&self, idx: usize) -> Option<&SpaceState> {
        self.spaces.get(idx)
    }

    pub fn switch_to(&mut self, index: usize) -> bool {
        if index < self.spaces.len() && index != self.active {
            self.previous_active = Some(self.active);
            self.active = index;
            true
        } else {
            false
        }
    }

    pub fn switch_to_for_monitors(&mut self, index: usize, visible_count: usize) -> bool {
        let vis = visible_count.max(1);
        let max_vp = self.spaces.len().saturating_sub(vis);
        self.switch_to(index.min(max_vp))
    }

    pub fn switch_to_former(&mut self) -> bool {
        self.switch_to_former_for_monitors(1)
    }

    pub fn switch_to_former_for_monitors(&mut self, visible_count: usize) -> bool {
        let Some(prev) = self.previous_active else {
            return false;
        };
        self.switch_to_for_monitors(prev, visible_count)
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
        let vis = visible_count.max(1);
        if self.spaces.is_empty() || delta == 0 {
            return false;
        }
        if delta > 0 {
            let desired = self.active.saturating_add(delta as usize);
            let max_vp = self.spaces.len().saturating_sub(vis);
            if delta == 1 && desired > max_vp && self.active == max_vp && has_visible_window {
                self.create_desktop_space();
            }
            self.switch_to_for_monitors(desired, vis)
        } else {
            let target = self.active.saturating_sub(delta.unsigned_abs() as usize);
            self.switch_to_for_monitors(target, vis)
        }
    }

    pub fn create_desktop_space(&mut self) -> usize {
        let desktop_count = self
            .spaces
            .iter()
            .filter(|s| !s.is_fullscreen_space)
            .count();
        let idx = self.spaces.len();
        self.spaces.push(SpaceState {
            name: format!("Desktop {}", desktop_count + 1),
            is_fullscreen_space: false,
            owner_window_id: None,
        });
        idx
    }

    /// Creates a dedicated Fullscreen Space immediately after the active space.
    pub fn create_fullscreen_space(&mut self, window_id: u64, title: &str) -> usize {
        let insert_idx = (self.active + 1).min(self.spaces.len());
        let name = if title.is_empty() {
            "Fullscreen".to_string()
        } else {
            title.chars().take(24).collect()
        };
        self.spaces.insert(
            insert_idx,
            SpaceState {
                name,
                is_fullscreen_space: true,
                owner_window_id: Some(window_id),
            },
        );
        self.previous_active = Some(self.active);
        self.active = insert_idx;
        insert_idx
    }

    /// Removes the dedicated Fullscreen Space owned by `window_id`, returning an index remap map.
    pub fn remove_fullscreen_space(&mut self, window_id: u64) -> Option<usize> {
        let idx = self
            .spaces
            .iter()
            .position(|s| s.is_fullscreen_space && s.owner_window_id == Some(window_id))?;
        self.spaces.remove(idx);
        if self.spaces.is_empty() {
            self.spaces.push(SpaceState {
                name: "Desktop 1".to_string(),
                is_fullscreen_space: false,
                owner_window_id: None,
            });
            self.active = 0;
            self.previous_active = None;
        } else {
            if self.active >= self.spaces.len() {
                self.active = self.spaces.len() - 1;
            } else if self.active > idx {
                self.active -= 1;
            }
            self.previous_active = match self.previous_active {
                Some(p) if p == idx => None,
                Some(p) if p > idx => Some(p - 1),
                Some(p) if p < self.spaces.len() => Some(p),
                _ => None,
            };
        }
        Some(idx)
    }

    /// Maintains macOS dynamic spaces invariant:
    /// - Removes empty intermediate desktop spaces (never removing the active space or the trailing empty space).
    /// - Always keeps one trailing empty desktop space when the last desktop has windows.
    /// Returns a list of `(removed_index)` for callers to shift window workspace indices.
    pub fn reconcile(&mut self, window_workspaces: &[usize]) -> Vec<usize> {
        self.reconcile_for_monitors(window_workspaces, 1)
    }

    /// Maintains macOS dynamic spaces invariant across a sliding `visible_count`-monitor viewport:
    /// - Removes empty intermediate desktop spaces (never removing spaces in the active viewport
    ///   or the trailing empty space).
    /// - Always keeps at least `visible_count` spaces and one trailing empty desktop space when
    ///   the last desktop has windows.
    /// Returns a list of `(removed_index)` for callers to shift window workspace indices.
    pub fn reconcile_for_monitors(
        &mut self,
        window_workspaces: &[usize],
        visible_count: usize,
    ) -> Vec<usize> {
        let vis = visible_count.max(1);
        let in_viewport = |i: usize, active: usize| i >= active && i < active + vis;

        let mut ws: Vec<usize> = window_workspaces.to_vec();
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.spaces.len() {
            let s = &self.spaces[idx];
            let has_windows = ws.iter().any(|&w| w == idx);
            let is_last_desktop = !s.is_fullscreen_space
                && self.spaces[idx + 1..]
                    .iter()
                    .all(|later| later.is_fullscreen_space);
            if s.is_fullscreen_space && !has_windows {
                self.spaces.remove(idx);
                removed.push(idx);
                for w in &mut ws {
                    if *w > idx {
                        *w -= 1;
                    }
                }
                if self.active > idx {
                    self.active -= 1;
                }
                self.previous_active = match self.previous_active {
                    Some(p) if p == idx => None,
                    Some(p) if p > idx => Some(p - 1),
                    other => other,
                };
                continue;
            }
            if !s.is_fullscreen_space
                && !has_windows
                && !in_viewport(idx, self.active)
                && !is_last_desktop
                && self.spaces.len() > vis
            {
                self.spaces.remove(idx);
                removed.push(idx);
                for w in &mut ws {
                    if *w > idx {
                        *w -= 1;
                    }
                }
                if self.active > idx {
                    self.active -= 1;
                }
                self.previous_active = match self.previous_active {
                    Some(p) if p == idx => None,
                    Some(p) if p > idx => Some(p - 1),
                    other => other,
                };
                continue;
            }
            idx += 1;
        }

        // Collapse redundant trailing empty desktops when both the last and
        // second-to-last non-fullscreen desktops are empty (keeping active viewport & min count).
        loop {
            if self.spaces.len() <= vis {
                break;
            }
            let desktop_indices: Vec<usize> = self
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
            let last_empty = !ws.iter().any(|&w| w == last);
            let prev_empty = !ws.iter().any(|&w| w == prev);
            if last_empty && prev_empty && !in_viewport(last, self.active) {
                self.spaces.remove(last);
                removed.push(last);
                for w in &mut ws {
                    if *w > last {
                        *w -= 1;
                    }
                }
                if self.active > last {
                    self.active -= 1;
                }
                self.previous_active = match self.previous_active {
                    Some(p) if p == last => None,
                    Some(p) if p > last => Some(p - 1),
                    other => other,
                };
            } else {
                break;
            }
        }

        // Ensure trailing empty desktop space if the last desktop contains windows.
        let last_desktop = self
            .spaces
            .iter()
            .rposition(|s| !s.is_fullscreen_space);
        match last_desktop {
            None => {
                self.spaces.push(SpaceState {
                    name: "Desktop 1".to_string(),
                    is_fullscreen_space: false,
                    owner_window_id: None,
                });
            }
            Some(ld) => {
                if ws.iter().any(|&w| w == ld) {
                    self.create_desktop_space();
                }
            }
        }

        // Ensure at least `visible_count` spaces exist for multi-monitor viewports.
        while self.spaces.len() < vis {
            self.create_desktop_space();
        }

        let max_vp = self.spaces.len().saturating_sub(vis);
        if self.active > max_vp {
            self.active = max_vp;
        }
        if self.previous_active.is_some_and(|p| p >= self.spaces.len()) {
            self.previous_active = None;
        }

        // Renumber desktop spaces cleanly.
        let mut desktop_num = 1;
        for s in &mut self.spaces {
            if !s.is_fullscreen_space {
                s.name = format!("Desktop {desktop_num}");
                desktop_num += 1;
            }
        }
        removed
    }

    pub fn snapshots(&self, window_workspaces: &[usize]) -> Vec<WorkspaceSnapshot> {
        self.spaces
            .iter()
            .enumerate()
            .map(|(i, s)| WorkspaceSnapshot {
                index: i,
                name: s.name.clone(),
                is_fullscreen_space: s.is_fullscreen_space,
                window_count: window_workspaces.iter().filter(|&&w| w == i).count(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_spaces_maintain_trailing_empty_desktop() {
        let mut wm = WorkspaceManager::new();
        assert_eq!(wm.len(), 1);
        wm.reconcile(&[0]);
        assert_eq!(wm.len(), 2);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 2");

        // Emptying space 0 collapses trailing empty space 1 back to 1 space.
        let removed = wm.reconcile(&[]);
        assert_eq!(removed, vec![1]);
        assert_eq!(wm.len(), 1);

        // If active is space 1 when both spaces are empty, space 0 is removed instead.
        wm.reconcile(&[0]);
        assert_eq!(wm.len(), 2);
        assert!(wm.switch_to(1));
        let removed = wm.reconcile(&[]);
        assert_eq!(removed, vec![0]);
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.len(), 1);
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
        assert_eq!(wm.len(), 1);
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
        assert!(wm.previous_active.is_none_or(|p| p < wm.len()));
    }

    #[test]
    fn dual_monitor_sliding_viewport_keeps_right_space_on_left_and_steps_one_screen() {
        let mut wm = WorkspaceManager::new();
        // Startup guarantees 2 spaces for a 2-monitor viewport.
        wm.reconcile_for_monitors(&[], 2);
        assert_eq!(wm.len(), 2);
        assert_eq!(wm.active(), 0);
        assert_eq!(wm.get(0).unwrap().name, "Desktop 1");
        assert_eq!(wm.get(1).unwrap().name, "Desktop 2");

        // Opening a window on space 1 (right/primary monitor) appends Desktop 3 without removing Desktop 1.
        let removed = wm.reconcile_for_monitors(&[1], 2);
        assert!(removed.is_empty());
        assert_eq!(wm.len(), 3);
        assert_eq!(wm.active(), 0);

        // Step +1: viewport shifts 0 -> 1 (space 1 is now on left slot, space 2 on right slot).
        assert!(wm.step_for_monitors(1, 2, true));
        assert_eq!(wm.active(), 1);
        assert_eq!(wm.len(), 3);

        // Step +1 again while space 1 is still visible on the left slot: appends Desktop 4 and shifts 1 -> 2.
        assert!(wm.step_for_monitors(1, 2, true));
        assert_eq!(wm.active(), 2);
        assert_eq!(wm.len(), 4);

        // Step +1 on empty pair (2, 3) returns false (does not grow endlessly).
        assert!(!wm.step_for_monitors(1, 2, false));
        assert_eq!(wm.active(), 2);
        assert_eq!(wm.len(), 4);

        // Step -1 shifts smoothly back to 1 then 0.
        assert!(wm.step_for_monitors(-1, 2, false));
        assert_eq!(wm.active(), 1);
        assert!(wm.step_for_monitors(-1, 2, true));
        assert_eq!(wm.active(), 0);
        assert!(!wm.step_for_monitors(-1, 2, true));
    }
}
