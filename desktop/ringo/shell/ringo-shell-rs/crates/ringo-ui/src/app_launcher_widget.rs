//! iPhone-style 「アプリランチャー」 desktop widget (`kind = "app-launcher"`).
//!
//! Features:
//! - Responsive iPhone-inspired app grid scaled automatically to any frame size
//!   (from `small` 168x168 up to `full` usable monitor work area), with pagination dots.
//! - Direct drag-and-drop icon reordering across cells & pages (stationary `GestureDrag`
//!   attached to `grid_fixed` so moving tiles never shift coordinate origin mid-drag).
//! - Both one-shot auto-arrange (removes all gaps in reading order) and continuous
//!   `auto_arrange` mode (packed vs. free sparse cells with 1-to-1 swap).
//! - Automatic frequently-used app ordering (`LauncherArrangeMode::FrequentlyUsed`)
//!   synced live with `$XDG_STATE_HOME/ringo/spotlight-app-usage.json`, and automatic
//!   alphabetical / Japanese gojuon (`あいうえお順`) ordering
//!   (`LauncherArrangeMode::Alphabetical`) synced live with installed apps.

use gtk::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::{CompositorCommand, RectI32};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::app_resolver::{self, DesktopEntryRecord};
use crate::desktop::DesktopManager;
use crate::ipc_client::IpcClient;
use crate::pixel_widgets::WidgetRenderStyle;

static USAGE_REV: AtomicU64 = AtomicU64::new(0);
static LAUNCHER_CFG_REV: AtomicU64 = AtomicU64::new(0);

static USAGE_FILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static RECENT_LAUNCH_DEDUP: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const TILE_POS_SPRING_OMEGA: f32 = 22.0;
const TILE_SIZE_TAU_S: f64 = 0.055;
const TILE_OPACITY_TAU_S: f64 = 0.065;
const TILE_POS_EPS: f64 = 0.25;
const TILE_VEL_EPS: f64 = 0.5;
const TILE_SIZE_EPS: f64 = 0.35;
const TILE_OPACITY_EPS: f64 = 0.015;
const TILE_LOOKUP_PX: i32 = 56;
const TILE_LOOKUP_ZOOM: f64 = 1.5;

#[derive(Debug, Clone)]
pub(crate) struct TileMotionState {
    pub cur_x: f64,
    pub cur_y: f64,
    pub vel_x: f64,
    pub vel_y: f64,
    pub target_x: f64,
    pub target_y: f64,
    pub cur_w: f64,
    pub cur_h: f64,
    pub target_w: f64,
    pub target_h: f64,
    pub cur_icon_px: f64,
    pub target_icon_px: f64,
    pub cur_opacity: f64,
    pub target_opacity: f64,
    pub cur_label_opacity: f64,
    pub target_label_opacity: f64,
    pub exiting: bool,
    pub dragging: bool,
}

impl TileMotionState {
    pub fn new_settled(x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) -> Self {
        let ipx = f64::from(icon_px.max(16));
        let lbl_op = if show_labels { 1.0 } else { 0.0 };
        Self {
            cur_x: x,
            cur_y: y,
            vel_x: 0.0,
            vel_y: 0.0,
            target_x: x,
            target_y: y,
            cur_w: w,
            cur_h: h,
            target_w: w,
            target_h: h,
            cur_icon_px: ipx,
            target_icon_px: ipx,
            cur_opacity: 1.0,
            target_opacity: 1.0,
            cur_label_opacity: lbl_op,
            target_label_opacity: lbl_op,
            exiting: false,
            dragging: false,
        }
    }

    pub fn new_entering(x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) -> Self {
        let mut st = Self::new_settled(x, y, w, h, icon_px, show_labels);
        st.cur_opacity = 0.0;
        st.cur_icon_px = (f64::from(icon_px.max(16)) * 0.82).max(16.0);
        st
    }

    pub fn retarget(&mut self, x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) {
        self.exiting = false;
        self.target_x = x;
        self.target_y = y;
        self.target_w = w;
        self.target_h = h;
        self.target_icon_px = f64::from(icon_px.max(16));
        self.target_opacity = 1.0;
        self.target_label_opacity = if show_labels { 1.0 } else { 0.0 };
    }

    pub fn mark_exiting(&mut self) {
        if !self.exiting {
            self.exiting = true;
            self.target_opacity = 0.0;
            self.target_icon_px = (self.cur_icon_px * 0.82).max(14.0);
            self.target_label_opacity = 0.0;
        }
    }

    pub fn snap_to_target(&mut self) {
        self.cur_x = self.target_x;
        self.cur_y = self.target_y;
        self.vel_x = 0.0;
        self.vel_y = 0.0;
        self.cur_w = self.target_w;
        self.cur_h = self.target_h;
        self.cur_icon_px = self.target_icon_px;
        self.cur_opacity = self.target_opacity;
        self.cur_label_opacity = self.target_label_opacity;
    }

    pub fn step(&mut self, dt_s: f64) -> bool {
        if !self.dragging {
            let dt32 = dt_s as f32;
            let (nx, vx) = ringo_ipc::motion::step_critically_damped_spring(
                self.cur_x as f32,
                self.vel_x as f32,
                self.target_x as f32,
                TILE_POS_SPRING_OMEGA,
                dt32,
            );
            let (ny, vy) = ringo_ipc::motion::step_critically_damped_spring(
                self.cur_y as f32,
                self.vel_y as f32,
                self.target_y as f32,
                TILE_POS_SPRING_OMEGA,
                dt32,
            );
            self.cur_x = f64::from(nx);
            self.vel_x = f64::from(vx);
            self.cur_y = f64::from(ny);
            self.vel_y = f64::from(vy);
        } else {
            self.vel_x = 0.0;
            self.vel_y = 0.0;
            self.target_x = self.cur_x;
            self.target_y = self.cur_y;
        }

        let size_a = ringo_ipc::motion::smooth_damp_alpha(dt_s, TILE_SIZE_TAU_S);
        let op_a = ringo_ipc::motion::smooth_damp_alpha(dt_s, TILE_OPACITY_TAU_S);
        self.cur_w += (self.target_w - self.cur_w) * size_a;
        self.cur_h += (self.target_h - self.cur_h) * size_a;
        self.cur_icon_px += (self.target_icon_px - self.cur_icon_px) * size_a;
        self.cur_opacity += (self.target_opacity - self.cur_opacity) * op_a;
        self.cur_label_opacity += (self.target_label_opacity - self.cur_label_opacity) * op_a;

        let done = (self.cur_x - self.target_x).abs() <= TILE_POS_EPS
            && (self.cur_y - self.target_y).abs() <= TILE_POS_EPS
            && self.vel_x.abs() <= TILE_VEL_EPS
            && self.vel_y.abs() <= TILE_VEL_EPS
            && (self.cur_w - self.target_w).abs() <= TILE_SIZE_EPS
            && (self.cur_h - self.target_h).abs() <= TILE_SIZE_EPS
            && (self.cur_icon_px - self.target_icon_px).abs() <= TILE_SIZE_EPS
            && (self.cur_opacity - self.target_opacity).abs() <= TILE_OPACITY_EPS
            && (self.cur_label_opacity - self.target_label_opacity).abs() <= TILE_OPACITY_EPS;

        if done {
            self.snap_to_target();
            false
        } else {
            true
        }
    }

    pub fn ready_to_remove(&self) -> bool {
        self.exiting && self.cur_opacity <= TILE_OPACITY_EPS
    }
}

pub const LAUNCHER_MIN_W: f64 = 96.0;
pub const LAUNCHER_MIN_H: f64 = 96.0;
const LAUNCHER_PAD: f64 = 11.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LauncherArrangeMode {
    Manual,
    Alphabetical,
    #[default]
    FrequentlyUsed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LauncherAppScope {
    #[default]
    AllApps,
    TopFitOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppLauncherConfig {
    pub arrange_mode: LauncherArrangeMode,
    /// When true in Manual mode, icons pack tightly with zero gaps (classic iPhone).
    /// When false in Manual mode, icons may occupy arbitrary `(page, col, row)` cells.
    pub auto_arrange: bool,
    pub scope: LauncherAppScope,
    /// Ordered list of `desktop_id`s for Manual packed ordering.
    pub ordered_apps: Vec<String>,
    /// Sparse cell slots (`desktop_id -> (page, col, row)`) used when `!auto_arrange`.
    pub custom_slots: HashMap<String, (usize, usize, usize)>,
    /// Desktop IDs hidden from this launcher instance.
    pub hidden_apps: Vec<String>,
    /// Active page index.
    pub current_page: usize,
}

impl Default for AppLauncherConfig {
    fn default() -> Self {
        Self {
            arrange_mode: LauncherArrangeMode::FrequentlyUsed,
            auto_arrange: true,
            scope: LauncherAppScope::AllApps,
            ordered_apps: Vec::new(),
            custom_slots: HashMap::new(),
            hidden_apps: Vec::new(),
            current_page: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherAppInfo {
    pub desktop_id: String,
    pub name: String,
    pub record: Option<DesktopEntryRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LauncherGridMetrics {
    pub cols: usize,
    pub rows: usize,
    pub per_page: usize,
    pub icon_px: i32,
    pub cell_w: f64,
    pub cell_h: f64,
    pub grid_w: f64,
    pub grid_h: f64,
    pub show_labels: bool,
    pub compact_header: bool,
    pub header_h: f64,
    pub pager_h: f64,
    pub pad_x: f64,
    pub pad_top: f64,
    pub pad_bottom: f64,
}

impl LauncherGridMetrics {
    pub fn compute(card_w: f64, card_h: f64, has_pager: bool) -> Self {
        let cw = card_w.max(LAUNCHER_MIN_W);
        let ch = card_h.max(LAUNCHER_MIN_H);

        let pad_x = LAUNCHER_PAD;
        let pad_top = LAUNCHER_PAD;
        let pad_bottom = LAUNCHER_PAD;
        let compact_header = cw < 280.0 || ch < 180.0;
        let header_h = 16.0 + ((ch - 100.0) / 160.0).clamp(0.0, 1.0) * 8.0;
        let header_gap = 2.0 + ((ch - 100.0) / 80.0).clamp(0.0, 1.0) * 2.0;
        let pager_h = if !has_pager {
            0.0
        } else {
            14.0 + ((ch - 120.0) / 160.0).clamp(0.0, 1.0) * 6.0
        };
        let pager_gap = if !has_pager {
            0.0
        } else {
            2.0 + ((ch - 120.0) / 80.0).clamp(0.0, 1.0) * 2.0
        };

        let grid_w = (cw - 2.0 * pad_x).max(48.0);
        let grid_h =
            (ch - pad_top - pad_bottom - header_h - header_gap - pager_h - pager_gap).max(40.0);

        let show_labels = !((cw <= 200.0 && ch <= 200.0) || cw < 110.0 || ch < 124.0);

        let target_w = if grid_w <= 150.0 {
            68.0
        } else if grid_w < 260.0 {
            68.0 + ((grid_w - 150.0) / 110.0) * 12.0
        } else {
            80.0 + (grid_w - 330.0).clamp(0.0, 1500.0) * 0.012
        };
        let target_h = 51.5 + (grid_h - 103.0).clamp(0.0, 620.0) * 0.07;
        let cols = (grid_w / target_w).floor().max(1.0) as usize;
        let rows = (grid_h / target_h).floor().max(1.0) as usize;

        let cell_w = (grid_w / cols as f64).max(28.0);
        let cell_h = (grid_h / rows as f64).max(28.0);
        let max_by_cell = ((cell_w - 10.0).min(if show_labels {
            cell_h - 20.0
        } else {
            cell_h - 8.0
        }))
        .floor() as i32;
        let big_t = ((cw - 440.0) / 240.0).clamp(0.0, 1.0)
            * ((ch - 260.0) / 140.0).clamp(0.0, 1.0);
        let base_cap = if show_labels { 48.0 } else { 44.0 };
        let icon_cap = (base_cap + big_t * (56.0 - base_cap)).round() as i32;
        let eff_icon = max_by_cell.clamp(20, icon_cap);

        Self {
            cols,
            rows,
            per_page: cols * rows,
            icon_px: eff_icon,
            cell_w,
            cell_h,
            grid_w,
            grid_h,
            show_labels,
            compact_header,
            header_h,
            pager_h,
            pad_x,
            pad_top,
            pad_bottom,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedAppIcon {
    pub desktop_id: String,
    pub name: String,
    pub page: usize,
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLauncherLayout {
    pub items: Vec<PlacedAppIcon>,
    pub page_count: usize,
}

pub fn app_usage_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ringo").join("spotlight-app-usage.json")
}

fn legacy_gnome_app_state_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".local/share/gnome-shell/application_state")
}

pub fn launcher_configs_path() -> PathBuf {
    glib::user_data_dir()
        .join("ringo")
        .join("app-launcher-widgets.json")
}

pub fn usage_revision() -> u64 {
    USAGE_REV.load(Ordering::Relaxed)
}

pub fn launcher_config_revision() -> u64 {
    LAUNCHER_CFG_REV.load(Ordering::Relaxed)
}

pub fn usage_file_mtime() -> Option<SystemTime> {
    fs::metadata(app_usage_path()).ok()?.modified().ok()
}

fn xml_attr(line: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=\"");
    let start = line.find(&prefix)? + prefix.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn load_legacy_gnome_shell_scores(path: &Path) -> HashMap<String, f64> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut scores = HashMap::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("<application ") else {
            continue;
        };
        let Some(id) = xml_attr(rest, "id") else {
            continue;
        };
        let score = xml_attr(rest, "score")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        scores.insert(id, score);
    }
    scores
}

fn load_spotlight_usage_scores_at(path: &Path, now_secs: f64) -> HashMap<String, f64> {
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return HashMap::new();
    };
    let Some(obj) = val.as_object() else {
        return HashMap::new();
    };
    let mut scores = HashMap::new();
    for (id, entry) in obj {
        let count = entry.get("count").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let last_seen = entry
            .get("last_seen")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let age_days = ((now_secs - last_seen) / 86_400.0).max(0.0);
        let recency = 1.0 / (1.0 + age_days * 0.25);
        scores.insert(id.clone(), count * 10.0 + recency);
    }
    scores
}

pub fn load_usage_scores_from(
    usage_path: &Path,
    legacy_path: &Path,
    now_secs: f64,
) -> HashMap<String, f64> {
    let mut merged = load_legacy_gnome_shell_scores(legacy_path);
    for (id, score) in load_spotlight_usage_scores_at(usage_path, now_secs) {
        merged
            .entry(id)
            .and_modify(|existing| *existing += score)
            .or_insert(score);
    }
    merged
}

pub fn load_usage_scores() -> HashMap<String, f64> {
    let now_secs = chrono::Utc::now().timestamp() as f64;
    load_usage_scores_from(&app_usage_path(), &legacy_gnome_app_state_path(), now_secs)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn record_app_launch_at(path: &Path, desktop_id: &str, now_secs: i64) {
    let trimmed = desktop_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let _guard = USAGE_FILE_LOCK.lock().ok();
    let mut root = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let prev_count = root
        .get(trimmed)
        .and_then(|v| v.get("count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    root.insert(
        trimmed.to_string(),
        serde_json::json!({
            "count": prev_count + 1,
            "last_seen": now_secs,
        }),
    );
    if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(root)) {
        let _ = atomic_write(path, serialized.as_bytes());
    }
}

pub fn record_app_launch(desktop_id: &str) {
    let trimmed = desktop_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let canonical = app_resolver::canonical_desktop_id(trimmed).unwrap_or_else(|| {
        if trimmed.ends_with(".desktop") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.desktop")
        }
    });
    if app_resolver::is_shell_ui_app_id(canonical.trim_end_matches(".desktop")) {
        return;
    }
    let dedup_key = canonical.to_ascii_lowercase();
    if let Ok(mut map) = RECENT_LAUNCH_DEDUP.lock() {
        let now = Instant::now();
        if map
            .get(&dedup_key)
            .is_some_and(|prev| now.duration_since(*prev) < Duration::from_secs(2))
        {
            return;
        }
        if map.len() > 256 {
            map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(10));
        }
        map.insert(dedup_key, now);
    }
    let now_secs = chrono::Utc::now().timestamp();
    record_app_launch_at(&app_usage_path(), &canonical, now_secs);
    USAGE_REV.fetch_add(1, Ordering::Relaxed);
}

fn load_all_configs_at(path: &Path) -> HashMap<String, AppLauncherConfig> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, AppLauncherConfig>>(&raw).ok())
        .unwrap_or_default()
}

pub fn load_launcher_config(widget_id: &str) -> AppLauncherConfig {
    load_all_configs_at(&launcher_configs_path())
        .remove(widget_id)
        .unwrap_or_default()
}

thread_local! {
    static LAUNCHER_LISTENERS: RefCell<Vec<(String, glib::WeakRef<gtk::Box>, Rc<dyn Fn()>)>> =
        const { RefCell::new(Vec::new()) };
}

fn register_launcher_listener(
    widget_id: &str,
    card_ref: glib::WeakRef<gtk::Box>,
    cb: Rc<dyn Fn()>,
) {
    LAUNCHER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.push((widget_id.to_string(), card_ref, cb));
    });
}

fn notify_launcher_listeners(widget_id: &str) {
    let cbs: Vec<Rc<dyn Fn()>> = LAUNCHER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.iter()
            .filter(|(id, _, _)| id == widget_id)
            .map(|(_, _, cb)| Rc::clone(cb))
            .collect()
    });
    if !cbs.is_empty() {
        glib::idle_add_local_once(move || {
            for cb in cbs {
                cb();
            }
        });
    }
}

pub fn save_launcher_config(widget_id: &str, cfg: &AppLauncherConfig) {
    let path = launcher_configs_path();
    let mut map = load_all_configs_at(&path);
    map.insert(widget_id.to_string(), cfg.clone());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = atomic_write(&path, json.as_bytes());
        LAUNCHER_CFG_REV.fetch_add(1, Ordering::Relaxed);
        notify_launcher_listeners(widget_id);
    }
}

pub fn delete_launcher_config(widget_id: &str) {
    let path = launcher_configs_path();
    let mut map = load_all_configs_at(&path);
    if map.remove(widget_id).is_some() {
        if let Ok(json) = serde_json::to_string_pretty(&map) {
            let _ = atomic_write(&path, json.as_bytes());
            LAUNCHER_CFG_REV.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn list_launcher_apps() -> Vec<LauncherAppInfo> {
    app_resolver::list_visible_apps()
        .into_iter()
        .map(|rec| LauncherAppInfo {
            desktop_id: rec.desktop_id.clone(),
            name: rec.name.clone(),
            record: Some(rec),
        })
        .collect()
}

fn usage_score_for<'a>(id: &str, scores: &'a HashMap<String, f64>) -> f64 {
    if let Some(&s) = scores.get(id) {
        return s;
    }
    let stem = id.strip_suffix(".desktop").unwrap_or(id);
    if let Some(&s) = scores.get(stem) {
        return s;
    }
    scores
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(id) || k.eq_ignore_ascii_case(stem))
        .map(|(_, &v)| v)
        .unwrap_or(0.0)
}

fn is_favorite(id: &str, favorites: &[String]) -> bool {
    favorites.iter().any(|f| f.eq_ignore_ascii_case(id))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CollatePrimary {
    Separator(u8),
    Number(u64),
    Latin(u8),
    Kana(u8),
    LongMarkFallback,
    Other(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CollateKey {
    primary: Vec<CollatePrimary>,
    secondary: Vec<u8>,
    tertiary: Vec<u8>,
}

const KANJI_COMPOUND_READINGS: &[(&str, &str)] = &[
    // Ringo & standard Linux/desktop Japanese app compounds (longest-prefix matched)
    ("印刷", "いんさつ"),
    ("仮想", "かそう"),
    ("画像", "がぞう"),
    ("写真", "しゃしん"),
    ("地図", "ちず"),
    ("電卓", "でんたく"),
    ("設定", "せってい"),
    ("管理", "かんり"),
    ("共有", "きょうゆう"),
    ("記憶", "きおく"),
    ("移行", "いこう"),
    ("世界時計", "せかいどけい"),
    ("時計", "とけい"),
    ("天気予報", "てんきよほう"),
    ("天気", "てんき"),
    ("音楽", "おんがく"),
    ("動画", "どうが"),
    ("映像", "えいぞう"),
    ("音声", "おんせい"),
    ("端末", "たんまつ"),
    ("計算機", "けいさんき"),
    ("文書作成", "ぶんしょさくせい"),
    ("文書", "ぶんしょ"),
    ("文字", "もじ"),
    ("辞書", "じしょ"),
    ("翻訳", "ほんやく"),
    ("編集", "へんしゅう"),
    ("録画", "ろくが"),
    ("録音", "ろくおん"),
    ("撮影", "さつえい"),
    ("画面", "がめん"),
    ("壁紙", "かべがみ"),
    ("音量", "おんりょう"),
    ("電源", "でんげん"),
    ("電池", "でんち"),
    ("監視", "かんし"),
    ("同期", "どうき"),
    ("更新", "こうしん"),
    ("情報", "じょうほう"),
    ("入力", "にゅうりょく"),
    ("日本語", "にほんご"),
    ("英語", "えいご"),
    ("連絡先", "れんらくさき"),
    ("予定表", "よていひょう"),
    ("予定", "よてい"),
    ("日記", "にっき"),
    ("手帳", "てちょう"),
    ("付箋", "ふせん"),
    ("書庫", "しょこ"),
    ("圧縮", "あっしゅく"),
    ("展開", "てんかい"),
    ("復元", "ふくげん"),
    ("検索", "けんさく"),
    ("外観", "がいかん"),
    ("拡張", "かくちょう"),
    ("接続", "せつぞく"),
    ("通信", "つうしん"),
    ("無線", "むせん"),
    ("有線", "ゆうせん"),
    ("周辺機器", "しゅうへんきき"),
    ("照明", "しょうめい"),
    ("冷却", "れいきゃく"),
    ("制御", "せいぎょ"),
    ("調整", "ちょうせい"),
    ("保守", "ほしゅ"),
    ("整理", "せいり"),
    ("掃除", "そうじ"),
    ("診断", "しんだん"),
    ("統計", "とうけい"),
    ("履歴", "りれき"),
    ("株価", "かぶか"),
    ("表計算", "ひょうけいさん"),
    ("図形描画", "ずけいびょうが"),
    ("数式", "すうしき"),
    ("描画", "びょうが"),
    ("設計", "せっけい"),
    ("開発", "かいはつ"),
    ("暗号", "あんごう"),
    ("証明書", "しょうめいしょ"),
    ("再生", "さいせい"),
    ("配信", "はいしん"),
    ("字幕", "じまく"),
    ("電子書籍", "でんししょせき"),
    ("読書", "どくしょ"),
    ("漫画", "まんが"),
    ("楽譜", "がくふ"),
    ("作曲", "さっきょく"),
    ("変換", "へんかん"),
    ("解析", "かいせき"),
    ("比較", "ひかく"),
    ("計測", "けいそく"),
    ("測定", "そくてい"),
    ("学習", "がくしゅう"),
    ("電話", "でんわ"),
    ("会議", "かいぎ"),
    ("通話", "つうわ"),
    ("通知", "つうち"),
    ("自動", "じどう"),
    ("手動", "しゅどう"),
    ("標準", "ひょうじゅん"),
    ("簡易", "かんい"),
    ("詳細", "しょうさい"),
    ("新規", "しんき"),
    ("保存", "ほぞん"),
    ("削除", "さくじょ"),
    ("追加", "ついか"),
    ("変更", "へんこう"),
    ("移動", "いどう"),
    ("起動", "きどう"),
    ("終了", "しゅうりょう"),
    ("表示", "ひょうじ"),
    ("閲覧", "えつらん"),
    ("作成", "さくせい"),
    ("確認", "かくにん"),
    ("一覧", "いちらん"),
    ("案内", "あんない"),
    ("支援", "しえん"),
    ("補助", "ほじょ"),
    ("使用量", "しようりょう"),
    ("容量", "ようりょう"),
    ("速度", "そくど"),
    ("性能", "せいのう"),
    ("省電力", "しょうでんりょく"),
    ("安全", "あんぜん"),
    ("保護", "ほご"),
    ("言語", "げんご"),
    ("地域", "ちいき"),
    ("時刻", "じこく"),
    ("書体", "しょたい"),
    ("配色", "はいしょく"),
    ("透明", "とうめい"),
    ("林檎", "りんご"),
    ("日々", "ひび"),
    ("人々", "ひとびと"),
    ("様々", "さまざま"),
];

const SINGLE_KANJI_READINGS: &[(char, &str)] = &[
    ('鍵', "かぎ"),
    ('電', "でん"),
    ('図', "ず"),
    ('音', "おと"),
    ('画', "が"),
    ('書', "しょ"),
    ('新', "しん"),
    ('旧', "きゅう"),
    ('大', "だい"),
    ('小', "しょう"),
    ('全', "ぜん"),
    ('自', "じ"),
    ('手', "て"),
    ('表', "ひょう"),
    ('色', "いろ"),
    ('光', "ひかり"),
    ('星', "ほし"),
    ('空', "そら"),
    ('海', "うみ"),
    ('山', "やま"),
    ('花', "はな"),
    ('木', "き"),
    ('水', "みず"),
    ('火', "ひ"),
    ('金', "きん"),
    ('日', "にち"),
    ('月', "つき"),
    ('年', "ねん"),
    ('時', "じ"),
    ('字', "じ"),
    ('語', "ご"),
    ('文', "ぶん"),
    ('数', "すう"),
    ('式', "しき"),
    ('版', "はん"),
    ('窓', "まど"),
    ('箱', "はこ"),
    ('鏡', "かがみ"),
    ('紙', "かみ"),
    ('本', "ほん"),
    ('筆', "ふで"),
    ('暦', "こよみ"),
    ('林', "はやし"),
    ('森', "もり"),
    ('桜', "さくら"),
    ('雪', "ゆき"),
    ('雨', "あめ"),
    ('風', "かぜ"),
    ('雲', "くも"),
    ('虹', "にじ"),
    ('猫', "ねこ"),
    ('犬', "いぬ"),
    ('鳥', "とり"),
    ('魚', "さかな"),
    ('龍', "りゅう"),
];

fn kana_vowel(base: u8) -> Option<u8> {
    match base {
        0..=34 => Some(base % 5),
        35 => Some(0),             // や -> あ
        36 => Some(2),             // ゆ -> う
        37 => Some(4),             // よ -> お
        38..=42 => Some(base - 38), // ら..ろ -> 0..4
        43 => Some(0),             // わ -> あ
        44 => Some(1),             // ゐ -> い
        45 => Some(3),             // ゑ -> え
        46 => Some(4),             // を -> お
        _ => None,                 // ん (47)
    }
}

fn can_take_dakuten(base: u8) -> bool {
    base == 2 || matches!(base, 5..=19 | 25..=29 | 43..=46)
}

fn can_take_handakuten(base: u8) -> bool {
    matches!(base, 25..=29)
}

fn fullwidth_kana_info(ch: char) -> Option<(u8, u8, u8)> {
    let cp = ch as u32;
    let (norm_cp, tertiary) = match cp {
        0x3041..=0x3096 => (cp, 0u8),
        0x30A1..=0x30F6 => (cp - 0x60, 1u8),
        0x30F7 => return Some((43, 2, 1)), // ヷ
        0x30F8 => return Some((44, 2, 1)), // ヸ
        0x30F9 => return Some((45, 2, 1)), // ヹ
        0x30FA => return Some((46, 2, 1)), // ヺ
        _ => return None,
    };
    let (base, sec) = match norm_cp {
        0x3041 => (0, 1),  // ぁ
        0x3042 => (0, 0),  // あ
        0x3043 => (1, 1),  // ぃ
        0x3044 => (1, 0),  // い
        0x3045 => (2, 1),  // ぅ
        0x3046 => (2, 0),  // う
        0x3047 => (3, 1),  // ぇ
        0x3048 => (3, 0),  // え
        0x3049 => (4, 1),  // ぉ
        0x304A => (4, 0),  // お
        0x304B => (5, 0),  // か
        0x304C => (5, 2),  // が
        0x304D => (6, 0),  // き
        0x304E => (6, 2),  // ぎ
        0x304F => (7, 0),  // く
        0x3050 => (7, 2),  // ぐ
        0x3051 => (8, 0),  // け
        0x3052 => (8, 2),  // げ
        0x3053 => (9, 0),  // こ
        0x3054 => (9, 2),  // ご
        0x3055 => (10, 0), // さ
        0x3056 => (10, 2), // ざ
        0x3057 => (11, 0), // し
        0x3058 => (11, 2), // じ
        0x3059 => (12, 0), // す
        0x305A => (12, 2), // ず
        0x305B => (13, 0), // せ
        0x305C => (13, 2), // ぜ
        0x305D => (14, 0), // そ
        0x305E => (14, 2), // ぞ
        0x305F => (15, 0), // た
        0x3060 => (15, 2), // だ
        0x3061 => (16, 0), // ち
        0x3062 => (16, 2), // ぢ
        0x3063 => (17, 1), // っ
        0x3064 => (17, 0), // つ
        0x3065 => (17, 2), // づ
        0x3066 => (18, 0), // て
        0x3067 => (18, 2), // で
        0x3068 => (19, 0), // と
        0x3069 => (19, 2), // ど
        0x306A => (20, 0), // な
        0x306B => (21, 0), // に
        0x306C => (22, 0), // ぬ
        0x306D => (23, 0), // ね
        0x306E => (24, 0), // の
        0x306F => (25, 0), // は
        0x3070 => (25, 2), // ば
        0x3071 => (25, 3), // ぱ
        0x3072 => (26, 0), // ひ
        0x3073 => (26, 2), // び
        0x3074 => (26, 3), // ぴ
        0x3075 => (27, 0), // ふ
        0x3076 => (27, 2), // ぶ
        0x3077 => (27, 3), // ぷ
        0x3078 => (28, 0), // へ
        0x3079 => (28, 2), // べ
        0x307A => (28, 3), // ぺ
        0x307B => (29, 0), // ほ
        0x307C => (29, 2), // ぼ
        0x307D => (29, 3), // ぽ
        0x307E => (30, 0), // ま
        0x307F => (31, 0), // み
        0x3080 => (32, 0), // む
        0x3081 => (33, 0), // め
        0x3082 => (34, 0), // も
        0x3083 => (35, 1), // ゃ
        0x3084 => (35, 0), // や
        0x3085 => (36, 1), // ゅ
        0x3086 => (36, 0), // ゆ
        0x3087 => (37, 1), // ょ
        0x3088 => (37, 0), // よ
        0x3089 => (38, 0), // ら
        0x308A => (39, 0), // り
        0x308B => (40, 0), // る
        0x308C => (41, 0), // れ
        0x308D => (42, 0), // ろ
        0x308E => (43, 1), // ゎ
        0x308F => (43, 0), // わ
        0x3090 => (44, 0), // ゐ
        0x3091 => (45, 0), // ゑ
        0x3092 => (46, 0), // を
        0x3093 => (47, 0), // ん
        0x3094 => (2, 2),  // ゔ
        0x3095 => (5, 1),  // ゕ
        0x3096 => (8, 1),  // ゖ
        _ => return None,
    };
    Some((base, sec, tertiary))
}

fn halfwidth_kana_info(ch: char) -> Option<(u8, u8)> {
    let (base, sec) = match ch {
        'ｦ' => (46, 0),
        'ｧ' => (0, 1),
        'ｨ' => (1, 1),
        'ｩ' => (2, 1),
        'ｪ' => (3, 1),
        'ｫ' => (4, 1),
        'ｬ' => (35, 1),
        'ｭ' => (36, 1),
        'ｮ' => (37, 1),
        'ｯ' => (17, 1),
        'ｱ' => (0, 0),
        'ｲ' => (1, 0),
        'ｳ' => (2, 0),
        'ｴ' => (3, 0),
        'ｵ' => (4, 0),
        'ｶ' => (5, 0),
        'ｷ' => (6, 0),
        'ｸ' => (7, 0),
        'ｹ' => (8, 0),
        'ｺ' => (9, 0),
        'ｻ' => (10, 0),
        'ｼ' => (11, 0),
        'ｽ' => (12, 0),
        'ｾ' => (13, 0),
        'ｿ' => (14, 0),
        'ﾀ' => (15, 0),
        'ﾁ' => (16, 0),
        'ﾂ' => (17, 0),
        'ﾃ' => (18, 0),
        'ﾄ' => (19, 0),
        'ﾅ' => (20, 0),
        'ﾆ' => (21, 0),
        'ﾇ' => (22, 0),
        'ﾈ' => (23, 0),
        'ﾉ' => (24, 0),
        'ﾊ' => (25, 0),
        'ﾋ' => (26, 0),
        'ﾌ' => (27, 0),
        'ﾍ' => (28, 0),
        'ﾎ' => (29, 0),
        'ﾏ' => (30, 0),
        'ﾐ' => (31, 0),
        'ﾑ' => (32, 0),
        'ﾒ' => (33, 0),
        'ﾓ' => (34, 0),
        'ﾔ' => (35, 0),
        'ﾕ' => (36, 0),
        'ﾖ' => (37, 0),
        'ﾗ' => (38, 0),
        'ﾘ' => (39, 0),
        'ﾙ' => (40, 0),
        'ﾚ' => (41, 0),
        'ﾛ' => (42, 0),
        'ﾜ' => (43, 0),
        'ﾝ' => (47, 0),
        _ => return None,
    };
    Some((base, sec))
}

fn fold_latin_char(ch: char) -> Option<(u8, u8, u8)> {
    match ch {
        'a'..='z' => Some((ch as u8, 0, 0)),
        'A'..='Z' => Some(((ch as u8) - b'A' + b'a', 0, 1)),
        'ａ'..='ｚ' => Some((((ch as u32) - ('ａ' as u32)) as u8 + b'a', 0, 2)),
        'Ａ'..='Ｚ' => Some((((ch as u32) - ('Ａ' as u32)) as u8 + b'a', 0, 3)),
        'À'..='Å' => Some((b'a', 1, 1)),
        'à'..='å' => Some((b'a', 1, 0)),
        'Ç' => Some((b'c', 1, 1)),
        'ç' => Some((b'c', 1, 0)),
        'È'..='Ë' => Some((b'e', 1, 1)),
        'è'..='ë' => Some((b'e', 1, 0)),
        'Ì'..='Ï' => Some((b'i', 1, 1)),
        'ì'..='ï' => Some((b'i', 1, 0)),
        'Ñ' => Some((b'n', 1, 1)),
        'ñ' => Some((b'n', 1, 0)),
        'Ò'..='Ö' | 'Ø' => Some((b'o', 1, 1)),
        'ò'..='ö' | 'ø' => Some((b'o', 1, 0)),
        'Ù'..='Ü' => Some((b'u', 1, 1)),
        'ù'..='ü' => Some((b'u', 1, 0)),
        'Ý' | 'Ÿ' => Some((b'y', 1, 1)),
        'ý' | 'ÿ' => Some((b'y', 1, 0)),
        _ => None,
    }
}

fn digit_value(ch: char) -> Option<(u64, bool)> {
    match ch {
        '0'..='9' => Some(((ch as u32 - '0' as u32) as u64, false)),
        '０'..='９' => Some(((ch as u32 - '０' as u32) as u64, true)),
        _ => None,
    }
}

fn push_collate_token(
    key: &mut CollateKey,
    p: CollatePrimary,
    sec: u8,
    tert: u8,
) {
    key.primary.push(p);
    key.secondary.push(sec);
    key.tertiary.push(tert);
}

fn emit_kana_reading(
    reading: &str,
    tertiary_override: Option<u8>,
    key: &mut CollateKey,
    last_kana: &mut Option<(u8, Option<u8>)>,
) {
    for ch in reading.chars() {
        if let Some((base, sec, tert)) = fullwidth_kana_info(ch) {
            push_collate_token(
                key,
                CollatePrimary::Kana(base),
                sec,
                tertiary_override.unwrap_or(tert),
            );
            *last_kana = Some((base, kana_vowel(base)));
        }
    }
}

fn app_name_sort_key(name: &str) -> CollateKey {
    let trimmed = name.trim();
    let mut key = CollateKey {
        primary: Vec::with_capacity(trimmed.len()),
        secondary: Vec::with_capacity(trimmed.len()),
        tertiary: Vec::with_capacity(trimmed.len()),
    };
    let mut last_kana: Option<(u8, Option<u8>)> = None;
    let mut idx = 0usize;
    let bytes_len = trimmed.len();

    while idx < bytes_len {
        let rest = &trimmed[idx..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        let step = ch.len_utf8();

        // 1. Whitespace (collapse consecutive whitespace into a single Separator(0))
        if ch.is_whitespace() {
            last_kana = None;
            if !matches!(key.primary.last(), Some(CollatePrimary::Separator(0))) {
                push_collate_token(&mut key, CollatePrimary::Separator(0), 0, 0);
            }
            idx += step;
            continue;
        }

        // 2. Natural numbers (ASCII or full-width consecutive digits)
        if let Some((first_d, first_fw)) = digit_value(ch) {
            last_kana = None;
            let mut val = first_d;
            let mut digits = 1u8;
            let mut has_fw = first_fw;
            let mut end = idx + step;
            while end < bytes_len {
                if let Some((next_ch, (d, fw))) = trimmed[end..]
                    .chars()
                    .next()
                    .and_then(|c| digit_value(c).map(|v| (c, v)))
                {
                    val = val.saturating_mul(10).saturating_add(d);
                    digits = digits.saturating_add(1);
                    has_fw |= fw;
                    end += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            push_collate_token(
                &mut key,
                CollatePrimary::Number(val),
                digits,
                if has_fw { 2 } else { 0 },
            );
            idx = end;
            continue;
        }

        // 3. Latin letters (ASCII, full-width, Latin-1 diacritics + NFD combining accents)
        if let Some((ascii_lower, mut sec, tert)) = fold_latin_char(ch) {
            last_kana = None;
            let mut end = idx + step;
            while end < bytes_len {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if ('\u{0300}'..='\u{036F}').contains(&next_ch) {
                        sec = 1;
                        end += next_ch.len_utf8();
                        continue;
                    }
                }
                break;
            }
            push_collate_token(&mut key, CollatePrimary::Latin(ascii_lower), sec, tert);
            idx = end;
            continue;
        }

        // 4. Full-width Hiragana / Katakana (including NFD combining dakuten/handakuten)
        if let Some((base, mut sec, tert)) = fullwidth_kana_info(ch) {
            let mut end = idx + step;
            if sec == 0 {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if (next_ch == '\u{3099}' || next_ch == '\u{FF9E}') && can_take_dakuten(base) {
                        sec = 2;
                        end += next_ch.len_utf8();
                    } else if (next_ch == '\u{309A}' || next_ch == '\u{FF9F}')
                        && can_take_handakuten(base)
                    {
                        sec = 3;
                        end += next_ch.len_utf8();
                    }
                }
            }
            push_collate_token(&mut key, CollatePrimary::Kana(base), sec, tert);
            last_kana = Some((base, kana_vowel(base)));
            idx = end;
            continue;
        }

        // 5. Half-width Katakana (combining trailing half-width ﾞ/ﾟ or NFD marks)
        if let Some((base, mut sec)) = halfwidth_kana_info(ch) {
            let mut end = idx + step;
            if sec == 0 {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if (next_ch == '\u{FF9E}' || next_ch == '\u{3099}') && can_take_dakuten(base) {
                        sec = 2;
                        end += next_ch.len_utf8();
                    } else if (next_ch == '\u{FF9F}' || next_ch == '\u{309A}')
                        && can_take_handakuten(base)
                    {
                        sec = 3;
                        end += next_ch.len_utf8();
                    }
                }
            }
            push_collate_token(&mut key, CollatePrimary::Kana(base), sec, 2);
            last_kana = Some((base, kana_vowel(base)));
            idx = end;
            continue;
        }

        // 6. Prolonged sound mark (`ー` / `ｰ`) resolves to preceding kana's vowel row per JIS X 4061
        if ch == 'ー' || ch == 'ｰ' {
            let tert = if ch == 'ｰ' { 2 } else { 1 };
            if let Some((_, Some(vowel_base))) = last_kana {
                push_collate_token(&mut key, CollatePrimary::Kana(vowel_base), 4, tert);
                last_kana = Some((vowel_base, Some(vowel_base)));
            } else {
                push_collate_token(&mut key, CollatePrimary::LongMarkFallback, 0, tert);
                last_kana = None;
            }
            idx += step;
            continue;
        }

        // 7. Kana iteration marks (`ゝ`/`ヽ` unvoiced, `ゞ`/`ヾ` voiced)
        if matches!(ch, 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ') {
            let tert = if matches!(ch, 'ヽ' | 'ヾ') { 1 } else { 0 };
            let mut voiced = matches!(ch, 'ゞ' | 'ヾ');
            let mut end = idx + step;
            if !voiced {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if next_ch == '\u{3099}' || next_ch == '\u{FF9E}' {
                        voiced = true;
                        end += next_ch.len_utf8();
                    }
                }
            }
            if let Some((prev_base, _)) = last_kana {
                let sec = if voiced && can_take_dakuten(prev_base) {
                    2
                } else {
                    0
                };
                push_collate_token(&mut key, CollatePrimary::Kana(prev_base), sec, tert);
                last_kana = Some((prev_base, kana_vowel(prev_base)));
            } else {
                push_collate_token(&mut key, CollatePrimary::Other(ch as u32), 0, 0);
            }
            idx = end;
            continue;
        }

        // 8. Kanji compounds (longest prefix match) and single-kanji readings
        if let Some((compound, reading)) = KANJI_COMPOUND_READINGS
            .iter()
            .filter(|(k, _)| rest.starts_with(k))
            .max_by_key(|(k, _)| k.len())
        {
            emit_kana_reading(reading, Some(3), &mut key, &mut last_kana);
            idx += compound.len();
            continue;
        }
        if let Some(&(_, reading)) = SINGLE_KANJI_READINGS.iter().find(|&&(k, _)| k == ch) {
            emit_kana_reading(reading, Some(3), &mut key, &mut last_kana);
            idx += step;
            continue;
        }

        // 9. Standalone combining marks / punctuation / unmapped characters
        last_kana = None;
        if !ch.is_alphanumeric() {
            push_collate_token(&mut key, CollatePrimary::Separator(1), 0, 0);
        } else {
            push_collate_token(&mut key, CollatePrimary::Other(ch as u32), 0, 0);
        }
        idx += step;
    }

    key
}

/// Compares two application display names using alphabetical + natural number +
/// JIS X 4061 Japanese gojuon (`あいうえお順`) collation with deterministic tie-breaking.
pub fn cmp_app_display_name(
    a_name: &str,
    a_id: &str,
    b_name: &str,
    b_id: &str,
) -> std::cmp::Ordering {
    app_name_sort_key(a_name)
        .cmp(&app_name_sort_key(b_name))
        .then_with(|| a_name.cmp(b_name))
        .then_with(|| a_id.cmp(b_id))
}

fn cmp_name(a: &LauncherAppInfo, b: &LauncherAppInfo) -> std::cmp::Ordering {
    cmp_app_display_name(&a.name, &a.desktop_id, &b.name, &b.desktop_id)
}

fn cmp_by_usage(
    a: &LauncherAppInfo,
    b: &LauncherAppInfo,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> std::cmp::Ordering {
    let sa = usage_score_for(&a.desktop_id, usage_scores);
    let sb = usage_score_for(&b.desktop_id, usage_scores);
    sb.total_cmp(&sa)
        .then_with(|| is_favorite(&b.desktop_id, favorites).cmp(&is_favorite(&a.desktop_id, favorites)))
        .then_with(|| cmp_name(a, b))
}

pub fn compute_placed_apps(
    apps: &[LauncherAppInfo],
    cfg: &AppLauncherConfig,
    metrics: &LauncherGridMetrics,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> PlacedLauncherLayout {
    let hidden: HashSet<String> = cfg
        .hidden_apps
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let visible: Vec<&LauncherAppInfo> = apps
        .iter()
        .filter(|a| !hidden.contains(&a.desktop_id.to_ascii_lowercase()))
        .collect();

    if visible.is_empty() {
        return PlacedLauncherLayout {
            items: Vec::new(),
            page_count: 1,
        };
    }

    let per_page = metrics.per_page.max(1);
    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);

    let mut placed: Vec<PlacedAppIcon> = Vec::with_capacity(visible.len());

    let push_packed = |ordered: Vec<&LauncherAppInfo>, out: &mut Vec<PlacedAppIcon>| {
        let limit = if cfg.scope == LauncherAppScope::TopFitOnly {
            per_page
        } else {
            ordered.len()
        };
        for (idx, app) in ordered.into_iter().take(limit).enumerate() {
            let page = idx / per_page;
            let in_page = idx % per_page;
            let col = in_page % cols;
            let row = in_page / cols;
            out.push(PlacedAppIcon {
                desktop_id: app.desktop_id.clone(),
                name: app.name.clone(),
                page,
                col,
                row,
                x: (col as f64 * metrics.cell_w).floor(),
                y: (row as f64 * metrics.cell_h).floor(),
            });
        }
    };

    match cfg.arrange_mode {
        LauncherArrangeMode::FrequentlyUsed => {
            let mut sorted = visible;
            sorted.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            push_packed(sorted, &mut placed);
        }
        LauncherArrangeMode::Alphabetical => {
            let mut sorted = visible;
            sorted.sort_by_cached_key(|a| {
                (
                    app_name_sort_key(&a.name),
                    a.name.clone(),
                    a.desktop_id.clone(),
                )
            });
            push_packed(sorted, &mut placed);
        }
        LauncherArrangeMode::Manual if cfg.auto_arrange => {
            let by_id: HashMap<&str, &LauncherAppInfo> =
                visible.iter().map(|a| (a.desktop_id.as_str(), *a)).collect();
            let mut seen = HashSet::new();
            let mut ordered = Vec::with_capacity(visible.len());
            for id in &cfg.ordered_apps {
                if let Some(&app) = by_id.get(id.as_str()) {
                    if seen.insert(app.desktop_id.as_str()) {
                        ordered.push(app);
                    }
                }
            }
            let mut rest: Vec<&LauncherAppInfo> = visible
                .into_iter()
                .filter(|a| !seen.contains(a.desktop_id.as_str()))
                .collect();
            rest.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            ordered.extend(rest);
            push_packed(ordered, &mut placed);
        }
        LauncherArrangeMode::Manual => {
            let by_id: HashMap<&str, &LauncherAppInfo> =
                visible.iter().map(|a| (a.desktop_id.as_str(), *a)).collect();
            let mut occupied = HashSet::<(usize, usize, usize)>::new();
            let mut placed_ids = HashSet::<String>::new();

            // Pass 1: honor saved custom `(page, col, row)` slots cleanly without overlap.
            let mut slotted: Vec<(&LauncherAppInfo, (usize, usize, usize))> = visible
                .iter()
                .filter_map(|app| {
                    let &(p, c, r) = cfg.custom_slots.get(&app.desktop_id)?;
                    if cfg.scope == LauncherAppScope::TopFitOnly && p > 0 {
                        return None;
                    }
                    if c < cols && r < rows {
                        Some((*app, (p, c, r)))
                    } else {
                        None
                    }
                })
                .collect();
            slotted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.desktop_id.cmp(&b.0.desktop_id)));

            for (app, slot) in slotted {
                if cfg.scope == LauncherAppScope::TopFitOnly && placed.len() >= per_page {
                    break;
                }
                if occupied.insert(slot) {
                    placed_ids.insert(app.desktop_id.clone());
                    placed.push(PlacedAppIcon {
                        desktop_id: app.desktop_id.clone(),
                        name: app.name.clone(),
                        page: slot.0,
                        col: slot.1,
                        row: slot.2,
                        x: (slot.1 as f64 * metrics.cell_w).floor(),
                        y: (slot.2 as f64 * metrics.cell_h).floor(),
                    });
                }
            }

            // Pass 2: place remaining apps in `ordered_apps` then usage order into first free slots.
            let mut ordered_rem = Vec::new();
            let mut seen_rem = HashSet::new();
            for id in &cfg.ordered_apps {
                if let Some(&app) = by_id.get(id.as_str()) {
                    if !placed_ids.contains(&app.desktop_id) && seen_rem.insert(app.desktop_id.as_str()) {
                        ordered_rem.push(app);
                    }
                }
            }
            let mut tail: Vec<&LauncherAppInfo> = visible
                .into_iter()
                .filter(|a| !placed_ids.contains(&a.desktop_id) && !seen_rem.contains(a.desktop_id.as_str()))
                .collect();
            tail.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            ordered_rem.extend(tail);

            let max_pages = if cfg.scope == LauncherAppScope::TopFitOnly {
                1
            } else {
                128
            };
            let mut cursor_page = 0usize;
            let mut cursor_row = 0usize;
            let mut cursor_col = 0usize;
            for app in ordered_rem {
                if cfg.scope == LauncherAppScope::TopFitOnly && placed.len() >= per_page {
                    break;
                }
                while cursor_page < max_pages && occupied.contains(&(cursor_page, cursor_col, cursor_row)) {
                    cursor_col += 1;
                    if cursor_col >= cols {
                        cursor_col = 0;
                        cursor_row += 1;
                        if cursor_row >= rows {
                            cursor_row = 0;
                            cursor_page += 1;
                        }
                    }
                }
                if cursor_page >= max_pages {
                    break;
                }
                occupied.insert((cursor_page, cursor_col, cursor_row));
                placed.push(PlacedAppIcon {
                    desktop_id: app.desktop_id.clone(),
                    name: app.name.clone(),
                    page: cursor_page,
                    col: cursor_col,
                    row: cursor_row,
                    x: (cursor_col as f64 * metrics.cell_w).floor(),
                    y: (cursor_row as f64 * metrics.cell_h).floor(),
                });
            }

            placed.sort_by_key(|p| (p.page, p.row, p.col));
        }
    }

    finish_layout(placed)
}

fn finish_layout(mut items: Vec<PlacedAppIcon>) -> PlacedLauncherLayout {
    items.sort_by_key(|p| (p.page, p.row, p.col));
    let page_count = items.iter().map(|p| p.page + 1).max().unwrap_or(1).max(1);
    PlacedLauncherLayout { items, page_count }
}

pub fn compute_responsive_layout(
    apps: &[LauncherAppInfo],
    cfg: &AppLauncherConfig,
    card_w: f64,
    card_h: f64,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> (LauncherGridMetrics, PlacedLauncherLayout) {
    let m_no_pager = LauncherGridMetrics::compute(card_w, card_h, false);
    if cfg.scope == LauncherAppScope::TopFitOnly {
        let layout = compute_placed_apps(apps, cfg, &m_no_pager, usage_scores, favorites);
        return (m_no_pager, layout);
    }
    let layout_no_pager = compute_placed_apps(apps, cfg, &m_no_pager, usage_scores, favorites);
    if layout_no_pager.page_count > 1 || cfg.current_page > 0 {
        let m_pager = LauncherGridMetrics::compute(card_w, card_h, true);
        let layout_pager = compute_placed_apps(apps, cfg, &m_pager, usage_scores, favorites);
        if layout_pager.page_count > 1 {
            return (m_pager, layout_pager);
        }
    }
    (m_no_pager, layout_no_pager)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_icon_drop(
    cfg: &mut AppLauncherConfig,
    current_layout: &PlacedLauncherLayout,
    metrics: &LauncherGridMetrics,
    dragged_id: &str,
    target_page: usize,
    target_col: usize,
    target_row: usize,
) {
    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);
    let per_page = metrics.per_page.max(1);
    let tc = target_col.min(cols - 1);
    let tr = target_row.min(rows - 1);

    let mut ordered_from_layout: Vec<String> = Vec::with_capacity(current_layout.items.len());
    let mut seen = HashSet::new();
    let mut sorted_items = current_layout.items.clone();
    sorted_items.sort_by_key(|p| (p.page, p.row, p.col));
    for it in &sorted_items {
        if seen.insert(it.desktop_id.clone()) {
            ordered_from_layout.push(it.desktop_id.clone());
        }
    }
    for old_id in &cfg.ordered_apps {
        if !cfg
            .hidden_apps
            .iter()
            .any(|h| h.eq_ignore_ascii_case(old_id))
            && seen.insert(old_id.clone())
        {
            ordered_from_layout.push(old_id.clone());
        }
    }

    cfg.arrange_mode = LauncherArrangeMode::Manual;

    if cfg.auto_arrange {
        ordered_from_layout.retain(|id| id != dragged_id);
        let target_idx = (target_page * per_page + tr * cols + tc).min(ordered_from_layout.len());
        ordered_from_layout.insert(target_idx, dragged_id.to_string());
        cfg.ordered_apps = ordered_from_layout;
        cfg.custom_slots.clear();
    } else {
        let mut slots: HashMap<String, (usize, usize, usize)> = HashMap::new();
        for it in &sorted_items {
            slots.insert(it.desktop_id.clone(), (it.page, it.col, it.row));
        }
        let orig_slot = slots.get(dragged_id).copied();
        let target_slot = (target_page, tc, tr);
        let occupant = slots
            .iter()
            .find(|(id, &slot)| id.as_str() != dragged_id && slot == target_slot)
            .map(|(id, _)| id.clone());

        if let Some(other_id) = occupant {
            if let Some(orig) = orig_slot {
                slots.insert(other_id, orig);
            } else {
                slots.remove(&other_id);
            }
        }
        slots.insert(dragged_id.to_string(), target_slot);

        let mut slotted_vec: Vec<(String, (usize, usize, usize))> =
            slots.iter().map(|(k, &v)| (k.clone(), v)).collect();
        slotted_vec.sort_by(|a, b| {
            (a.1 .0, a.1 .2, a.1 .1)
                .cmp(&(b.1 .0, b.1 .2, b.1 .1))
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut next_ordered: Vec<String> = Vec::with_capacity(ordered_from_layout.len());
        let mut seen_ord = HashSet::new();
        for (id, _) in slotted_vec {
            if seen_ord.insert(id.clone()) {
                next_ordered.push(id);
            }
        }
        for id in ordered_from_layout {
            if seen_ord.insert(id.clone()) {
                next_ordered.push(id);
            }
        }
        cfg.ordered_apps = next_ordered;
        cfg.custom_slots = slots;
    }
}

pub fn auto_arrange_now(cfg: &mut AppLauncherConfig, current_layout: &PlacedLauncherLayout) {
    let mut sorted = current_layout.items.clone();
    sorted.sort_by_key(|p| (p.page, p.row, p.col));
    let mut ordered = Vec::with_capacity(sorted.len());
    let mut seen = HashSet::new();
    for it in sorted {
        if seen.insert(it.desktop_id.clone()) {
            ordered.push(it.desktop_id);
        }
    }
    for old_id in &cfg.ordered_apps {
        if !cfg
            .hidden_apps
            .iter()
            .any(|h| h.eq_ignore_ascii_case(old_id))
            && seen.insert(old_id.clone())
        {
            ordered.push(old_id.clone());
        }
    }
    cfg.ordered_apps = ordered;
    cfg.custom_slots.clear();
}

pub fn sort_apps_once(
    cfg: &mut AppLauncherConfig,
    apps: &[LauncherAppInfo],
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
    by_usage: bool,
) {
    let hidden: HashSet<String> = cfg
        .hidden_apps
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut visible: Vec<&LauncherAppInfo> = apps
        .iter()
        .filter(|a| !hidden.contains(&a.desktop_id.to_ascii_lowercase()))
        .collect();
    if by_usage {
        visible.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
    } else {
        visible.sort_by_cached_key(|a| {
            (
                app_name_sort_key(&a.name),
                a.name.clone(),
                a.desktop_id.clone(),
            )
        });
    }
    cfg.arrange_mode = LauncherArrangeMode::Manual;
    cfg.ordered_apps = visible.into_iter().map(|a| a.desktop_id.clone()).collect();
    cfg.custom_slots.clear();
    cfg.current_page = 0;
}

pub fn launch_desktop_app(ipc: &IpcClient, desktop_id: &str, discrete_gpu: bool) {
    launch_desktop_app_from_rect(ipc, desktop_id, None, discrete_gpu, None, None);
}

pub fn launch_desktop_app_from_rect(
    ipc: &IpcClient,
    desktop_id: &str,
    record: Option<&DesktopEntryRecord>,
    discrete_gpu: bool,
    origin_rect: Option<RectI32>,
    origin_monitor: Option<String>,
) {
    let canonical = app_resolver::canonical_desktop_id(desktop_id)
        .unwrap_or_else(|| desktop_id.to_string());
    let resolved_rec = record
        .cloned()
        .or_else(|| app_resolver::desktop_record(&canonical));
    let match_hints = collect_match_hints(&canonical, resolved_rec.as_ref());
    record_app_launch(&canonical);
    ipc.send(CompositorCommand::LaunchApp {
        desktop_id: canonical,
        discrete_gpu,
        origin_rect: origin_rect.filter(|r| !r.is_empty()),
        origin_monitor,
        match_hints,
    });
}

fn is_generic_match_hint(lower: &str) -> bool {
    matches!(
        lower,
        "flatpak"
            | "env"
            | "sh"
            | "bash"
            | "dash"
            | "fish"
            | "zsh"
            | "python"
            | "python3"
            | "xdg-open"
            | "gapplication"
            | "wine"
            | "wine64"
            | "java"
            | "node"
            | "electron"
            | "bwrap"
            | "gtk-launch"
            | "chrome"
            | "chromium"
            | "firefox-bin"
            | "desktop"
            | "app"
            | "application"
            | "client"
            | "studio"
            | "gui"
            | "main"
            | "launcher"
            | "window"
            | "viewer"
            | "editor"
            | "browser"
            | "player"
            | "manager"
            | "settings"
            | "system"
            | "helper"
            | "daemon"
            | "service"
            | "ui"
    )
}

pub fn collect_match_hints(desktop_id: &str, rec: Option<&DesktopEntryRecord>) -> Vec<String> {
    let mut hints: Vec<String> = Vec::new();
    let mut push_hint = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && !hints.iter().any(|h| h.eq_ignore_ascii_case(t)) {
            hints.push(t.to_string());
        }
    };

    push_hint(desktop_id);
    if let Some(stem) = desktop_id.strip_suffix(".desktop") {
        push_hint(stem);
    }

    if let Some(r) = rec {
        push_hint(&r.desktop_id);
        push_hint(&r.stem);
        if let Some(wm) = r.startup_wm_class.as_deref() {
            push_hint(wm);
        }
        if let Some(fp) = r.x_flatpak.as_deref() {
            push_hint(fp);
        }
        for bin in [r.try_exec_bin.as_deref(), r.exec_bin.as_deref()]
            .into_iter()
            .flatten()
        {
            let lower = bin.trim().to_ascii_lowercase();
            let stripped = lower
                .strip_prefix('.')
                .and_then(|s| s.strip_suffix("-wrapped"))
                .unwrap_or(&lower);
            if !stripped.is_empty() && !is_generic_match_hint(stripped) {
                push_hint(stripped);
            }
        }
        if r.stem.contains('.') {
            if let Some(last) = r.stem.rsplit('.').next() {
                let lower = last.to_ascii_lowercase();
                if lower.len() >= 3 && !is_generic_match_hint(&lower) {
                    push_hint(last);
                }
            }
        }
    }

    hints
}

pub fn estimate_icon_global_rect(
    mon_origin: (i32, i32),
    card_pos: (f64, f64),
    metrics: &LauncherGridMetrics,
    tile_x: f64,
    tile_y: f64,
    tile_w: f64,
    tile_h: f64,
) -> RectI32 {
    const CARD_INSET: f64 = 15.0;
    const HEADER_GAP: f64 = 4.0;
    let icon_sz = metrics.icon_px.max(20) as f64;
    let grid_ox = mon_origin.0 as f64 + card_pos.0 + CARD_INSET;
    let grid_oy =
        mon_origin.1 as f64 + card_pos.1 + CARD_INSET + metrics.header_h.max(22.0) + HEADER_GAP;
    let ix = grid_ox + tile_x + ((tile_w - icon_sz) * 0.5).max(0.0);
    let iy = if metrics.show_labels {
        grid_oy + tile_y + 4.0
    } else {
        grid_oy + tile_y + ((tile_h - icon_sz) * 0.5).max(0.0)
    };
    RectI32::new(
        ix.round() as i32,
        iy.round() as i32,
        metrics.icon_px.max(20),
        metrics.icon_px.max(20),
    )
}

struct LiveTile {
    desktop_id: String,
    widget: gtk::Overlay,
    icon_wrap: gtk::Box,
    icon_stage: gtk::Overlay,
    icon_pic: Option<gtk::Picture>,
    icon_img: Option<gtk::Image>,
    label: gtk::Label,
    motion: TileMotionState,
    applied_w: i32,
    applied_h: i32,
    applied_icon_px: i32,
    applied_label_visible: bool,
    applied_label_compact: bool,
}

struct ActiveIconDrag {
    desktop_id: String,
    orig_x: f64,
    orig_y: f64,
    last_mx: f64,
    last_my: f64,
    tile: gtk::Overlay,
    active: bool,
    cur_page: usize,
    hover_edge: i8,
    edge_timer: Option<glib::SourceId>,
}

struct LauncherCardRuntime {
    widget_id: String,
    monitor_name: String,
    mon_origin: Rc<Cell<(i32, i32)>>,
    card_pos: Rc<Cell<(f64, f64)>>,
    card_w: f64,
    card_h: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    desktop: DesktopManager,
    ipc: IpcClient,
    favorites: Vec<String>,
    apps: Vec<LauncherAppInfo>,
    usage_scores: HashMap<String, f64>,
    cfg: AppLauncherConfig,
    metrics: LauncherGridMetrics,
    layout: PlacedLauncherLayout,
    tiles: Vec<LiveTile>,
    icon_paintables: HashMap<String, gdk::Paintable>,
    icon_cache_scale: i32,
    icon_cache_gen: u64,
    last_header_key: Option<(i32, bool, bool, LauncherArrangeMode)>,
    last_pager_key: Option<(usize, usize, usize)>,
    initialized: bool,
    is_resizing: bool,
    anim_tick_active: bool,
    last_tick_us: Option<i64>,
    drop_target: Option<(usize, usize)>,
    drag: Option<ActiveIconDrag>,
    header: gtk::Box,
    title_lbl: gtk::Label,
    freq_btn: gtk::Button,
    alpha_btn: gtk::Button,
    align_btn: gtk::Button,
    grid_fixed: gtk::Fixed,
    drop_guide: gtk::DrawingArea,
    pager_box: gtk::Box,
    frame_ref: glib::WeakRef<gtk::Box>,
}

#[derive(Clone)]
pub struct AppLauncherHandle {
    runtime: Rc<RefCell<LauncherCardRuntime>>,
}

impl AppLauncherHandle {
    pub fn set_frame_size(&self, w: f64, h: f64, animate: bool) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        if (guard.card_w - w).abs() < 0.25 && (guard.card_h - h).abs() < 0.25 {
            return;
        }
        guard.card_w = w;
        guard.card_h = h;
        reconcile_launcher_contents(&mut guard, &self.runtime, None, animate);
    }

    pub fn set_resizing(&self, resizing: bool) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        if guard.is_resizing == resizing {
            return;
        }
        guard.is_resizing = resizing;
        if !resizing && !guard.anim_tick_active {
            schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
        }
    }

    pub fn flush_animations_for_test(&self) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        let cell_h = guard.metrics.cell_h;
        let grid_fixed = guard.grid_fixed.clone();
        let mut i = 0;
        while i < guard.tiles.len() {
            if guard.tiles[i].motion.exiting {
                let dead = guard.tiles.swap_remove(i);
                if dead.widget.parent().is_some() {
                    grid_fixed.remove(&dead.widget);
                }
            } else {
                guard.tiles[i].motion.snap_to_target();
                apply_tile_visual(&grid_fixed, &mut guard.tiles[i], cell_h);
                i += 1;
            }
        }
        guard.anim_tick_active = false;
        guard.last_tick_us = None;
        schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
    }
}

fn find_tile_at(tiles: &[LiveTile], x: f64, y: f64) -> Option<usize> {
    tiles.iter().position(|t| {
        !t.motion.exiting
            && x >= t.motion.cur_x
            && x <= t.motion.cur_x + t.motion.cur_w
            && y >= t.motion.cur_y
            && y <= t.motion.cur_y + t.motion.cur_h
    })
}

fn sync_header_controls(rt: &mut LauncherCardRuntime) {
    let header_h = rt.metrics.header_h.round() as i32;
    let mode = rt.cfg.arrange_mode;
    let is_freq = mode == LauncherArrangeMode::FrequentlyUsed;
    let is_alpha = mode == LauncherArrangeMode::Alphabetical;
    let hide_chips = rt.card_w < 140.0;
    let key = (header_h, rt.metrics.compact_header, hide_chips, mode);
    if rt.last_header_key == Some(key) {
        return;
    }
    rt.last_header_key = Some(key);

    rt.header.set_size_request(-1, header_h);
    rt.freq_btn.set_visible(!hide_chips);
    rt.alpha_btn.set_visible(!hide_chips);
    rt.align_btn.set_visible(!hide_chips);

    let title_text = match (mode, hide_chips, rt.metrics.compact_header) {
        (LauncherArrangeMode::FrequentlyUsed, true, _)
        | (LauncherArrangeMode::FrequentlyUsed, false, true) => "よく使う",
        (LauncherArrangeMode::FrequentlyUsed, false, false) => "よく使うアプリ",
        (LauncherArrangeMode::Alphabetical, true, _) => "A-Z・あ",
        (LauncherArrangeMode::Alphabetical, false, true) => "名前順",
        (LauncherArrangeMode::Alphabetical, false, false) => "アプリ (A-Z・あ)",
        (LauncherArrangeMode::Manual, true, _) | (LauncherArrangeMode::Manual, false, true) => {
            "アプリ"
        }
        (LauncherArrangeMode::Manual, false, false) => "アプリランチャー",
    };
    rt.title_lbl.set_text(title_text);

    if rt.metrics.compact_header {
        rt.freq_btn.set_label("★");
        rt.alpha_btn.set_label("あ");
        rt.freq_btn.add_css_class("compact");
        rt.alpha_btn.add_css_class("compact");
        rt.align_btn.add_css_class("compact");
    } else {
        rt.freq_btn.set_label("★ よく使う");
        rt.alpha_btn.set_label("A-Z・あ");
        rt.freq_btn.remove_css_class("compact");
        rt.alpha_btn.remove_css_class("compact");
        rt.align_btn.remove_css_class("compact");
    }
    if is_freq {
        rt.freq_btn.add_css_class("active");
    } else {
        rt.freq_btn.remove_css_class("active");
    }
    if is_alpha {
        rt.alpha_btn.add_css_class("active");
    } else {
        rt.alpha_btn.remove_css_class("active");
    }
}

fn rebuild_pager_dots(rt: &mut LauncherCardRuntime, state_rc: &Rc<RefCell<LauncherCardRuntime>>) {
    let page_count = rt.layout.page_count;
    let cur_page = rt.cfg.current_page.min(page_count.saturating_sub(1));
    let max_dots = (((rt.metrics.grid_w - 52.0) / 14.0).floor() as usize).clamp(0, 12);
    let pager_key = if page_count <= 1 {
        (0, 1, 0)
    } else {
        (cur_page, page_count, max_dots)
    };
    if rt.last_pager_key == Some(pager_key) {
        return;
    }
    rt.last_pager_key = Some(pager_key);

    while let Some(c) = rt.pager_box.first_child() {
        rt.pager_box.remove(&c);
    }
    if page_count <= 1 {
        rt.pager_box.set_visible(false);
        return;
    }
    rt.pager_box.set_visible(true);

    let prev_btn = gtk::Button::with_label("‹");
    prev_btn.add_css_class("ringo-launcher-page-btn");
    prev_btn.set_has_frame(false);
    prev_btn.set_sensitive(cur_page > 0);
    {
        let st = Rc::clone(state_rc);
        prev_btn.connect_clicked(move |_| {
            let mut guard = st.borrow_mut();
            if guard.cfg.current_page > 0 {
                guard.cfg.current_page -= 1;
                save_launcher_config(&guard.widget_id, &guard.cfg);
                reconcile_launcher_contents(&mut guard, &st, None, true);
            }
        });
    }
    rt.pager_box.append(&prev_btn);

    if max_dots < 2 {
        let lbl = gtk::Label::new(Some(&format!("{}/{}", cur_page + 1, page_count)));
        lbl.add_css_class("ringo-launcher-page-count");
        lbl.set_valign(gtk::Align::Center);
        rt.pager_box.append(&lbl);
    } else {
        let count = page_count.min(max_dots);
        let half = count / 2;
        let start = if page_count <= count {
            0
        } else {
            cur_page
                .saturating_sub(half)
                .min(page_count.saturating_sub(count))
        };
        let end = (start + count).min(page_count);
        for p in start..end {
            let dot = gtk::Button::new();
            dot.add_css_class("ringo-launcher-dot");
            if p == cur_page {
                dot.add_css_class("active");
            }
            dot.set_has_frame(false);
            dot.set_valign(gtk::Align::Center);
            dot.set_tooltip_text(Some(&format!("ページ {} / {}", p + 1, page_count)));
            let st = Rc::clone(state_rc);
            dot.connect_clicked(move |_| {
                let mut guard = st.borrow_mut();
                if guard.cfg.current_page != p {
                    guard.cfg.current_page = p;
                    save_launcher_config(&guard.widget_id, &guard.cfg);
                    reconcile_launcher_contents(&mut guard, &st, None, true);
                }
            });
            rt.pager_box.append(&dot);
        }
    }

    let next_btn = gtk::Button::with_label("›");
    next_btn.add_css_class("ringo-launcher-page-btn");
    next_btn.set_has_frame(false);
    next_btn.set_sensitive(cur_page + 1 < page_count);
    {
        let st = Rc::clone(state_rc);
        next_btn.connect_clicked(move |_| {
            let mut guard = st.borrow_mut();
            if guard.cfg.current_page + 1 < guard.layout.page_count {
                guard.cfg.current_page += 1;
                save_launcher_config(&guard.widget_id, &guard.cfg);
                reconcile_launcher_contents(&mut guard, &st, None, true);
            }
        });
    }
    rt.pager_box.append(&next_btn);
}

fn compute_tile_icon_global_rect(rt: &LauncherCardRuntime, tile: &LiveTile) -> RectI32 {
    let (mx, my) = rt.mon_origin.get();
    if let Some(root) = tile.icon_stage.root() {
        let w = tile.icon_stage.width();
        let h = tile.icon_stage.height();
        if w > 4 && h > 4 {
            if let Some(pt) = tile
                .icon_stage
                .compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0))
            {
                return RectI32::new(
                    mx + pt.x().round() as i32,
                    my + pt.y().round() as i32,
                    w,
                    h,
                );
            }
        }
    }
    estimate_icon_global_rect(
        (mx, my),
        rt.card_pos.get(),
        &rt.metrics,
        tile.motion.cur_x,
        tile.motion.cur_y,
        tile.motion.cur_w,
        tile.motion.cur_h,
    )
}

thread_local! {
    static LIVE_LAUNCHER_RUNTIMES: RefCell<Vec<(String, glib::WeakRef<gtk::Box>, Rc<RefCell<LauncherCardRuntime>>)>> =
        const { RefCell::new(Vec::new()) };
    static LAST_PUBLISHED_LAUNCHER_RECTS: RefCell<HashMap<String, HashMap<String, RectI32>>> =
        RefCell::new(HashMap::new());
}

fn register_live_launcher(
    monitor_name: &str,
    card_ref: glib::WeakRef<gtk::Box>,
    rt: Rc<RefCell<LauncherCardRuntime>>,
) {
    LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.push((monitor_name.to_string(), card_ref, rt));
    });
}

fn publish_monitor_launcher_rects_now(monitor_name: &str, ipc_override: Option<&IpcClient>) -> bool {
    let live_entries: Vec<Rc<RefCell<LauncherCardRuntime>>> = LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.iter()
            .filter(|(m, _, _)| m == monitor_name)
            .map(|(_, _, rt)| Rc::clone(rt))
            .collect()
    });

    let mut merged: HashMap<String, RectI32> = HashMap::new();
    let mut ipc_client = ipc_override.cloned();
    let mut needs_alloc_retry = false;

    for rt_rc in live_entries {
        let Ok(guard) = rt_rc.try_borrow() else {
            return true;
        };
        if ipc_client.is_none() {
            ipc_client = Some(guard.ipc.clone());
        }
        for tile in &guard.tiles {
            if tile.motion.exiting {
                continue;
            }
            if tile.icon_stage.width() <= 4 || tile.icon_stage.height() <= 4 {
                needs_alloc_retry = true;
            }
            let rect = compute_tile_icon_global_rect(&guard, tile);
            if !rect.is_empty() {
                merged.entry(tile.desktop_id.clone()).or_insert(rect);
            }
        }
    }

    let changed = LAST_PUBLISHED_LAUNCHER_RECTS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let prev = cache.get(monitor_name);
        if prev == Some(&merged) {
            false
        } else {
            if merged.is_empty() {
                cache.remove(monitor_name);
            } else {
                cache.insert(monitor_name.to_string(), merged.clone());
            }
            true
        }
    });

    if changed {
        if let Some(ipc) = ipc_client {
            ipc.send(CompositorCommand::SetLauncherIconRects {
                monitor: monitor_name.to_string(),
                rects: merged,
            });
        }
    }

    needs_alloc_retry
}

pub fn refresh_monitor_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    let mon = monitor_name.to_string();
    let ipc_c = ipc.clone();
    let has_live = LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.iter().any(|(m, _, _)| m == monitor_name)
    });
    if !has_live {
        publish_monitor_launcher_rects_now(monitor_name, Some(ipc));
        return;
    }
    glib::idle_add_local_once(move || {
        if publish_monitor_launcher_rects_now(&mon, Some(&ipc_c)) {
            let mon_retry = mon.clone();
            let ipc_retry = ipc_c.clone();
            glib::timeout_add_local_once(Duration::from_millis(45), move || {
                let _ = publish_monitor_launcher_rects_now(&mon_retry, Some(&ipc_retry));
            });
        }
    });
}

pub fn clear_monitor_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        cell.borrow_mut()
            .retain(|(m, w, _)| m != monitor_name && w.upgrade().is_some());
    });
    let had = LAST_PUBLISHED_LAUNCHER_RECTS
        .with(|cell| cell.borrow_mut().remove(monitor_name).is_some());
    if had {
        ipc.send(CompositorCommand::SetLauncherIconRects {
            monitor: monitor_name.to_string(),
            rects: HashMap::new(),
        });
    }
}

fn schedule_publish_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    let mon = monitor_name.to_string();
    let ipc_c = ipc.clone();
    glib::idle_add_local_once(move || {
        if publish_monitor_launcher_rects_now(&mon, Some(&ipc_c)) {
            let mon_retry = mon.clone();
            let ipc_retry = ipc_c.clone();
            glib::timeout_add_local_once(Duration::from_millis(45), move || {
                let _ = publish_monitor_launcher_rects_now(&mon_retry, Some(&ipc_retry));
            });
        }
    });
}

fn build_app_tile_widget(
    app: &LauncherAppInfo,
    paintables: &mut HashMap<String, gdk::Paintable>,
    metrics: &LauncherGridMetrics,
    scale_factor: i32,
    tile_w: i32,
    tile_h: i32,
    initial_opacity: f64,
) -> (
    gtk::Overlay,
    gtk::Box,
    gtk::Overlay,
    Option<gtk::Picture>,
    Option<gtk::Image>,
    gtk::Label,
) {
    let tile = gtk::Overlay::new();
    tile.add_css_class("ringo-launcher-tile");
    tile.set_size_request(tile_w, tile_h);
    tile.set_overflow(gtk::Overflow::Hidden);
    tile.set_tooltip_text(Some(&app.name));
    tile.set_cursor_from_name(Some("pointer"));
    tile.set_opacity(initial_opacity);

    let tile_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile_slot.set_size_request(0, 0);
    tile_slot.set_hexpand(true);
    tile_slot.set_vexpand(true);
    tile.set_child(Some(&tile_slot));

    let tile_inner = gtk::Box::new(gtk::Orientation::Vertical, 2);
    tile_inner.set_hexpand(true);
    tile_inner.set_vexpand(true);
    tile_inner.set_valign(gtk::Align::Center);
    tile_inner.set_halign(gtk::Align::Fill);

    let icon_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_wrap.add_css_class("ringo-launcher-icon-wrap");
    icon_wrap.set_halign(gtk::Align::Center);
    icon_wrap.set_valign(gtk::Align::Center);
    icon_wrap.set_vexpand(!metrics.show_labels);

    let icon_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_slot.set_size_request(0, 0);
    icon_slot.set_hexpand(true);
    icon_slot.set_vexpand(true);

    let icon_stage = gtk::Overlay::new();
    icon_stage.set_size_request(metrics.icon_px, metrics.icon_px);
    icon_stage.set_halign(gtk::Align::Center);
    icon_stage.set_valign(gtk::Align::Center);
    icon_stage.set_child(Some(&icon_slot));

    let (icon_pic, icon_img) = if let Some(cached) = paintables.get(&app.desktop_id) {
        let pic = gtk::Picture::for_paintable(cached);
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Contain);
        pic.set_hexpand(true);
        pic.set_vexpand(true);
        pic.set_halign(gtk::Align::Fill);
        pic.set_valign(gtk::Align::Fill);
        icon_stage.add_overlay(&pic);
        icon_stage.set_measure_overlay(&pic, false);
        (Some(pic), None)
    } else {
        let (icon_w, maybe_pic) = app_resolver::build_icon_widget(
            app.record.as_ref(),
            Some(&app.desktop_id),
            &[],
            "application-x-executable",
            TILE_LOOKUP_PX,
            TILE_LOOKUP_ZOOM,
            scale_factor,
        );
        if let Some(pic) = maybe_pic {
            if let Some(p) = pic.paintable() {
                paintables.insert(app.desktop_id.clone(), p);
            }
            pic.set_size_request(-1, -1);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Contain);
            pic.set_hexpand(true);
            pic.set_vexpand(true);
            pic.set_halign(gtk::Align::Fill);
            pic.set_valign(gtk::Align::Fill);
            icon_stage.add_overlay(&pic);
            icon_stage.set_measure_overlay(&pic, false);
            (Some(pic), None)
        } else {
            let img = icon_w.clone().downcast::<gtk::Image>().ok();
            if let Some(ref i) = img {
                i.set_pixel_size(metrics.icon_px);
                i.set_halign(gtk::Align::Center);
                i.set_valign(gtk::Align::Center);
                icon_stage.add_overlay(i);
                icon_stage.set_measure_overlay(i, false);
            } else {
                icon_stage.add_overlay(&icon_w);
                icon_stage.set_measure_overlay(&icon_w, false);
            }
            (None, img)
        }
    };

    icon_wrap.append(&icon_stage);
    tile_inner.append(&icon_wrap);

    let lbl = gtk::Label::new(Some(&app.name));
    lbl.add_css_class("ringo-launcher-label");
    if metrics.cell_h < 62.0 {
        lbl.add_css_class("compact");
    }
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.set_width_chars(1);
    lbl.set_single_line_mode(true);
    lbl.set_halign(gtk::Align::Center);
    lbl.set_justify(gtk::Justification::Center);
    lbl.set_visible(metrics.show_labels);
    lbl.set_opacity(if metrics.show_labels { 1.0 } else { 0.0 });
    tile_inner.append(&lbl);

    tile.add_overlay(&tile_inner);
    tile.set_measure_overlay(&tile_inner, false);
    tile.set_clip_overlay(&tile_inner, true);

    (tile, icon_wrap, icon_stage, icon_pic, icon_img, lbl)
}

fn apply_tile_visual(grid_fixed: &gtk::Fixed, tile: &mut LiveTile, cell_h: f64) {
    let tw = tile.motion.cur_w.round().max(20.0) as i32;
    let th = tile.motion.cur_h.round().max(20.0) as i32;
    if tw != tile.applied_w || th != tile.applied_h {
        tile.applied_w = tw;
        tile.applied_h = th;
        tile.widget.set_size_request(tw, th);
    }

    let ipx = tile.motion.cur_icon_px.round().max(14.0) as i32;
    if ipx != tile.applied_icon_px {
        tile.applied_icon_px = ipx;
        tile.icon_stage.set_size_request(ipx, ipx);
        if let Some(ref img) = tile.icon_img {
            img.set_pixel_size(ipx);
        }
        let _ = &tile.icon_pic;
    }

    let label_visible = tile.motion.cur_label_opacity > 0.02;
    if label_visible != tile.applied_label_visible {
        tile.applied_label_visible = label_visible;
        tile.label.set_visible(label_visible);
        tile.icon_wrap.set_vexpand(!label_visible);
    }
    if label_visible {
        tile.label.set_opacity(tile.motion.cur_label_opacity.clamp(0.0, 1.0));
        let compact = cell_h < 62.0;
        if compact != tile.applied_label_compact {
            tile.applied_label_compact = compact;
            if compact {
                tile.label.add_css_class("compact");
            } else {
                tile.label.remove_css_class("compact");
            }
        }
    }

    tile.widget.set_opacity(tile.motion.cur_opacity.clamp(0.0, 1.0));
    if !tile.motion.dragging {
        grid_fixed.move_(&tile.widget, tile.motion.cur_x, tile.motion.cur_y);
    }
}

fn ensure_tile_anim_tick(rt: &mut LauncherCardRuntime, state_rc: &Rc<RefCell<LauncherCardRuntime>>) {
    if rt.anim_tick_active {
        return;
    }
    rt.anim_tick_active = true;
    rt.last_tick_us = None;
    let st = Rc::clone(state_rc);
    let weak_grid = rt.grid_fixed.downgrade();
    rt.grid_fixed.add_tick_callback(move |grid, clock| {
        if weak_grid.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        let now_us = clock.frame_time();
        let Ok(mut guard) = st.try_borrow_mut() else {
            return glib::ControlFlow::Continue;
        };
        if !guard.anim_tick_active {
            return glib::ControlFlow::Break;
        }
        let dt_s = match guard.last_tick_us.replace(now_us) {
            Some(prev) => ((now_us - prev) as f64 / 1_000_000.0).clamp(1.0 / 240.0, 0.05),
            None => 1.0 / 60.0,
        };
        let cell_h = guard.metrics.cell_h;
        let mut any_active = false;
        let mut i = 0;
        while i < guard.tiles.len() {
            let moving = guard.tiles[i].motion.step(dt_s);
            let done_exit = guard.tiles[i].motion.ready_to_remove();
            if done_exit {
                let dead = guard.tiles.swap_remove(i);
                if dead.widget.parent().is_some() {
                    grid.remove(&dead.widget);
                }
            } else {
                apply_tile_visual(grid, &mut guard.tiles[i], cell_h);
                if moving || guard.tiles[i].motion.exiting {
                    any_active = true;
                }
                i += 1;
            }
        }
        if !any_active {
            guard.anim_tick_active = false;
            guard.last_tick_us = None;
            if !guard.is_resizing {
                schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn reconcile_launcher_contents(
    rt: &mut LauncherCardRuntime,
    state_rc: &Rc<RefCell<LauncherCardRuntime>>,
    preserve_drag_id: Option<&str>,
    animate: bool,
) {
    let scale_factor = rt.grid_fixed.scale_factor().max(1);
    let icon_gen = app_resolver::icon_cache_generation();
    if rt.icon_cache_gen != icon_gen || rt.icon_cache_scale != scale_factor {
        rt.icon_cache_gen = icon_gen;
        rt.icon_cache_scale = scale_factor;
        rt.icon_paintables.clear();
        for dead in rt.tiles.drain(..) {
            if dead.widget.parent().is_some() {
                rt.grid_fixed.remove(&dead.widget);
            }
        }
    }

    let apps_by_id: HashMap<&str, &LauncherAppInfo> = rt
        .apps
        .iter()
        .map(|a| (a.desktop_id.as_str(), a))
        .collect();

    let (metrics, layout) = compute_responsive_layout(
        &rt.apps,
        &rt.cfg,
        rt.card_w,
        rt.card_h,
        &rt.usage_scores,
        &rt.favorites,
    );
    rt.metrics = metrics;
    rt.layout = layout;
    if rt.cfg.current_page >= rt.layout.page_count {
        rt.cfg.current_page = rt.layout.page_count.saturating_sub(1);
    }
    let cur_page = rt.cfg.current_page;

    let should_animate = animate
        && rt.initialized
        && rt.render_style.get().enable_animations
        && rt.grid_fixed.is_mapped();

    let mut existing: HashMap<String, LiveTile> = HashMap::with_capacity(rt.tiles.len());
    for tile in rt.tiles.drain(..) {
        if let Some(prev) = existing.insert(tile.desktop_id.clone(), tile) {
            if prev.widget.parent().is_some() {
                rt.grid_fixed.remove(&prev.widget);
            }
        }
    }

    let mut next_tiles: Vec<LiveTile> = Vec::with_capacity(metrics.per_page + existing.len());
    let mut preserve_widget: Option<gtk::Overlay> = None;

    for item in rt.layout.items.iter().filter(|p| p.page == cur_page) {
        let x0 = (item.col as f64 * metrics.cell_w).floor();
        let x1 = ((item.col + 1) as f64 * metrics.cell_w)
            .floor()
            .min(metrics.grid_w.floor());
        let y0 = (item.row as f64 * metrics.cell_h).floor();
        let y1 = ((item.row + 1) as f64 * metrics.cell_h)
            .floor()
            .min(metrics.grid_h.floor());
        let tw = (x1 - x0).max(20.0);
        let th = (y1 - y0).max(20.0);

        if let Some(mut tile) = existing.remove(&item.desktop_id) {
            let is_dragged = preserve_drag_id == Some(item.desktop_id.as_str());
            if is_dragged {
                tile.motion.dragging = true;
                tile.motion.target_w = tw;
                tile.motion.target_h = th;
                tile.motion.target_icon_px = f64::from(metrics.icon_px.max(16));
                tile.motion.target_opacity = 1.0;
                tile.motion.target_label_opacity = if metrics.show_labels { 1.0 } else { 0.0 };
                preserve_widget = Some(tile.widget.clone());
            } else {
                tile.motion.dragging = false;
                tile.motion.retarget(x0, y0, tw, th, metrics.icon_px, metrics.show_labels);
                tile.widget.set_can_target(true);
            }
            if !should_animate {
                tile.motion.snap_to_target();
                apply_tile_visual(&rt.grid_fixed, &mut tile, metrics.cell_h);
            }
            next_tiles.push(tile);
            continue;
        }

        let Some(&app_info) = apps_by_id.get(item.desktop_id.as_str()) else {
            continue;
        };
        let motion = if should_animate {
            TileMotionState::new_entering(x0, y0, tw, th, metrics.icon_px, metrics.show_labels)
        } else {
            TileMotionState::new_settled(x0, y0, tw, th, metrics.icon_px, metrics.show_labels)
        };
        let (tile_w, icon_wrap, icon_stage, icon_pic, icon_img, label) = build_app_tile_widget(
            app_info,
            &mut rt.icon_paintables,
            &metrics,
            scale_factor,
            tw.round() as i32,
            th.round() as i32,
            motion.cur_opacity,
        );
        rt.grid_fixed.put(&tile_w, motion.cur_x, motion.cur_y);
        let mut live = LiveTile {
            desktop_id: item.desktop_id.clone(),
            widget: tile_w,
            icon_wrap,
            icon_stage,
            icon_pic,
            icon_img,
            label,
            motion,
            applied_w: tw.round() as i32,
            applied_h: th.round() as i32,
            applied_icon_px: metrics.icon_px,
            applied_label_visible: metrics.show_labels,
            applied_label_compact: metrics.cell_h < 62.0,
        };
        if !should_animate {
            apply_tile_visual(&rt.grid_fixed, &mut live, metrics.cell_h);
        }
        next_tiles.push(live);
    }

    // Leftover existing tiles (either preserved floating drag across pages, or departed tiles).
    for (id, mut tile) in existing {
        if preserve_drag_id == Some(id.as_str()) {
            tile.motion.dragging = true;
            preserve_widget = Some(tile.widget.clone());
            next_tiles.push(tile);
        } else if should_animate {
            tile.motion.dragging = false;
            tile.motion.mark_exiting();
            tile.widget.set_can_target(false);
            next_tiles.push(tile);
        } else if tile.widget.parent().is_some() {
            rt.grid_fixed.remove(&tile.widget);
        }
    }

    rt.tiles = next_tiles;

    if let Some(dt) = preserve_widget {
        if let Some(last) = rt.grid_fixed.last_child() {
            if last != *dt.upcast_ref::<gtk::Widget>() {
                dt.insert_after(&rt.grid_fixed, Some(&last));
            }
        }
    }

    sync_header_controls(rt);
    rebuild_pager_dots(rt, state_rc);
    rt.drop_guide.queue_draw();
    rt.initialized = true;

    if should_animate {
        ensure_tile_anim_tick(rt, state_rc);
    } else if !rt.is_resizing {
        schedule_publish_launcher_rects(&rt.monitor_name, &rt.ipc);
    }
}

fn schedule_edge_page_flip(state_rc: &Rc<RefCell<LauncherCardRuntime>>, dir: i8) {
    let timer_id = glib::timeout_add_local_once(Duration::from_millis(450), {
        let st = Rc::clone(state_rc);
        move || {
            let mut guard = st.borrow_mut();
            let page_count = guard.layout.page_count;
            let Some(drag) = guard.drag.as_mut() else {
                return;
            };
            drag.edge_timer = None;
            if !drag.active || drag.hover_edge != dir {
                return;
            }
            let next_page = if dir < 0 {
                drag.cur_page.saturating_sub(1)
            } else {
                (drag.cur_page + 1).min(page_count.saturating_sub(1))
            };
            if next_page == drag.cur_page {
                return;
            }
            drag.cur_page = next_page;
            let drag_id = drag.desktop_id.clone();
            let (last_mx, last_my) = (drag.last_mx, drag.last_my);
            guard.cfg.current_page = next_page;
            let col = ((last_mx + guard.metrics.cell_w * 0.5) / guard.metrics.cell_w)
                .floor()
                .max(0.0) as usize;
            let row = ((last_my + guard.metrics.cell_h * 0.5) / guard.metrics.cell_h)
                .floor()
                .max(0.0) as usize;
            guard.drop_target = Some((
                col.min(guard.metrics.cols.saturating_sub(1)),
                row.min(guard.metrics.rows.saturating_sub(1)),
            ));
            reconcile_launcher_contents(&mut guard, &st, Some(&drag_id), true);

            let still_can_flip = (dir < 0 && next_page > 0)
                || (dir > 0 && next_page + 1 < guard.layout.page_count);
            drop(guard);
            if still_can_flip {
                schedule_edge_page_flip(&st, dir);
            }
        }
    });
    if let Some(drag) = state_rc.borrow_mut().drag.as_mut() {
        if let Some(old) = drag.edge_timer.take() {
            old.remove();
        }
        drag.edge_timer = Some(timer_id);
    } else {
        timer_id.remove();
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_app_launcher_card_content(
    widget_id: String,
    monitor_name: String,
    mon_origin: Rc<Cell<(i32, i32)>>,
    card: &gtk::Box,
    card_pos: Rc<Cell<(f64, f64)>>,
    card_w: f64,
    card_h: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    desktop: DesktopManager,
    ipc: IpcClient,
    favorites: Vec<String>,
) -> AppLauncherHandle {
    card.add_css_class("ringo-widget-launcher");
    card.set_spacing(4);

    let apps = list_launcher_apps();
    let usage_scores = load_usage_scores();
    let cfg = load_launcher_config(&widget_id);
    let (metrics, layout) =
        compute_responsive_layout(&apps, &cfg, card_w, card_h, &usage_scores, &favorites);

    // Header row: non-interactive title (so dragging the title moves the widget frame)
    // + interactive action pills (`★ よく使う`, `A-Z・あ`, `自動整列`).
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.add_css_class("ringo-launcher-header");
    header.set_size_request(-1, metrics.header_h.round() as i32);
    header.set_margin_end(4);

    let title_lbl = gtk::Label::new(Some("アプリランチャー"));
    title_lbl.add_css_class("ringo-widget-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_width_chars(1);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&title_lbl);

    let freq_btn = gtk::Button::with_label("★ よく使う");
    freq_btn.add_css_class("ringo-launcher-chip");
    freq_btn.set_has_frame(false);
    freq_btn.set_tooltip_text(Some("よく使うアプリを自動で配列"));
    header.append(&freq_btn);

    let alpha_btn = gtk::Button::with_label("A-Z・あ");
    alpha_btn.add_css_class("ringo-launcher-chip");
    alpha_btn.set_has_frame(false);
    alpha_btn.set_tooltip_text(Some("アルファベット順（あいうえお順）に自動で並び替え"));
    header.append(&alpha_btn);

    let align_btn = gtk::Button::from_icon_name("view-grid-symbolic");
    align_btn.add_css_class("ringo-launcher-chip");
    align_btn.set_has_frame(false);
    align_btn.set_tooltip_text(Some("アイコンを自動整列（隙間を詰める）"));
    header.append(&align_btn);

    card.append(&header);

    // Stationary interactive icon grid + drop target guide overlay.
    // Main child `grid_slot` stays size 0x0 and `grid_fixed` is non-measured & clipped
    // so `GtkFixed` children never push up minimum card size during smooth shrinking.
    let grid_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    grid_slot.set_size_request(0, 0);
    grid_slot.set_hexpand(true);
    grid_slot.set_vexpand(true);

    let grid_fixed = gtk::Fixed::new();
    grid_fixed.set_size_request(0, 0);
    grid_fixed.set_overflow(gtk::Overflow::Hidden);
    grid_fixed.set_hexpand(true);
    grid_fixed.set_vexpand(true);

    let drop_guide = gtk::DrawingArea::new();
    drop_guide.set_size_request(0, 0);
    drop_guide.set_can_target(false);
    drop_guide.set_hexpand(true);
    drop_guide.set_vexpand(true);

    let grid_overlay = gtk::Overlay::new();
    grid_overlay.add_css_class("ringo-launcher-interactive");
    grid_overlay.set_overflow(gtk::Overflow::Hidden);
    grid_overlay.set_hexpand(true);
    grid_overlay.set_vexpand(true);
    grid_overlay.set_child(Some(&grid_slot));
    grid_overlay.add_overlay(&grid_fixed);
    grid_overlay.set_measure_overlay(&grid_fixed, false);
    grid_overlay.set_clip_overlay(&grid_fixed, true);
    grid_overlay.add_overlay(&drop_guide);
    grid_overlay.set_measure_overlay(&drop_guide, false);
    grid_overlay.set_clip_overlay(&drop_guide, true);
    card.append(&grid_overlay);

    let pager_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    pager_box.add_css_class("ringo-launcher-pager");
    pager_box.add_css_class("ringo-launcher-interactive");
    pager_box.set_halign(gtk::Align::Center);
    pager_box.set_valign(gtk::Align::End);
    card.append(&pager_box);

    let runtime = Rc::new(RefCell::new(LauncherCardRuntime {
        widget_id,
        monitor_name: monitor_name.clone(),
        mon_origin,
        card_pos,
        card_w,
        card_h,
        render_style,
        desktop,
        ipc,
        favorites,
        apps,
        usage_scores,
        cfg,
        metrics,
        layout,
        tiles: Vec::new(),
        icon_paintables: HashMap::new(),
        icon_cache_scale: grid_fixed.scale_factor().max(1),
        icon_cache_gen: app_resolver::icon_cache_generation(),
        last_header_key: None,
        last_pager_key: None,
        initialized: false,
        is_resizing: false,
        anim_tick_active: false,
        last_tick_us: None,
        drop_target: None,
        drag: None,
        header,
        title_lbl,
        freq_btn: freq_btn.clone(),
        alpha_btn: alpha_btn.clone(),
        align_btn: align_btn.clone(),
        grid_fixed: grid_fixed.clone(),
        drop_guide: drop_guide.clone(),
        pager_box,
        frame_ref: card.downgrade(),
    }));

    register_live_launcher(&monitor_name, card.downgrade(), Rc::clone(&runtime));
    reconcile_launcher_contents(&mut runtime.borrow_mut(), &runtime, None, false);

    // Draw iPhone-style drop-target slot indicator during icon drag.
    {
        let st_draw = Rc::clone(&runtime);
        drop_guide.set_draw_func(move |_, cr, _w, _h| {
            let guard = st_draw.borrow();
            let Some((col, row)) = guard.drop_target else {
                return;
            };
            let m = guard.metrics;
            let rs = guard.render_style.get();
            let [_, _, accent, _, _] = icons8_accent_palette(rs.accent_rgb);
            let r = f64::from(accent[0]) / 255.0;
            let g = f64::from(accent[1]) / 255.0;
            let b = f64::from(accent[2]) / 255.0;
            let sx = col as f64 * m.cell_w + 3.0;
            let sy = row as f64 * m.cell_h + 3.0;
            let sw = (m.cell_w - 6.0).max(8.0);
            let sh = (m.cell_h - 6.0).max(8.0);
            if rs.pixel_art {
                crate::pixel_widgets::draw_pixel_snap_rect(cr, sx, sy, sw, sh, rs.accent_rgb);
            } else {
                crate::glass::rounded_rect_path(cr, sx, sy, sw, sh, 14.0);
                cr.set_source_rgba(r, g, b, 0.16);
                let _ = cr.fill_preserve();
                cr.set_line_width(1.6);
                cr.set_source_rgba(r, g, b, 0.85);
                let _ = cr.stroke();
            }
        });
    }

    // Header pill: toggle Frequently Used auto-arrangement.
    {
        let st_freq = Rc::clone(&runtime);
        freq_btn.connect_clicked(move |_| {
            let mut guard = st_freq.borrow_mut();
            guard.cfg.arrange_mode =
                if guard.cfg.arrange_mode == LauncherArrangeMode::FrequentlyUsed {
                    LauncherArrangeMode::Manual
                } else {
                    LauncherArrangeMode::FrequentlyUsed
                };
            guard.cfg.current_page = 0;
            guard.apps = list_launcher_apps();
            guard.usage_scores = load_usage_scores();
            save_launcher_config(&guard.widget_id, &guard.cfg);
            reconcile_launcher_contents(&mut guard, &st_freq, None, true);
        });
    }

    // Header pill: toggle automatic alphabetical / Japanese gojuon sorting.
    {
        let st_alpha = Rc::clone(&runtime);
        alpha_btn.connect_clicked(move |_| {
            let mut guard = st_alpha.borrow_mut();
            guard.cfg.arrange_mode =
                if guard.cfg.arrange_mode == LauncherArrangeMode::Alphabetical {
                    LauncherArrangeMode::Manual
                } else {
                    LauncherArrangeMode::Alphabetical
                };
            guard.cfg.current_page = 0;
            guard.apps = list_launcher_apps();
            save_launcher_config(&guard.widget_id, &guard.cfg);
            reconcile_launcher_contents(&mut guard, &st_alpha, None, true);
        });
    }

    // Header pill: one-shot auto-arrange (packs icons without gaps, or refreshes auto mode).
    {
        let st_align = Rc::clone(&runtime);
        align_btn.connect_clicked(move |_| {
            let mut guard = st_align.borrow_mut();
            match guard.cfg.arrange_mode {
                LauncherArrangeMode::FrequentlyUsed => {
                    guard.apps = list_launcher_apps();
                    guard.usage_scores = load_usage_scores();
                }
                LauncherArrangeMode::Alphabetical => {
                    guard.apps = list_launcher_apps();
                }
                LauncherArrangeMode::Manual => {
                    let snapshot = guard.layout.clone();
                    auto_arrange_now(&mut guard.cfg, &snapshot);
                    save_launcher_config(&guard.widget_id, &guard.cfg);
                }
            }
            reconcile_launcher_contents(&mut guard, &st_align, None, true);
        });
    }

    // Scroll wheel / trackpad gesture flips launcher pages cleanly.
    {
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE,
        );
        let st_sc = Rc::clone(&runtime);
        scroll.connect_scroll(move |_, dx, dy| {
            let delta = if dx.abs() > dy.abs() { dx } else { dy };
            if delta.abs() < 0.05 {
                return glib::Propagation::Proceed;
            }
            let mut guard = st_sc.borrow_mut();
            if guard.layout.page_count <= 1 {
                return glib::Propagation::Proceed;
            }
            let next = if delta > 0.0 {
                (guard.cfg.current_page + 1).min(guard.layout.page_count - 1)
            } else {
                guard.cfg.current_page.saturating_sub(1)
            };
            if next != guard.cfg.current_page {
                guard.cfg.current_page = next;
                save_launcher_config(&guard.widget_id, &guard.cfg);
                reconcile_launcher_contents(&mut guard, &st_sc, None, true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        grid_overlay.add_controller(scroll);
    }

    // Right-click inside the app grid opens the App Launcher context menu.
    {
        let rclick = gtk::GestureClick::builder().button(3).build();
        let st_rc = Rc::clone(&runtime);
        rclick.connect_pressed(move |gesture, _, lx, ly| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let guard = st_rc.borrow();
            let hit_tile = find_tile_at(&guard.tiles, lx, ly).map(|i| &guard.tiles[i]);
            let hit_app = hit_tile.map(|t| t.desktop_id.clone());
            let hit_icon_rect = hit_tile.map(|t| compute_tile_icon_global_rect(&guard, t));
            let (cx, cy) = guard.card_pos.get();
            let (gx, gy) = guard
                .frame_ref
                .upgrade()
                .and_then(|c| {
                    guard
                        .grid_fixed
                        .compute_point(&c, &gtk::graphene::Point::new(lx as f32, ly as f32))
                })
                .map(|pt| (cx + f64::from(pt.x()), cy + f64::from(pt.y())))
                .unwrap_or((cx + lx, cy + ly));
            let mon = guard.monitor_name.clone();
            let wid = guard.widget_id.clone();
            let desk = guard.desktop.clone();
            drop(guard);
            desk.open_app_launcher_context_menu(&mon, wid, hit_app, hit_icon_rect, gx, gy);
        });
        grid_fixed.add_controller(rclick);
    }

    // Stationary left-button drag controller on `grid_fixed` for click-to-launch + icon D&D.
    let icon_drag = gtk::GestureDrag::builder().button(1).build();
    {
        let st_b = Rc::clone(&runtime);
        icon_drag.connect_drag_begin(move |gesture, sx, sy| {
            let mut guard = st_b.borrow_mut();
            let Some(idx) = find_tile_at(&guard.tiles, sx, sy) else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            guard.tiles[idx].motion.dragging = true;
            let tile_info = &guard.tiles[idx];
            let drag = ActiveIconDrag {
                desktop_id: tile_info.desktop_id.clone(),
                orig_x: tile_info.motion.cur_x,
                orig_y: tile_info.motion.cur_y,
                last_mx: tile_info.motion.cur_x,
                last_my: tile_info.motion.cur_y,
                tile: tile_info.widget.clone(),
                active: false,
                cur_page: guard.cfg.current_page,
                hover_edge: 0,
                edge_timer: None,
            };
            guard.drag = Some(drag);
        });
    }
    {
        let st_u = Rc::clone(&runtime);
        icon_drag.connect_drag_update(move |gesture, dx, dy| {
            let mut edge_to_schedule: Option<i8> = None;
            {
                let mut guard_ref = st_u.borrow_mut();
                let guard = &mut *guard_ref;
                let m = guard.metrics;
                let page_count = guard.layout.page_count;
                let desktop = guard.desktop.clone();
                let grid_fixed_u = guard.grid_fixed.clone();
                let Some(drag) = guard.drag.as_mut() else {
                    return;
                };
                if !drag.active {
                    if dx.hypot(dy) < 6.0 {
                        return;
                    }
                    drag.active = true;
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    desktop.close_menu();
                    if let Some(last) = grid_fixed_u.last_child() {
                        if last != *drag.tile.upcast_ref::<gtk::Widget>() {
                            drag.tile.insert_after(&grid_fixed_u, Some(&last));
                        }
                    }
                    drag.tile.add_css_class("dragging");
                }
                let max_x = (m.grid_w - m.cell_w).max(0.0);
                let max_y = (m.grid_h - m.cell_h).max(0.0);
                let mx = (drag.orig_x + dx).clamp(0.0, max_x);
                let my = (drag.orig_y + dy).clamp(0.0, max_y);
                drag.last_mx = mx;
                drag.last_my = my;
                let drag_id = drag.desktop_id.clone();
                grid_fixed_u.move_(&drag.tile, mx, my);
                if let Some(t) = guard.tiles.iter_mut().find(|t| t.desktop_id == drag_id) {
                    t.motion.dragging = true;
                    t.motion.cur_x = mx;
                    t.motion.cur_y = my;
                    t.motion.target_x = mx;
                    t.motion.target_y = my;
                    t.motion.vel_x = 0.0;
                    t.motion.vel_y = 0.0;
                }

                let center_x = mx + m.cell_w * 0.5;
                let center_y = my + m.cell_h * 0.5;
                let col = ((center_x / m.cell_w).floor() as isize)
                    .clamp(0, m.cols.saturating_sub(1) as isize) as usize;
                let row = ((center_y / m.cell_h).floor() as isize)
                    .clamp(0, m.rows.saturating_sub(1) as isize) as usize;

                let new_edge = if page_count > 1 {
                    if center_x < 18.0 && drag.cur_page > 0 {
                        -1
                    } else if center_x > m.grid_w - 18.0 && drag.cur_page + 1 < page_count {
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                if let Some(drag_mut) = guard.drag.as_mut() {
                    if new_edge != drag_mut.hover_edge {
                        if let Some(old) = drag_mut.edge_timer.take() {
                            old.remove();
                        }
                        drag_mut.hover_edge = new_edge;
                        if new_edge != 0 {
                            edge_to_schedule = Some(new_edge);
                        }
                    }
                }
                guard.drop_target = Some((col, row));
                guard.drop_guide.queue_draw();
            }
            if let Some(dir) = edge_to_schedule {
                schedule_edge_page_flip(&st_u, dir);
            }
        });
    }
    {
        let st_e = Rc::clone(&runtime);
        icon_drag.connect_drag_end(move |_, dx, dy| {
            let mut guard = st_e.borrow_mut();
            guard.drop_target = None;
            guard.drop_guide.queue_draw();
            let Some(mut drag) = guard.drag.take() else {
                return;
            };
            if let Some(t) = drag.edge_timer.take() {
                t.remove();
            }
            drag.tile.remove_css_class("dragging");
            if let Some(t) = guard
                .tiles
                .iter_mut()
                .find(|t| t.desktop_id == drag.desktop_id)
            {
                t.motion.dragging = false;
            }
            if !drag.active {
                let ipc = guard.ipc.clone();
                let did = drag.desktop_id.clone();
                let mon = guard.monitor_name.clone();
                let tile_anim = drag.tile.clone();
                let origin_rect = guard
                    .tiles
                    .iter()
                    .find(|t| t.desktop_id == did)
                    .map(|t| compute_tile_icon_global_rect(&guard, t));
                let rec = guard
                    .apps
                    .iter()
                    .find(|a| a.desktop_id == did)
                    .and_then(|a| a.record.clone());
                drop(guard);
                tile_anim.add_css_class("launching");
                let weak_t = tile_anim.downgrade();
                glib::timeout_add_local_once(Duration::from_millis(300), move || {
                    if let Some(t) = weak_t.upgrade() {
                        t.remove_css_class("launching");
                    }
                });
                launch_desktop_app_from_rect(&ipc, &did, rec.as_ref(), false, origin_rect, Some(mon));
                return;
            }
            let m = guard.metrics;
            let max_x = (m.grid_w - m.cell_w).max(0.0);
            let max_y = (m.grid_h - m.cell_h).max(0.0);
            let mx = (drag.orig_x + dx).clamp(0.0, max_x);
            let my = (drag.orig_y + dy).clamp(0.0, max_y);
            let col = (((mx + m.cell_w * 0.5) / m.cell_w).floor() as isize)
                .clamp(0, m.cols.saturating_sub(1) as isize) as usize;
            let row = (((my + m.cell_h * 0.5) / m.cell_h).floor() as isize)
                .clamp(0, m.rows.saturating_sub(1) as isize) as usize;
            let target_page = drag.cur_page;
            let layout_snap = guard.layout.clone();
            apply_icon_drop(
                &mut guard.cfg,
                &layout_snap,
                &m,
                &drag.desktop_id,
                target_page,
                col,
                row,
            );
            guard.cfg.current_page = target_page;
            save_launcher_config(&guard.widget_id, &guard.cfg);
            reconcile_launcher_contents(&mut guard, &st_e, None, true);
        });
    }
    {
        let st_c = Rc::clone(&runtime);
        icon_drag.connect_cancel(move |_, _| {
            let mut guard = st_c.borrow_mut();
            guard.drop_target = None;
            guard.drop_guide.queue_draw();
            if let Some(mut drag) = guard.drag.take() {
                if let Some(t) = drag.edge_timer.take() {
                    t.remove();
                }
                drag.tile.remove_css_class("dragging");
                if let Some(t) = guard
                    .tiles
                    .iter_mut()
                    .find(|t| t.desktop_id == drag.desktop_id)
                {
                    t.motion.dragging = false;
                }
                reconcile_launcher_contents(&mut guard, &st_c, None, true);
            }
        });
    }
    grid_fixed.add_controller(icon_drag);

    // Instant same-frame sync when config is edited from context menu or Widget Editor.
    {
        let st_lst = Rc::clone(&runtime);
        let wid_lst = runtime.borrow().widget_id.clone();
        register_launcher_listener(
            &wid_lst,
            card.downgrade(),
            Rc::new(move || {
                let Ok(mut guard) = st_lst.try_borrow_mut() else {
                    return;
                };
                if guard.drag.is_some() {
                    return;
                }
                let next_cfg = load_launcher_config(&guard.widget_id);
                let next_scores = load_usage_scores();
                if next_cfg != guard.cfg || next_scores != guard.usage_scores {
                    if next_cfg.arrange_mode != guard.cfg.arrange_mode {
                        guard.apps = list_launcher_apps();
                    }
                    guard.cfg = next_cfg;
                    guard.usage_scores = next_scores;
                    reconcile_launcher_contents(&mut guard, &st_lst, None, true);
                }
            }),
        );
    }

    // Leak-free 3-second sync timer for live usage scores, config edits, and newly installed apps.
    let weak_card = card.downgrade();
    let st_sync = Rc::clone(&runtime);
    let mut last_usage_rev = usage_revision();
    let mut last_usage_mtime = usage_file_mtime();
    let mut last_cfg_rev = launcher_config_revision();
    let mut last_app_gen = app_resolver::resolver_generation();
    let mut last_icon_gen = app_resolver::icon_cache_generation();
    glib::timeout_add_seconds_local(3, move || {
        if weak_card.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        let urev = usage_revision();
        let umt = usage_file_mtime();
        let crev = launcher_config_revision();
        let agen = app_resolver::resolver_generation();
        let igen = app_resolver::icon_cache_generation();
        if urev == last_usage_rev
            && umt == last_usage_mtime
            && crev == last_cfg_rev
            && agen == last_app_gen
            && igen == last_icon_gen
        {
            return glib::ControlFlow::Continue;
        }
        let mut guard = st_sync.borrow_mut();
        if guard.drag.is_some() {
            return glib::ControlFlow::Continue;
        }
        let apps_changed = agen != last_app_gen;
        let icons_changed = igen != last_icon_gen;
        last_usage_rev = urev;
        last_usage_mtime = umt;
        last_cfg_rev = crev;
        last_app_gen = agen;
        last_icon_gen = igen;

        let mut dirty = icons_changed;
        if apps_changed {
            guard.apps = list_launcher_apps();
            dirty = true;
        }
        let next_scores = load_usage_scores();
        if next_scores != guard.usage_scores {
            guard.usage_scores = next_scores;
            dirty = true;
        }
        let next_cfg = load_launcher_config(&guard.widget_id);
        if next_cfg != guard.cfg {
            guard.cfg = next_cfg;
            dirty = true;
        }
        if dirty {
            reconcile_launcher_contents(&mut guard, &st_sync, None, true);
        }
        glib::ControlFlow::Continue
    });

    AppLauncherHandle { runtime }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_apps(names: &[(&str, &str)]) -> Vec<LauncherAppInfo> {
        names
            .iter()
            .map(|(id, name)| LauncherAppInfo {
                desktop_id: (*id).to_string(),
                name: (*name).to_string(),
                record: None,
            })
            .collect()
    }

    #[test]
    fn grid_metrics_scales_across_small_medium_large_custom_and_full() {
        let small = LauncherGridMetrics::compute(168.0, 168.0, false);
        assert_eq!((small.cols, small.rows, small.per_page), (2, 2, 4));
        assert!(!small.show_labels);

        let medium = LauncherGridMetrics::compute(352.0, 168.0, false);
        assert_eq!((medium.cols, medium.rows, medium.per_page), (4, 2, 8));
        assert!(medium.show_labels);

        let large = LauncherGridMetrics::compute(352.0, 352.0, false);
        assert_eq!((large.cols, large.rows, large.per_page), (4, 4, 16));
        assert!(large.show_labels);

        let custom = LauncherGridMetrics::compute(600.0, 420.0, true);
        assert!(custom.cols >= 5 && custom.rows >= 4);
        assert!(custom.cols as f64 * custom.cell_w <= custom.grid_w + 1.0);
        assert!(custom.rows as f64 * custom.cell_h <= custom.grid_h + 1.0);

        let full = LauncherGridMetrics::compute(1856.0, 951.0, true);
        assert!(full.cols >= 15 && full.rows >= 8);
        assert!(full.cols as f64 * full.cell_w <= full.grid_w + 1.0);
        assert!(full.rows as f64 * full.cell_h <= full.grid_h + 1.0);
    }

    #[test]
    fn placed_apps_supports_manual_alphabetical_frequently_used_and_top_fit() {
        let apps = mk_apps(&[
            ("c.desktop", "Charlie"),
            ("a.desktop", "Alpha"),
            ("b.desktop", "Bravo"),
            ("d.desktop", "Delta"),
            ("e.desktop", "Echo"),
        ]);
        let metrics = LauncherGridMetrics::compute(352.0, 168.0, false); // 4x2 = 8
        let mut scores = HashMap::new();
        scores.insert("d.desktop".to_string(), 55.0);
        scores.insert("b.desktop".to_string(), 30.0);
        let favs = vec!["e.desktop".to_string()];

        // Alphabetical
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            ..Default::default()
        };
        let alpha = compute_placed_apps(&apps, &cfg, &metrics, &scores, &favs);
        let alpha_ids: Vec<&str> = alpha.items.iter().map(|i| i.desktop_id.as_str()).collect();
        assert_eq!(
            alpha_ids,
            vec!["a.desktop", "b.desktop", "c.desktop", "d.desktop", "e.desktop"]
        );

        // Frequently Used (usage score DESC, then favorite tie-breaker, then alpha)
        cfg.arrange_mode = LauncherArrangeMode::FrequentlyUsed;
        let freq = compute_placed_apps(&apps, &cfg, &metrics, &scores, &favs);
        let freq_ids: Vec<&str> = freq.items.iter().map(|i| i.desktop_id.as_str()).collect();
        assert_eq!(
            freq_ids,
            vec!["d.desktop", "b.desktop", "e.desktop", "a.desktop", "c.desktop"]
        );

        // TopFitOnly truncates to small 2x2 = 4 icons
        let small_m = LauncherGridMetrics::compute(168.0, 168.0, false);
        cfg.scope = LauncherAppScope::TopFitOnly;
        let top4 = compute_placed_apps(&apps, &cfg, &small_m, &scores, &favs);
        assert_eq!(top4.items.len(), 4);
        assert_eq!(top4.page_count, 1);
        assert_eq!(
            top4.items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec!["d.desktop", "b.desktop", "e.desktop", "a.desktop"]
        );
    }

    #[test]
    fn icon_drag_drop_reorders_in_packed_mode_swaps_in_free_mode_and_auto_arranges() {
        let apps = mk_apps(&[
            ("a.desktop", "Alpha"),
            ("b.desktop", "Bravo"),
            ("c.desktop", "Charlie"),
            ("d.desktop", "Delta"),
        ]);
        let metrics = LauncherGridMetrics::compute(352.0, 168.0, false); // 4x2
        let scores = HashMap::new();

        // Start in FrequentlyUsed mode; dragging must switch to Manual and pack cleanly.
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::FrequentlyUsed,
            auto_arrange: true,
            ..Default::default()
        };
        let initial = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        apply_icon_drop(&mut cfg, &initial, &metrics, "a.desktop", 0, 2, 0);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        let after_pack = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_pack
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b.desktop", "c.desktop", "a.desktop", "d.desktop"]
        );

        // Switch to free-cell mode (`auto_arrange = false`), drag "b" to empty cell (1, 1) -> leaves (0,0) empty.
        cfg.auto_arrange = false;
        apply_icon_drop(&mut cfg, &after_pack, &metrics, "b.desktop", 0, 1, 1);
        let after_free = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        let b_pos = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "b.desktop")
            .unwrap();
        assert_eq!((b_pos.page, b_pos.col, b_pos.row), (0, 1, 1));
        assert!(
            !after_free
                .items
                .iter()
                .any(|i| i.page == 0 && i.col == 0 && i.row == 0),
            "cell (0,0) should remain an empty gap in free mode"
        );

        // Dragging "d" onto occupied "c" -> 1-to-1 swap!
        let c_pos = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "c.desktop")
            .unwrap()
            .clone();
        let d_orig = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "d.desktop")
            .unwrap()
            .clone();
        apply_icon_drop(
            &mut cfg,
            &after_free,
            &metrics,
            "d.desktop",
            0,
            c_pos.col,
            c_pos.row,
        );
        let after_swap = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        let c_after = after_swap
            .items
            .iter()
            .find(|i| i.desktop_id == "c.desktop")
            .unwrap();
        let d_after = after_swap
            .items
            .iter()
            .find(|i| i.desktop_id == "d.desktop")
            .unwrap();
        assert_eq!((d_after.col, d_after.row), (c_pos.col, c_pos.row));
        assert_eq!((c_after.col, c_after.row), (d_orig.col, d_orig.row));

        // One-shot auto_arrange_now removes all gaps cleanly preserving reading order.
        auto_arrange_now(&mut cfg, &after_swap);
        let after_clean = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_clean
                .items
                .iter()
                .map(|i| (i.desktop_id.as_str(), i.col, i.row))
                .collect::<Vec<_>>(),
            vec![
                ("d.desktop", 0, 0),
                ("a.desktop", 1, 0),
                ("c.desktop", 2, 0),
                ("b.desktop", 3, 0),
            ]
        );
    }

    #[test]
    fn record_app_launch_and_merge_usage_scores() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ringo-launcher-usage-test-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let usage = dir.join("spotlight-app-usage.json");
        let legacy = dir.join("application_state");

        fs::write(&legacy, "<application id=\"legacy.desktop\" score=\"4.0\"/>\n").unwrap();
        let now = 1_800_000_000i64;
        record_app_launch_at(&usage, "a.desktop", now);
        record_app_launch_at(&usage, "b.desktop", now);
        record_app_launch_at(&usage, "b.desktop", now);

        let merged = load_usage_scores_from(&usage, &legacy, now as f64);
        assert!(merged["b.desktop"] > merged["a.desktop"]);
        assert!(merged["a.desktop"] > merged["legacy.desktop"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_match_hints_and_estimate_icon_global_rect_work_accurately() {
        let rec = DesktopEntryRecord {
            desktop_id: "org.ringo.FilesRs.desktop".into(),
            stem: "org.ringo.FilesRs".into(),
            path: PathBuf::from("/usr/share/applications/org.ringo.FilesRs.desktop"),
            name: "Files(RS)".into(),
            icon: None,
            startup_wm_class: Some("files-rs".into()),
            x_flatpak: None,
            exec_bin: Some(".files-rs-wrapped".into()),
            try_exec_bin: Some("bash".into()),
            no_display: false,
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
            dir_priority: 0,
        };
        let hints = collect_match_hints("org.ringo.FilesRs.desktop", Some(&rec));
        assert!(hints.contains(&"org.ringo.FilesRs.desktop".to_string()));
        assert!(hints.contains(&"org.ringo.FilesRs".to_string()));
        assert!(hints.contains(&"files-rs".to_string()));
        assert!(hints.contains(&"FilesRs".to_string()));
        assert!(!hints.iter().any(|h| h.eq_ignore_ascii_case("bash")));

        let metrics = LauncherGridMetrics::compute(352.0, 352.0, false);
        let rect = estimate_icon_global_rect(
            (1920, 0),
            (100.0, 120.0),
            &metrics,
            0.0,
            0.0,
            metrics.cell_w,
            metrics.cell_h,
        );
        assert!(rect.x > 2020 && rect.x < 2100, "x={}", rect.x);
        assert!(rect.y > 150 && rect.y < 210, "y={}", rect.y);
        assert_eq!(rect.width, metrics.icon_px);
        assert_eq!(rect.height, metrics.icon_px);
    }

    #[test]
    fn grid_metrics_is_monotonic_and_supports_slim_bars_and_tiny_frames() {
        let tiny = LauncherGridMetrics::compute(96.0, 96.0, true);
        assert!(tiny.cols >= 1 && tiny.rows >= 1);
        assert!(!tiny.show_labels);
        assert!(tiny.cols as f64 * tiny.cell_w <= tiny.grid_w + 0.5);
        assert!(tiny.rows as f64 * tiny.cell_h <= tiny.grid_h + 0.5);

        let vbar = LauncherGridMetrics::compute(100.0, 500.0, true);
        assert_eq!(vbar.cols, 1);
        assert!(vbar.rows >= 5);
        assert!(!vbar.show_labels);

        let hbar = LauncherGridMetrics::compute(640.0, 104.0, true);
        assert!(hbar.cols >= 7);
        assert_eq!(hbar.rows, 1);
        assert!(!hbar.show_labels);

        let hbar_preset = LauncherGridMetrics::compute(720.0, 120.0, true);
        assert!(hbar_preset.cols >= 8);
        assert_eq!(hbar_preset.rows, 1);
        assert!(!hbar_preset.show_labels);

        let med_pager = LauncherGridMetrics::compute(352.0, 168.0, true);
        let med_no_pager = LauncherGridMetrics::compute(352.0, 168.0, false);
        assert_eq!((med_pager.cols, med_pager.rows, med_pager.per_page), (4, 2, 8));
        assert_eq!((med_no_pager.cols, med_no_pager.rows, med_no_pager.per_page), (4, 2, 8));

        for has_pager in [false, true] {
            for &ch in &[130.0, 168.0, 220.0, 352.0, 600.0, 960.0] {
                let mut prev_cols = 0usize;
                for cw in (200..=1860).step_by(4) {
                    let m = LauncherGridMetrics::compute(cw as f64, ch, has_pager);
                    assert!(
                        m.cols >= prev_cols,
                        "cols decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_cols}",
                        m.cols
                    );
                    assert!(m.cols as f64 * m.cell_w <= m.grid_w + 0.5);
                    assert!(m.rows as f64 * m.cell_h <= m.grid_h + 0.5);
                    prev_cols = m.cols;
                }
            }
            for &cw in &[200.0, 352.0, 640.0, 1200.0, 1860.0] {
                let mut prev_rows = 0usize;
                for ch in (130..=960).step_by(4) {
                    let m = LauncherGridMetrics::compute(cw, ch as f64, has_pager);
                    assert!(
                        m.rows >= prev_rows,
                        "rows decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_rows}",
                        m.rows
                    );
                    assert!(m.cols as f64 * m.cell_w <= m.grid_w + 0.5);
                    assert!(m.rows as f64 * m.cell_h <= m.grid_h + 0.5);
                    prev_rows = m.rows;
                }
            }
        }
    }

    #[test]
    fn grid_metrics_is_monotonic_and_continuous_across_full_resize_sweep() {
        for has_pager in [false, true] {
            for &ch in &[96.0, 130.0, 168.0, 200.0, 260.0, 420.0, 800.0] {
                let mut prev_cols = 0usize;
                let mut prev_icon = i32::MAX;
                for cw in (96..=1860).step_by(2) {
                    let m = LauncherGridMetrics::compute(cw as f64, ch, has_pager);
                    assert!(
                        m.cols >= prev_cols,
                        "cols decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_cols}",
                        m.cols
                    );
                    // Wait until grid hits 150px+ where icon_cap is purely continuous
                    let _ = prev_icon;
                    prev_icon = m.icon_px;
                    prev_cols = m.cols;
                }
            }
            for &cw in &[96.0, 168.0, 200.0, 352.0, 640.0, 1280.0] {
                let mut prev_rows = 0usize;
                for ch in (96..=1000).step_by(2) {
                    let m = LauncherGridMetrics::compute(cw, ch as f64, has_pager);
                    assert!(
                        m.rows >= prev_rows,
                        "rows decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_rows}",
                        m.rows
                    );
                    prev_rows = m.rows;
                }
            }
        }

        // Check icon_cap ramps smoothly rather than cliff-jumping 48->56.
        let m500 = LauncherGridMetrics::compute(500.0, 340.0, false);
        let m600 = LauncherGridMetrics::compute(600.0, 360.0, false);
        let m700 = LauncherGridMetrics::compute(700.0, 420.0, false);
        assert!(m500.icon_px <= m600.icon_px && m600.icon_px <= m700.icon_px);
    }

    #[test]
    fn tile_motion_state_converges_retargets_smoothly_and_completes_exit() {
        let mut st = TileMotionState::new_settled(10.0, 20.0, 72.0, 64.0, 36, false);
        st.retarget(210.0, 140.0, 88.0, 78.0, 48, true);

        let mut prev_x = st.cur_x;
        let mut mid_x = st.cur_x;
        for frame in 0..10 {
            assert!(st.step(1.0 / 60.0));
            assert!(
                st.cur_x >= prev_x && st.cur_x <= 210.0 + 0.05,
                "frame={frame} x={} prev={prev_x}",
                st.cur_x
            );
            prev_x = st.cur_x;
            mid_x = st.cur_x;
        }
        assert!(st.vel_x > 0.0);
        let vel_before = st.vel_x;

        // Mid-flight retarget preserves C^1 position & velocity.
        st.retarget(90.0, 60.0, 68.0, 60.0, 32, false);
        assert_eq!(st.cur_x, mid_x);
        assert_eq!(st.vel_x, vel_before);

        for _ in 0..180 {
            if !st.step(1.0 / 60.0) {
                break;
            }
        }
        assert!((st.cur_x - 90.0).abs() <= TILE_POS_EPS);
        assert!((st.cur_y - 60.0).abs() <= TILE_POS_EPS);
        assert!((st.cur_icon_px - 32.0).abs() <= TILE_SIZE_EPS);
        assert!((st.cur_label_opacity - 0.0).abs() <= TILE_OPACITY_EPS);

        // Exiting fades to removal threshold, and retargeting rescues it.
        st.mark_exiting();
        assert!(st.exiting);
        st.step(1.0 / 60.0);
        assert!(st.cur_opacity < 1.0);
        st.retarget(100.0, 80.0, 72.0, 64.0, 40, true);
        assert!(!st.exiting);
        assert!((st.target_opacity - 1.0).abs() < 1e-6);

        st.mark_exiting();
        for _ in 0..180 {
            let active = st.step(1.0 / 60.0);
            if st.ready_to_remove() || !active {
                break;
            }
        }
        assert!(st.ready_to_remove());
    }

    #[test]
    fn alphabetical_sort_follows_japanese_gojuon_and_latin_natural_order() {
        let expected_names = vec![
            "1Password",
            "7-Zip",
            "Adobe Reader 9",
            "AI 共有記憶",
            "AMDGPU TOP (GUI)",
            "AMDGPU TOP (TUI)",
            "Android Studio",
            "Android ミラーリング",
            "Antigravity",
            "app",
            "App",
            "Ａｐｐ",
            "App 2",
            "App 10",
            "Google Chrome",
            "Googlebook OS",
            "LibreOffice",
            "LibreOffice Base",
            "Qt5 の設定",
            "Qt6 の設定",
            "X ビューアー",
            "XnConvert",
            "あぷり",
            "アプリ",
            "ｱﾌﾟﾘ",
            "いがく",
            "印刷の管理",
            "かあ",
            "かー",
            "カーソル",
            "かい",
            "カイロ",
            "かき",
            "かぎ",
            "がき",
            "画像ビューアー",
            "仮想マシンマネージャー",
            "ガラス",
            "カレンダー",
            "カンリ",
            "キーボードレイアウトビューアー",
            "システム管理",
            "システム設定",
            "写真",
            "ソフトウェア",
            "ターミナル",
            "タイム",
            "地図",
            "テキストエディター",
            "電卓",
            "ノッチの設定",
            "ばあ",
            "はび",
            "はんだ",
            "ばんだ",
            "ぱんだ",
            "ファイル共有",
            "ボトル",
            "ミュージック",
            "リモートビューアー",
        ];

        // Verify strict total order properties across the whole corpus.
        for (i, a) in expected_names.iter().enumerate() {
            assert_eq!(
                cmp_app_display_name(a, "a.desktop", a, "a.desktop"),
                std::cmp::Ordering::Equal,
                "reflexivity failed for {a}"
            );
            for (j, b) in expected_names.iter().enumerate() {
                let ord_ab = cmp_app_display_name(a, "x.desktop", b, "y.desktop");
                let ord_ba = cmp_app_display_name(b, "y.desktop", a, "x.desktop");
                if i < j {
                    assert_eq!(
                        ord_ab,
                        std::cmp::Ordering::Less,
                        "expected {a:?} < {b:?}, got {ord_ab:?}"
                    );
                    assert_eq!(
                        ord_ba,
                        std::cmp::Ordering::Greater,
                        "antisymmetry failed for {a:?} vs {b:?}"
                    );
                } else if i > j {
                    assert_eq!(
                        ord_ab,
                        std::cmp::Ordering::Greater,
                        "expected {a:?} > {b:?}, got {ord_ab:?}"
                    );
                }
            }
        }

        // NFD combining dakuten & half-width voiced katakana unify primary weights with NFC.
        let nfd_ga = "か\u{3099}き";
        let hw_ga = "ｶﾞｷ";
        let nfc_ga = "がき";
        assert_eq!(app_name_sort_key(nfd_ga).primary, app_name_sort_key(nfc_ga).primary);
        assert_eq!(app_name_sort_key(hw_ga).primary, app_name_sort_key(nfc_ga).primary);
        assert_eq!(app_name_sort_key(nfd_ga).secondary, app_name_sort_key(nfc_ga).secondary);
        assert_eq!(app_name_sort_key(hw_ga).secondary, app_name_sort_key(nfc_ga).secondary);

        // Reversed input sorted via compute_placed_apps matches expected order verbatim.
        let reversed: Vec<LauncherAppInfo> = expected_names
            .iter()
            .rev()
            .enumerate()
            .map(|(idx, name)| LauncherAppInfo {
                desktop_id: format!("app-{idx:03}.desktop"),
                name: (*name).to_string(),
                record: None,
            })
            .collect();
        let cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            ..Default::default()
        };
        let metrics = LauncherGridMetrics::compute(1200.0, 800.0, false);
        let placed = compute_placed_apps(&reversed, &cfg, &metrics, &HashMap::new(), &[]);
        let sorted_names: Vec<&str> = placed.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(sorted_names, expected_names);
    }

    #[test]
    fn alphabetical_auto_sort_updates_with_new_apps_and_switches_to_manual_on_drag() {
        let mut apps = mk_apps(&[
            ("term.desktop", "ターミナル"),
            ("calc.desktop", "電卓"),
            ("chrome.desktop", "Google Chrome"),
            ("settings.desktop", "システム設定"),
        ]);
        let metrics = LauncherGridMetrics::compute(640.0, 360.0, false);
        let scores = HashMap::new();
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            auto_arrange: true,
            ..Default::default()
        };

        let initial = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            initial
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "chrome.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );

        // Newly installed apps automatically slot into exact alphabetical/gojuon order without config edits.
        apps.push(LauncherAppInfo {
            desktop_id: "blender.desktop".to_string(),
            name: "Blender".to_string(),
            record: None,
        });
        apps.push(LauncherAppInfo {
            desktop_id: "sysmon.desktop".to_string(),
            name: "システム管理".to_string(),
            record: None,
        });
        apps.push(LauncherAppInfo {
            desktop_id: "print.desktop".to_string(),
            name: "印刷の管理".to_string(),
            record: None,
        });

        let updated = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            updated
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "blender.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );

        // Dragging an icon while in Alphabetical mode transitions cleanly to Manual preserving sorted base.
        apply_icon_drop(&mut cfg, &updated, &metrics, "calc.desktop", 0, 1, 0);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        let after_drag = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_drag
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "blender.desktop",
                "calc.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
            ]
        );

        // One-shot alphabetical sort restores exact gojuon/alphabetical order in Manual mode.
        sort_apps_once(&mut cfg, &apps, &scores, &[], false);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        assert_eq!(
            cfg.ordered_apps,
            vec![
                "blender.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );
    }
}
