//! Serializable UI snapshot schemas pushed over `PulsarMenuBarBridge::host-command`.

use serde::{Deserialize, Serialize};

/// Unified snapshot for Wi-Fi and Bluetooth popup menus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToggleMenuSnapshot {
    pub toggle_label: String,
    pub enabled: bool,
    pub sensitive: bool,
    pub status: Option<String>,
    pub settings_label: String,
    pub rows: Vec<MenuRow>,
}

/// A single row rendered inside the dynamic section of a status popup menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MenuRow {
    Heading {
        text: String,
    },
    Empty {
        text: String,
    },
    Item {
        id: String,
        key: String,
        label: String,
        icon: String,
        active: bool,
        secure: bool,
        note: Option<String>,
        accessible_name: String,
    },
}

/// Lightweight in-place signal icon update for Wi-Fi rows when structure did not change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiIconPatch {
    pub key: String,
    pub icon: String,
}

/// Snapshot for the Battery popup menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatteryMenuSnapshot {
    pub pct_text: String,
    pub status_text: String,
    pub fill_width: i32,
    pub fill_color: String,
    pub manager_label: String,
    pub power_label: String,
}
