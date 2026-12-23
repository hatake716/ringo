//! Persistent configuration (`~/.config/notchnux/config.json`) and shared theme palette.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::i18n::tr;

pub const DEFAULT_ACCENT: &str = "#7aa2ff";

#[derive(Debug, Clone, Copy)]
pub struct TabDef {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
}

pub const TAB_DEFS: &[TabDef] = &[
    TabDef { id: "media",         label: "Music",     icon: "audio-x-generic-symbolic" },
    TabDef { id: "system",        label: "Control",   icon: "emblem-system-symbolic" },
    TabDef { id: "weather",       label: "Weather",   icon: "weather-few-clouds-symbolic" },
    TabDef { id: "studio",        label: "Studio",    icon: "camera-web-symbolic" },
    TabDef { id: "calendar",      label: "Calendar",  icon: "x-office-calendar-symbolic" },
    TabDef { id: "notifications", label: "Alerts",    icon: "preferences-system-notifications-symbolic" },
    TabDef { id: "shelf",         label: "Shelf",     icon: "view-list-symbolic" },
    TabDef { id: "wallpaper",     label: "Wallpaper", icon: "preferences-desktop-wallpaper-symbolic" },
];

#[derive(Debug, Clone, Copy)]
pub struct FeatureDef {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default: bool,
}

pub const FEATURE_DEFS: &[FeatureDef] = &[
    FeatureDef { id: "showDateOnPill", label: "Show date on notch", description: "Show the weekday and date beside the clock on the collapsed pill.", default: true },
    FeatureDef { id: "showBattery", label: "Battery on pill", description: "Show the battery indicator on the collapsed pill.", default: true },
    FeatureDef { id: "showPrivacy", label: "Privacy indicators", description: "Show mic/camera in-use dots on the collapsed pill.", default: true },
    FeatureDef { id: "pillMarquee", label: "Scrolling track title", description: "Scroll long track titles across the pill while playing.", default: true },
    FeatureDef { id: "weatherAutoRefresh", label: "Auto-refresh weather", description: "Periodically refresh weather in the background.", default: false },
    FeatureDef { id: "calendarSync", label: "Calendar sync", description: "Pull events from Google Calendar (via Online Accounts) into the Calendar tab.", default: true },
    FeatureDef { id: "notifPeek", label: "Notification peek", description: "Expand the pill into a banner when a notification arrives.", default: true },
    FeatureDef { id: "showPowerButton", label: "Power button", description: "Show a power menu (suspend, log out, restart, power off) in the dashboard header.", default: true },
    FeatureDef { id: "stageOnDrag", label: "Drop staging shelf", description: "Drag files to the notch to stage them, then choose files to send with AirDrop.", default: true },
    FeatureDef { id: "stageOnClipboard", label: "Stage on copy", description: "Auto-stage copied text, files or images into Shelf and preview on notch pill.", default: false },
    FeatureDef { id: "singleClipboardItem", label: "Single item in shelf", description: "Replace previous items when copying something new to keep Shelf clean.", default: true },
    FeatureDef { id: "autoHideWithPanel", label: "Hide notch with top bar in spaces mode", description: "Hide notch when top bar is retracted on maximized windows, revealing on top edge hover.", default: true },
    FeatureDef { id: "hideShellDateMenu", label: "Hide top bar date/clock", description: "Hide the standard GNOME date and clock from the top bar.", default: false },
    FeatureDef { id: "hidePanel", label: "Hide top panel", description: "Hide the GNOME top bar and rely on the notch instead.", default: false },
    FeatureDef { id: "reclaimSpace", label: "Reclaim panel space", description: "Let maximized windows use the top strip the panel occupied (only applies when the panel is hidden).", default: false },
    FeatureDef { id: "mirrorTray", label: "Mirror top-bar indicators", description: "Show the top bar’s extension and status icons inside the Tray tab, so you can reach them with the panel hidden.", default: true },
    FeatureDef { id: "topScroll", label: "Scroll top edge to switch workspaces", description: "Restore top-edge scroll-to-switch-workspace when the panel is hidden — scroll anywhere along the top of the screen to move between workspaces.", default: false },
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
    pub description: &'static str,
    pub tint: &'static str,
    pub alpha: f64,
    pub rim_top: f64,
    pub rim: f64,
    pub brightness: f64,
    pub collapsed_radius: i32,
    pub expanded_radius: i32,
}

pub const BLUR_PRESETS: &[BlurPreset] = &[
    BlurPreset {
        id: "liquid",
        label: "Liquid Glass",
        description: "Apple-style vivid frosted glass — light tint, bright rim, colour lift.",
        tint: "250,250,252",
        alpha: 0.28,
        rim_top: 0.55,
        rim: 0.16,
        brightness: 1.06,
        collapsed_radius: 18,
        expanded_radius: 36,
    },
    BlurPreset {
        id: "frosted",
        label: "Frosted",
        description: "Neutral Samsung-style frosted panel — balanced tint and rim.",
        tint: "18,18,22",
        alpha: 0.55,
        rim_top: 0.20,
        rim: 0.10,
        brightness: 0.94,
        collapsed_radius: 22,
        expanded_radius: 44,
    },
    BlurPreset {
        id: "clear",
        label: "Clear glass",
        description: "Barely-there glass — mostly the blurred backdrop, faint rim.",
        tint: "13,13,16",
        alpha: 0.18,
        rim_top: 0.14,
        rim: 0.06,
        brightness: 1.0,
        collapsed_radius: 12,
        expanded_radius: 24,
    },
    BlurPreset {
        id: "acrylic",
        label: "Acrylic",
        description: "Windows-style acrylic — darker tint with a soft rim over the blur.",
        tint: "10,10,14",
        alpha: 0.66,
        rim_top: 0.16,
        rim: 0.08,
        brightness: 0.9,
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

    pub fn key(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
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

/// Normalize `#rgb` / `#rrggbb` into lowercase `#rrggbb`, returning `None` if invalid.
pub fn normalize_hex(input: &str) -> Option<String> {
    let trimmed = input.trim().strip_prefix('#').unwrap_or(input.trim()).to_ascii_lowercase();
    let expanded = if trimmed.len() == 3 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut s = String::with_capacity(6);
        for ch in trimmed.chars() {
            s.push(ch);
            s.push(ch);
        }
        s
    } else if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        trimmed
    } else {
        return None;
    };
    Some(format!("#{expanded}"))
}

pub fn hex_to_rgb01(hex: &str) -> [f64; 3] {
    ringo_common::color::hex_to_rgb01(hex)
        .or_else(|| ringo_common::color::hex_to_rgb01(DEFAULT_ACCENT))
        .unwrap_or([0x7a as f64 / 255.0, 0xa2 as f64 / 255.0, 1.0])
}

fn accent_state_dir() -> Option<PathBuf> {
    if let Some(st) = std::env::var_os("XDG_STATE_HOME") {
        let p = PathBuf::from(st);
        if p.is_absolute() {
            return Some(ringo_common::state::appearance_state_dir(&p));
        }
    }
    glib::home_dir()
        .is_absolute()
        .then(|| ringo_common::state::appearance_state_dir(&glib::home_dir().join(".local").join("state")))
}

pub fn accent_state_dir_path() -> Option<PathBuf> {
    accent_state_dir()
}

pub fn native_accent_hex(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "blue" => Some("#3584e4"),
        "teal" => Some("#2190a4"),
        "green" => Some("#3a944a"),
        "yellow" => Some("#c88800"),
        "orange" => Some("#ed5b00"),
        "red" => Some("#e62d42"),
        "pink" => Some("#d56199"),
        "purple" => Some("#9141ac"),
        "slate" => Some("#6f8396"),
        _ => None,
    }
}

pub fn parse_accent_json_hex(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    v.get("color")
        .and_then(|s| s.as_str())
        .and_then(normalize_hex)
        .or_else(|| {
            v.get("native")
                .and_then(|s| s.as_str())
                .and_then(native_accent_hex)
                .map(ToString::to_string)
        })
}

fn read_interface_accent() -> Option<String> {
    let schema = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup("org.gnome.desktop.interface", true))?;
    if !schema.has_key("accent-color") {
        return None;
    }
    let iface = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
    let native = iface.string("accent-color").trim().to_ascii_lowercase();
    (!native.is_empty()).then_some(native)
}

pub fn resolve_accent_from_sources(
    accent_json_raw: Option<&str>,
    iface_native: Option<&str>,
) -> Option<String> {
    if let Some(raw) = accent_json_raw {
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            let json_native = v
                .get("native")
                .and_then(|s| s.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let (Some(j_nat), Some(g_nat)) = (json_native.as_deref(), iface_native) {
                if !j_nat.eq_ignore_ascii_case(g_nat) {
                    return native_accent_hex(g_nat).map(ToString::to_string);
                }
            }
            if let Some(hex) = parse_accent_json_hex(raw) {
                return Some(hex);
            }
        }
    }
    iface_native
        .and_then(native_accent_hex)
        .map(ToString::to_string)
}

pub fn resolve_system_accent_hex() -> Option<String> {
    let accent_json_raw = accent_state_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join("accent.json")).ok());
    let iface_native = read_interface_accent();
    resolve_accent_from_sources(accent_json_raw.as_deref(), iface_native.as_deref())
}

/// Shared mutable palette updated whenever the accent changes.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub accent: [f64; 3],
    pub accent2: [f64; 3],
    pub amber: [f64; 3],
}

impl Default for Palette {
    fn default() -> Self {
        Self::from_rgb01(hex_to_rgb01(DEFAULT_ACCENT))
    }
}

impl Palette {
    pub const AMBER: [f64; 3] = [0.910, 0.690, 0.416];

    pub fn from_rgb01(rgb: [f64; 3]) -> Self {
        let accent2 = [
            rgb[0] + (1.0 - rgb[0]) * 0.4,
            rgb[1] + (1.0 - rgb[1]) * 0.4,
            rgb[2] + (1.0 - rgb[2]) * 0.4,
        ];
        Self {
            accent: rgb,
            accent2,
            amber: Self::AMBER,
        }
    }

    pub fn from_hex(hex: &str) -> Self {
        Self::from_rgb01(hex_to_rgb01(hex))
    }

    pub fn accent_hex(&self) -> String {
        let to = |c: f64| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!(
            "#{:02x}{:02x}{:02x}",
            to(self.accent[0]),
            to(self.accent[1]),
            to(self.accent[2])
        )
    }

    pub fn accent_rgb_str(&self) -> String {
        let to = |c: f64| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!(
            "{}, {}, {}",
            to(self.accent[0]),
            to(self.accent[1]),
            to(self.accent[2])
        )
    }
}

thread_local! {
    static ACTIVE_PALETTE: RefCell<Palette> = RefCell::new(Palette::default());
}

pub fn set_active_palette(rgb: [f64; 3]) {
    ACTIVE_PALETTE.with(|cell| {
        *cell.borrow_mut() = Palette::from_rgb01(rgb);
    });
}

pub fn active_palette() -> Palette {
    ACTIVE_PALETTE.with(|cell| *cell.borrow())
}

pub fn accent_hex() -> String {
    active_palette().accent_hex()
}

pub fn accent_rgb_str() -> String {
    active_palette().accent_rgb_str()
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
pub struct ConfigStore {
    dir: PathBuf,
    path: PathBuf,
    raw: Map<String, Value>,
}

impl ConfigStore {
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
        let Ok(text) = std::fs::read_to_string(&self.path) else {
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
        if let Err(err) = std::fs::create_dir_all(&self.dir) {
            eprintln!("NotchNux: Failed to create config dir: {err}");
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
            eprintln!("NotchNux: Failed to save config: {err}");
        }
    }

    pub fn accent(&self) -> String {
        self.raw
            .get("accent")
            .and_then(|v| v.as_str())
            .and_then(normalize_hex)
            .unwrap_or_else(|| DEFAULT_ACCENT.to_string())
    }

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

    pub fn accent_rgb(&self) -> [f64; 3] {
        hex_to_rgb01(&self.accent())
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

    pub fn visible_tabs(&self) -> Vec<String> {
        self.tab_order()
            .into_iter()
            .filter(|id| self.is_tab_enabled(id))
            .collect()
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

    pub fn tray_mirror_key(&self) -> String {
        let mut pairs: Vec<(String, bool)> = self
            .raw
            .get("trayMirror")
            .and_then(|v| v.as_object())
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_bool() != Some(false)))
                    .collect()
            })
            .unwrap_or_default();
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        serde_json::to_string(&pairs).unwrap_or_default()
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

    pub fn publish_tray_mirror_items(&mut self, items: &[TrayMirrorItem]) -> bool {
        let prev = self.tray_mirror_items();
        if prev == items {
            return false;
        }
        let val = serde_json::to_value(items).unwrap_or(Value::Array(Vec::new()));
        self.raw.insert("trayMirrorItems".into(), val);
        self.save();
        true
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

    pub fn tabs_key(&self) -> String {
        let order = self.tab_order();
        let enabled: Vec<(String, bool)> = order
            .iter()
            .map(|id| (id.clone(), self.is_tab_enabled(id)))
            .collect();
        serde_json::to_string(&(order, enabled)).unwrap_or_default()
    }
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self::new()
    }
}

pub fn translated_tab_label(def: &TabDef) -> String {
    tr(def.label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn hex_normalization_and_palette() {
        assert_eq!(normalize_hex("#abc"), Some("#aabbcc".to_string()));
        assert_eq!(normalize_hex(" 7AA2FF "), Some("#7aa2ff".to_string()));
        assert_eq!(normalize_hex("invalid"), None);
        let p = Palette::from_hex("#22d3ee");
        assert_eq!(p.accent_hex(), "#22d3ee");
    }

    #[test]
    fn config_preserves_unknown_keys_and_reconciles_tabs() {
        let td = tempdir().unwrap();
        let cfg_path = td.path().join("config.json");
        std::fs::write(
            &cfg_path,
            r##"{
              "accent": "#22d3ee",
              "tabOrder": ["weather", "stale_tab", "media"],
              "tabs": {"shelf": false},
              "customFutureKey": {"x": 42}
            }"##,
        )
        .unwrap();

        let mut store = ConfigStore::with_dir(td.path().to_path_buf());
        assert_eq!(store.accent(), "#22d3ee");
        let order = store.tab_order();
        assert_eq!(order[0], "weather");
        assert_eq!(order[1], "media");
        assert!(!order.contains(&"stale_tab".to_string()));
        assert_eq!(order.len(), TAB_DEFS.len());
        assert!(!store.is_tab_enabled("shelf"));
        assert!(store.is_tab_enabled("weather"));

        store.set_feature_enabled("hidePanel", true);
        let raw_after = std::fs::read_to_string(&cfg_path).unwrap();
        let parsed: Value = serde_json::from_str(&raw_after).unwrap();
        assert_eq!(parsed["customFutureKey"]["x"], 42);
        assert_eq!(parsed["features"]["hidePanel"], true);
    }

    #[test]
    fn publish_tray_mirror_items_deduplicates_identical_writes() {
        let td = tempdir().unwrap();
        let mut store = ConfigStore::with_dir(td.path().to_path_buf());
        let items = vec![TrayMirrorItem {
            id: "sa:foo".into(),
            label: "Foo".into(),
        }];
        assert!(store.publish_tray_mirror_items(&items));
        assert!(!store.publish_tray_mirror_items(&items));
    }

    #[test]
    fn resolves_native_and_accent_json_hex() {
        assert_eq!(native_accent_hex("purple"), Some("#9141ac"));
        assert_eq!(native_accent_hex("TEAL"), Some("#2190a4"));
        assert_eq!(native_accent_hex("unknown"), None);

        assert_eq!(
            parse_accent_json_hex(r##"{"mode":"multicolor","color":"#a8c7fa","light":"#0b57d0"}"##),
            Some("#a8c7fa".to_string())
        );
        assert_eq!(
            parse_accent_json_hex(r##"{"native":"orange"}"##),
            Some("#ed5b00".to_string())
        );
        assert_eq!(parse_accent_json_hex("not-json"), None);

        assert_eq!(
            resolve_accent_from_sources(
                Some(r##"{"native":"slate","color":"#b3c5ff","light":"#495d92","mode":"multicolor"}"##),
                Some("slate"),
            ),
            Some("#b3c5ff".to_string())
        );
        assert_eq!(
            resolve_accent_from_sources(
                Some(r##"{"native":"red","color":"#ffb3ae","light":"#904a47","mode":"multicolor"}"##),
                Some("slate"),
            ),
            Some("#6f8396".to_string())
        );
        assert_eq!(
            resolve_accent_from_sources(None, Some("teal")),
            Some("#2190a4".to_string())
        );
        assert_eq!(
            resolve_accent_from_sources(Some("not-json"), Some("green")),
            Some("#3a944a".to_string())
        );
        assert!(accent_state_dir_path()
            .is_some_and(|p| p.ends_with("ringo-appearance-apply")));
    }

    #[test]
    fn follow_system_accent_defaults_and_reset_preserves_tray_items() {
        let td = tempdir().unwrap();
        let store = ConfigStore::with_dir(td.path().to_path_buf());
        assert!(store.follow_system_accent());

        // Legacy file with custom accent and followSystemAccent=false must still sync with system accent.
        let legacy_dir = tempdir().unwrap();
        std::fs::write(
            legacy_dir.path().join("config.json"),
            r##"{"accent": "#f87171", "followSystemAccent": false, "trayMirrorItems": [{"id": "sni:foo", "label": "Foo"}]}"##,
        )
        .unwrap();
        let mut legacy = ConfigStore::with_dir(legacy_dir.path().to_path_buf());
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

        let blur = legacy.blur();
        assert!(!blur.enabled);
        assert_eq!(blur.preset, "liquid");
        assert_eq!(blur.collapsed_radius, 18);
        assert_eq!(blur.expanded_radius, 36);
    }
}
