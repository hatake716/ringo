//! Pure-Rust desktop state, settings persistence, macOS sorting & Stacks,
//! grid layout placement, and safe filesystem operations for `ringo-shell-ui`.

use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local};
use gio::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::panel::{LEFT_BAR_WIDTH, PANEL_HEIGHT};
use crate::widgets::{compute_widget_geometry, WidgetItem, WidgetWorkArea, CELL_STRIDE};

const DOCK_RESERVE_FIXED: f64 = 86.0;
const DOCK_RESERVE_FLOAT: f64 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    None,
    SnapToGrid,
    #[default]
    Name,
    Kind,
    DateLastOpened,
    DateAdded,
    DateModified,
    DateCreated,
    Size,
}

impl SortMode {
    pub fn label_ja(self) -> &'static str {
        match self {
            Self::None => "なし",
            Self::SnapToGrid => "グリッドに沿う",
            Self::Name => "名前",
            Self::Kind => "種類",
            Self::DateLastOpened => "最後に開いた日",
            Self::DateAdded => "追加日",
            Self::DateModified => "変更日",
            Self::DateCreated => "作成日",
            Self::Size => "サイズ",
        }
    }

    pub fn dconf_arrangeorder(self) -> Option<&'static str> {
        match self {
            Self::Name => Some("NAME"),
            Self::Kind => Some("KIND"),
            Self::DateModified | Self::DateCreated | Self::DateAdded | Self::DateLastOpened => {
                Some("MODIFIEDTIME")
            }
            Self::Size => Some("SIZE"),
            Self::None | Self::SnapToGrid => None,
        }
    }

    pub fn from_dconf(keep_arranged: bool, arrangeorder: &str) -> Self {
        if !keep_arranged {
            return Self::None;
        }
        match arrangeorder.trim().to_ascii_uppercase().as_str() {
            "KIND" => Self::Kind,
            "MODIFIEDTIME" => Self::DateModified,
            "SIZE" => Self::Size,
            _ => Self::Name,
        }
    }

    pub fn is_auto_sorted(self) -> bool {
        !matches!(self, Self::None | Self::SnapToGrid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StackGroupBy {
    #[default]
    Kind,
    DateLastOpened,
    DateAdded,
    DateModified,
    DateCreated,
}

impl StackGroupBy {
    pub fn label_ja(self) -> &'static str {
        match self {
            Self::Kind => "種類",
            Self::DateLastOpened => "最後に開いた日",
            Self::DateAdded => "追加日",
            Self::DateModified => "変更日",
            Self::DateCreated => "作成日",
        }
    }

    pub const ALL: &'static [StackGroupBy] = &[
        Self::Kind,
        Self::DateLastOpened,
        Self::DateAdded,
        Self::DateModified,
        Self::DateCreated,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LabelPosition {
    #[default]
    Bottom,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StartCorner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl StartCorner {
    pub fn as_dconf_nick(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
        }
    }

    pub fn from_dconf_nick(s: &str) -> Self {
        match s.trim() {
            "top-left" => Self::TopLeft,
            "bottom-left" => Self::BottomLeft,
            "bottom-right" => Self::BottomRight,
            _ => Self::TopRight,
        }
    }

    pub fn label_ja(self) -> &'static str {
        match self {
            Self::TopRight => "右上 (macOS標準)",
            Self::TopLeft => "左上",
            Self::BottomRight => "右下",
            Self::BottomLeft => "左下",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopViewSettings {
    pub icon_size_px: i32,
    pub grid_spacing: i32,
    pub text_size: i32,
    pub label_position: LabelPosition,
    pub show_item_info: bool,
    pub show_icon_preview: bool,
    pub use_stacks: bool,
    pub stack_group_by: StackGroupBy,
    pub sort_by: SortMode,
    pub start_corner: StartCorner,
    pub show_home: bool,
    pub show_trash: bool,
    pub show_volumes: bool,
    pub show_hidden: bool,
    pub dark_text_labels: bool,
    /// Saved free/snapped grid `(col, row)` positions keyed by item id when `sort_by` is None/SnapToGrid.
    pub custom_cells: HashMap<String, (i32, i32)>,
    /// Normalized `(nx, ny)` in `[0.0, 1.0]` grid space synced across displays of varying resolutions.
    pub custom_positions: HashMap<String, (f64, f64)>,
}

impl Default for DesktopViewSettings {
    fn default() -> Self {
        Self {
            icon_size_px: 64,
            grid_spacing: 52,
            text_size: 12,
            label_position: LabelPosition::Bottom,
            show_item_info: false,
            show_icon_preview: true,
            use_stacks: false,
            stack_group_by: StackGroupBy::Kind,
            sort_by: SortMode::Name,
            start_corner: StartCorner::TopRight,
            show_home: false,
            show_trash: false,
            show_volumes: false,
            show_hidden: false,
            dark_text_labels: false,
            custom_cells: HashMap::new(),
            custom_positions: HashMap::new(),
        }
    }
}

impl DesktopViewSettings {
    pub fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("ringo").join("desktop-view.json"))
    }

    pub fn load() -> Self {
        let mut s = Self::default();
        let has_file = Self::config_path()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<DesktopViewSettings>(&raw).ok());

        if let Some(loaded) = has_file {
            s = loaded;
        } else {
            // Seed initial defaults from existing desktop-icons dconf settings.
            s.sync_from_dconf();
        }
        s.clamp();
        s
    }

    pub fn clamp(&mut self) {
        self.icon_size_px = self.icon_size_px.clamp(32, 128);
        self.grid_spacing = self.grid_spacing.clamp(16, 100);
        self.text_size = self.text_size.clamp(10, 16);
    }

    fn sync_from_dconf(&mut self) {
        let map = dconf_dump_section("/org/ringo/shell/extensions/desktop-icons/");
        if let Some(v) = map.get("icon-size") {
            self.icon_size_px = match unquote_gvariant(v).as_str() {
                "tiny" => 40,
                "small" => 48,
                "standard" => 64,
                "large" => 76,
                _ => 64,
            };
        }
        if let Some(v) = map.get("start-corner") {
            self.start_corner = StartCorner::from_dconf_nick(&unquote_gvariant(v));
        }
        if let Some(b) = parse_bool(map.get("keep-stacked")) {
            self.use_stacks = b;
        }
        let keep_arranged = parse_bool(map.get("keep-arranged")).unwrap_or(true);
        let arrange_order = map
            .get("arrangeorder")
            .map(|v| unquote_gvariant(v))
            .unwrap_or_else(|| "NAME".to_string());
        self.sort_by = SortMode::from_dconf(keep_arranged, &arrange_order);
        if let Some(b) = parse_bool(map.get("show-home")) {
            self.show_home = b;
        }
        if let Some(b) = parse_bool(map.get("show-trash")) {
            self.show_trash = b;
        }
        if let Some(b) = parse_bool(map.get("show-volumes")) {
            self.show_volumes = b;
        }
        if let Some(b) = parse_bool(map.get("dark-text-in-labels")) {
            self.dark_text_labels = b;
        }
    }

    pub fn save(&self) {
        if let Some(path) = Self::config_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let tmp = path.with_extension("json.tmp");
                if fs::write(&tmp, &json).is_ok() {
                    let _ = fs::rename(&tmp, &path);
                }
            }
        }
        self.sync_to_dconf();
    }

    fn sync_to_dconf(&self) {
        let icon_nick = if self.icon_size_px <= 42 {
            "tiny"
        } else if self.icon_size_px <= 54 {
            "small"
        } else if self.icon_size_px <= 70 {
            "standard"
        } else {
            "large"
        };
        let keep_arranged = self.sort_by.is_auto_sorted();
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/icon-size",
            &format!("'{icon_nick}'"),
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/start-corner",
            &format!("'{}'", self.start_corner.as_dconf_nick()),
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/keep-stacked",
            if self.use_stacks { "true" } else { "false" },
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/keep-arranged",
            if keep_arranged { "true" } else { "false" },
        );
        if let Some(ord) = self.sort_by.dconf_arrangeorder() {
            dconf_write_async(
                "/org/ringo/shell/extensions/desktop-icons/arrangeorder",
                &format!("'{ord}'"),
            );
        }
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/show-home",
            if self.show_home { "true" } else { "false" },
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/show-trash",
            if self.show_trash { "true" } else { "false" },
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/show-volumes",
            if self.show_volumes { "true" } else { "false" },
        );
        dconf_write_async(
            "/org/ringo/shell/extensions/desktop-icons/dark-text-in-labels",
            if self.dark_text_labels { "true" } else { "false" },
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialItemKind {
    None,
    Home,
    Trash,
    Volume,
}

#[derive(Debug, Clone)]
pub struct DesktopItem {
    pub id: String,
    pub path: Option<PathBuf>,
    pub uri: String,
    pub name: String,
    pub display_name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub size: u64,
    pub child_count: Option<usize>,
    pub modified_secs: i64,
    pub created_secs: i64,
    pub accessed_secs: i64,
    pub added_secs: i64,
    pub mime_type: String,
    pub kind_label: String,
    pub icon_name: String,
    pub special: SpecialItemKind,
}

impl DesktopItem {
    pub fn is_special(&self) -> bool {
        self.special != SpecialItemKind::None
    }

    pub fn info_subtitle(&self) -> String {
        if self.special == SpecialItemKind::Trash {
            return "ゴミ箱".to_string();
        }
        if self.is_dir {
            match self.child_count {
                Some(n) => format!("{n} 項目"),
                None => "フォルダ".to_string(),
            }
        } else {
            format_bytes_ja(self.size)
        }
    }

    pub fn is_image_previewable(&self) -> bool {
        if self.is_dir || self.is_broken_symlink || self.size == 0 || self.size > 32 * 1024 * 1024 {
            return false;
        }
        let mime = self.mime_type.as_str();
        matches!(
            mime,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp" | "image/svg+xml"
        )
    }

    pub fn stack_key(&self, group_by: StackGroupBy, now_secs: i64) -> Option<(String, i64)> {
        if self.is_special() {
            return None;
        }
        match group_by {
            StackGroupBy::Kind => {
                // macOS keeps folders outside kind-stacks while stacking files by kind.
                if self.is_dir {
                    return None;
                }
                Some((self.kind_label.clone(), kind_rank(&self.kind_label)))
            }
            StackGroupBy::DateLastOpened => Some(date_bucket_ja(self.accessed_secs, now_secs)),
            StackGroupBy::DateAdded => Some(date_bucket_ja(self.added_secs, now_secs)),
            StackGroupBy::DateModified => Some(date_bucket_ja(self.modified_secs, now_secs)),
            StackGroupBy::DateCreated => Some(date_bucket_ja(self.created_secs, now_secs)),
        }
    }
}

#[derive(Debug, Clone)]
pub enum DesktopDisplayNode {
    Single(DesktopItem),
    Stack {
        id: String,
        title: String,
        items: Vec<DesktopItem>,
        expanded: bool,
    },
}

impl DesktopDisplayNode {
    pub fn id(&self) -> &str {
        match self {
            Self::Single(item) => &item.id,
            Self::Stack { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlacedNode {
    pub node: DesktopDisplayNode,
    pub col: i32,
    pub row: i32,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct DesktopGridMetrics {
    pub area_x: f64,
    pub area_y: f64,
    pub area_w: f64,
    pub area_h: f64,
    pub cell_w: f64,
    pub cell_h: f64,
    pub cols: i32,
    pub rows: i32,
    pub align_right: bool,
    pub align_bottom: bool,
}

impl DesktopGridMetrics {
    pub fn compute(mon_w: f64, mon_h: f64, dock_fixed: bool, settings: &DesktopViewSettings) -> Self {
        // Unified 16px macOS outer margin matching Desktop Widgets (`GAP = 16.0`, left = `LEFT_BAR_WIDTH + 16.0`, top = `PANEL_HEIGHT + 16.0`).
        let left_reserve = LEFT_BAR_WIDTH as f64;
        let margin_x = 16.0;
        let top = PANEL_HEIGHT as f64 + 16.0;
        let bottom = if dock_fixed {
            DOCK_RESERVE_FIXED
        } else {
            DOCK_RESERVE_FLOAT
        };
        let area_x = left_reserve + margin_x;
        let area_y = top;
        let area_w = (mon_w - area_x - margin_x).max(200.0);
        let area_h = (mon_h - top - bottom).max(160.0);

        let spacing_factor = (settings.grid_spacing as f64 - 52.0) * 0.45;
        let (cell_w, cell_h) = match settings.label_position {
            LabelPosition::Bottom => {
                let w = (settings.icon_size_px as f64 + 34.0 + spacing_factor).clamp(76.0, 176.0);
                let extra_info = if settings.show_item_info { 16.0 } else { 0.0 };
                let h = (settings.icon_size_px as f64
                    + (settings.text_size as f64 * 2.9)
                    + 22.0
                    + extra_info
                    + spacing_factor * 0.7)
                    .clamp(84.0, 210.0);
                (w.round(), h.round())
            }
            LabelPosition::Right => {
                let w = (settings.icon_size_px as f64 + 132.0 + spacing_factor).clamp(164.0, 290.0);
                let h = (settings.icon_size_px as f64 + 22.0 + spacing_factor * 0.5).clamp(56.0, 160.0);
                (w.round(), h.round())
            }
        };

        let cols = ((area_w / cell_w).floor() as i32).max(1);
        let rows = ((area_h / cell_h).floor() as i32).max(1);
        let align_right = matches!(
            settings.start_corner,
            StartCorner::TopRight | StartCorner::BottomRight
        );
        let align_bottom = matches!(
            settings.start_corner,
            StartCorner::BottomRight | StartCorner::BottomLeft
        );
        Self {
            area_x,
            area_y,
            area_w,
            area_h,
            cell_w,
            cell_h,
            cols,
            rows,
            align_right,
            align_bottom,
        }
    }

    pub fn cell_origin(&self, col: i32, row: i32) -> (f64, f64) {
        let c = col.clamp(0, self.cols - 1);
        let r = row.clamp(0, self.rows - 1);
        // Hug whichever outer corner `StartCorner` targets cleanly at the 16px margin.
        let total_w = self.cols as f64 * self.cell_w;
        let total_h = self.rows as f64 * self.cell_h;
        let offset_x = if self.align_right {
            (self.area_w - total_w).max(0.0)
        } else {
            0.0
        };
        let offset_y = if self.align_bottom {
            (self.area_h - total_h).max(0.0)
        } else {
            0.0
        };
        let x = self.area_x + offset_x + c as f64 * self.cell_w;
        let y = self.area_y + offset_y + r as f64 * self.cell_h;
        (x.round(), y.round())
    }

    pub fn point_to_cell(&self, px: f64, py: f64) -> (i32, i32) {
        let total_w = self.cols as f64 * self.cell_w;
        let total_h = self.rows as f64 * self.cell_h;
        let offset_x = if self.align_right {
            (self.area_w - total_w).max(0.0)
        } else {
            0.0
        };
        let offset_y = if self.align_bottom {
            (self.area_h - total_h).max(0.0)
        } else {
            0.0
        };
        let col = (((px - (self.area_x + offset_x)) / self.cell_w).floor() as i32)
            .clamp(0, self.cols - 1);
        let row = (((py - (self.area_y + offset_y)) / self.cell_h).floor() as i32)
            .clamp(0, self.rows - 1);
        (col, row)
    }

    pub fn ordered_slots(&self, corner: StartCorner) -> Vec<(i32, i32)> {
        let mut slots = Vec::with_capacity((self.cols * self.rows) as usize);
        let col_iter: Vec<i32> = match corner {
            StartCorner::TopRight | StartCorner::BottomRight => (0..self.cols).rev().collect(),
            StartCorner::TopLeft | StartCorner::BottomLeft => (0..self.cols).collect(),
        };
        let row_iter: Vec<i32> = match corner {
            StartCorner::TopRight | StartCorner::TopLeft => (0..self.rows).collect(),
            StartCorner::BottomRight | StartCorner::BottomLeft => (0..self.rows).rev().collect(),
        };
        for &c in &col_iter {
            for &r in &row_iter {
                slots.push((c, r));
            }
        }
        slots
    }

    pub fn cell_to_normalized(&self, col: i32, row: i32) -> (f64, f64) {
        let c = col.clamp(0, self.cols - 1);
        let r = row.clamp(0, self.rows - 1);
        let nx = if self.cols > 1 {
            f64::from(c) / f64::from(self.cols - 1)
        } else {
            0.0
        };
        let ny = if self.rows > 1 {
            f64::from(r) / f64::from(self.rows - 1)
        } else {
            0.0
        };
        (nx, ny)
    }

    pub fn normalized_to_cell(&self, nx: f64, ny: f64) -> (i32, i32) {
        let fx = if nx.is_finite() {
            nx.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fy = if ny.is_finite() {
            ny.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let col = ((fx * f64::from((self.cols - 1).max(0))).round() as i32)
            .clamp(0, self.cols - 1);
        let row = ((fy * f64::from((self.rows - 1).max(0))).round() as i32)
            .clamp(0, self.rows - 1);
        (col, row)
    }

    pub fn widget_occupied_cells(
        &self,
        widget_rects: &[(f64, f64, f64, f64)],
    ) -> HashSet<(i32, i32)> {
        let mut occupied = HashSet::new();
        for c in 0..self.cols {
            for r in 0..self.rows {
                let (cx, cy) = self.cell_origin(c, r);
                let overlaps = widget_rects.iter().any(|&(wx, wy, ww, wh)| {
                    cx < wx + ww + 8.0
                        && cx + self.cell_w > wx - 8.0
                        && cy < wy + wh + 8.0
                        && cy + self.cell_h > wy - 8.0
                });
                if overlaps {
                    occupied.insert((c, r));
                }
            }
        }
        occupied
    }

    pub fn find_nearest_free_cell(
        &self,
        occupied: &HashSet<(i32, i32)>,
        target_col: i32,
        target_row: i32,
    ) -> Option<(i32, i32)> {
        let tc = target_col.clamp(0, self.cols - 1);
        let tr = target_row.clamp(0, self.rows - 1);
        let mut best: Option<(i32, i32, i32)> = None;
        for c in 0..self.cols {
            for r in 0..self.rows {
                if occupied.contains(&(c, r)) {
                    continue;
                }
                let dc = c - tc;
                let dr = r - tr;
                let cand = (dc * dc + dr * dr, c, r);
                if best.is_none_or(|b| cand < b) {
                    best = Some(cand);
                }
            }
        }
        best.map(|(_, c, r)| (c, r))
    }
}

/// Resolves and validates the user's XDG Desktop directory, refusing `$HOME` itself.
pub fn resolve_desktop_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME 環境変数が設定されていません".to_string())?;

    let candidate = glib::user_special_dir(glib::UserDirectory::Desktop)
        .or_else(|| parse_user_dirs_desktop(&home));

    validate_and_ensure_desktop_dir(candidate.as_deref(), &home)
}

pub fn validate_and_ensure_desktop_dir(
    candidate: Option<&Path>,
    home: &Path,
) -> Result<PathBuf, String> {
    let Some(path) = candidate else {
        return Err("XDG_DESKTOP_DIR が設定されていません".to_string());
    };
    if path.as_os_str().is_empty() || path == home {
        return Err("XDG_DESKTOP_DIR がホームディレクトリと同一のため操作を中止しました".to_string());
    }
    if !path.exists() {
        fs::create_dir_all(path).map_err(|e| format!("デスクトップフォルダの作成に失敗しました: {e}"))?;
    }
    if !path.is_dir() {
        return Err("デスクトップパスがディレクトリではありません".to_string());
    }
    Ok(path.to_path_buf())
}

fn parse_user_dirs_desktop(home: &Path) -> Option<PathBuf> {
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("user-dirs.dirs");
    let raw = fs::read_to_string(cfg).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("XDG_DESKTOP_DIR=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if val.is_empty() {
                return None;
            }
            if let Some(rel) = val.strip_prefix("$HOME/") {
                return Some(home.join(rel));
            }
            if val == "$HOME" {
                return Some(home.to_path_buf());
            }
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Scans `desktop_dir` plus optional special items (Home / Trash / Volumes).
pub fn scan_desktop_items(desktop_dir: &Path, settings: &DesktopViewSettings) -> Vec<DesktopItem> {
    let mut items = Vec::new();

    if settings.show_home {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            items.push(DesktopItem {
                id: "special:home".to_string(),
                uri: path_to_file_uri(&home),
                path: Some(home),
                name: "ホーム".to_string(),
                display_name: "ホーム".to_string(),
                is_dir: true,
                is_symlink: false,
                is_broken_symlink: false,
                size: 0,
                child_count: None,
                modified_secs: 0,
                created_secs: 0,
                accessed_secs: 0,
                added_secs: 0,
                mime_type: "inode/directory".to_string(),
                kind_label: "フォルダ".to_string(),
                icon_name: "user-home".to_string(),
                special: SpecialItemKind::Home,
            });
        }
    }

    if settings.show_trash {
        items.push(DesktopItem {
            id: "special:trash".to_string(),
            path: None,
            uri: "trash:///".to_string(),
            name: "ゴミ箱".to_string(),
            display_name: "ゴミ箱".to_string(),
            is_dir: true,
            is_symlink: false,
            is_broken_symlink: false,
            size: 0,
            child_count: None,
            modified_secs: 0,
            created_secs: 0,
            accessed_secs: 0,
            added_secs: 0,
            mime_type: "inode/directory".to_string(),
            kind_label: "フォルダ".to_string(),
            icon_name: "user-trash".to_string(),
            special: SpecialItemKind::Trash,
        });
    }

    if settings.show_volumes {
        let vm = gio::VolumeMonitor::get();
        for mount in vm.mounts() {
            let root = mount.root();
            let path = root.path();
            let uri = root.uri().to_string();
            let name = mount.name().to_string();
            items.push(DesktopItem {
                id: format!("special:volume:{uri}"),
                path,
                uri,
                name: name.clone(),
                display_name: name,
                is_dir: true,
                is_symlink: false,
                is_broken_symlink: false,
                size: 0,
                child_count: None,
                modified_secs: 0,
                created_secs: 0,
                accessed_secs: 0,
                added_secs: 0,
                mime_type: "inode/directory".to_string(),
                kind_label: "ボリューム".to_string(),
                icon_name: "drive-removable-media".to_string(),
                special: SpecialItemKind::Volume,
            });
        }
    }

    if let Ok(rd) = fs::read_dir(desktop_dir) {
        for entry in rd.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !settings.show_hidden && file_name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let sym_meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_symlink = sym_meta.file_type().is_symlink();
            let target_meta = if is_symlink { fs::metadata(&path).ok() } else { Some(sym_meta.clone()) };
            let is_broken_symlink = is_symlink && target_meta.is_none();
            let meta = target_meta.as_ref().unwrap_or(&sym_meta);
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let child_count = if is_dir {
                fs::read_dir(&path)
                    .ok()
                    .map(|it| {
                        it.flatten()
                            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                            .count()
                    })
            } else {
                None
            };

            let modified_secs = system_time_secs(meta.modified().ok()).unwrap_or(meta.mtime());
            let created_secs = system_time_secs(meta.created().ok()).unwrap_or(modified_secs);
            let accessed_secs = system_time_secs(meta.accessed().ok()).unwrap_or(meta.atime());
            let added_secs = meta.ctime();

            let (mime_type, kind_label, icon_name) = classify_entry(&path, &file_name, is_dir, is_broken_symlink);
            let display_name = if file_name.ends_with(".desktop") {
                read_desktop_entry_name(&path).unwrap_or_else(|| file_name.clone())
            } else {
                file_name.clone()
            };

            items.push(DesktopItem {
                id: format!("file:{file_name}"),
                uri: path_to_file_uri(&path),
                path: Some(path),
                name: file_name,
                display_name,
                is_dir,
                is_symlink,
                is_broken_symlink,
                size,
                child_count,
                modified_secs,
                created_secs,
                accessed_secs,
                added_secs,
                mime_type,
                kind_label,
                icon_name,
                special: SpecialItemKind::None,
            });
        }
    }

    let first_regular = items.iter().position(|i| !i.is_special()).unwrap_or(items.len());
    items[first_regular..].sort_by(|a, b| {
        nat_cmp(&a.display_name, &b.display_name).then_with(|| a.name.cmp(&b.name))
    });

    items
}

pub fn sort_items(items: &mut [DesktopItem], mode: SortMode) {
    items.sort_by(|a, b| {
        // Special icons first, then regular entries.
        let sp = b.is_special().cmp(&a.is_special());
        if sp != std::cmp::Ordering::Equal {
            return sp;
        }
        match mode {
            SortMode::None | SortMode::SnapToGrid | SortMode::Name => {
                nat_cmp(&a.display_name, &b.display_name)
            }
            SortMode::Kind => kind_rank(&a.kind_label)
                .cmp(&kind_rank(&b.kind_label))
                .then_with(|| a.kind_label.cmp(&b.kind_label))
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
            SortMode::DateLastOpened => b
                .accessed_secs
                .cmp(&a.accessed_secs)
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
            SortMode::DateAdded => b
                .added_secs
                .cmp(&a.added_secs)
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
            SortMode::DateModified => b
                .modified_secs
                .cmp(&a.modified_secs)
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
            SortMode::DateCreated => b
                .created_secs
                .cmp(&a.created_secs)
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
            SortMode::Size => b
                .size
                .cmp(&a.size)
                .then_with(|| nat_cmp(&a.display_name, &b.display_name)),
        }
    });
}

/// Builds display nodes (either individual items or macOS collapsible Stacks).
pub fn build_display_nodes(
    mut items: Vec<DesktopItem>,
    settings: &DesktopViewSettings,
    expanded_stacks: &HashSet<String>,
    now_secs: i64,
) -> Vec<DesktopDisplayNode> {
    if !settings.use_stacks {
        if settings.sort_by.is_auto_sorted() {
            sort_items(&mut items, settings.sort_by);
        }
        return items.into_iter().map(DesktopDisplayNode::Single).collect();
    }

    sort_items(&mut items, SortMode::Name);
    let mut singles: Vec<DesktopDisplayNode> = Vec::new();
    let mut groups: HashMap<String, (i64, Vec<DesktopItem>)> = HashMap::new();

    for item in items {
        if let Some((title, rank)) = item.stack_key(settings.stack_group_by, now_secs) {
            groups
                .entry(title)
                .or_insert_with(|| (rank, Vec::new()))
                .1
                .push(item);
        } else {
            singles.push(DesktopDisplayNode::Single(item));
        }
    }

    let mut group_vec: Vec<(String, i64, Vec<DesktopItem>)> = groups
        .into_iter()
        .map(|(k, (rank, list))| (k, rank, list))
        .collect();
    group_vec.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut result = singles;
    for (title, _rank, mut list) in group_vec {
        if list.len() == 1 {
            result.push(DesktopDisplayNode::Single(list.remove(0)));
        } else {
            let stack_id = format!("stack:{:?}:{title}", settings.stack_group_by);
            let expanded = expanded_stacks.contains(&stack_id);
            let stack_items = list.clone();
            result.push(DesktopDisplayNode::Stack {
                id: stack_id,
                title,
                items: stack_items,
                expanded,
            });
            if expanded {
                for child in list {
                    result.push(DesktopDisplayNode::Single(child));
                }
            }
        }
    }
    result
}

/// Places display nodes onto the monitor grid while avoiding widget rectangles.
pub fn layout_nodes(
    nodes: Vec<DesktopDisplayNode>,
    metrics: DesktopGridMetrics,
    settings: &DesktopViewSettings,
    widget_rects: &[(f64, f64, f64, f64)],
) -> Vec<PlacedNode> {
    let mut occupied = metrics.widget_occupied_cells(widget_rects);

    let slots = metrics.ordered_slots(settings.start_corner);
    let mut placed = Vec::with_capacity(nodes.len());
    let use_custom = !settings.use_stacks && !settings.sort_by.is_auto_sorted();

    // Pass 1: honor saved normalized/legacy custom positions when Sort By is None / SnapToGrid.
    let mut remaining = Vec::new();
    for node in nodes {
        if use_custom {
            let desired = settings
                .custom_positions
                .get(node.id())
                .copied()
                .filter(|(nx, ny)| nx.is_finite() && ny.is_finite())
                .map(|(nx, ny)| metrics.normalized_to_cell(nx, ny))
                .or_else(|| {
                    settings
                        .custom_cells
                        .get(node.id())
                        .copied()
                        .map(|(sc, sr)| (sc.clamp(0, metrics.cols - 1), sr.clamp(0, metrics.rows - 1)))
                });
            if let Some(target) = desired {
                let resolved = if !occupied.contains(&target) {
                    Some(target)
                } else {
                    metrics.find_nearest_free_cell(&occupied, target.0, target.1)
                };
                if let Some((cc, cr)) = resolved {
                    occupied.insert((cc, cr));
                    let (x, y) = metrics.cell_origin(cc, cr);
                    placed.push(PlacedNode {
                        node,
                        col: cc,
                        row: cr,
                        x,
                        y,
                        width: metrics.cell_w,
                        height: metrics.cell_h,
                    });
                    continue;
                }
            }
        }
        remaining.push(node);
    }

    // Pass 2: assign remaining nodes into ordered free slots.
    for node in remaining {
        let cell = slots
            .iter()
            .copied()
            .find(|slot| !occupied.contains(slot))
            .unwrap_or((metrics.cols - 1, metrics.rows - 1));
        occupied.insert(cell);
        let (x, y) = metrics.cell_origin(cell.0, cell.1);
        placed.push(PlacedNode {
            node,
            col: cell.0,
            row: cell.1,
            x,
            y,
            width: metrics.cell_w,
            height: metrics.cell_h,
        });
    }

    placed
}

/// Applies a desktop icon drag-drop to `settings`, snapshotting auto-sorted layouts
/// before switching to `SortMode::None`, swapping 1-to-1 when dropping on an occupied cell,
/// and avoiding widget rectangles.
pub fn apply_desktop_icon_drop(
    settings: &mut DesktopViewSettings,
    placed_nodes: &[PlacedNode],
    metrics: DesktopGridMetrics,
    widget_rects: &[(f64, f64, f64, f64)],
    item_id: &str,
    target_cell: (i32, i32),
) -> bool {
    if settings.use_stacks {
        return false;
    }
    let widget_occupied = metrics.widget_occupied_cells(widget_rects);
    let tc = (
        target_cell.0.clamp(0, metrics.cols - 1),
        target_cell.1.clamp(0, metrics.rows - 1),
    );
    let dest = if !widget_occupied.contains(&tc) {
        tc
    } else if let Some(free) = metrics.find_nearest_free_cell(&widget_occupied, tc.0, tc.1) {
        free
    } else {
        return false;
    };

    if settings.sort_by.is_auto_sorted() {
        settings.custom_cells.clear();
        settings.custom_positions.clear();
        for p in placed_nodes {
            let id = p.node.id().to_string();
            settings.custom_cells.insert(id.clone(), (p.col, p.row));
            settings
                .custom_positions
                .insert(id, metrics.cell_to_normalized(p.col, p.row));
        }
        settings.sort_by = SortMode::None;
    } else {
        for p in placed_nodes {
            let id = p.node.id();
            if !settings.custom_positions.contains_key(id) {
                settings
                    .custom_cells
                    .entry(id.to_string())
                    .or_insert((p.col, p.row));
                settings
                    .custom_positions
                    .insert(id.to_string(), metrics.cell_to_normalized(p.col, p.row));
            }
        }
    }

    let orig_cell = placed_nodes
        .iter()
        .find(|p| p.node.id() == item_id)
        .map(|p| (p.col, p.row));
    let occupant_id = placed_nodes
        .iter()
        .find(|p| p.node.id() != item_id && (p.col, p.row) == dest)
        .map(|p| p.node.id().to_string());

    if let (Some(occ_id), Some(orig)) = (occupant_id, orig_cell) {
        if !widget_occupied.contains(&orig) {
            settings.custom_cells.insert(occ_id.clone(), orig);
            settings
                .custom_positions
                .insert(occ_id, metrics.cell_to_normalized(orig.0, orig.1));
        }
    }

    settings.custom_cells.insert(item_id.to_string(), dest);
    settings
        .custom_positions
        .insert(item_id.to_string(), metrics.cell_to_normalized(dest.0, dest.1));
    true
}

/// Assigns custom grid positions for externally dropped files around `(drop_x, drop_y)`.
pub fn assign_dropped_file_positions(
    settings: &mut DesktopViewSettings,
    placed_nodes: &[PlacedNode],
    metrics: DesktopGridMetrics,
    widget_rects: &[(f64, f64, f64, f64)],
    new_item_ids: &[String],
    drop_x: f64,
    drop_y: f64,
) -> bool {
    if settings.use_stacks || settings.sort_by.is_auto_sorted() || new_item_ids.is_empty() {
        return false;
    }
    let mut occupied = metrics.widget_occupied_cells(widget_rects);
    let new_set: HashSet<&str> = new_item_ids.iter().map(String::as_str).collect();
    for p in placed_nodes {
        if !new_set.contains(p.node.id()) {
            occupied.insert((p.col, p.row));
        }
    }
    let drop_cell = metrics.point_to_cell(drop_x, drop_y);
    let mut changed = false;
    for id in new_item_ids {
        let cell = if !occupied.contains(&drop_cell) {
            Some(drop_cell)
        } else {
            metrics.find_nearest_free_cell(&occupied, drop_cell.0, drop_cell.1)
        };
        if let Some(c) = cell {
            occupied.insert(c);
            settings.custom_cells.insert(id.clone(), c);
            settings
                .custom_positions
                .insert(id.clone(), metrics.cell_to_normalized(c.0, c.1));
            changed = true;
        }
    }
    changed
}

/// Migrates saved custom cell/normalized positions when a desktop item is renamed.
pub fn migrate_custom_position_on_rename(
    settings: &mut DesktopViewSettings,
    old_id: &str,
    new_id: &str,
) -> bool {
    if old_id == new_id {
        return false;
    }
    let mut changed = false;
    if let Some(cell) = settings.custom_cells.remove(old_id) {
        settings.custom_cells.insert(new_id.to_string(), cell);
        changed = true;
    }
    if let Some(pos) = settings.custom_positions.remove(old_id) {
        settings.custom_positions.insert(new_id.to_string(), pos);
        changed = true;
    }
    changed
}

/// Creates a unique macOS-named folder (`名称未設定フォルダ`, `名称未設定フォルダ 2`, ...).
pub fn create_new_folder(desktop_dir: &Path) -> io::Result<PathBuf> {
    let base = "名称未設定フォルダ";
    for idx in 1..=9999u32 {
        let name = if idx == 1 {
            base.to_string()
        } else {
            format!("{base} {idx}")
        };
        let target = desktop_dir.join(&name);
        match fs::create_dir(&target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "新規フォルダの名前を確保できませんでした",
    ))
}

/// Atomically creates a unique file (`O_CREAT | O_EXCL`, never overwrites or follows symlinks).
pub fn create_unique_file(
    desktop_dir: &Path,
    base_stem: &str,
    ext: &str,
    content: &[u8],
) -> io::Result<PathBuf> {
    use std::io::Write;
    let suffix = if ext.is_empty() {
        String::new()
    } else if ext.starts_with('.') {
        ext.to_string()
    } else {
        format!(".{ext}")
    };
    for idx in 1..=9999u32 {
        let name = if idx == 1 {
            format!("{base_stem}{suffix}")
        } else {
            format!("{base_stem} {idx}{suffix}")
        };
        let target = desktop_dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut f) => {
                if !content.is_empty() {
                    f.write_all(content)?;
                }
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "一意なファイル名を確保できませんでした",
    ))
}

pub fn rename_item(src: &Path, new_name: &str) -> Result<PathBuf, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains('/') {
        return Err("無効な名前です".to_string());
    }
    let parent = src
        .parent()
        .ok_or_else(|| "親ディレクトリを特定できません".to_string())?;
    let dst = parent.join(trimmed);
    if dst == src {
        return Ok(dst);
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(format!("「{trimmed}」は既に存在します"));
    }
    fs::rename(src, &dst).map_err(|e| format!("名前の変更に失敗しました: {e}"))?;
    Ok(dst)
}

pub fn duplicate_item(src: &Path) -> Result<PathBuf, String> {
    let parent = src
        .parent()
        .ok_or_else(|| "親ディレクトリを特定できません".to_string())?;
    let fname = src
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "ファイル名を取得できません".to_string())?;
    let is_dir = src.is_dir();
    let (stem, ext) = split_name_ext(fname, is_dir);

    let dst = find_unique_copy_target(parent, &stem, &ext)?;
    copy_path_recursive(src, &dst).map_err(|e| format!("複製に失敗しました: {e}"))?;
    Ok(dst)
}

pub fn paste_paths(
    desktop_dir: &Path,
    sources: &[PathBuf],
    is_cut: bool,
) -> Result<Vec<PathBuf>, String> {
    let mut created = Vec::new();
    for src in sources {
        if !src.exists() && fs::symlink_metadata(src).is_err() {
            continue;
        }
        let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let is_dir = src.is_dir();
        let mut dst = desktop_dir.join(fname);
        if dst == *src {
            if is_cut {
                continue;
            }
            let (stem, ext) = split_name_ext(fname, is_dir);
            dst = find_unique_copy_target(desktop_dir, &stem, &ext)?;
        } else if fs::symlink_metadata(&dst).is_ok() {
            let (stem, ext) = split_name_ext(fname, is_dir);
            dst = find_unique_copy_target(desktop_dir, &stem, &ext)?;
        }

        if is_cut {
            if fs::rename(src, &dst).is_err() {
                copy_path_recursive(src, &dst)
                    .map_err(|e| format!("移動コピーに失敗しました: {e}"))?;
                if is_dir {
                    let _ = fs::remove_dir_all(src);
                } else {
                    let _ = fs::remove_file(src);
                }
            }
        } else {
            copy_path_recursive(src, &dst).map_err(|e| format!("コピーに失敗しました: {e}"))?;
        }
        created.push(dst);
    }
    Ok(created)
}

pub fn trash_paths(paths: &[PathBuf]) -> Result<(), String> {
    for p in paths {
        let gfile = gio::File::for_path(p);
        gfile
            .trash(gio::Cancellable::NONE)
            .map_err(|e| format!("ゴミ箱への移動に失敗しました ({}): {e}", p.display()))?;
    }
    Ok(())
}

pub fn compress_paths(desktop_dir: &Path, paths: &[PathBuf]) -> Result<PathBuf, String> {
    if paths.is_empty() {
        return Err("圧縮する項目がありません".to_string());
    }
    let base_stem = if paths.len() == 1 {
        let fname = paths[0]
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("アーカイブ");
        let (stem, _) = split_name_ext(fname, paths[0].is_dir());
        stem
    } else {
        "アーカイブ".to_string()
    };

    let archive_path = find_unique_named_target(desktop_dir, &base_stem, ".zip")?;
    let archive_name = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "アーカイブ名を作成できません".to_string())?
        .to_string();

    let rel_names: Vec<String> = paths
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(ToOwned::to_owned))
        .collect();
    if rel_names.is_empty() {
        return Err("圧縮対象の名前を取得できません".to_string());
    }

    let status = Command::new("zip")
        .current_dir(desktop_dir)
        .arg("-r")
        .arg("-q")
        .arg(&archive_name)
        .args(&rel_names)
        .status()
        .map_err(|e| format!("zip の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err(format!("圧縮に失敗しました (終了コード {:?})", status.code()));
    }
    Ok(archive_path)
}

pub fn is_archive_path(path: &Path) -> bool {
    let lower = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tzst")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
}

pub fn extract_archive(desktop_dir: &Path, archive: &Path) -> Result<PathBuf, String> {
    let fname = archive
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "アーカイブ名を取得できません".to_string())?;
    let lower = fname.to_ascii_lowercase();
    let stem = strip_archive_ext(fname);
    let out_dir = find_unique_named_target(desktop_dir, &stem, "")?;
    fs::create_dir(&out_dir).map_err(|e| format!("展開先フォルダを作成できません: {e}"))?;

    let status = if lower.ends_with(".zip") {
        Command::new("unzip")
            .arg("-q")
            .arg(archive)
            .arg("-d")
            .arg(&out_dir)
            .status()
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        Command::new("tar")
            .arg("--zstd")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(&out_dir)
            .status()
    } else {
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(&out_dir)
            .status()
    }
    .map_err(|e| format!("展開コマンドの起動に失敗しました: {e}"))?;

    if !status.success() {
        let _ = fs::remove_dir(&out_dir);
        return Err(format!("展開に失敗しました (終了コード {:?})", status.code()));
    }
    Ok(out_dir)
}

/// Parses `x-special/gnome-copied-files` or `text/uri-list` into `(is_cut, Vec<PathBuf>)`.
pub fn parse_clipboard_file_uris(raw: &str) -> Option<(bool, Vec<PathBuf>)> {
    let mut lines = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .peekable();
    let mut is_cut = false;
    if let Some(&first) = lines.peek() {
        if first == "cut" {
            is_cut = true;
            lines.next();
        } else if first == "copy" {
            lines.next();
        }
    }
    let mut paths = Vec::new();
    for line in lines {
        if let Some(p) = file_uri_to_path(line) {
            paths.push(p);
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some((is_cut, paths))
    }
}

pub fn format_gnome_copied_files(is_cut: bool, paths: &[PathBuf]) -> String {
    let mut out = String::from(if is_cut { "cut\n" } else { "copy\n" });
    for (i, p) in paths.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&path_to_file_uri(p));
    }
    out
}

pub fn format_uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| path_to_file_uri(p))
        .collect::<Vec<_>>()
        .join("\r\n")
}

pub fn path_to_file_uri(path: &Path) -> String {
    gio::File::for_path(path).uri().to_string()
}

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    if !uri.starts_with("file://") {
        return None;
    }
    gio::File::for_uri(uri).path()
}

/// Persists updated desktop widget layout to `/org/ringo/shell/extensions/desktop/widgets/layout`.
pub fn save_widget_layout(items: &[WidgetItem]) -> Result<(), String> {
    let normalized = crate::widgets::normalize_synced_widget_layout(items.to_vec());
    let json = serde_json::to_string(&normalized).map_err(|e| format!("JSON生成エラー: {e}"))?;
    let escaped = json.replace('\\', "\\\\").replace('\'', "\\'");
    let gvariant = format!("'{escaped}'");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/layout",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("ウィジェット配置の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Persists `/org/ringo/shell/extensions/desktop/widgets/auto-align` as a bare GVariant boolean.
pub fn save_widget_auto_align(enabled: bool) -> Result<(), String> {
    let val = if enabled { "true" } else { "false" };
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/auto-align",
            val,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("ウィジェットの自動整列設定の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Persists `/org/ringo/shell/extensions/desktop/widget-style` (`'default'` or `'pixel-art'`).
pub fn save_widget_style(style: &str) -> Result<(), String> {
    let norm = ringo_common::widget_style::normalize(style);
    let gvariant = format!("'{norm}'");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widget-style",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("ウィジェットのデザイン設定の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Persists updated world-clock zones to `/org/ringo/shell/extensions/desktop/widgets/world-zones`.
pub fn save_world_zones(zones: &[String]) -> Result<(), String> {
    let inner = zones
        .iter()
        .map(|z| format!("'{}'", z.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect::<Vec<_>>()
        .join(", ");
    let gvariant = format!("[{inner}]");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/world-zones",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("世界時計の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Persists updated stock/market symbols to `/org/ringo/shell/extensions/desktop/widgets/stock-symbols`.
pub fn save_stock_symbols(symbols: &[String]) -> Result<(), String> {
    let clean = crate::market::sanitize_symbol_list(symbols);
    let inner = clean
        .iter()
        .map(|s| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect::<Vec<_>>()
        .join(", ");
    let gvariant = format!("[{inner}]");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/stock-symbols",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("株価・市況銘柄の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Persists updated slideshow folder to `/org/ringo/shell/extensions/desktop/widgets/photos-directory`.
pub fn save_photos_directory(dir: &str) -> Result<(), String> {
    let escaped = dir.trim().replace('\\', "\\\\").replace('\'', "\\'");
    let gvariant = format!("'{escaped}'");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/photos-directory",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("写真フォルダ設定の保存に失敗しました".to_string());
    }
    Ok(())
}

/// Finds a non-overlapping normalized `(x, y)` slot for a new synced widget.
pub fn find_free_widget_slot(
    existing: &[WidgetItem],
    _monitor_idx: usize,
    size: &str,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> (f64, f64) {
    if size == "full" {
        return (0.0, 0.0);
    }
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let existing_rects: Vec<(f64, f64, f64, f64)> = existing
        .iter()
        .map(|w| compute_widget_geometry(w, mon_w, mon_h, dock_fixed))
        .collect();

    let (card_w, card_h) = area.card_dims(size);
    let col_span = area.col_span(size);
    let max_col = (area.grid_cols - col_span).max(0);

    for col in 0..=max_col {
        for row in 0..area.grid_rows {
            let px = area.left + col as f64 * CELL_STRIDE;
            let py = area.top + row as f64 * CELL_STRIDE;
            if px + card_w > area.left + area.usable_w + 1.0
                || py + card_h > area.top + area.usable_h + 1.0
            {
                continue;
            }
            let collides = existing_rects.iter().any(|&(ex, ey, ew, eh)| {
                px < ex + ew + 4.0
                    && px + card_w + 4.0 > ex
                    && py < ey + eh + 4.0
                    && py + card_h + 4.0 > ey
            });
            if !collides {
                return area.pixel_to_normalized(size, px, py);
            }
        }
    }
    (0.0, 0.0)
}

/// Computes total recursive size and item count for Get Info dialog.
pub fn summarize_directory(path: &Path) -> (u64, usize) {
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > 25_000 {
                return (total_bytes, count);
            }
            let p = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&p) {
                count += 1;
                if meta.is_file() {
                    total_bytes = total_bytes.saturating_add(meta.len());
                } else if meta.is_dir() && !meta.file_type().is_symlink() {
                    stack.push(p);
                }
            }
        }
    }
    (total_bytes, count)
}

pub fn format_bytes_ja(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    const MB: f64 = 1000.0 * 1000.0;
    const GB: f64 = 1000.0 * 1000.0 * 1000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", (b / KB).ceil())
    } else {
        format!("{bytes} バイト")
    }
}

pub fn format_timestamp_ja(secs: i64) -> String {
    if secs <= 0 {
        return "—".to_string();
    }
    DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            let local: DateTime<Local> = dt.with_timezone(&Local);
            local.format("%Y年%m月%d日 %H:%M").to_string()
        })
        .unwrap_or_else(|| "—".to_string())
}

pub fn send_desktop_notification(summary: &str, body: &str) {
    let summary = summary.to_string();
    let body = body.to_string();
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
        let Ok(conn) = res else { return };
        let actions: Vec<String> = Vec::new();
        let hints: HashMap<String, glib::Variant> = HashMap::new();
        let params = (
            "デスクトップ",
            0u32,
            "user-desktop-symbolic",
            summary.as_str(),
            body.as_str(),
            actions,
            hints,
            -1i32,
        )
            .to_variant();
        conn.call(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
            |_| {},
        );
    });
}

fn copy_path_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_path_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn find_unique_copy_target(dir: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
    for idx in 1..=9999u32 {
        let name = if idx == 1 {
            format!("{stem} のコピー{ext}")
        } else {
            format!("{stem} のコピー {idx}{ext}")
        };
        let cand = dir.join(name);
        if fs::symlink_metadata(&cand).is_err() {
            return Ok(cand);
        }
    }
    Err("コピー先の名前を確保できませんでした".to_string())
}

fn find_unique_named_target(dir: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
    for idx in 1..=9999u32 {
        let name = if idx == 1 {
            format!("{stem}{ext}")
        } else {
            format!("{stem} {idx}{ext}")
        };
        let cand = dir.join(name);
        if fs::symlink_metadata(&cand).is_err() {
            return Ok(cand);
        }
    }
    Err("一意な名前を確保できませんでした".to_string())
}

pub fn split_name_ext(name: &str, is_dir: bool) -> (String, String) {
    if is_dir {
        return (name.to_string(), String::new());
    }
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot + 1 < name.len() {
            return (name[..dot].to_string(), name[dot..].to_string());
        }
    }
    (name.to_string(), String::new())
}

fn strip_archive_ext(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2", ".tgz", ".txz", ".tzst", ".tbz2", ".zip", ".tar"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    format!("{name}_extracted")
}

fn classify_entry(path: &Path, file_name: &str, is_dir: bool, broken: bool) -> (String, String, String) {
    if broken {
        return (
            "inode/symlink".to_string(),
            "壊れたエイリアス".to_string(),
            "dialog-warning-symbolic".to_string(),
        );
    }
    if is_dir {
        return (
            "inode/directory".to_string(),
            "フォルダ".to_string(),
            "folder".to_string(),
        );
    }
    let (guessed, _) = gio::content_type_guess(Some(path), &[]);
    let mime = gio::content_type_get_mime_type(&guessed)
        .map(|s| s.to_string())
        .unwrap_or_else(|| guessed.to_string());
    let lower = file_name.to_ascii_lowercase();

    let (kind, icon) = if lower.ends_with(".pdf") || mime == "application/pdf" {
        ("PDF書類", "application-pdf")
    } else if mime.starts_with("image/") {
        ("画像", "image-x-generic")
    } else if mime.starts_with("video/") {
        ("ムービー", "video-x-generic")
    } else if mime.starts_with("audio/") {
        ("ミュージック", "audio-x-generic")
    } else if is_archive_path(path)
        || mime.contains("zip")
        || mime.contains("tar")
        || mime.contains("compressed")
        || mime.contains("archive")
    {
        ("アーカイブ", "package-x-generic")
    } else if lower.ends_with(".desktop") {
        ("アプリケーション", "application-x-executable")
    } else if lower.ends_with(".xlsx")
        || lower.ends_with(".xls")
        || lower.ends_with(".ods")
        || lower.ends_with(".csv")
    {
        ("スプレッドシート", "x-office-spreadsheet")
    } else if lower.ends_with(".pptx") || lower.ends_with(".ppt") || lower.ends_with(".odp") {
        ("プレゼンテーション", "x-office-presentation")
    } else if lower.ends_with(".docx")
        || lower.ends_with(".doc")
        || lower.ends_with(".odt")
        || lower.ends_with(".rtf")
    {
        ("書類", "x-office-document")
    } else if lower.ends_with(".rs")
        || lower.ends_with(".nix")
        || lower.ends_with(".py")
        || lower.ends_with(".js")
        || lower.ends_with(".ts")
        || lower.ends_with(".sh")
        || lower.ends_with(".json")
        || lower.ends_with(".toml")
    {
        ("ソースコード", "text-x-script")
    } else if mime.starts_with("text/") || lower.ends_with(".txt") || lower.ends_with(".md") {
        ("書類", "text-x-generic")
    } else {
        ("その他", "text-x-generic")
    };
    (mime, kind.to_string(), icon.to_string())
}

fn kind_rank(kind: &str) -> i64 {
    match kind {
        "フォルダ" => 0,
        "アプリケーション" => 1,
        "画像" => 2,
        "PDF書類" => 3,
        "書類" => 4,
        "スプレッドシート" => 5,
        "プレゼンテーション" => 6,
        "ムービー" => 7,
        "ミュージック" => 8,
        "アーカイブ" => 9,
        "ソースコード" => 10,
        _ => 20,
    }
}

fn date_bucket_ja(ts_secs: i64, now_secs: i64) -> (String, i64) {
    let now_dt = DateTime::from_timestamp(now_secs, 0)
        .unwrap_or_else(|| DateTime::from_timestamp(0, 0).unwrap())
        .with_timezone(&Local);
    let item_dt = DateTime::from_timestamp(ts_secs, 0)
        .unwrap_or_else(|| DateTime::from_timestamp(0, 0).unwrap())
        .with_timezone(&Local);
    let today = now_dt.date_naive();
    let item_day = item_dt.date_naive();
    if item_day >= today {
        ("今日".to_string(), 0)
    } else if item_day >= today - ChronoDuration::days(1) {
        ("昨日".to_string(), 1)
    } else if item_day >= today - ChronoDuration::days(7) {
        ("過去7日間".to_string(), 2)
    } else if item_day >= today - ChronoDuration::days(30) {
        ("過去30日間".to_string(), 3)
    } else if item_dt.year() == now_dt.year() {
        ("今年".to_string(), 4)
    } else {
        (format!("{}年", item_dt.year()), 10_000 - item_dt.year() as i64)
    }
}

fn read_desktop_entry_name(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let mut fallback = None;
    for line in raw.lines() {
        if let Some(v) = line.strip_prefix("Name[ja]=") {
            return Some(v.trim().to_string());
        }
        if fallback.is_none() {
            if let Some(v) = line.strip_prefix("Name=") {
                fallback = Some(v.trim().to_string());
            }
        }
    }
    fallback
}

fn system_time_secs(t: Option<SystemTime>) -> Option<i64> {
    let st = t?;
    st.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

fn nat_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

fn dconf_dump_section(root: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(out) = Command::new("dconf").args(["dump", root]).output() else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return map;
    };
    let mut section = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = if sec == "/" { String::new() } else { sec.to_string() };
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            if section.is_empty() {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    map
}

fn dconf_write_async(key: &str, value: &str) {
    let mut cmd = Command::new("dconf");
    cmd.args(["write", key, value]);
    crate::sysinfo::spawn_and_reap(cmd);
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

fn parse_bool(raw: Option<&String>) -> Option<bool> {
    match raw?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_desktop_dir_safety() {
        let tmp = std::env::temp_dir().join(format!("ringo-desk-val-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let home = tmp.join("home");
        fs::create_dir_all(&home).unwrap();

        assert!(validate_and_ensure_desktop_dir(None, &home).is_err());
        assert!(validate_and_ensure_desktop_dir(Some(&home), &home).is_err());

        let desk = home.join("デスクトップ");
        let resolved = validate_and_ensure_desktop_dir(Some(&desk), &home).unwrap();
        assert_eq!(resolved, desk);
        assert!(resolved.is_dir());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn creates_unique_folders_and_files_and_duplicates() {
        let tmp = std::env::temp_dir().join(format!("ringo-desk-ops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let f1 = create_new_folder(&tmp).unwrap();
        let f2 = create_new_folder(&tmp).unwrap();
        assert_eq!(f1.file_name().unwrap(), "名称未設定フォルダ");
        assert_eq!(f2.file_name().unwrap(), "名称未設定フォルダ 2");

        let t1 = create_unique_file(&tmp, "名称未設定", "txt", b"hello").unwrap();
        let t2 = create_unique_file(&tmp, "名称未設定", "txt", b"world").unwrap();
        assert_eq!(t1.file_name().unwrap(), "名称未設定.txt");
        assert_eq!(t2.file_name().unwrap(), "名称未設定 2.txt");

        let dup = duplicate_item(&t1).unwrap();
        assert_eq!(dup.file_name().unwrap(), "名称未設定 のコピー.txt");
        assert_eq!(fs::read(&dup).unwrap(), b"hello");

        let renamed = rename_item(&dup, "メモ.txt").unwrap();
        assert_eq!(renamed.file_name().unwrap(), "メモ.txt");
        assert!(rename_item(&t1, "メモ.txt").is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stacks_group_files_by_kind_keeping_folders_single() {
        let make = |name: &str, is_dir: bool, kind: &str| DesktopItem {
            id: format!("file:{name}"),
            path: Some(PathBuf::from(format!("/tmp/{name}"))),
            uri: format!("file:///tmp/{name}"),
            name: name.into(),
            display_name: name.into(),
            is_dir,
            is_symlink: false,
            is_broken_symlink: false,
            size: 100,
            child_count: None,
            modified_secs: 1_700_000_000,
            created_secs: 1_700_000_000,
            accessed_secs: 1_700_000_000,
            added_secs: 1_700_000_000,
            mime_type: if is_dir { "inode/directory" } else { "image/png" }.into(),
            kind_label: kind.into(),
            icon_name: "image-x-generic".into(),
            special: SpecialItemKind::None,
        };

        let items = vec![
            make("Project", true, "フォルダ"),
            make("a.png", false, "画像"),
            make("b.png", false, "画像"),
            make("c.pdf", false, "PDF書類"),
        ];
        let mut settings = DesktopViewSettings::default();
        settings.use_stacks = true;
        settings.stack_group_by = StackGroupBy::Kind;

        let nodes = build_display_nodes(items, &settings, &HashSet::new(), 1_700_000_100);
        // Folder stays single, 2 images merge into 1 stack, 1 PDF stays single.
        assert_eq!(nodes.len(), 3);
        assert!(matches!(&nodes[0], DesktopDisplayNode::Single(i) if i.name == "Project"));
        assert!(matches!(&nodes[1], DesktopDisplayNode::Stack { title, items, .. } if title == "画像" && items.len() == 2));
        assert!(matches!(&nodes[2], DesktopDisplayNode::Single(i) if i.name == "c.pdf"));
    }

    #[test]
    fn grid_layout_starts_top_right_and_avoids_widgets() {
        let settings = DesktopViewSettings::default();
        let metrics = DesktopGridMetrics::compute(1920.0, 1080.0, true, &settings);
        let widget_rects = vec![(48.0, 48.0, 352.0, 168.0)];
        let node = DesktopDisplayNode::Single(DesktopItem {
            id: "file:test".into(),
            path: Some(PathBuf::from("/tmp/test")),
            uri: "file:///tmp/test".into(),
            name: "test".into(),
            display_name: "test".into(),
            is_dir: true,
            is_symlink: false,
            is_broken_symlink: false,
            size: 0,
            child_count: Some(0),
            modified_secs: 0,
            created_secs: 0,
            accessed_secs: 0,
            added_secs: 0,
            mime_type: "inode/directory".into(),
            kind_label: "フォルダ".into(),
            icon_name: "folder".into(),
            special: SpecialItemKind::None,
        });
        let placed = layout_nodes(vec![node], metrics, &settings, &widget_rects);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].col, metrics.cols - 1);
        assert_eq!(placed[0].row, 0);
        assert_eq!(placed[0].y, 44.0, "top row must align with widgets at PANEL_HEIGHT + 16");
        assert_eq!(
            (placed[0].x + placed[0].width).round(),
            1920.0 - 16.0,
            "right-most column must hug right margin cleanly at 16px"
        );

        let mut left_settings = DesktopViewSettings::default();
        left_settings.start_corner = StartCorner::TopLeft;
        let left_metrics = DesktopGridMetrics::compute(1920.0, 1080.0, true, &left_settings);
        assert_eq!(left_metrics.cell_origin(0, 0), (44.0, 44.0));
    }

    #[test]
    fn parses_gnome_copied_files_and_uri_list() {
        let cut = "cut\nfile:///tmp/a.txt\nfile:///tmp/b.txt\n";
        let (is_cut, paths) = parse_clipboard_file_uris(cut).unwrap();
        assert!(is_cut);
        assert_eq!(paths.len(), 2);

        let copy = "file:///tmp/hello%20world.txt\r\n";
        let (is_cut2, paths2) = parse_clipboard_file_uris(copy).unwrap();
        assert!(!is_cut2);
        assert_eq!(paths2[0], PathBuf::from("/tmp/hello world.txt"));
    }

    #[test]
    fn paste_copy_and_cut_handle_collisions_cleanly() {
        let tmp = std::env::temp_dir().join(format!("ringo-desk-paste-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("src");
        let desk_dir = tmp.join("desk");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&desk_dir).unwrap();

        let src_file = src_dir.join("note.txt");
        fs::write(&src_file, b"abc").unwrap();

        // Copy from outside into desktop.
        let pasted = paste_paths(&desk_dir, std::slice::from_ref(&src_file), false).unwrap();
        assert_eq!(pasted.len(), 1);
        assert_eq!(pasted[0], desk_dir.join("note.txt"));
        assert!(src_file.exists());

        // Copy again from desktop onto desktop -> produces macOS "のコピー".
        let copied_again = paste_paths(&desk_dir, &[pasted[0].clone()], false).unwrap();
        assert_eq!(
            copied_again[0].file_name().unwrap(),
            "note のコピー.txt"
        );

        // Cut from src_dir into desk_dir -> moves and avoids existing name.
        let moved = paste_paths(&desk_dir, std::slice::from_ref(&src_file), true).unwrap();
        assert_eq!(moved[0].file_name().unwrap(), "note のコピー 2.txt");
        assert!(!src_file.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sorts_items_by_name_kind_size_and_modified() {
        let make = |name: &str, kind: &str, size: u64, mtime: i64| DesktopItem {
            id: format!("file:{name}"),
            path: Some(PathBuf::from(format!("/tmp/{name}"))),
            uri: format!("file:///tmp/{name}"),
            name: name.into(),
            display_name: name.into(),
            is_dir: kind == "フォルダ",
            is_symlink: false,
            is_broken_symlink: false,
            size,
            child_count: None,
            modified_secs: mtime,
            created_secs: mtime,
            accessed_secs: mtime,
            added_secs: mtime,
            mime_type: "application/octet-stream".into(),
            kind_label: kind.into(),
            icon_name: "text-x-generic".into(),
            special: SpecialItemKind::None,
        };

        let mut list = vec![
            make("b.txt", "書類", 10, 100),
            make("a.png", "画像", 500, 300),
            make("c.zip", "アーカイブ", 200, 200),
        ];
        sort_items(&mut list, SortMode::Name);
        assert_eq!(list[0].name, "a.png");
        sort_items(&mut list, SortMode::Size);
        assert_eq!(list[0].name, "a.png");
        assert_eq!(list[1].name, "c.zip");
        sort_items(&mut list, SortMode::DateModified);
        assert_eq!(list[0].name, "a.png");
        assert_eq!(list[2].name, "b.txt");
        sort_items(&mut list, SortMode::Kind);
        assert_eq!(list[0].kind_label, "画像");
        assert_eq!(list[1].kind_label, "書類");
        assert_eq!(list[2].kind_label, "アーカイブ");
    }

    #[test]
    fn finds_non_overlapping_widget_slot() {
        let existing = vec![
            WidgetItem {
                id: "w1".into(),
                kind: "clock".into(),
                size: "small".into(),
                monitor: 0,
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            },
            WidgetItem {
                id: "w2".into(),
                kind: "weather".into(),
                size: "small".into(),
                monitor: 1,
                x: 0.0,
                y: 0.25,
                width: None,
                height: None,
            },
        ];
        let (nx, ny) = find_free_widget_slot(&existing, 0, "small", 1920.0, 1080.0, true);
        assert!(nx > 0.0 || ny > 0.1, "new widget must not overlap (0,0)");
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (px, py, cw, ch) = area.normalized_to_pixel("small", nx, ny);
        assert!(px >= 44.0 && py >= 44.0);
        for item in &existing {
            let (ex, ey, ew, eh) = compute_widget_geometry(item, 1920.0, 1080.0, true);
            assert!(
                px + cw <= ex || px >= ex + ew || py + ch <= ey || py >= ey + eh,
                "returned slot ({px}, {py}) overlaps card {} ({ex}, {ey})",
                item.id
            );
        }
    }

    #[test]
    fn desktop_icon_normalized_positions_sync_across_same_and_different_resolutions() {
        let make_node = |name: &str| {
            DesktopDisplayNode::Single(DesktopItem {
                id: format!("file:{name}"),
                path: Some(PathBuf::from(format!("/tmp/{name}"))),
                uri: format!("file:///tmp/{name}"),
                name: name.into(),
                display_name: name.into(),
                is_dir: false,
                is_symlink: false,
                is_broken_symlink: false,
                size: 10,
                child_count: None,
                modified_secs: 0,
                created_secs: 0,
                accessed_secs: 0,
                added_secs: 0,
                mime_type: "text/plain".into(),
                kind_label: "書類".into(),
                icon_name: "text-x-generic".into(),
                special: SpecialItemKind::None,
            })
        };

        let mut settings = DesktopViewSettings::default();
        settings.sort_by = SortMode::None;
        let m_land = DesktopGridMetrics::compute(1920.0, 1080.0, true, &settings);
        let m_land2 = DesktopGridMetrics::compute(1920.0, 1080.0, true, &settings);
        let m_port = DesktopGridMetrics::compute(1080.0, 1920.0, true, &settings);

        // Four corners + center placed on landscape 1920x1080.
        let targets = [
            ("file:tl", (0, 0)),
            ("file:tr", (m_land.cols - 1, 0)),
            ("file:bl", (0, m_land.rows - 1)),
            ("file:br", (m_land.cols - 1, m_land.rows - 1)),
            ("file:mid", (m_land.cols / 2, m_land.rows / 2)),
        ];
        for &(id, cell) in &targets {
            settings.custom_cells.insert(id.to_string(), cell);
            settings
                .custom_positions
                .insert(id.to_string(), m_land.cell_to_normalized(cell.0, cell.1));
        }

        let nodes = vec![
            make_node("tl"),
            make_node("tr"),
            make_node("bl"),
            make_node("br"),
            make_node("mid"),
        ];
        let placed1 = layout_nodes(nodes.clone(), m_land, &settings, &[]);
        let placed2 = layout_nodes(nodes.clone(), m_land2, &settings, &[]);
        for (a, b) in placed1.iter().zip(placed2.iter()) {
            assert_eq!((a.col, a.row), (b.col, b.row));
        }

        // Portrait 1080x1920 maps normalized corners accurately onto portrait edges with zero overlap.
        let placed_p = layout_nodes(nodes, m_port, &settings, &[]);
        assert_eq!(placed_p.len(), 5);
        let p_by_id: HashMap<&str, (i32, i32)> = placed_p
            .iter()
            .map(|p| (p.node.id(), (p.col, p.row)))
            .collect();
        assert_eq!(p_by_id["file:tl"], (0, 0));
        assert_eq!(p_by_id["file:tr"], (m_port.cols - 1, 0));
        assert_eq!(p_by_id["file:bl"], (0, m_port.rows - 1));
        assert_eq!(p_by_id["file:br"], (m_port.cols - 1, m_port.rows - 1));
        let unique_cells: HashSet<(i32, i32)> = placed_p.iter().map(|p| (p.col, p.row)).collect();
        assert_eq!(unique_cells.len(), 5);

        // Collision on smaller grid falls back cleanly to nearest free cell without dropping items.
        let mut collide_settings = DesktopViewSettings::default();
        collide_settings.sort_by = SortMode::None;
        collide_settings.custom_positions.insert("file:a".into(), (0.50, 0.50));
        collide_settings.custom_positions.insert("file:b".into(), (0.51, 0.50));
        let m_small = DesktopGridMetrics::compute(1024.0, 768.0, true, &collide_settings);
        let placed_c = layout_nodes(
            vec![make_node("a"), make_node("b")],
            m_small,
            &collide_settings,
            &[],
        );
        assert_eq!(placed_c.len(), 2);
        assert_ne!(
            (placed_c[0].col, placed_c[0].row),
            (placed_c[1].col, placed_c[1].row)
        );
    }

    #[test]
    fn desktop_icon_drop_snapshots_autosort_swaps_and_avoids_widgets() {
        let make_item = |name: &str| DesktopItem {
            id: format!("file:{name}"),
            path: Some(PathBuf::from(format!("/tmp/{name}"))),
            uri: format!("file:///tmp/{name}"),
            name: name.into(),
            display_name: name.into(),
            is_dir: false,
            is_symlink: false,
            is_broken_symlink: false,
            size: 10,
            child_count: None,
            modified_secs: 0,
            created_secs: 0,
            accessed_secs: 0,
            added_secs: 0,
            mime_type: "text/plain".into(),
            kind_label: "書類".into(),
            icon_name: "text-x-generic".into(),
            special: SpecialItemKind::None,
        };

        let mut settings = DesktopViewSettings::default();
        assert_eq!(settings.sort_by, SortMode::Name);
        let metrics = DesktopGridMetrics::compute(1920.0, 1080.0, true, &settings);
        let widget_rects = vec![(44.0, 44.0, 352.0, 168.0)];
        let nodes = build_display_nodes(
            vec![make_item("alpha"), make_item("beta")],
            &settings,
            &HashSet::new(),
            0,
        );
        let placed = layout_nodes(nodes.clone(), metrics, &settings, &widget_rects);
        let a_orig = (placed[0].col, placed[0].row);
        let b_orig = (placed[1].col, placed[1].row);

        // Dragging "file:alpha" onto "file:beta" switches SortMode::Name -> None and swaps 1-to-1.
        assert!(apply_desktop_icon_drop(
            &mut settings,
            &placed,
            metrics,
            &widget_rects,
            "file:alpha",
            b_orig
        ));
        assert_eq!(settings.sort_by, SortMode::None);
        assert_eq!(settings.custom_cells["file:alpha"], b_orig);
        assert_eq!(settings.custom_cells["file:beta"], a_orig);

        // Dropping onto widget area (0, 0) redirects outside widget_occupied.
        let placed_after = layout_nodes(nodes.clone(), metrics, &settings, &widget_rects);
        assert!(apply_desktop_icon_drop(
            &mut settings,
            &placed_after,
            metrics,
            &widget_rects,
            "file:alpha",
            (0, 0)
        ));
        let w_occ = metrics.widget_occupied_cells(&widget_rects);
        assert!(!w_occ.contains(&settings.custom_cells["file:alpha"]));
        assert!(settings.custom_positions.contains_key("file:alpha"));

        // External file drop assigns free position near drop coords, avoiding widgets/existing icons.
        let placed_now = layout_nodes(nodes, metrics, &settings, &widget_rects);
        let new_ids = vec!["file:gamma".to_string()];
        let (ax, ay) = metrics.cell_origin(b_orig.0, b_orig.1);
        assert!(assign_dropped_file_positions(
            &mut settings,
            &placed_now,
            metrics,
            &widget_rects,
            &new_ids,
            ax + 10.0,
            ay + 10.0
        ));
        assert!(settings.custom_cells.contains_key("file:gamma"));
        assert!(settings.custom_positions.contains_key("file:gamma"));
        assert!(!w_occ.contains(&settings.custom_cells["file:gamma"]));

        // Rename migrates both custom_cells and custom_positions.
        let old_cell = settings.custom_cells["file:gamma"];
        let old_pos = settings.custom_positions["file:gamma"];
        assert!(migrate_custom_position_on_rename(
            &mut settings,
            "file:gamma",
            "file:delta"
        ));
        assert!(!settings.custom_cells.contains_key("file:gamma"));
        assert!(!settings.custom_positions.contains_key("file:gamma"));
        assert_eq!(settings.custom_cells["file:delta"], old_cell);
        assert_eq!(settings.custom_positions["file:delta"], old_pos);
    }
}
