//! Shared per-application screen time data model, aggregation, persistence,
//! formatting, and widget contract used across `ringo-ui` and `system-settings`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_RETAINED_DAYS: usize = 30;
pub const STATE_SUBDIR: &str = "ringo";
pub const PERSISTENT_FILE: &str = "screen-time.json";
pub const LIVE_FILE: &str = "screen-time-live.json";
pub const RESET_FILE: &str = "screen-time-reset.json";
pub const WIDGET_KIND: &str = "screen-time";
pub const OTHER_COLOR_RGB: [u8; 3] = [142, 142, 147];

pub const PALETTE_RGB: [[u8; 3]; 8] = [
    [0x0a, 0x84, 0xff],
    [0x30, 0xd1, 0x58],
    [0xff, 0x9f, 0x0a],
    [0xbf, 0x5a, 0xf2],
    [0xff, 0x37, 0x5f],
    [0x64, 0xd2, 0xff],
    [0xff, 0xd6, 0x0a],
    [0x5e, 0x5c, 0xe6],
];

/// Returns `$XDG_STATE_HOME/ringo/screen-time.json` for a given state base path.
pub fn persistent_path(state_home: &Path) -> PathBuf {
    state_home.join(STATE_SUBDIR).join(PERSISTENT_FILE)
}

/// Resolves the user's persistent screen time file path via `XDG_STATE_HOME` or `$HOME/.local/state`.
pub fn default_persistent_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(persistent_path(&base))
}

/// Returns `$XDG_RUNTIME_DIR/ringo/screen-time-live.json` for a given runtime dir.
pub fn runtime_live_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(STATE_SUBDIR).join(LIVE_FILE)
}

/// Resolves the user's RAM-backed live screen time file path via `XDG_RUNTIME_DIR`.
pub fn default_runtime_live_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    Some(runtime_live_path(&base))
}

/// Returns `$XDG_STATE_HOME/ringo/screen-time-reset.json` for a given state base path.
pub fn reset_request_path(state_home: &Path) -> PathBuf {
    state_home.join(STATE_SUBDIR).join(RESET_FILE)
}

/// Resolves the reset request file path via `XDG_STATE_HOME` or `$HOME/.local/state`.
pub fn default_reset_request_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(reset_request_path(&base))
}

/// Formats `(year, month, day)` as canonical `YYYY-MM-DD`.
pub fn date_key_from_ymd(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Returns `true` if `year` is a Gregorian leap year.
pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Returns the number of days in Gregorian `month` (`1..=12`) of `year`.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns the previous Gregorian calendar date `(year, month, day)`.
pub fn prev_ymd(year: i32, month: u32, day: u32) -> (i32, u32, u32) {
    if day > 1 {
        return (year, month, day - 1);
    }
    if month > 1 {
        let pm = month - 1;
        return (year, pm, days_in_month(year, pm));
    }
    let py = year - 1;
    (py, 12, 31)
}

/// Returns the last `count` dates ending on `today` in chronological order (oldest -> today).
pub fn recent_dates(today: (i32, u32, u32), count: usize) -> Vec<(i32, u32, u32, String)> {
    if count == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    let mut cur = today;
    for _ in 0..count {
        out.push((cur.0, cur.1, cur.2, date_key_from_ymd(cur.0, cur.1, cur.2)));
        cur = prev_ymd(cur.0, cur.1, cur.2);
    }
    out.reverse();
    out
}

/// Returns the Japanese short weekday name (`"日"`..`"土"`) via Sakamoto's algorithm.
pub fn weekday_short_ja(year: i32, month: u32, day: u32) -> &'static str {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    const NAMES: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];
    let m = month.clamp(1, 12) as usize;
    let y = if m < 3 { year - 1 } else { year };
    let idx = (y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + T[m - 1] + day as i32)
        .rem_euclid(7) as usize;
    NAMES[idx]
}

/// Formats a duration in Japanese (`1時間24分`, `1時間`, `15分`, `42秒`).
pub fn format_duration_ja(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m > 0 {
            format!("{h}時間{m}分")
        } else {
            format!("{h}時間")
        }
    } else if secs >= 60 {
        let m = secs / 60;
        format!("{m}分")
    } else {
        format!("{secs}秒")
    }
}

/// Formats a live ticking duration with second resolution (`1時間04分09秒`, `5分12秒`, `42秒`).
pub fn format_duration_live_ja(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        format!("{h}時間{m:02}分{s:02}秒")
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m}分{s:02}秒")
    } else {
        format!("{secs}秒")
    }
}

/// Formats a compact duration suitable for tight widget columns and chart axes (`1h05m`, `15分`, `42秒`).
pub fn format_duration_compact_ja(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m > 0 {
            format!("{h}h{m:02}m")
        } else {
            format!("{h}h")
        }
    } else if secs >= 60 {
        let m = secs / 60;
        format!("{m}分")
    } else {
        format!("{secs}秒")
    }
}

/// Returns the deterministic chart color `[r, g, b]` for a 0-based rank index.
pub fn color_for_rank(rank: usize) -> [u8; 3] {
    PALETTE_RGB[rank % PALETTE_RGB.len()]
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMetadata {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

fn default_hourly_total() -> [u64; 24] {
    [0; 24]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyScreenTime {
    #[serde(default)]
    pub apps: BTreeMap<String, u64>,
    #[serde(default = "default_hourly_total")]
    pub hourly_total: [u64; 24],
    #[serde(default)]
    pub hourly_apps: BTreeMap<String, [u64; 24]>,
    #[serde(default)]
    pub activations: BTreeMap<String, u32>,
}

impl Default for DailyScreenTime {
    fn default() -> Self {
        Self {
            apps: BTreeMap::new(),
            hourly_total: [0; 24],
            hourly_apps: BTreeMap::new(),
            activations: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionInfo {
    pub app_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub session_secs: u64,
    #[serde(default)]
    pub updated_at_unix: i64,
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenTimeStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub updated_at_unix: i64,
    #[serde(default)]
    pub days: BTreeMap<String, DailyScreenTime>,
    #[serde(default)]
    pub app_meta: BTreeMap<String, AppMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<ActiveSessionInfo>,
}

impl Default for ScreenTimeStore {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            updated_at_unix: 0,
            days: BTreeMap::new(),
            app_meta: BTreeMap::new(),
            active: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetScope {
    Today,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenTimeResetRequest {
    pub requested_at_ms: i64,
    pub scope: ResetScope,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppUsageEntry {
    pub app_id: String,
    pub display_name: String,
    pub icon: Option<String>,
    pub seconds: u64,
    pub share: f64,
    pub activations: u32,
    pub is_active: bool,
    pub color_rgb: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackedBarSlot {
    pub label: String,
    pub date_key: Option<String>,
    pub total_secs: u64,
    pub segments: Vec<(String, [u8; 3], u64)>,
}

impl ScreenTimeStore {
    /// Records elapsed focus seconds and optional activation event for `(date_key, hour)`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_seconds(
        &mut self,
        date_key: &str,
        hour: usize,
        app_id: &str,
        display_name: &str,
        icon: Option<&str>,
        secs: u64,
        is_new_activation: bool,
        now_unix: i64,
    ) {
        if app_id.trim().is_empty() || date_key.trim().is_empty() {
            return;
        }
        let h = hour.min(23);
        let entry_meta = self
            .app_meta
            .entry(app_id.to_string())
            .or_insert_with(|| AppMetadata {
                name: display_name.to_string(),
                icon: icon.map(ToString::to_string),
            });
        if !display_name.trim().is_empty() {
            entry_meta.name = display_name.to_string();
        }
        if let Some(ic) = icon.filter(|s| !s.trim().is_empty()) {
            entry_meta.icon = Some(ic.to_string());
        }

        let day = self.days.entry(date_key.to_string()).or_default();
        if is_new_activation {
            let cnt = day.activations.entry(app_id.to_string()).or_insert(0);
            *cnt = cnt.saturating_add(1);
        }
        if secs > 0 {
            let app_secs = day.apps.entry(app_id.to_string()).or_insert(0);
            *app_secs = app_secs.saturating_add(secs);
            day.hourly_total[h] = day.hourly_total[h].saturating_add(secs);
            let per_hour = day
                .hourly_apps
                .entry(app_id.to_string())
                .or_insert([0; 24]);
            per_hour[h] = per_hour[h].saturating_add(secs);
        }
        self.updated_at_unix = now_unix;
        self.prune_old_days(MAX_RETAINED_DAYS);
    }

    /// Retains at most the latest `max_days` entries in `days` and removes orphaned metadata.
    pub fn prune_old_days(&mut self, max_days: usize) {
        if max_days == 0 {
            self.days.clear();
        } else {
            while self.days.len() > max_days {
                let Some(oldest_key) = self.days.keys().next().cloned() else {
                    break;
                };
                self.days.remove(&oldest_key);
            }
        }
        self.prune_orphaned_meta();
    }

    fn prune_orphaned_meta(&mut self) {
        let mut live_ids: HashSet<String> = HashSet::new();
        for day in self.days.values() {
            for id in day.apps.keys() {
                live_ids.insert(id.clone());
            }
            for id in day.activations.keys() {
                live_ids.insert(id.clone());
            }
        }
        if let Some(ref act) = self.active {
            live_ids.insert(act.app_id.clone());
        }
        self.app_meta.retain(|id, _| live_ids.contains(id));
    }

    /// Clears today's screen time data and resets the active session counter.
    pub fn reset_today(&mut self, today_key: &str, now_unix: i64) {
        self.days.remove(today_key);
        if let Some(ref mut act) = self.active {
            act.session_secs = 0;
            act.updated_at_unix = now_unix;
        }
        self.updated_at_unix = now_unix;
        self.prune_orphaned_meta();
    }

    /// Clears all stored screen time days, metadata, and active session info.
    pub fn reset_all(&mut self, now_unix: i64) {
        self.days.clear();
        self.app_meta.clear();
        self.active = None;
        self.updated_at_unix = now_unix;
    }

    /// Aggregates per-app totals across `date_keys`, sorted by duration descending.
    pub fn ranked_apps_for_dates(&self, date_keys: &[String]) -> Vec<AppUsageEntry> {
        let mut secs_by_app: HashMap<String, u64> = HashMap::new();
        let mut acts_by_app: HashMap<String, u32> = HashMap::new();

        for key in date_keys {
            let Some(day) = self.days.get(key) else {
                continue;
            };
            for (app_id, &secs) in &day.apps {
                if secs > 0 {
                    let cur = secs_by_app.entry(app_id.clone()).or_insert(0);
                    *cur = cur.saturating_add(secs);
                }
            }
            for (app_id, &cnt) in &day.activations {
                if cnt > 0 {
                    let cur = acts_by_app.entry(app_id.clone()).or_insert(0);
                    *cur = cur.saturating_add(cnt);
                }
            }
        }

        let active_id = self.active.as_ref().map(|a| a.app_id.as_str());
        if let Some(aid) = active_id {
            if !secs_by_app.contains_key(aid) && self.days.keys().any(|k| date_keys.contains(k)) {
                secs_by_app.entry(aid.to_string()).or_insert(0);
            }
        }

        let mut items: Vec<(String, u64, u32)> = secs_by_app
            .into_iter()
            .filter(|(id, secs)| *secs > 0 || active_id == Some(id.as_str()))
            .map(|(id, secs)| {
                let acts = acts_by_app.get(&id).copied().unwrap_or(0);
                (id, secs, acts)
            })
            .collect();

        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let total_secs: u64 = items.iter().map(|(_, s, _)| *s).sum();
        items
            .into_iter()
            .enumerate()
            .map(|(rank, (app_id, seconds, activations))| {
                let meta = self.app_meta.get(&app_id);
                let is_active = active_id == Some(app_id.as_str());
                let display_name = meta
                    .map(|m| m.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .or_else(|| {
                        self.active
                            .as_ref()
                            .filter(|a| a.app_id == app_id)
                            .map(|a| a.display_name.clone())
                    })
                    .unwrap_or_else(|| app_id.clone());
                let icon = meta.and_then(|m| m.icon.clone()).or_else(|| {
                    self.active
                        .as_ref()
                        .filter(|a| a.app_id == app_id)
                        .and_then(|a| a.icon.clone())
                });
                let share = if total_secs > 0 {
                    seconds as f64 / total_secs as f64
                } else {
                    0.0
                };
                AppUsageEntry {
                    app_id,
                    display_name,
                    icon,
                    seconds,
                    share,
                    activations,
                    is_active,
                    color_rgb: color_for_rank(rank),
                }
            })
            .collect()
    }

    /// Builds 24 hourly stacked bar slots (`0時`..`23時`) for `date_key`.
    pub fn hourly_stacked_slots(
        &self,
        date_key: &str,
        ranked_apps: &[AppUsageEntry],
        top_n: usize,
    ) -> Vec<StackedBarSlot> {
        let day = self.days.get(date_key);
        let top_apps: Vec<&AppUsageEntry> = ranked_apps.iter().take(top_n).collect();
        let mut slots = Vec::with_capacity(24);
        for hour in 0..24 {
            let mut segments = Vec::new();
            let mut top_sum = 0u64;
            let mut all_apps_hour_sum = 0u64;
            if let Some(d) = day {
                for arr in d.hourly_apps.values() {
                    all_apps_hour_sum = all_apps_hour_sum.saturating_add(arr[hour]);
                }
                for app in &top_apps {
                    let s = d
                        .hourly_apps
                        .get(&app.app_id)
                        .map(|arr| arr[hour])
                        .unwrap_or(0);
                    if s > 0 {
                        top_sum = top_sum.saturating_add(s);
                        segments.push((app.display_name.clone(), app.color_rgb, s));
                    }
                }
            }
            let recorded_total = day.map(|d| d.hourly_total[hour]).unwrap_or(0);
            let total_secs = recorded_total.max(all_apps_hour_sum).max(top_sum);
            if total_secs > top_sum {
                segments.push(("その他".to_string(), OTHER_COLOR_RGB, total_secs - top_sum));
            }
            slots.push(StackedBarSlot {
                label: format!("{hour}時"),
                date_key: Some(date_key.to_string()),
                total_secs,
                segments,
            });
        }
        slots
    }

    /// Builds multi-day stacked bar slots for `dates` (chronological order).
    pub fn daily_stacked_slots(
        &self,
        dates: &[(i32, u32, u32, String)],
        ranked_apps: &[AppUsageEntry],
        top_n: usize,
    ) -> Vec<StackedBarSlot> {
        let top_apps: Vec<&AppUsageEntry> = ranked_apps.iter().take(top_n).collect();
        let mut slots = Vec::with_capacity(dates.len());
        for (idx, &(year, month, day_num, ref key)) in dates.iter().enumerate() {
            let label = if idx + 1 == dates.len() {
                "今日".to_string()
            } else {
                format!("{month}/{day_num}({})", weekday_short_ja(year, month, day_num))
            };
            let day = self.days.get(key);
            let mut segments = Vec::new();
            let mut top_sum = 0u64;
            let mut total_secs = 0u64;
            if let Some(d) = day {
                for &s in d.apps.values() {
                    total_secs = total_secs.saturating_add(s);
                }
                for app in &top_apps {
                    let s = d.apps.get(&app.app_id).copied().unwrap_or(0);
                    if s > 0 {
                        top_sum = top_sum.saturating_add(s);
                        segments.push((app.display_name.clone(), app.color_rgb, s));
                    }
                }
            }
            total_secs = total_secs.max(top_sum);
            if total_secs > top_sum {
                segments.push(("その他".to_string(), OTHER_COLOR_RGB, total_secs - top_sum));
            }
            slots.push(StackedBarSlot {
                label,
                date_key: Some(key.clone()),
                total_secs,
                segments,
            });
        }
        slots
    }

    /// Collapses `ranked_apps` into top `top_n` donut chart slices plus optional `"その他"`.
    pub fn donut_segments(
        ranked_apps: &[AppUsageEntry],
        top_n: usize,
    ) -> Vec<(String, [u8; 3], u64)> {
        let mut out = Vec::new();
        let mut other_secs = 0u64;
        for (idx, app) in ranked_apps.iter().enumerate() {
            if app.seconds == 0 {
                continue;
            }
            if idx < top_n {
                out.push((app.display_name.clone(), app.color_rgb, app.seconds));
            } else {
                other_secs = other_secs.saturating_add(app.seconds);
            }
        }
        if other_secs > 0 {
            out.push(("その他".to_string(), OTHER_COLOR_RGB, other_secs));
        }
        out
    }

    /// Loads and deserializes a `ScreenTimeStore` from `path`.
    pub fn load_from_path(path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(path).ok()?;
        let mut parsed: Self = serde_json::from_str(&raw).ok()?;
        if parsed.version == 0 {
            parsed.version = SCHEMA_VERSION;
        }
        Some(parsed)
    }

    /// Loads whichever of `runtime_live_path` and `persistent_path` has the newer `updated_at_unix`.
    pub fn load_freshest(
        runtime_live_path: Option<&Path>,
        persistent_path: Option<&Path>,
    ) -> Self {
        let live = runtime_live_path.and_then(Self::load_from_path);
        let persist = persistent_path.and_then(Self::load_from_path);
        match (live, persist) {
            (Some(l), Some(p)) => {
                if l.updated_at_unix >= p.updated_at_unix {
                    l
                } else {
                    p
                }
            }
            (Some(l), None) => l,
            (None, Some(p)) => p,
            (None, None) => Self::default(),
        }
    }

    /// Atomically writes the store as JSON using a PID-suffixed temp file + rename.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        save_json_atomic(path, self)
    }
}

fn save_json_atomic<T: Serialize>(path: &Path, val: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json =
        serde_json::to_string(val).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("screen-time.json");
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
    if let Err(err) = fs::write(&tmp, json) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Atomically writes a reset request signal for `ringo-ui` to consume before writing.
pub fn write_reset_request(path: &Path, scope: ResetScope, now_ms: i64) -> io::Result<()> {
    let req = ScreenTimeResetRequest {
        requested_at_ms: now_ms,
        scope,
    };
    save_json_atomic(path, &req)
}

/// Reads and consumes a pending reset request file, returning `None` if absent or invalid.
pub fn take_reset_request(path: &Path) -> Option<ScreenTimeResetRequest> {
    let raw = fs::read_to_string(path).ok()?;
    let _ = fs::remove_file(path);
    serde_json::from_str(&raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_dates_handle_leap_years_and_weekdays() {
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2025));
        assert!(!is_leap_year(2100));
        assert!(is_leap_year(2000));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);

        assert_eq!(prev_ymd(2024, 3, 1), (2024, 2, 29));
        assert_eq!(prev_ymd(2026, 1, 1), (2025, 12, 31));
        assert_eq!(weekday_short_ja(2026, 12, 29), "火");

        let days = recent_dates((2024, 3, 2), 4);
        assert_eq!(
            days,
            vec![
                (2024, 2, 28, "2024-02-28".to_string()),
                (2024, 2, 29, "2024-02-29".to_string()),
                (2024, 3, 1, "2024-03-01".to_string()),
                (2024, 3, 2, "2024-03-02".to_string()),
            ]
        );
    }

    #[test]
    fn duration_formatters_cover_seconds_minutes_hours() {
        assert_eq!(format_duration_ja(0), "0秒");
        assert_eq!(format_duration_ja(59), "59秒");
        assert_eq!(format_duration_ja(60), "1分");
        assert_eq!(format_duration_ja(3600), "1時間");
        assert_eq!(format_duration_ja(5040), "1時間24分");

        assert_eq!(format_duration_live_ja(42), "42秒");
        assert_eq!(format_duration_live_ja(65), "1分05秒");
        assert_eq!(format_duration_live_ja(3661), "1時間01分01秒");

        assert_eq!(format_duration_compact_ja(18), "18秒");
        assert_eq!(format_duration_compact_ja(180), "3分");
        assert_eq!(format_duration_compact_ja(3600), "1h");
        assert_eq!(format_duration_compact_ja(3900), "1h05m");
    }

    #[test]
    fn recording_ranking_stacking_and_donut_aggregate_correctly() {
        let mut store = ScreenTimeStore::default();
        store.record_seconds(
            "2026-12-28",
            22,
            "org.mozilla.firefox.desktop",
            "Firefox",
            Some("firefox"),
            300,
            true,
            100,
        );
        store.record_seconds(
            "2026-12-29",
            9,
            "org.mozilla.firefox.desktop",
            "Firefox",
            None,
            1200,
            true,
            200,
        );
        store.record_seconds(
            "2026-12-29",
            9,
            "org.ringo.Terminal.desktop",
            "Ringo Terminal",
            Some("utilities-terminal"),
            600,
            true,
            201,
        );
        store.record_seconds(
            "2026-12-29",
            10,
            "code.desktop",
            "VS Code",
            Some("code"),
            180,
            true,
            202,
        );
        store.active = Some(ActiveSessionInfo {
            app_id: "org.mozilla.firefox.desktop".into(),
            display_name: "Firefox".into(),
            icon: Some("firefox".into()),
            session_secs: 45,
            updated_at_unix: 202,
        });

        let today_ranked = store.ranked_apps_for_dates(&["2026-12-29".to_string()]);
        assert_eq!(today_ranked.len(), 3);
        assert_eq!(today_ranked[0].app_id, "org.mozilla.firefox.desktop");
        assert_eq!(today_ranked[0].seconds, 1200);
        assert_eq!(today_ranked[0].color_rgb, PALETTE_RGB[0]);
        assert!(today_ranked[0].is_active);
        assert_eq!(today_ranked[0].icon.as_deref(), Some("firefox"));
        assert_eq!(today_ranked[1].app_id, "org.ringo.Terminal.desktop");
        assert_eq!(today_ranked[1].seconds, 600);
        assert_eq!(today_ranked[2].app_id, "code.desktop");
        assert_eq!(today_ranked[2].seconds, 180);

        let hourly = store.hourly_stacked_slots("2026-12-29", &today_ranked, 2);
        assert_eq!(hourly.len(), 24);
        assert_eq!(hourly[9].total_secs, 1800);
        assert_eq!(hourly[9].segments.len(), 2);
        assert_eq!(hourly[10].total_secs, 180);
        assert_eq!(hourly[10].segments, vec![("その他".to_string(), OTHER_COLOR_RGB, 180)]);

        let dates = recent_dates((2026, 12, 29), 2);
        let keys: Vec<String> = dates.iter().map(|d| d.3.clone()).collect();
        let week_ranked = store.ranked_apps_for_dates(&keys);
        assert_eq!(week_ranked[0].seconds, 1500);
        assert_eq!(week_ranked[0].activations, 2);

        let daily = store.daily_stacked_slots(&dates, &week_ranked, 2);
        assert_eq!(daily.len(), 2);
        assert_eq!(daily[0].label, "12/28(月)");
        assert_eq!(daily[0].total_secs, 300);
        assert_eq!(daily[1].label, "今日");
        assert_eq!(daily[1].total_secs, 1980);

        let donut = ScreenTimeStore::donut_segments(&today_ranked, 2);
        assert_eq!(donut.len(), 3);
        assert_eq!(donut[2], ("その他".to_string(), OTHER_COLOR_RGB, 180));
    }

    #[test]
    fn prune_and_reset_clean_up_days_and_metadata() {
        let mut store = ScreenTimeStore::default();
        for d in 1..=35 {
            let key = format!("2026-12-{d:02}");
            let app = format!("app-{d}.desktop");
            store.record_seconds(&key, 12, &app, &app, None, 10, true, d as i64);
        }
        assert_eq!(store.days.len(), MAX_RETAINED_DAYS);
        assert!(!store.days.contains_key("2026-12-01"));
        assert!(!store.app_meta.contains_key("app-1.desktop"));
        assert!(store.days.contains_key("2026-12-35"));

        store.reset_today("2026-12-35", 99);
        assert!(!store.days.contains_key("2026-12-35"));
        assert!(!store.app_meta.contains_key("app-35.desktop"));
        assert_eq!(store.updated_at_unix, 99);

        store.reset_all(120);
        assert!(store.days.is_empty());
        assert!(store.app_meta.is_empty());
        assert!(store.active.is_none());
        assert_eq!(store.updated_at_unix, 120);
    }

    #[test]
    fn atomic_save_load_freshest_and_reset_request_round_trip() {
        let dir = std::env::temp_dir().join(format!("ringo-st-common-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let live_p = runtime_live_path(&dir);
        let persist_p = persistent_path(&dir);
        let reset_p = reset_request_path(&dir);

        let mut old_store = ScreenTimeStore::default();
        old_store.record_seconds("2026-12-29", 8, "a", "App A", None, 10, true, 100);
        old_store.save_atomic(&persist_p).unwrap();

        let mut new_store = ScreenTimeStore::default();
        new_store.record_seconds("2026-12-29", 8, "a", "App A", None, 42, true, 200);
        new_store.save_atomic(&live_p).unwrap();

        let loaded = ScreenTimeStore::load_freshest(Some(&live_p), Some(&persist_p));
        assert_eq!(loaded.updated_at_unix, 200);
        assert_eq!(loaded.days["2026-12-29"].apps["a"], 42);

        write_reset_request(&reset_p, ResetScope::Today, 12345).unwrap();
        let req = take_reset_request(&reset_p).unwrap();
        assert_eq!(req.scope, ResetScope::Today);
        assert_eq!(req.requested_at_ms, 12345);
        assert!(take_reset_request(&reset_p).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
