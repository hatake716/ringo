use crate::types::{IntellihideMode, Rect};

/// Window types considered by Intellihide (matches `Meta.WindowType` order).
pub const HANDLED_WINDOW_TYPES: &[i32] = &[
    0, // NORMAL
    2, // DOCK
    3, // DIALOG
    4, // MODAL_DIALOG
    5, // TOOLBAR
    6, // MENU
    7, // UTILITY
    8, // SPLASHSCREEN
    9, // DROPDOWN_MENU
];

const IGNORE_GTK_APPS: &[&str] = &["org.ringo.DesktopIcons", "com.desktop.ding"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntellihideWindow {
    pub app_id: String,
    pub wm_class: String,
    pub gtk_app_id: String,
    pub frame: Rect,
    pub monitor: i32,
    pub workspace_index: i32,
    pub showing_on_workspace: bool,
    pub window_type: i32,
    pub skip_taskbar: bool,
    pub maximized_v: bool,
    pub maximized_h: bool,
    pub fullscreen: bool,
    pub is_above: bool,
}

pub fn is_handled_window(win: &IntellihideWindow) -> bool {
    if IGNORE_GTK_APPS.contains(&win.gtk_app_id.as_str()) && win.skip_taskbar {
        return false;
    }
    if win.wm_class == "DropDownTerminalWindow" {
        return true;
    }
    HANDLED_WINDOW_TYPES.contains(&win.window_type)
}

pub fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x2() && a.x2() >= b.x && a.y < b.y2() && a.y2() >= b.y
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_intellihide_overlap(
    target_box: Rect,
    dock_monitor: i32,
    active_workspace: i32,
    mode: IntellihideMode,
    focus_app_id: Option<&str>,
    focus_win_half_max_monitor: Option<i32>,
    focus_win_fullscreen: bool,
    windows_bottom_to_top: &[IntellihideWindow],
) -> bool {
    let handled: Vec<&IntellihideWindow> = windows_bottom_to_top
        .iter()
        .filter(|w| is_handled_window(w))
        .collect();

    let Some(top_win) = handled
        .iter()
        .rev()
        .find(|w| w.monitor == dock_monitor)
        .copied()
    else {
        return false;
    };

    let top_app = top_win.app_id.as_str();
    let effective_focus_app = focus_app_id.filter(|s| !s.is_empty()).unwrap_or(top_app);

    for win in handled {
        if win.workspace_index != active_workspace || !win.showing_on_workspace {
            continue;
        }
        let matches_mode = match mode {
            IntellihideMode::AllWindows => true,
            IntellihideMode::FocusApplicationWindows => {
                if win.wm_class == "DropDownTerminalWindow" {
                    true
                } else {
                    let same_app = win.app_id == effective_focus_app || win.app_id == top_app;
                    let half_max_side_by_side = focus_win_half_max_monitor == Some(win.monitor)
                        && win.maximized_v
                        && !win.maximized_h;
                    same_app || half_max_side_by_side || win.is_above
                }
            }
            IntellihideMode::MaximizedWindows => {
                win.maximized_v || win.maximized_h || win.fullscreen
            }
            IntellihideMode::AlwaysOnTop => focus_win_fullscreen,
        };
        if matches_mode && rects_overlap(win.frame, target_box) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_win(app: &str, frame: Rect) -> IntellihideWindow {
        IntellihideWindow {
            app_id: app.into(),
            wm_class: app.into(),
            gtk_app_id: app.into(),
            frame,
            monitor: 0,
            workspace_index: 0,
            showing_on_workspace: true,
            window_type: 0,
            skip_taskbar: false,
            maximized_v: false,
            maximized_h: false,
            fullscreen: false,
            is_above: false,
        }
    }

    #[test]
    fn intellihide_filters_by_mode_and_ignores_ding() {
        let dock_box = Rect::new(500, 1010, 920, 70);
        let mut ding = mk_win("ding", Rect::new(0, 0, 1920, 1080));
        ding.gtk_app_id = "org.ringo.DesktopIcons".into();
        ding.skip_taskbar = true;

        let term = mk_win("org.gnome.Terminal.desktop", Rect::new(100, 100, 800, 950));
        assert!(!evaluate_intellihide_overlap(
            dock_box,
            0,
            0,
            IntellihideMode::AllWindows,
            None,
            None,
            false,
            &[ding],
        ));
        assert!(evaluate_intellihide_overlap(
            dock_box,
            0,
            0,
            IntellihideMode::AllWindows,
            None,
            None,
            false,
            &[term.clone()],
        ));
        assert!(!evaluate_intellihide_overlap(
            dock_box,
            0,
            0,
            IntellihideMode::MaximizedWindows,
            None,
            None,
            false,
            &[term.clone()],
        ));
        let mut max_term = term;
        max_term.maximized_v = true;
        assert!(evaluate_intellihide_overlap(
            dock_box,
            0,
            0,
            IntellihideMode::MaximizedWindows,
            None,
            None,
            false,
            &[max_term],
        ));
    }
}
