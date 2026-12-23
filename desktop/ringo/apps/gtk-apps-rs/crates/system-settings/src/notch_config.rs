//! Persistent configuration (`~/.config/notchnux/config.json`) and shelf helpers
//! for Notch (`notch@ringo.local`) settings integrated into System Settings.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use ringo_common::manual_palette::normalize_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const DEFAULT_ACCENT: &str = "#7aa2ff";

#[derive(Debug, Clone, Copy)]
pub struct TabDef {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
}

pub const TAB_DEFS: &[TabDef] = &[
    TabDef {
        id: "media",
        label: "ミュージック",
        icon: "audio-x-generic-symbolic",
    },
    TabDef {
        id: "system",
        label: "コントロール",
        icon: "emblem-system-symbolic",
    },
    TabDef {
        id: "weather",
        label: "天気",
        icon: "weather-few-clouds-symbolic",
    },
    TabDef {
        id: "studio",
        label: "スタジオ",
        icon: "camera-web-symbolic",
    },
    TabDef {
        id: "calendar",
        label: "カレンダー",
        icon: "x-office-calendar-symbolic",
    },
    TabDef {
        id: "notifications",
        label: "通知",
        icon: "preferences-system-notifications-symbolic",
    },
    TabDef {
        id: "shelf",
        label: "シェルフ",
        icon: "view-list-symbolic",
    },
    TabDef {
        id: "wallpaper",
        label: "壁紙",
        icon: "preferences-desktop-wallpaper-symbolic",
    },
];

#[derive(Debug, Clone, Copy)]
pub struct FeatureDef {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default: bool,
}

pub const FEATURE_DEFS: &[FeatureDef] = &[
    FeatureDef {
        id: "showDateOnPill",
        label: "ノッチに日付を表示",
        description: "ノッチを閉じたとき、時計の横に曜日と日付を表示します。",
        default: true,
    },
    FeatureDef {
        id: "showBattery",
        label: "ノッチにバッテリーを表示",
        description: "閉じたノッチにバッテリーの状態を表示します。",
        default: true,
    },
    FeatureDef {
        id: "showPrivacy",
        label: "プライバシーインジケーター",
        description: "マイクやカメラの使用中に、閉じたノッチに点を表示します。",
        default: true,
    },
    FeatureDef {
        id: "pillMarquee",
        label: "曲名をスクロール",
        description: "再生中の長い曲名をノッチ上でスクロールします。",
        default: true,
    },
    FeatureDef {
        id: "weatherAutoRefresh",
        label: "天気を自動更新",
        description: "バックグラウンドで天気を定期的に更新します。",
        default: false,
    },
    FeatureDef {
        id: "calendarSync",
        label: "カレンダーの同期",
        description: "オンラインアカウントの Google カレンダーから予定を取得してカレンダータブに表示します。",
        default: true,
    },
    FeatureDef {
        id: "notifPeek",
        label: "通知プレビュー",
        description: "通知が届くとノッチを広げてバナーを表示します。",
        default: true,
    },
    FeatureDef {
        id: "showPowerButton",
        label: "電源ボタン",
        description: "ダッシュボード上部にサスペンド、ログアウト、再起動、電源オフのメニューを表示します。",
        default: true,
    },
    FeatureDef {
        id: "stageOnDrag",
        label: "ファイルのドロップ用シェルフ",
        description: "ファイルをノッチにドラッグするとシェルフに追加されます。送りたいファイルを選んで AirDrop で送信できます。",
        default: true,
    },
    FeatureDef {
        id: "stageOnClipboard",
        label: "コピー時にシェルフに追加",
        description: "コピーしたテキスト、ファイル、画像をシェルフに追加し、ノッチにプレビューします。",
        default: false,
    },
    FeatureDef {
        id: "singleClipboardItem",
        label: "シェルフを1件に制限",
        description: "新しくコピーした項目で前の項目を置き換えます。",
        default: true,
    },
    FeatureDef {
        id: "autoHideWithPanel",
        label: "全画面表示でノッチを上部バーと一緒に隠す",
        description: "ウィンドウを全画面表示して上部バーが隠れたときはノッチも一緒に隠します。",
        default: true,
    },
    FeatureDef {
        id: "hideShellDateMenu",
        label: "上部バーの日付と時計を隠す",
        description: "上部バーにある標準の日付と時計を隠します。",
        default: false,
    },
    FeatureDef {
        id: "hidePanel",
        label: "上部バーを隠す",
        description: "上部バーを隠してノッチを使います。",
        default: false,
    },
    FeatureDef {
        id: "reclaimSpace",
        label: "上部バーの領域を使う",
        description: "上部バーを隠したとき、最大化したウィンドウを画面上端まで広げます。",
        default: false,
    },
    FeatureDef {
        id: "mirrorTray",
        label: "上部バーのインジケーターをノッチに表示",
        description: "上部バーのシステムトレイ項目をコントロールタブにも表示し、上部バーを隠していても操作できるようにします。",
        default: true,
    },
    FeatureDef {
        id: "topScroll",
        label: "画面上端のスクロールでワークスペースを切り替える",
        description: "上部バーを隠したとき、画面上端のスクロールでワークスペースを移動できます。",
        default: false,
    },
];

pub const ENHANCE_AUTO_SHARPEN: f64 = 0.6;
pub const ENHANCE_AUTO_CONTRAST: f64 = 1.06;
pub const ENHANCE_AUTO_SATURATION: f64 = 1.08;

pub const ENHANCE_SHARPEN_RANGE: (f64, f64) = (0.0, 2.0);
pub const ENHANCE_CONTRAST_RANGE: (f64, f64) = (1.0, 1.5);
pub const ENHANCE_SATURATION_RANGE: (f64, f64) = (1.0, 1.5);

#[derive(Debug, Clone, Copy)]
pub struct BlurPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub collapsed_radius: i32,
    pub expanded_radius: i32,
}

pub const BLUR_PRESETS: &[BlurPreset] = &[
    BlurPreset {
        id: "liquid",
        label: "リキッドガラス",
        collapsed_radius: 18,
        expanded_radius: 36,
    },
    BlurPreset {
        id: "frosted",
        label: "すりガラス",
        collapsed_radius: 22,
        expanded_radius: 44,
    },
    BlurPreset {
        id: "clear",
        label: "クリア",
        collapsed_radius: 12,
        expanded_radius: 24,
    },
    BlurPreset {
        id: "acrylic",
        label: "アクリル",
        collapsed_radius: 28,
        expanded_radius: 52,
    },
];

pub const BLUR_RADIUS_MIN: i32 = 0;
pub const BLUR_RADIUS_MAX: i32 = 64;
pub const BLUR_DEFAULT_ENABLED: bool = false;
pub const BLUR_DEFAULT_PRESET: &str = "liquid";
pub const BLUR_DEFAULT_COLLAPSED: i32 = 18;
pub const BLUR_DEFAULT_EXPANDED: i32 = 36;

pub fn blur_preset(id: &str) -> &'static BlurPreset {
    BLUR_PRESETS
        .iter()
        .find(|p| p.id == id)
        .unwrap_or(&BLUR_PRESETS[0])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WallpaperConfig {
    #[serde(default)]
    pub folder: String,
    #[serde(default = "default_interval_sec")]
    pub interval_sec: i32,
    #[serde(default = "default_order")]
    pub order: String,
    #[serde(default)]
    pub rotation_enabled: bool,
    #[serde(default)]
    pub auto_landscape: bool,
    #[serde(default)]
    pub enhance: bool,
    #[serde(default = "default_enhance_mode")]
    pub enhance_mode: String,
    #[serde(default = "default_sharpen")]
    pub enhance_sharpen: f64,
    #[serde(default = "default_contrast")]
    pub enhance_contrast: f64,
    #[serde(default = "default_saturation")]
    pub enhance_saturation: f64,
    #[serde(default = "default_true")]
    pub pause_on_battery: bool,
    #[serde(default = "default_true")]
    pub pause_on_fullscreen: bool,
}

fn default_interval_sec() -> i32 {
    300
}
fn default_order() -> String {
    "sequential".to_string()
}
fn default_enhance_mode() -> String {
    "auto".to_string()
}
fn default_sharpen() -> f64 {
    ENHANCE_AUTO_SHARPEN
}
fn default_contrast() -> f64 {
    ENHANCE_AUTO_CONTRAST
}
fn default_saturation() -> f64 {
    ENHANCE_AUTO_SATURATION
}
fn default_true() -> bool {
    true
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            folder: String::new(),
            interval_sec: 300,
            order: "sequential".to_string(),
            rotation_enabled: false,
            auto_landscape: false,
            enhance: false,
            enhance_mode: "auto".to_string(),
            enhance_sharpen: ENHANCE_AUTO_SHARPEN,
            enhance_contrast: ENHANCE_AUTO_CONTRAST,
            enhance_saturation: ENHANCE_AUTO_SATURATION,
            pause_on_battery: true,
            pause_on_fullscreen: true,
        }
    }
}

impl WallpaperConfig {
    pub fn normalized(mut self) -> Self {
        self.interval_sec = self.interval_sec.max(5);
        self.order = if self.order == "random" {
            "random".to_string()
        } else {
            "sequential".to_string()
        };
        self.enhance_mode = if self.enhance_mode == "manual" {
            "manual".to_string()
        } else {
            "auto".to_string()
        };
        self.enhance_sharpen = clamp_finite(
            self.enhance_sharpen,
            ENHANCE_AUTO_SHARPEN,
            ENHANCE_SHARPEN_RANGE,
        );
        self.enhance_contrast = clamp_finite(
            self.enhance_contrast,
            ENHANCE_AUTO_CONTRAST,
            ENHANCE_CONTRAST_RANGE,
        );
        self.enhance_saturation = clamp_finite(
            self.enhance_saturation,
            ENHANCE_AUTO_SATURATION,
            ENHANCE_SATURATION_RANGE,
        );
        self
    }
}

fn clamp_finite(v: f64, def: f64, (min, max): (f64, f64)) -> f64 {
    let val = if v.is_finite() { v } else { def };
    val.clamp(min, max)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlurConfig {
    #[serde(default = "default_blur_enabled")]
    pub enabled: bool,
    #[serde(default = "default_blur_preset")]
    pub preset: String,
    #[serde(default = "default_collapsed_radius")]
    pub collapsed_radius: i32,
    #[serde(default = "default_expanded_radius")]
    pub expanded_radius: i32,
}

fn default_blur_enabled() -> bool {
    BLUR_DEFAULT_ENABLED
}
fn default_blur_preset() -> String {
    BLUR_DEFAULT_PRESET.to_string()
}
fn default_collapsed_radius() -> i32 {
    BLUR_DEFAULT_COLLAPSED
}
fn default_expanded_radius() -> i32 {
    BLUR_DEFAULT_EXPANDED
}

impl Default for BlurConfig {
    fn default() -> Self {
        Self {
            enabled: BLUR_DEFAULT_ENABLED,
            preset: BLUR_DEFAULT_PRESET.to_string(),
            collapsed_radius: BLUR_DEFAULT_COLLAPSED,
            expanded_radius: BLUR_DEFAULT_EXPANDED,
        }
    }
}

impl BlurConfig {
    pub fn normalized(mut self) -> Self {
        self.preset = blur_preset(&self.preset).id.to_string();
        self.collapsed_radius = self.collapsed_radius.clamp(BLUR_RADIUS_MIN, BLUR_RADIUS_MAX);
        self.expanded_radius = self.expanded_radius.clamp(BLUR_RADIUS_MIN, BLUR_RADIUS_MAX);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMirrorItem {
    pub id: String,
    pub label: String,
}

pub fn reconcile_order(stored: &[String]) -> Vec<String> {
    let known: HashSet<&'static str> = TAB_DEFS.iter().map(|t| t.id).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut order = Vec::with_capacity(TAB_DEFS.len());
    for id in stored {
        if known.contains(id.as_str()) && seen.insert(id.clone()) {
            order.push(id.clone());
        }
    }
    for def in TAB_DEFS {
        if seen.insert(def.id.to_string()) {
            order.push(def.id.to_string());
        }
    }
    order
}

/// Persistent configuration store backed by `~/.config/notchnux/config.json`.
#[derive(Debug, Clone)]
pub struct NotchConfigStore {
    dir: PathBuf,
    path: PathBuf,
    raw: Map<String, Value>,
}

impl NotchConfigStore {
    pub fn new() -> Self {
        let dir = glib::user_config_dir().join("notchnux");
        Self::with_dir(dir)
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        let path = dir.join("config.json");
        let mut store = Self {
            dir,
            path,
            raw: Map::new(),
        };
        store.reload();
        store
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn raw(&self) -> &Map<String, Value> {
        &self.raw
    }

    pub fn reload(&mut self) {
        self.raw = self.load_from_disk();
    }

    fn default_tabs_map() -> Map<String, Value> {
        let mut m = Map::new();
        for t in TAB_DEFS {
            m.insert(t.id.to_string(), Value::Bool(true));
        }
        m
    }

    fn default_features_map() -> Map<String, Value> {
        let mut m = Map::new();
        for f in FEATURE_DEFS {
            m.insert(f.id.to_string(), Value::Bool(f.default));
        }
        m
    }

    fn defaults_map() -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("accent".into(), Value::String(DEFAULT_ACCENT.to_string()));
        m.insert("followSystemAccent".into(), Value::Bool(true));
        m.insert(
            "tabOrder".into(),
            Value::Array(
                TAB_DEFS
                    .iter()
                    .map(|t| Value::String(t.id.to_string()))
                    .collect(),
            ),
        );
        m.insert("displayMonitor".into(), Value::String("primary".to_string()));
        m.insert("tabs".into(), Value::Object(Self::default_tabs_map()));
        m.insert("features".into(), Value::Object(Self::default_features_map()));
        m.insert(
            "wallpaper".into(),
            serde_json::to_value(WallpaperConfig::default()).unwrap_or(Value::Object(Map::new())),
        );
        m.insert(
            "blur".into(),
            serde_json::to_value(BlurConfig::default()).unwrap_or(Value::Object(Map::new())),
        );
        m.insert("trayMirror".into(), Value::Object(Map::new()));
        m.insert("trayMirrorItems".into(), Value::Array(Vec::new()));
        m
    }

    fn load_from_disk(&self) -> Map<String, Value> {
        let mut data = Self::defaults_map();
        let Ok(text) = fs::read_to_string(&self.path) else {
            return data;
        };
        let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(&text) else {
            return data;
        };

        for (k, v) in &parsed {
            data.insert(k.clone(), v.clone());
        }

        if let Some(dm) = parsed.get("displayMonitor") {
            let s = match dm {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => "primary".to_string(),
            };
            data.insert("displayMonitor".into(), Value::String(s));
        } else {
            data.insert("displayMonitor".into(), Value::String("primary".to_string()));
        }

        let mut tabs = Self::default_tabs_map();
        if let Some(Value::Object(ptabs)) = parsed.get("tabs") {
            for (k, v) in ptabs {
                tabs.insert(k.clone(), v.clone());
            }
        }
        data.insert("tabs".into(), Value::Object(tabs));

        let mut features = Self::default_features_map();
        if let Some(Value::Object(pfeat)) = parsed.get("features") {
            for (k, v) in pfeat {
                features.insert(k.clone(), v.clone());
            }
        }
        data.insert("features".into(), Value::Object(features));

        let wp: WallpaperConfig = parsed
            .get("wallpaper")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        data.insert(
            "wallpaper".into(),
            serde_json::to_value(wp).unwrap_or_default(),
        );

        let blur: BlurConfig = parsed
            .get("blur")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        data.insert(
            "blur".into(),
            serde_json::to_value(blur).unwrap_or_default(),
        );

        if let Some(Value::Object(tm)) = parsed.get("trayMirror") {
            data.insert("trayMirror".into(), Value::Object(tm.clone()));
        } else {
            data.insert("trayMirror".into(), Value::Object(Map::new()));
        }

        let items: Vec<Value> = parsed
            .get("trayMirrorItems")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|it| it.get("id").and_then(|x| x.as_str()).is_some())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        data.insert("trayMirrorItems".into(), Value::Array(items));

        let accent = parsed
            .get("accent")
            .and_then(|v| v.as_str())
            .and_then(normalize_hex)
            .unwrap_or_else(|| DEFAULT_ACCENT.to_string());
        data.insert("accent".into(), Value::String(accent.clone()));

        data.insert("followSystemAccent".into(), Value::Bool(true));

        let stored_order: Vec<String> = parsed
            .get("tabOrder")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let reconciled = reconcile_order(&stored_order);
        data.insert(
            "tabOrder".into(),
            Value::Array(reconciled.into_iter().map(Value::String).collect()),
        );

        data
    }

    pub fn save(&self) {
        if let Err(err) = fs::create_dir_all(&self.dir) {
            eprintln!("Notch 設定ディレクトリの作成に失敗しました: {err}");
            return;
        }
        let Ok(text) = serde_json::to_string_pretty(&self.raw) else {
            return;
        };
        let file = gio::File::for_path(&self.path);
        if let Err(err) = file.replace_contents(
            text.as_bytes(),
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
            gio::Cancellable::NONE,
        ) {
            eprintln!("Notch 設定の保存に失敗しました: {err}");
        }
    }

    #[cfg(test)]
    pub fn accent(&self) -> String {
        self.raw
            .get("accent")
            .and_then(|v| v.as_str())
            .and_then(normalize_hex)
            .unwrap_or_else(|| DEFAULT_ACCENT.to_string())
    }

    #[cfg(test)]
    pub fn follow_system_accent(&self) -> bool {
        true
    }

    pub fn reset_to_defaults(&mut self) {
        let tray_items = self
            .raw
            .get("trayMirrorItems")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let mut defaults = Self::defaults_map();
        defaults.insert("trayMirrorItems".into(), tray_items);
        self.raw = defaults;
        self.save();
    }

    pub fn tab_order(&self) -> Vec<String> {
        let stored: Vec<String> = self
            .raw
            .get("tabOrder")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        reconcile_order(&stored)
    }

    pub fn set_tab_order(&mut self, order: &[String]) {
        let reconciled = reconcile_order(order);
        self.raw.insert(
            "tabOrder".into(),
            Value::Array(reconciled.into_iter().map(Value::String).collect()),
        );
        self.save();
    }

    pub fn is_tab_enabled(&self, id: &str) -> bool {
        self.raw
            .get("tabs")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(id))
            .and_then(|v| v.as_bool())
            != Some(false)
    }

    pub fn set_tab_enabled(&mut self, id: &str, enabled: bool) {
        let tabs = self
            .raw
            .entry("tabs")
            .or_insert_with(|| Value::Object(Map::new()));
        if !tabs.is_object() {
            *tabs = Value::Object(Map::new());
        }
        if let Some(obj) = tabs.as_object_mut() {
            obj.insert(id.to_string(), Value::Bool(enabled));
        }
        self.save();
    }

    pub fn is_feature_enabled(&self, id: &str) -> bool {
        if let Some(val) = self
            .raw
            .get("features")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(id))
            .and_then(|v| v.as_bool())
        {
            return val;
        }
        FEATURE_DEFS
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.default)
            .unwrap_or(true)
    }

    pub fn set_feature_enabled(&mut self, id: &str, enabled: bool) {
        let features = self
            .raw
            .entry("features")
            .or_insert_with(|| Value::Object(Map::new()));
        if !features.is_object() {
            *features = Value::Object(Map::new());
        }
        if let Some(obj) = features.as_object_mut() {
            obj.insert(id.to_string(), Value::Bool(enabled));
        }
        self.save();
    }

    pub fn is_tray_mirror_enabled(&self, id: &str) -> bool {
        self.raw
            .get("trayMirror")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(id))
            .and_then(|v| v.as_bool())
            != Some(false)
    }

    pub fn set_tray_mirror_enabled(&mut self, id: &str, enabled: bool) {
        let tm = self
            .raw
            .entry("trayMirror")
            .or_insert_with(|| Value::Object(Map::new()));
        if !tm.is_object() {
            *tm = Value::Object(Map::new());
        }
        if let Some(obj) = tm.as_object_mut() {
            obj.insert(id.to_string(), Value::Bool(enabled));
        }
        self.save();
    }

    pub fn tray_mirror_items(&self) -> Vec<TrayMirrorItem> {
        self.raw
            .get("trayMirrorItems")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        let id = v.get("id")?.as_str()?.to_string();
                        let label = v
                            .get("label")
                            .and_then(|l| l.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| id.clone());
                        Some(TrayMirrorItem { id, label })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn wallpaper(&self) -> WallpaperConfig {
        self.raw
            .get("wallpaper")
            .and_then(|v| serde_json::from_value::<WallpaperConfig>(v.clone()).ok())
            .unwrap_or_default()
            .normalized()
    }

    pub fn update_wallpaper<F>(&mut self, mut f: F)
    where
        F: FnMut(&mut WallpaperConfig),
    {
        let mut wp = self.wallpaper();
        f(&mut wp);
        let wp = wp.normalized();
        if let Ok(v) = serde_json::to_value(&wp) {
            self.raw.insert("wallpaper".into(), v);
        }
        self.save();
    }

    pub fn blur(&self) -> BlurConfig {
        self.raw
            .get("blur")
            .and_then(|v| serde_json::from_value::<BlurConfig>(v.clone()).ok())
            .unwrap_or_default()
            .normalized()
    }

    pub fn update_blur<F>(&mut self, mut f: F)
    where
        F: FnMut(&mut BlurConfig),
    {
        let mut b = self.blur();
        f(&mut b);
        let b = b.normalized();
        if let Ok(v) = serde_json::to_value(&b) {
            self.raw.insert("blur".into(), v);
        }
        self.save();
    }

    pub fn display_monitor(&self) -> String {
        self.raw
            .get("displayMonitor")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| "primary".to_string())
    }

    pub fn set_display_monitor(&mut self, value: &str) {
        self.raw
            .insert("displayMonitor".into(), Value::String(value.to_string()));
        self.save();
    }
}

impl Default for NotchConfigStore {
    fn default() -> Self {
        Self::new()
    }
}

pub fn shelf_dir() -> PathBuf {
    glib::user_data_dir().join("notchnux").join("shelf")
}

fn ensure_shelf_dir(dir: &Path) {
    if let Err(err) = fs::create_dir_all(dir) {
        eprintln!("シェルフディレクトリの作成に失敗しました: {err}");
    } else {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
}

pub fn open_shelf_dir() {
    let dir = shelf_dir();
    ensure_shelf_dir(&dir);
    let uri = gio::File::for_path(&dir).uri();
    if let Err(err) = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE) {
        eprintln!("シェルフフォルダーを開けませんでした ({}): {err}", dir.display());
    }
}

pub fn clear_shelf_dir() {
    let dir = shelf_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "ringo-notch-config-test-{}-{}-{n}",
                std::process::id(),
                label
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defs_match_notchnux_contract() {
        assert_eq!(TAB_DEFS.len(), 8);
        assert_eq!(FEATURE_DEFS.len(), 17);
        assert_eq!(BLUR_PRESETS.len(), 4);
    }

    #[test]
    fn hex_normalization_and_unknown_key_preservation() {
        assert_eq!(normalize_hex("#abc"), Some("#aabbcc".to_string()));
        assert_eq!(normalize_hex(" 7AA2FF "), Some("#7aa2ff".to_string()));
        assert_eq!(normalize_hex("invalid"), None);

        let td = TestDir::new("preserve");
        let cfg_path = td.0.join("config.json");
        fs::write(
            &cfg_path,
            r##"{
              "accent": "#22d3ee",
              "displayMonitor": 1,
              "tabOrder": ["weather", "stale_tab", "media"],
              "tabs": {"shelf": false},
              "customFutureKey": {"x": 42}
            }"##,
        )
        .unwrap();

        let mut store = NotchConfigStore::with_dir(td.0.clone());
        assert_eq!(store.accent(), "#22d3ee");
        assert_eq!(store.display_monitor(), "1");
        let order = store.tab_order();
        assert_eq!(order[0], "weather");
        assert_eq!(order[1], "media");
        assert!(!order.contains(&"stale_tab".to_string()));
        assert_eq!(order.len(), TAB_DEFS.len());
        assert!(!store.is_tab_enabled("shelf"));
        assert!(store.is_tab_enabled("weather"));

        store.set_feature_enabled("hidePanel", true);
        let raw_after = fs::read_to_string(&cfg_path).unwrap();
        let parsed: Value = serde_json::from_str(&raw_after).unwrap();
        assert_eq!(parsed["customFutureKey"]["x"], 42);
        assert_eq!(parsed["features"]["hidePanel"], true);
    }

    #[test]
    fn follow_system_accent_and_reset_preserve_tray_items() {
        let td = TestDir::new("follow");
        let store = NotchConfigStore::with_dir(td.0.clone());
        assert!(store.follow_system_accent());

        let legacy_dir = TestDir::new("legacy");
        fs::write(
            legacy_dir.0.join("config.json"),
            r##"{"accent": "#f87171", "followSystemAccent": false, "trayMirrorItems": [{"id": "sni:foo", "label": "Foo"}]}"##,
        )
        .unwrap();
        let mut legacy = NotchConfigStore::with_dir(legacy_dir.0.clone());
        assert!(legacy.follow_system_accent());

        legacy.set_display_monitor("all");
        legacy.set_feature_enabled("hidePanel", true);
        legacy.reset_to_defaults();
        assert!(legacy.follow_system_accent());
        assert_eq!(legacy.accent(), DEFAULT_ACCENT);
        assert_eq!(legacy.display_monitor(), "primary");
        assert!(!legacy.is_feature_enabled("hidePanel"));
        assert_eq!(legacy.tray_mirror_items().len(), 1);
        assert_eq!(legacy.tray_mirror_items()[0].id, "sni:foo");
    }

    #[test]
    fn wallpaper_and_blur_normalization() {
        let wp = WallpaperConfig {
            interval_sec: 1,
            order: "weird".to_string(),
            enhance_mode: "bogus".to_string(),
            enhance_sharpen: f64::NAN,
            enhance_contrast: 9.0,
            enhance_saturation: -3.0,
            ..WallpaperConfig::default()
        }
        .normalized();
        assert_eq!(wp.interval_sec, 5);
        assert_eq!(wp.order, "sequential");
        assert_eq!(wp.enhance_mode, "auto");
        assert!((wp.enhance_sharpen - ENHANCE_AUTO_SHARPEN).abs() < f64::EPSILON);
        assert!((wp.enhance_contrast - ENHANCE_CONTRAST_RANGE.1).abs() < f64::EPSILON);
        assert!((wp.enhance_saturation - ENHANCE_SATURATION_RANGE.0).abs() < f64::EPSILON);

        let blur = BlurConfig {
            enabled: true,
            preset: "nonexistent".to_string(),
            collapsed_radius: -10,
            expanded_radius: 999,
        }
        .normalized();
        assert_eq!(blur.preset, BLUR_DEFAULT_PRESET);
        assert_eq!(blur.collapsed_radius, BLUR_RADIUS_MIN);
        assert_eq!(blur.expanded_radius, BLUR_RADIUS_MAX);

        let def_blur = BlurConfig::default();
        assert!(!def_blur.enabled);
        assert_eq!(def_blur.preset, "liquid");
        assert_eq!(def_blur.collapsed_radius, 18);
        assert_eq!(def_blur.expanded_radius, 36);
    }
}
