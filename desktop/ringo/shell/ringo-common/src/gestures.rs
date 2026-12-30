//! Shared Ringo trackpad & mouse gesture catalog, stroke recognizer,
//! and `~/.config/ringo/gestures.json` persistence layer.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const GESTURES_DIR: &str = "ringo";
pub const GESTURES_FILE: &str = "gestures.json";

pub const MIN_SWIPE_THRESHOLD: f64 = 40.0;
pub const MAX_SWIPE_THRESHOLD: f64 = 160.0;
pub const DEFAULT_SWIPE_THRESHOLD: f64 = 75.0;

pub const MIN_PINCH_THRESHOLD: f64 = 0.15;
pub const MAX_PINCH_THRESHOLD: f64 = 0.50;
pub const DEFAULT_PINCH_THRESHOLD: f64 = 0.25;

pub const MIN_MOUSE_THRESHOLD_PX: f64 = 20.0;
pub const MAX_MOUSE_THRESHOLD_PX: f64 = 120.0;
pub const DEFAULT_MOUSE_THRESHOLD_PX: f64 = 36.0;

pub const MAX_STROKE_LEN: usize = 4;
const MAX_TRAIL_POINTS: usize = 256;

pub fn config_path_in(config_home: &Path) -> PathBuf {
    config_home.join(GESTURES_DIR).join(GESTURES_FILE)
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(config_path_in(Path::new(&xdg)));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(config_path_in(&PathBuf::from(home).join(".config")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureActionDef {
    pub id: &'static str,
    pub category: &'static str,
    pub label: &'static str,
}

pub const GESTURE_ACTION_CATEGORIES: &[&str] = &[
    "なし",
    "ワークスペース",
    "ウィンドウ",
    "ナビゲーション",
    "システム・メディア",
    "カスタム",
];

pub const GESTURE_ACTIONS: &[GestureActionDef] = &[
    GestureActionDef {
        id: "none",
        category: "なし",
        label: "無効（割り当てなし）",
    },
    // --- ワークスペース ---
    GestureActionDef {
        id: "overview",
        category: "ワークスペース",
        label: "全体ビューを開く / 閉じる",
    },
    GestureActionDef {
        id: "ws_next",
        category: "ワークスペース",
        label: "次のワークスペースへ移動",
    },
    GestureActionDef {
        id: "ws_prev",
        category: "ワークスペース",
        label: "前のワークスペースへ移動",
    },
    GestureActionDef {
        id: "ws_row_up",
        category: "ワークスペース",
        label: "上のワークスペース行へ移動",
    },
    GestureActionDef {
        id: "ws_row_down",
        category: "ワークスペース",
        label: "下のワークスペース行へ移動",
    },
    GestureActionDef {
        id: "ws_former",
        category: "ワークスペース",
        label: "直前のワークスペースに戻る",
    },
    GestureActionDef {
        id: "show_desktop",
        category: "ワークスペース",
        label: "デスクトップを表示",
    },
    GestureActionDef {
        id: "launch_spotlight",
        category: "ワークスペース",
        label: "Ringo Spotlight を開く",
    },
    GestureActionDef {
        id: "toggle_app_grid",
        category: "ワークスペース",
        label: "アプリ一覧 (Spotlight)",
    },
    // --- ウィンドウ ---
    GestureActionDef {
        id: "close_window",
        category: "ウィンドウ",
        label: "ウィンドウを閉じる",
    },
    GestureActionDef {
        id: "minimize_window",
        category: "ウィンドウ",
        label: "ウィンドウを最小化",
    },
    GestureActionDef {
        id: "toggle_maximize",
        category: "ウィンドウ",
        label: "ウィンドウを最大化 / 元に戻す",
    },
    GestureActionDef {
        id: "toggle_fullscreen",
        category: "ウィンドウ",
        label: "フルスクリーンスペース切替",
    },
    GestureActionDef {
        id: "tile_left_half",
        category: "ウィンドウ",
        label: "左半分にタイル",
    },
    GestureActionDef {
        id: "tile_right_half",
        category: "ウィンドウ",
        label: "右半分にタイル",
    },
    GestureActionDef {
        id: "tile_top_half",
        category: "ウィンドウ",
        label: "上半分にタイル",
    },
    GestureActionDef {
        id: "tile_bottom_half",
        category: "ウィンドウ",
        label: "下半分にタイル",
    },
    GestureActionDef {
        id: "toggle_floating",
        category: "ウィンドウ",
        label: "フローティング / タイル切替",
    },
    GestureActionDef {
        id: "focus_next_window",
        category: "ウィンドウ",
        label: "次のウィンドウへ切替",
    },
    GestureActionDef {
        id: "focus_prev_window",
        category: "ウィンドウ",
        label: "前のウィンドウへ切替",
    },
    GestureActionDef {
        id: "move_ws_next",
        category: "ウィンドウ",
        label: "ウィンドウを次のワークスペースへ移動",
    },
    GestureActionDef {
        id: "move_ws_prev",
        category: "ウィンドウ",
        label: "ウィンドウを前のワークスペースへ移動",
    },
    // --- ナビゲーション ---
    GestureActionDef {
        id: "browser_back",
        category: "ナビゲーション",
        label: "戻る (Alt + ←)",
    },
    GestureActionDef {
        id: "browser_forward",
        category: "ナビゲーション",
        label: "進む (Alt + →)",
    },
    GestureActionDef {
        id: "browser_reload",
        category: "ナビゲーション",
        label: "再読み込み (Ctrl + R)",
    },
    GestureActionDef {
        id: "tab_new",
        category: "ナビゲーション",
        label: "新しいタブ (Ctrl + T)",
    },
    GestureActionDef {
        id: "tab_close",
        category: "ナビゲーション",
        label: "タブを閉じる (Ctrl + W)",
    },
    GestureActionDef {
        id: "tab_reopen",
        category: "ナビゲーション",
        label: "閉じたタブを開く (Ctrl + Shift + T)",
    },
    GestureActionDef {
        id: "tab_next",
        category: "ナビゲーション",
        label: "次のタブ (Ctrl + Tab)",
    },
    GestureActionDef {
        id: "tab_prev",
        category: "ナビゲーション",
        label: "前のタブ (Ctrl + Shift + Tab)",
    },
    GestureActionDef {
        id: "zoom_in",
        category: "ナビゲーション",
        label: "拡大 (Ctrl + +)",
    },
    GestureActionDef {
        id: "zoom_out",
        category: "ナビゲーション",
        label: "縮小 (Ctrl + -)",
    },
    GestureActionDef {
        id: "zoom_reset",
        category: "ナビゲーション",
        label: "拡大率をリセット (Ctrl + 0)",
    },
    GestureActionDef {
        id: "edit_copy",
        category: "ナビゲーション",
        label: "コピー (Ctrl + C)",
    },
    GestureActionDef {
        id: "edit_paste",
        category: "ナビゲーション",
        label: "貼り付け (Ctrl + V)",
    },
    GestureActionDef {
        id: "edit_undo",
        category: "ナビゲーション",
        label: "元に戻す (Ctrl + Z)",
    },
    // --- システム・メディア ---
    GestureActionDef {
        id: "volume_up",
        category: "システム・メディア",
        label: "音量を上げる (+5%)",
    },
    GestureActionDef {
        id: "volume_down",
        category: "システム・メディア",
        label: "音量を下げる (-5%)",
    },
    GestureActionDef {
        id: "volume_mute",
        category: "システム・メディア",
        label: "消音切替",
    },
    GestureActionDef {
        id: "media_play_pause",
        category: "システム・メディア",
        label: "メディア再生 / 一時停止",
    },
    GestureActionDef {
        id: "media_next",
        category: "システム・メディア",
        label: "次のトラック",
    },
    GestureActionDef {
        id: "media_prev",
        category: "システム・メディア",
        label: "前のトラック",
    },
    GestureActionDef {
        id: "toggle_control_center",
        category: "システム・メディア",
        label: "コントロールセンター切替",
    },
    GestureActionDef {
        id: "toggle_notification_center",
        category: "システム・メディア",
        label: "通知センター切替",
    },
    GestureActionDef {
        id: "show_clipboard",
        category: "システム・メディア",
        label: "クリップボード履歴",
    },
    GestureActionDef {
        id: "screenshot_full",
        category: "システム・メディア",
        label: "全画面スクリーンショット",
    },
    GestureActionDef {
        id: "screenshot_ocr",
        category: "システム・メディア",
        label: "囲んで検索 (OCR / QR)",
    },
    GestureActionDef {
        id: "lock_screen",
        category: "システム・メディア",
        label: "画面をロック",
    },
    // --- カスタム ---
    GestureActionDef {
        id: "custom",
        category: "カスタム",
        label: "カスタムコマンド…",
    },
];

pub fn find_action(id: &str) -> Option<&'static GestureActionDef> {
    GESTURE_ACTIONS.iter().find(|a| a.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureBinding {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl Default for GestureBinding {
    fn default() -> Self {
        Self::none()
    }
}

impl GestureBinding {
    pub fn none() -> Self {
        Self {
            action: "none".to_string(),
            command: None,
        }
    }

    pub fn builtin(id: &str) -> Self {
        let norm = id.trim();
        if norm.is_empty() || norm == "none" || norm == "custom" || find_action(norm).is_none() {
            Self::none()
        } else {
            Self {
                action: norm.to_string(),
                command: None,
            }
        }
    }

    pub fn custom(command: impl Into<String>) -> Self {
        let cmd = command.into().trim().to_string();
        if cmd.is_empty() {
            Self::none()
        } else {
            Self {
                action: "custom".to_string(),
                command: Some(cmd),
            }
        }
    }

    pub fn is_none(&self) -> bool {
        if self.action == "custom" {
            return self
                .command
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
        }
        self.action.is_empty() || self.action == "none" || find_action(&self.action).is_none()
    }

    pub fn is_custom(&self) -> bool {
        self.action == "custom"
    }

    pub fn canonicalized(&self) -> Self {
        if self.action == "custom" {
            let cmd = self.command.as_deref().unwrap_or("").trim();
            if cmd.is_empty() {
                return Self::none();
            }
            return Self {
                action: "custom".to_string(),
                command: Some(cmd.to_string()),
            };
        }
        Self::builtin(&self.action)
    }

    pub fn display_label(&self) -> String {
        if self.is_none() {
            return "無効（割り当てなし）".to_string();
        }
        if self.action == "custom" {
            let cmd = self.command.as_deref().unwrap_or("").trim();
            if cmd.is_empty() {
                return "カスタムコマンド…".to_string();
            }
            return format!("コマンド: {cmd}");
        }
        find_action(&self.action)
            .map(|a| a.label.to_string())
            .unwrap_or_else(|| self.action.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackpadGestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackpadGestureSlot {
    pub id: &'static str,
    pub fingers: u32,
    pub kind: TrackpadGestureKind,
    pub direction_label: &'static str,
    pub default_action: &'static str,
}

pub const TRACKPAD_SLOTS: &[TrackpadGestureSlot] = &[
    // --- 3 本指 ---
    TrackpadGestureSlot {
        id: "swipe_3_left",
        fingers: 3,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "左へスワイプ",
        default_action: "ws_next",
    },
    TrackpadGestureSlot {
        id: "swipe_3_right",
        fingers: 3,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "右へスワイプ",
        default_action: "ws_prev",
    },
    TrackpadGestureSlot {
        id: "swipe_3_up",
        fingers: 3,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "上へスワイプ",
        default_action: "overview",
    },
    TrackpadGestureSlot {
        id: "swipe_3_down",
        fingers: 3,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "下へスワイプ",
        default_action: "show_desktop",
    },
    TrackpadGestureSlot {
        id: "pinch_3_in",
        fingers: 3,
        kind: TrackpadGestureKind::Pinch,
        direction_label: "ピンチイン（つまむ）",
        default_action: "none",
    },
    TrackpadGestureSlot {
        id: "pinch_3_out",
        fingers: 3,
        kind: TrackpadGestureKind::Pinch,
        direction_label: "ピンチアウト（広げる）",
        default_action: "none",
    },
    TrackpadGestureSlot {
        id: "hold_3",
        fingers: 3,
        kind: TrackpadGestureKind::Hold,
        direction_label: "3 本指ホールド（長押し）",
        default_action: "none",
    },
    // --- 4 本指 ---
    TrackpadGestureSlot {
        id: "swipe_4_left",
        fingers: 4,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "左へスワイプ",
        default_action: "move_ws_next",
    },
    TrackpadGestureSlot {
        id: "swipe_4_right",
        fingers: 4,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "右へスワイプ",
        default_action: "move_ws_prev",
    },
    TrackpadGestureSlot {
        id: "swipe_4_up",
        fingers: 4,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "上へスワイプ",
        default_action: "ws_row_up",
    },
    TrackpadGestureSlot {
        id: "swipe_4_down",
        fingers: 4,
        kind: TrackpadGestureKind::Swipe,
        direction_label: "下へスワイプ",
        default_action: "ws_row_down",
    },
    TrackpadGestureSlot {
        id: "pinch_4_in",
        fingers: 4,
        kind: TrackpadGestureKind::Pinch,
        direction_label: "ピンチイン（つまむ）",
        default_action: "launch_spotlight",
    },
    TrackpadGestureSlot {
        id: "pinch_4_out",
        fingers: 4,
        kind: TrackpadGestureKind::Pinch,
        direction_label: "ピンチアウト（広げる）",
        default_action: "show_desktop",
    },
    TrackpadGestureSlot {
        id: "hold_4",
        fingers: 4,
        kind: TrackpadGestureKind::Hold,
        direction_label: "4 本指ホールド（長押し）",
        default_action: "none",
    },
];

pub fn find_trackpad_slot(id: &str) -> Option<&'static TrackpadGestureSlot> {
    TRACKPAD_SLOTS.iter().find(|s| s.id == id)
}

fn default_true() -> bool {
    true
}

fn default_swipe_threshold() -> f64 {
    DEFAULT_SWIPE_THRESHOLD
}

fn default_pinch_threshold() -> f64 {
    DEFAULT_PINCH_THRESHOLD
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackpadGesturesConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub invert_horizontal: bool,
    #[serde(default = "default_swipe_threshold")]
    pub swipe_threshold: f64,
    #[serde(default = "default_pinch_threshold")]
    pub pinch_threshold: f64,
    #[serde(default)]
    pub show_osd: bool,
    #[serde(default)]
    pub overrides: BTreeMap<String, GestureBinding>,
}

impl Default for TrackpadGesturesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            invert_horizontal: false,
            swipe_threshold: DEFAULT_SWIPE_THRESHOLD,
            pinch_threshold: DEFAULT_PINCH_THRESHOLD,
            show_osd: false,
            overrides: BTreeMap::new(),
        }
    }
}

impl TrackpadGesturesConfig {
    pub fn clamped_swipe_threshold(&self) -> f64 {
        if self.swipe_threshold.is_finite() {
            self.swipe_threshold
                .clamp(MIN_SWIPE_THRESHOLD, MAX_SWIPE_THRESHOLD)
        } else {
            DEFAULT_SWIPE_THRESHOLD
        }
    }

    pub fn clamped_pinch_threshold(&self) -> f64 {
        if self.pinch_threshold.is_finite() {
            self.pinch_threshold
                .clamp(MIN_PINCH_THRESHOLD, MAX_PINCH_THRESHOLD)
        } else {
            DEFAULT_PINCH_THRESHOLD
        }
    }

    pub fn effective_binding(&self, slot_id: &str) -> GestureBinding {
        if let Some(over) = self.overrides.get(slot_id) {
            return over.canonicalized();
        }
        find_trackpad_slot(slot_id)
            .map(|s| GestureBinding::builtin(s.default_action))
            .unwrap_or_else(GestureBinding::none)
    }

    pub fn set_binding(&mut self, slot_id: &str, binding: GestureBinding) {
        let Some(slot) = find_trackpad_slot(slot_id) else {
            return;
        };
        let canon = binding.canonicalized();
        let def = GestureBinding::builtin(slot.default_action);
        if canon == def {
            self.overrides.remove(slot_id);
        } else {
            self.overrides.insert(slot_id.to_string(), canon);
        }
    }

    pub fn is_slot_modified(&self, slot_id: &str) -> bool {
        self.overrides.contains_key(slot_id)
    }

    pub fn reset_slot(&mut self, slot_id: &str) {
        self.overrides.remove(slot_id);
    }

    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    pub fn has_swipe_binding(&self, fingers: u32) -> bool {
        TRACKPAD_SLOTS.iter().any(|s| {
            s.fingers == fingers
                && s.kind == TrackpadGestureKind::Swipe
                && !self.effective_binding(s.id).is_none()
        })
    }

    pub fn has_pinch_binding(&self, fingers: u32) -> bool {
        TRACKPAD_SLOTS.iter().any(|s| {
            s.fingers == fingers
                && s.kind == TrackpadGestureKind::Pinch
                && !self.effective_binding(s.id).is_none()
        })
    }

    pub fn has_hold_binding(&self, fingers: u32) -> bool {
        TRACKPAD_SLOTS.iter().any(|s| {
            s.fingers == fingers
                && s.kind == TrackpadGestureKind::Hold
                && !self.effective_binding(s.id).is_none()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeDir {
    Left,
    Right,
    Up,
    Down,
}

impl StrokeDir {
    pub const fn as_char(self) -> char {
        match self {
            Self::Left => 'L',
            Self::Right => 'R',
            Self::Up => 'U',
            Self::Down => 'D',
        }
    }

    pub const fn arrow(self) -> &'static str {
        match self {
            Self::Left => "←",
            Self::Right => "→",
            Self::Up => "↑",
            Self::Down => "↓",
        }
    }

    pub fn from_char(c: char) -> Option<Self> {
        match c.to_ascii_uppercase() {
            'L' => Some(Self::Left),
            'R' => Some(Self::Right),
            'U' => Some(Self::Up),
            'D' => Some(Self::Down),
            _ => None,
        }
    }
}

/// Normalizes a mouse gesture stroke string (e.g. `"dr"` or `"L U U R"`) to uppercase
/// deduplicated consecutive strokes of length `1..=4`. Returns `None` if invalid or empty.
pub fn normalize_stroke_pattern(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(MAX_STROKE_LEN);
    let mut prev: Option<char> = None;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch == '-' || ch == '>' {
            continue;
        }
        let dir = match ch {
            '←' => Some(StrokeDir::Left),
            '→' => Some(StrokeDir::Right),
            '↑' => Some(StrokeDir::Up),
            '↓' => Some(StrokeDir::Down),
            other => StrokeDir::from_char(other),
        }?;
        let code = dir.as_char();
        if prev == Some(code) {
            continue;
        }
        if out.len() >= MAX_STROKE_LEN {
            return None;
        }
        out.push(code);
        prev = Some(code);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Formats a stroke pattern such as `"DR"` into `"↓ →"`.
pub fn format_stroke_arrows(pattern: &str) -> String {
    let Some(norm) = normalize_stroke_pattern(pattern) else {
        return "—".to_string();
    };
    norm.chars()
        .filter_map(StrokeDir::from_char)
        .map(StrokeDir::arrow)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Incremental 4-direction stroke recognizer for mouse trails and test pads.
#[derive(Debug, Clone)]
pub struct StrokeRecognizer {
    start: (f64, f64),
    last_anchor: (f64, f64),
    threshold: f64,
    deadzone: f64,
    active: bool,
    points: Vec<(f64, f64)>,
    strokes: Vec<StrokeDir>,
}

impl StrokeRecognizer {
    pub fn new(start: (f64, f64), threshold_px: f64) -> Self {
        let threshold = if threshold_px.is_finite() {
            threshold_px.clamp(MIN_MOUSE_THRESHOLD_PX, MAX_MOUSE_THRESHOLD_PX)
        } else {
            DEFAULT_MOUSE_THRESHOLD_PX
        };
        let deadzone = (threshold * 0.65).clamp(16.0, 40.0);
        Self {
            start,
            last_anchor: start,
            threshold,
            deadzone,
            active: false,
            points: vec![start],
            strokes: Vec::with_capacity(MAX_STROKE_LEN),
        }
    }

    pub fn reset(&mut self, start: (f64, f64)) {
        self.start = start;
        self.last_anchor = start;
        self.active = false;
        self.points.clear();
        self.points.push(start);
        self.strokes.clear();
    }

    /// Feeds a new pointer position. Returns `true` if `active` state or recognized pattern changed.
    pub fn update(&mut self, pos: (f64, f64)) -> bool {
        if !pos.0.is_finite() || !pos.1.is_finite() {
            return false;
        }
        let mut changed = false;
        if !self.active {
            let dist = (pos.0 - self.start.0).hypot(pos.1 - self.start.1);
            if dist < self.deadzone {
                return false;
            }
            self.active = true;
            changed = true;
        }

        if let Some(&last_pt) = self.points.last() {
            if (pos.0 - last_pt.0).hypot(pos.1 - last_pt.1) >= 4.0 {
                if self.points.len() >= MAX_TRAIL_POINTS {
                    // Preserve start and downsample gently only if extremely long.
                    self.points.remove(1);
                }
                self.points.push(pos);
            }
        } else {
            self.points.push(pos);
        }

        let dx = pos.0 - self.last_anchor.0;
        let dy = pos.1 - self.last_anchor.1;
        let dist = dx.hypot(dy);
        if dist >= self.threshold {
            let dir = if dx.abs() >= dy.abs() {
                if dx >= 0.0 {
                    StrokeDir::Right
                } else {
                    StrokeDir::Left
                }
            } else if dy >= 0.0 {
                StrokeDir::Down
            } else {
                StrokeDir::Up
            };

            if self.strokes.last().copied() != Some(dir) {
                if self.strokes.len() < MAX_STROKE_LEN {
                    self.strokes.push(dir);
                    changed = true;
                }
                self.last_anchor = pos;
            } else {
                // Keep anchor fresh along the ongoing stroke so sharp corners turn responsively.
                self.last_anchor = pos;
            }
        } else if let Some(prev_dir) = self.strokes.last().copied() {
            if dist >= self.threshold * 0.5 {
                let dir = if dx.abs() >= dy.abs() {
                    if dx >= 0.0 {
                        StrokeDir::Right
                    } else {
                        StrokeDir::Left
                    }
                } else if dy >= 0.0 {
                    StrokeDir::Down
                } else {
                    StrokeDir::Up
                };
                if dir == prev_dir {
                    self.last_anchor = pos;
                }
            }
        }

        changed
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    pub fn pattern(&self) -> String {
        self.strokes.iter().map(|d| d.as_char()).collect()
    }

    pub fn arrows(&self) -> String {
        if self.strokes.is_empty() {
            String::new()
        } else {
            self.strokes
                .iter()
                .map(|d| d.arrow())
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseTriggerButton {
    #[default]
    Right,
    Middle,
    Side,
    Extra,
}

impl MouseTriggerButton {
    pub const ALL: &'static [Self] = &[Self::Right, Self::Middle, Self::Side, Self::Extra];

    pub const fn evdev_code(self) -> u32 {
        match self {
            Self::Right => 0x111,
            Self::Middle => 0x112,
            Self::Side => 0x113,
            Self::Extra => 0x114,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Right => "右ボタン（ドラッグ）",
            Self::Middle => "中ボタン（ホイールクリック）",
            Self::Side => "サイドボタン (戻る)",
            Self::Extra => "サイドボタン (進む)",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseTriggerModifier {
    #[default]
    None,
    Super,
    Alt,
    Ctrl,
}

impl MouseTriggerModifier {
    pub const ALL: &'static [Self] = &[Self::None, Self::Super, Self::Alt, Self::Ctrl];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "修飾キーなし",
            Self::Super => "Super キーを押しながら",
            Self::Alt => "Alt キーを押しながら",
            Self::Ctrl => "Ctrl キーを押しながら",
        }
    }

    pub const fn matches(self, ctrl: bool, alt: bool, logo: bool) -> bool {
        match self {
            Self::None => !ctrl && !alt && !logo,
            Self::Super => logo && !ctrl && !alt,
            Self::Alt => alt && !ctrl && !logo,
            Self::Ctrl => ctrl && !alt && !logo,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseGesturePreset {
    pub pattern: &'static str,
    pub default_action: &'static str,
}

pub const BUILTIN_MOUSE_GESTURES: &[MouseGesturePreset] = &[
    MouseGesturePreset {
        pattern: "L",
        default_action: "browser_back",
    },
    MouseGesturePreset {
        pattern: "R",
        default_action: "browser_forward",
    },
    MouseGesturePreset {
        pattern: "U",
        default_action: "overview",
    },
    MouseGesturePreset {
        pattern: "D",
        default_action: "minimize_window",
    },
    MouseGesturePreset {
        pattern: "DR",
        default_action: "close_window",
    },
    MouseGesturePreset {
        pattern: "DL",
        default_action: "ws_prev",
    },
    MouseGesturePreset {
        pattern: "UR",
        default_action: "ws_next",
    },
    MouseGesturePreset {
        pattern: "UL",
        default_action: "show_desktop",
    },
    MouseGesturePreset {
        pattern: "UD",
        default_action: "browser_reload",
    },
    MouseGesturePreset {
        pattern: "DU",
        default_action: "toggle_maximize",
    },
];

pub fn find_mouse_preset(pattern: &str) -> Option<&'static MouseGesturePreset> {
    BUILTIN_MOUSE_GESTURES.iter().find(|p| p.pattern == pattern)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomMouseGesture {
    pub id: String,
    pub pattern: String,
    pub binding: GestureBinding,
}

fn default_mouse_threshold() -> f64 {
    DEFAULT_MOUSE_THRESHOLD_PX
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseGesturesConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub trigger_button: MouseTriggerButton,
    #[serde(default)]
    pub trigger_modifier: MouseTriggerModifier,
    #[serde(default = "default_mouse_threshold")]
    pub threshold_px: f64,
    #[serde(default = "default_true")]
    pub show_trail: bool,
    #[serde(default = "default_true")]
    pub show_osd: bool,
    #[serde(default)]
    pub wheel_up: GestureBinding,
    #[serde(default)]
    pub wheel_down: GestureBinding,
    #[serde(default)]
    pub preset_overrides: BTreeMap<String, GestureBinding>,
    #[serde(default)]
    pub custom: Vec<CustomMouseGesture>,
}

impl Default for MouseGesturesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            trigger_button: MouseTriggerButton::Right,
            trigger_modifier: MouseTriggerModifier::None,
            threshold_px: DEFAULT_MOUSE_THRESHOLD_PX,
            show_trail: true,
            show_osd: true,
            wheel_up: GestureBinding::none(),
            wheel_down: GestureBinding::none(),
            preset_overrides: BTreeMap::new(),
            custom: Vec::new(),
        }
    }
}

impl MouseGesturesConfig {
    pub fn clamped_threshold_px(&self) -> f64 {
        if self.threshold_px.is_finite() {
            self.threshold_px
                .clamp(MIN_MOUSE_THRESHOLD_PX, MAX_MOUSE_THRESHOLD_PX)
        } else {
            DEFAULT_MOUSE_THRESHOLD_PX
        }
    }

    pub fn effective_preset(&self, pattern: &str) -> GestureBinding {
        if let Some(over) = self.preset_overrides.get(pattern) {
            return over.canonicalized();
        }
        find_mouse_preset(pattern)
            .map(|p| GestureBinding::builtin(p.default_action))
            .unwrap_or_else(GestureBinding::none)
    }

    pub fn set_preset(&mut self, pattern: &str, binding: GestureBinding) {
        let Some(preset) = find_mouse_preset(pattern) else {
            return;
        };
        let canon = binding.canonicalized();
        let def = GestureBinding::builtin(preset.default_action);
        if canon == def {
            self.preset_overrides.remove(pattern);
        } else {
            self.preset_overrides.insert(pattern.to_string(), canon);
        }
    }

    pub fn is_preset_modified(&self, pattern: &str) -> bool {
        self.preset_overrides.contains_key(pattern)
    }

    pub fn reset_preset(&mut self, pattern: &str) {
        self.preset_overrides.remove(pattern);
    }

    pub fn has_wheel_binding(&self) -> bool {
        !self.wheel_up.canonicalized().is_none() || !self.wheel_down.canonicalized().is_none()
    }

    /// Resolves a recognized stroke pattern (`"L"`, `"DR"`, ...) to an active `GestureBinding`.
    /// Custom entries take precedence over builtin presets.
    pub fn match_stroke(&self, pattern: &str) -> Option<GestureBinding> {
        let norm = normalize_stroke_pattern(pattern)?;
        for c in &self.custom {
            if normalize_stroke_pattern(&c.pattern).as_deref() == Some(norm.as_str()) {
                let b = c.binding.canonicalized();
                if !b.is_none() {
                    return Some(b);
                }
                return None;
            }
        }
        if find_mouse_preset(&norm).is_some() {
            let b = self.effective_preset(&norm);
            if !b.is_none() {
                return Some(b);
            }
        }
        None
    }

    /// Finds an active preset or custom gesture using `pattern`, excluding `ignore_id`
    /// (`"preset:<PAT>"` or custom item `id`).
    pub fn find_stroke_conflict(
        &self,
        pattern: &str,
        ignore_id: Option<&str>,
    ) -> Option<(String, String)> {
        let norm = normalize_stroke_pattern(pattern)?;
        for c in &self.custom {
            if ignore_id == Some(c.id.as_str()) {
                continue;
            }
            if normalize_stroke_pattern(&c.pattern).as_deref() == Some(norm.as_str()) {
                return Some((c.id.clone(), c.binding.display_label()));
            }
        }
        if let Some(p) = find_mouse_preset(&norm) {
            let preset_id = format!("preset:{}", p.pattern);
            if ignore_id != Some(preset_id.as_str()) {
                let b = self.effective_preset(p.pattern);
                if !b.is_none() {
                    return Some((preset_id, b.display_label()));
                }
            }
        }
        None
    }

    pub fn add_custom(&mut self, pattern: &str, binding: GestureBinding) -> Option<String> {
        let norm = normalize_stroke_pattern(pattern)?;
        let used: HashSet<&str> = self.custom.iter().map(|c| c.id.as_str()).collect();
        let mut n = 1usize;
        let id = loop {
            let cand = format!("mg_{n}");
            if !used.contains(cand.as_str()) {
                break cand;
            }
            n += 1;
        };
        self.custom.push(CustomMouseGesture {
            id: id.clone(),
            pattern: norm,
            binding: binding.canonicalized(),
        });
        Some(id)
    }

    pub fn update_custom(&mut self, id: &str, pattern: &str, binding: GestureBinding) -> bool {
        let Some(norm) = normalize_stroke_pattern(pattern) else {
            return false;
        };
        if let Some(c) = self.custom.iter_mut().find(|c| c.id == id) {
            c.pattern = norm;
            c.binding = binding.canonicalized();
            return true;
        }
        false
    }

    pub fn remove_custom(&mut self, id: &str) {
        self.custom.retain(|c| c.id != id);
    }

    pub fn clear_conflict_by_id(&mut self, conflict_id: &str) {
        if let Some(pat) = conflict_id.strip_prefix("preset:") {
            self.set_preset(pat, GestureBinding::none());
        } else {
            self.remove_custom(conflict_id);
        }
    }

    pub fn reset_all(&mut self) {
        let keep_enabled = self.enabled;
        *self = Self::default();
        self.enabled = keep_enabled;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GesturesConfig {
    #[serde(default)]
    pub trackpad: TrackpadGesturesConfig,
    #[serde(default)]
    pub mouse: MouseGesturesConfig,
}

impl GesturesConfig {
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load() -> Self {
        config_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, encoded)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save(&self) -> io::Result<()> {
        let path = config_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME/XDG_CONFIG_HOME unset"))?;
        self.save_to(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesture_catalog_and_slots_are_consistent() {
        let mut action_ids = HashSet::new();
        for a in GESTURE_ACTIONS {
            assert!(action_ids.insert(a.id), "duplicate action id: {}", a.id);
            assert!(
                GESTURE_ACTION_CATEGORIES.contains(&a.category),
                "unknown action category: {}",
                a.category
            );
        }

        let mut slot_ids = HashSet::new();
        for s in TRACKPAD_SLOTS {
            assert!(slot_ids.insert(s.id), "duplicate slot id: {}", s.id);
            assert!(
                find_action(s.default_action).is_some(),
                "unknown default action {} on {}",
                s.default_action,
                s.id
            );
        }
        assert_eq!(TRACKPAD_SLOTS.len(), 14);

        let mut preset_pats = HashSet::new();
        for p in BUILTIN_MOUSE_GESTURES {
            assert!(
                preset_pats.insert(p.pattern),
                "duplicate mouse preset: {}",
                p.pattern
            );
            assert_eq!(
                normalize_stroke_pattern(p.pattern).as_deref(),
                Some(p.pattern),
                "preset pattern must be canonical: {}",
                p.pattern
            );
            assert!(
                find_action(p.default_action).is_some(),
                "unknown preset action {} on {}",
                p.default_action,
                p.pattern
            );
        }
        assert_eq!(BUILTIN_MOUSE_GESTURES.len(), 10);
    }

    #[test]
    fn stroke_pattern_normalization_and_arrows_work() {
        assert_eq!(normalize_stroke_pattern("dr").as_deref(), Some("DR"));
        assert_eq!(normalize_stroke_pattern("d d r").as_deref(), Some("DR"));
        assert_eq!(normalize_stroke_pattern("↓ →").as_deref(), Some("DR"));
        assert_eq!(normalize_stroke_pattern("LUDRL"), None); // > 4 strokes
        assert_eq!(normalize_stroke_pattern("   "), None);
        assert_eq!(normalize_stroke_pattern("AX"), None);
        assert_eq!(format_stroke_arrows("DR"), "↓ →");
        assert_eq!(format_stroke_arrows("L"), "←");
        assert_eq!(format_stroke_arrows(""), "—");
    }

    #[test]
    fn stroke_recognizer_handles_deadzone_turns_and_max_len() {
        let mut rec = StrokeRecognizer::new((100.0, 100.0), 36.0);
        assert!(!rec.is_active());
        // Within deadzone (~23.4px): remains inactive, allowing normal right clicks.
        assert!(!rec.update((110.0, 105.0)));
        assert!(!rec.is_active());
        assert_eq!(rec.pattern(), "");

        // Move down 50px -> activates and records 'D'.
        assert!(rec.update((100.0, 150.0)));
        assert!(rec.is_active());
        assert_eq!(rec.pattern(), "D");

        // Continue moving down slightly -> deduplicated 'D'.
        rec.update((100.0, 180.0));
        assert_eq!(rec.pattern(), "D");

        // Turn right 50px -> records 'R' -> "DR".
        assert!(rec.update((150.0, 180.0)));
        assert_eq!(rec.pattern(), "DR");
        assert_eq!(rec.arrows(), "↓ →");

        // Further turns U, L, D cap at 4 strokes ("DRUL").
        rec.update((150.0, 120.0));
        rec.update((90.0, 120.0));
        rec.update((90.0, 180.0));
        assert_eq!(rec.pattern(), "DRUL");
    }

    #[test]
    fn trackpad_and_mouse_overrides_conflict_and_json_roundtrip() {
        let mut cfg = GesturesConfig::default();
        assert!(cfg.trackpad.enabled);
        assert!(!cfg.mouse.enabled);
        assert!(cfg.trackpad.has_swipe_binding(3));
        assert!(!cfg.trackpad.has_hold_binding(3));

        cfg.trackpad
            .set_binding("hold_3", GestureBinding::custom("ringo-terminal"));
        assert!(cfg.trackpad.has_hold_binding(3));
        assert!(cfg.trackpad.is_slot_modified("hold_3"));
        assert_eq!(
            cfg.trackpad.effective_binding("hold_3").display_label(),
            "コマンド: ringo-terminal"
        );
        cfg.trackpad.reset_slot("hold_3");
        assert!(!cfg.trackpad.is_slot_modified("hold_3"));

        // Mouse preset conflict & custom override
        assert_eq!(
            cfg.mouse
                .find_stroke_conflict("dr", None)
                .map(|(id, _)| id),
            Some("preset:DR".to_string())
        );
        let cid = cfg
            .mouse
            .add_custom("LR", GestureBinding::builtin("lock_screen"))
            .unwrap();
        assert_eq!(
            cfg.mouse.match_stroke("LR").as_ref().map(|b| b.action.as_str()),
            Some("lock_screen")
        );
        assert_eq!(
            cfg.mouse
                .find_stroke_conflict("LR", Some(&cid)),
            None
        );
        cfg.mouse.enabled = true;
        cfg.mouse.wheel_up = GestureBinding::builtin("volume_up");

        let dir = std::env::temp_dir().join(format!("ringo-gestures-test-{}", std::process::id()));
        let path = config_path_in(&dir);
        cfg.save_to(&path).unwrap();
        let loaded = GesturesConfig::load_from(&path);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_dir_all(&dir);
    }
}
