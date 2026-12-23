use crate::launcher::DbusMenuNode;
use crate::types::{DockPosition, Rect};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MenuItemSpec {
    SectionTitle {
        label: String,
    },
    Window {
        window_id: u64,
        title: String,
        active_workspace: bool,
    },
    WindowPreviewList {
        windows: Vec<WindowPreviewSpec>,
    },
    DesktopAction {
        action_id: String,
        label: String,
    },
    NewWindow {
        label: String,
        can_open: bool,
    },
    LaunchGpu {
        label: String,
        discrete: bool,
    },
    DbusItem {
        bus_name: String,
        object_path: String,
        item: DbusMenuNode,
    },
    PinToggle {
        label: String,
        pinned: bool,
    },
    AllWindows {
        label: String,
    },
    LocationAction {
        action: String,
        label: String,
    },
    Quit {
        label: String,
    },
    Separator,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPreviewSpec {
    pub window_id: u64,
    pub title: String,
    pub minimized: bool,
    pub urgent: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppMenuSpec {
    pub item_id: String,
    pub app_id: String,
    pub side: i32,
    pub is_favorite: bool,
    pub show_windows_preview: bool,
    pub items: Vec<MenuItemSpec>,
}

/// Compute screen coordinates for an icon tooltip label relative to its icon rect and dock side.
pub fn compute_tooltip_position(
    icon_x: f64,
    icon_y: f64,
    icon_w: f64,
    icon_h: f64,
    label_w: f64,
    label_h: f64,
    position: DockPosition,
    workarea: Rect,
    margin: f64,
) -> (f64, f64) {
    let center_x = icon_x + icon_w * 0.5;
    let center_y = icon_y + icon_h * 0.5;
    let (mut x, mut y) = match position {
        DockPosition::Bottom => (center_x - label_w * 0.5, icon_y - label_h - margin),
        DockPosition::Top => (center_x - label_w * 0.5, icon_y + icon_h + margin),
        DockPosition::Left => (icon_x + icon_w + margin, center_y - label_h * 0.5),
        DockPosition::Right => (icon_x - label_w - margin, center_y - label_h * 0.5),
    };

    let max_x = f64::from(workarea.x2()) - label_w - 4.0;
    let max_y = f64::from(workarea.y2()) - label_h - 4.0;
    x = x.clamp(f64::from(workarea.x) + 4.0, max_x.max(f64::from(workarea.x) + 4.0));
    y = y.clamp(f64::from(workarea.y) + 4.0, max_y.max(f64::from(workarea.y) + 4.0));
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_position_clamps_within_workarea() {
        let wa = Rect::new(0, 32, 1920, 1000);
        let (x, y) = compute_tooltip_position(4.0, 980.0, 48.0, 48.0, 140.0, 28.0, DockPosition::Bottom, wa, 8.0);
        assert!(x >= 4.0);
        assert!(y < 980.0);
    }

    #[test]
    fn menu_spec_roundtrips_json() {
        let spec = AppMenuSpec {
            item_id: "app:firefox.desktop".into(),
            app_id: "firefox.desktop".into(),
            side: 2,
            is_favorite: true,
            show_windows_preview: true,
            items: vec![
                MenuItemSpec::NewWindow {
                    label: "New Window".into(),
                    can_open: true,
                },
                MenuItemSpec::Separator,
                MenuItemSpec::PinToggle {
                    label: "Unpin".into(),
                    pinned: true,
                },
            ],
        };
        let json = serde_json::to_string(&spec).unwrap();
        let decoded: AppMenuSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec, decoded);
    }
}
