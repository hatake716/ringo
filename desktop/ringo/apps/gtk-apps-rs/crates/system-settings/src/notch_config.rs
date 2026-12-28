//! Persistent configuration (`~/.config/notchnux/config.json`)
//! for Notch (`notch@ringo.local`) settings integrated into System Settings.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use ringo_common::manual_palette::normalize_hex;
pub use ringo_common::weather::{
    format_location_summary, open_meteo_geocoding_url, parse_geocoding_response,
    preset_index_for, WeatherLocation, WeatherSearchResult, WEATHER_PRESETS,
};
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
        id: "calendar",
        label: "カレンダー",
        icon: "x-office-calendar-symbolic",
    },
    TabDef {
        id: "system",
        label: "コントロール",
        icon: "emblem-system-symbolic",
    },
    TabDef {
        id: "notifications",
        label: "通知",
        icon: "preferences-system-notifications-symbolic",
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
        default: false,
    },
    FeatureDef {
        id: "showPrivacy",
        label: "プライバシーインジケーター",
        description: "マイクやカメラの使用中・ミュート時に、閉じたノッチへインジケーターを表示します。",
        default: false,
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
        default: true,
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
        description: "ダッシュボード上部にロック・スリープ・ログアウト・再起動・システム終了のメニューを表示します。",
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
        description: "上部バー右端の日付と時計を隠します（ノッチ上に時刻を表示する既定構成ではオン）。",
        default: true,
    },
    FeatureDef {
        id: "hidePanel",
        label: "上部バーを隠す",
        description: "上部バーを隠してノッチのみを使います。",
        default: false,
    },
    FeatureDef {
        id: "reclaimSpace",
        label: "上部バーの領域を使う",
        description: "上部バーを隠したとき、ウィンドウや左ワークスペースバーを画面上端まで広げます。",
        default: false,
    },
    FeatureDef {
        id: "topScroll",
        label: "画面上端のスクロールでワークスペースを切り替える",
        description: "閉じたノッチや、上部バー非表示時の画面上端でのスクロールでワークスペースを切り替えます。",
        default: true,
    },
];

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
pub const BLUR_DEFAULT_ENABLED: bool = true;
pub const BLUR_DEFAULT_PRESET: &str = "frosted";
pub const BLUR_DEFAULT_COLLAPSED: i32 = 22;
pub const BLUR_DEFAULT_EXPANDED: i32 = 44;

pub fn blur_preset(id: &str) -> &'static BlurPreset {
    BLUR_PRESETS
        .iter()
        .find(|p| p.id == id)
        .or_else(|| BLUR_PRESETS.iter().find(|p| p.id == BLUR_DEFAULT_PRESET))
        .unwrap_or(&BLUR_PRESETS[0])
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

pub const TAB_ORDER_VERSION: u64 = 2;
const LEGACY_DEFAULT_TAB_ORDER: &[&str] = &["system", "notifications", "calendar"];

pub fn default_tab_order() -> Vec<String> {
    TAB_DEFS.iter().map(|t| t.id.to_string()).collect()
}

fn migrate_tab_order(stored: &[String], stored_version: u64) -> Vec<String> {
    let reconciled = reconcile_order(stored);
    if stored_version < TAB_ORDER_VERSION
        && reconciled.len() == LEGACY_DEFAULT_TAB_ORDER.len()
        && reconciled
            .iter()
            .zip(LEGACY_DEFAULT_TAB_ORDER.iter())
            .all(|(a, b)| a == b)
    {
        default_tab_order()
    } else {
        reconciled
    }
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
        m.insert("tabOrderVersion".into(), Value::Number(TAB_ORDER_VERSION.into()));
        m.insert("displayMonitor".into(), Value::String("all".to_string()));
        m.insert("tabs".into(), Value::Object(Self::default_tabs_map()));
        m.insert("features".into(), Value::Object(Self::default_features_map()));
        m.insert(
            "blur".into(),
            serde_json::to_value(BlurConfig::default()).unwrap_or(Value::Object(Map::new())),
        );
        m.insert(
            "weatherLocation".into(),
            serde_json::to_value(WeatherLocation::default()).unwrap_or(Value::Object(Map::new())),
        );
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
                _ => "all".to_string(),
            };
            data.insert("displayMonitor".into(), Value::String(s));
        } else {
            data.insert("displayMonitor".into(), Value::String("all".to_string()));
        }

        let known_tabs: HashSet<&'static str> = TAB_DEFS.iter().map(|t| t.id).collect();
        let mut tabs = Self::default_tabs_map();
        if let Some(Value::Object(ptabs)) = parsed.get("tabs") {
            for (k, v) in ptabs {
                if known_tabs.contains(k.as_str()) {
                    tabs.insert(k.clone(), v.clone());
                }
            }
        }
        data.insert("tabs".into(), Value::Object(tabs));

        let known_features: HashSet<&'static str> = FEATURE_DEFS.iter().map(|f| f.id).collect();
        let mut features = Self::default_features_map();
        if let Some(Value::Object(pfeat)) = parsed.get("features") {
            for (k, v) in pfeat {
                if known_features.contains(k.as_str()) {
                    features.insert(k.clone(), v.clone());
                }
            }
        }
        data.insert("features".into(), Value::Object(features));

        data.remove("wallpaper");
        data.remove("trayMirror");
        data.remove("trayMirrorItems");

        let blur: BlurConfig = parsed
            .get("blur")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        data.insert(
            "blur".into(),
            serde_json::to_value(blur).unwrap_or_default(),
        );

        let weather_location: WeatherLocation = parsed
            .get("weatherLocation")
            .and_then(|v| serde_json::from_value::<WeatherLocation>(v.clone()).ok())
            .unwrap_or_default()
            .sanitized();
        data.insert(
            "weatherLocation".into(),
            serde_json::to_value(weather_location).unwrap_or_default(),
        );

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
        let stored_version = parsed
            .get("tabOrderVersion")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let reconciled = migrate_tab_order(&stored_order, stored_version);
        data.insert(
            "tabOrder".into(),
            Value::Array(reconciled.into_iter().map(Value::String).collect()),
        );
        data.insert(
            "tabOrderVersion".into(),
            Value::Number(stored_version.max(TAB_ORDER_VERSION).into()),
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
        self.raw = Self::defaults_map();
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
        self.raw
            .insert("tabOrderVersion".into(), Value::Number(TAB_ORDER_VERSION.into()));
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
            .unwrap_or_else(|| "all".to_string())
    }

    pub fn set_display_monitor(&mut self, value: &str) {
        self.raw
            .insert("displayMonitor".into(), Value::String(value.to_string()));
        self.save();
    }

    pub fn weather_location(&self) -> WeatherLocation {
        self.raw
            .get("weatherLocation")
            .and_then(|v| serde_json::from_value::<WeatherLocation>(v.clone()).ok())
            .unwrap_or_default()
            .sanitized()
    }

    pub fn set_weather_location(&mut self, location: &WeatherLocation) {
        let sanitized = location.clone().sanitized();
        if let Ok(val) = serde_json::to_value(&sanitized) {
            self.raw.insert("weatherLocation".into(), val);
        }
        self.save();
    }
}

impl Default for NotchConfigStore {
    fn default() -> Self {
        Self::new()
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
        assert_eq!(TAB_DEFS.len(), 3);
        assert_eq!(
            TAB_DEFS.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec!["calendar", "system", "notifications"]
        );
        assert_eq!(FEATURE_DEFS.len(), 13);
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
              "tabOrder": ["calendar", "media", "weather", "stale_tab", "studio", "shelf", "wallpaper", "system"],
              "tabs": {"notifications": false, "media": false, "weather": false, "shelf": false, "studio": false, "wallpaper": false},
              "features": {"stageOnDrag": true, "stageOnClipboard": true, "singleClipboardItem": true, "mirrorTray": false},
              "trayMirror": {"sni:foo": false},
              "trayMirrorItems": [{"id": "sni:foo", "label": "Foo"}],
              "wallpaper": {"folder": "/tmp/wp", "rotationEnabled": true},
              "customFutureKey": {"x": 42}
            }"##,
        )
        .unwrap();

        let mut store = NotchConfigStore::with_dir(td.0.clone());
        assert_eq!(store.accent(), "#22d3ee");
        assert_eq!(store.display_monitor(), "1");
        let order = store.tab_order();
        assert_eq!(order[0], "calendar");
        assert_eq!(order[1], "system");
        assert!(!order.contains(&"media".to_string()));
        assert!(!order.contains(&"weather".to_string()));
        assert!(!order.contains(&"stale_tab".to_string()));
        assert!(!order.contains(&"studio".to_string()));
        assert!(!order.contains(&"shelf".to_string()));
        assert!(!order.contains(&"wallpaper".to_string()));
        assert_eq!(order.len(), TAB_DEFS.len());
        assert!(!store.is_tab_enabled("notifications"));
        assert!(store.is_tab_enabled("calendar"));

        store.set_feature_enabled("hidePanel", true);
        let raw_after = fs::read_to_string(&cfg_path).unwrap();
        let parsed: Value = serde_json::from_str(&raw_after).unwrap();
        assert_eq!(parsed["customFutureKey"]["x"], 42);
        assert_eq!(parsed["features"]["hidePanel"], true);
        assert!(parsed.get("wallpaper").is_none());
        assert!(parsed.get("trayMirror").is_none());
        assert!(parsed.get("trayMirrorItems").is_none());
        assert!(parsed["tabs"].get("media").is_none());
        assert!(parsed["tabs"].get("weather").is_none());
        assert!(parsed["tabs"].get("shelf").is_none());
        assert!(parsed["tabs"].get("studio").is_none());
        assert!(parsed["tabs"].get("wallpaper").is_none());
        assert!(parsed["features"].get("stageOnDrag").is_none());
        assert!(parsed["features"].get("stageOnClipboard").is_none());
        assert!(parsed["features"].get("singleClipboardItem").is_none());
        assert!(parsed["features"].get("mirrorTray").is_none());
    }

    #[test]
    fn follow_system_accent_and_reset_strips_legacy_tray_mirror() {
        let td = TestDir::new("follow");
        let store = NotchConfigStore::with_dir(td.0.clone());
        assert!(store.follow_system_accent());
        assert!(store.is_feature_enabled("hideShellDateMenu"));

        let legacy_dir = TestDir::new("legacy");
        let legacy_path = legacy_dir.0.join("config.json");
        fs::write(
            &legacy_path,
            r##"{"accent": "#f87171", "followSystemAccent": false, "features": {"mirrorTray": false}, "trayMirror": {"sni:foo": false}, "trayMirrorItems": [{"id": "sni:foo", "label": "Foo"}]}"##,
        )
        .unwrap();
        let mut legacy = NotchConfigStore::with_dir(legacy_dir.0.clone());
        assert!(legacy.follow_system_accent());

        legacy.set_display_monitor("primary");
        legacy.set_feature_enabled("hidePanel", true);
        legacy.set_feature_enabled("hideShellDateMenu", false);
        assert!(!legacy.is_feature_enabled("hideShellDateMenu"));
        legacy.reset_to_defaults();
        assert!(legacy.follow_system_accent());
        assert_eq!(legacy.accent(), DEFAULT_ACCENT);
        assert_eq!(legacy.display_monitor(), "all");
        assert!(!legacy.is_feature_enabled("hidePanel"));
        assert!(legacy.is_feature_enabled("hideShellDateMenu"));
        assert!(!legacy.is_feature_enabled("showBattery"));
        assert!(!legacy.is_feature_enabled("showPrivacy"));
        assert!(legacy.is_feature_enabled("weatherAutoRefresh"));
        assert!(legacy.is_feature_enabled("topScroll"));
        assert_eq!(
            legacy.tab_order(),
            vec!["calendar", "system", "notifications"]
        );
        let reset_raw: Value =
            serde_json::from_str(&fs::read_to_string(&legacy_path).unwrap()).unwrap();
        assert!(reset_raw.get("trayMirror").is_none());
        assert!(reset_raw.get("trayMirrorItems").is_none());
        assert!(reset_raw["features"].get("mirrorTray").is_none());
    }

    #[test]
    fn migrates_legacy_default_tab_order_and_preserves_explicit_custom_order() {
        let td5 = TestDir::new("legacy5");
        fs::write(
            td5.0.join("config.json"),
            r##"{"tabOrder": ["media", "weather", "system", "notifications", "calendar"]}"##,
        )
        .unwrap();
        let store5 = NotchConfigStore::with_dir(td5.0.clone());
        assert_eq!(
            store5.tab_order(),
            vec!["calendar", "system", "notifications"]
        );

        let td3 = TestDir::new("legacy3");
        fs::write(
            td3.0.join("config.json"),
            r##"{"tabOrder": ["system", "notifications", "calendar"]}"##,
        )
        .unwrap();
        let store3 = NotchConfigStore::with_dir(td3.0.clone());
        assert_eq!(
            store3.tab_order(),
            vec!["calendar", "system", "notifications"]
        );

        let td_custom = TestDir::new("custom");
        fs::write(
            td_custom.0.join("config.json"),
            r##"{"tabOrder": ["notifications", "calendar", "system"]}"##,
        )
        .unwrap();
        let mut store_custom = NotchConfigStore::with_dir(td_custom.0.clone());
        assert_eq!(
            store_custom.tab_order(),
            vec!["notifications", "calendar", "system"]
        );

        let explicit = vec![
            "system".to_string(),
            "notifications".to_string(),
            "calendar".to_string(),
        ];
        store_custom.set_tab_order(&explicit);
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(td_custom.0.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(parsed["tabOrderVersion"], TAB_ORDER_VERSION);
        let reloaded = NotchConfigStore::with_dir(td_custom.0.clone());
        assert_eq!(reloaded.tab_order(), explicit);
    }

    #[test]
    fn blur_normalization() {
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
        assert!(def_blur.enabled);
        assert_eq!(def_blur.preset, "frosted");
        assert_eq!(def_blur.collapsed_radius, 22);
        assert_eq!(def_blur.expanded_radius, 44);
    }

    #[test]
    fn weather_location_roundtrips_and_resets() {
        let td = TestDir::new("weather");
        let mut store = NotchConfigStore::with_dir(td.0.clone());
        assert_eq!(store.weather_location(), WeatherLocation::default());

        let naha = WEATHER_PRESETS
            .iter()
            .find(|p| p.name == "那覇")
            .unwrap()
            .to_location();
        store.set_weather_location(&naha);
        let reloaded = NotchConfigStore::with_dir(td.0.clone());
        assert_eq!(reloaded.weather_location(), naha);

        fs::write(
            td.0.join("config.json"),
            r##"{"weatherLocation": {"name": "Invalid", "latitude": 200.0, "longitude": 10.0, "timezone": "Asia/Tokyo"}}"##,
        )
        .unwrap();
        let invalid = NotchConfigStore::with_dir(td.0.clone());
        assert_eq!(invalid.weather_location(), WeatherLocation::default());

        store.reset_to_defaults();
        assert_eq!(store.weather_location(), WeatherLocation::default());
    }
}
