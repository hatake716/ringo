//! Authentic iPod Classic-style media player & playlist browser desktop widget (`kind = "ipod"`).
//!
//! Connects directly to the Ringo Music app backend (`cliamp.service` Unix socket
//! `~/.config/cliamp/cliamp.sock` + Music app state `~/.local/state/cliamp-music/state.json`
//! and `spotify-imports.json`) to browse & play registered playlists (`この PC`, `保存済み`,
//! `Spotify`, `cliamp radio`, etc.) and control playback via an interactive Click Wheel.
//!
//! Supports `small` (`168x168`), `medium` (`352x168`), and `large` (`352x352`) layouts in both
//! Liquid Glass (`default`) and 16-bit Pixel Art (`pixel-art`) widget styles.

use chrono::Local;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::AppearanceMode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::f64::consts::{PI, TAU};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::glass::trim_process_heap;
use crate::pixel_widgets::{
    macos9_palette, mix_u8, rect_f, rgb_f, snapshot_mac9_bevel_rect, snapshot_mac9_fluted_bar,
    snapshot_mac9_outline, WidgetRenderStyle, PIXEL_STEP,
};
use crate::sysinfo;

const VOLUME_MIN_DB: f64 = -30.0;
const VOLUME_MAX_DB: f64 = 6.0;
const VOLUME_STEP_DB: f64 = 1.5;

const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(3);
const CATALOG_IO_TIMEOUT: Duration = Duration::from_secs(18);
const MAX_IPC_BYTES: usize = 8 * 1024 * 1024;
const ART_MAX_BYTES: usize = 4 * 1024 * 1024;
const ART_FIT_PX: i32 = 160;
const ART_MAX_CACHE: usize = 24;

const ROTARY_ENGAGE_RAD: f64 = 0.16;
const ROTARY_STEP_RAD: f64 = 0.34;
const OVERLAY_DURATION: Duration = Duration::from_millis(1800);
const SLIDE_DURATION_SECS: f64 = 0.18;

static CFG_REV: AtomicU64 = AtomicU64::new(1);
static CFG_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

// ---------------------------------------------------------------------------
// Per-widget configuration & chassis finishes

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum IpodFinish {
    #[default]
    Silver,
    Black,
    White,
    Glass,
}

impl IpodFinish {
    pub const ALL: [Self; 4] = [Self::Silver, Self::Black, Self::White, Self::Glass];

    pub const fn label_ja(self) -> &'static str {
        match self {
            Self::Silver => "クラシックシルバー",
            Self::Black => "ブラック",
            Self::White => "ホワイト",
            Self::Glass => "アクセント連動",
        }
    }

    pub const fn short_label_ja(self) -> &'static str {
        match self {
            Self::Silver => "銀",
            Self::Black => "黒",
            Self::White => "白",
            Self::Glass => "彩",
        }
    }

    pub const fn css_class(self) -> &'static str {
        match self {
            Self::Silver => "ipod-finish-silver",
            Self::Black => "ipod-finish-black",
            Self::White => "ipod-finish-white",
            Self::Glass => "ipod-finish-glass",
        }
    }

    pub const fn cycle(self) -> Self {
        match self {
            Self::Silver => Self::Black,
            Self::Black => Self::White,
            Self::White => Self::Glass,
            Self::Glass => Self::Silver,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IpodWidgetConfig {
    pub finish: IpodFinish,
}

fn config_file_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ringo").join("ipod-widgets.json")
}

fn read_all_configs_locked() -> HashMap<String, IpodWidgetConfig> {
    let path = config_file_path();
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<String, IpodWidgetConfig>>(&s).ok())
        .unwrap_or_default()
}

fn write_all_configs_locked(map: &HashMap<String, IpodWidgetConfig>) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn ipod_config_revision() -> u64 {
    CFG_REV.load(Ordering::Acquire)
}

pub fn load_ipod_config(widget_id: &str) -> IpodWidgetConfig {
    let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_all_configs_locked()
        .get(widget_id)
        .cloned()
        .unwrap_or_default()
}

pub fn save_ipod_config(widget_id: &str, cfg: &IpodWidgetConfig) {
    {
        let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = read_all_configs_locked();
        map.insert(widget_id.to_string(), cfg.clone());
        write_all_configs_locked(&map);
    }
    CFG_REV.fetch_add(1, Ordering::Release);
}

pub fn delete_ipod_config(widget_id: &str) {
    let removed = {
        let _guard = CFG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = read_all_configs_locked();
        let ex = map.remove(widget_id).is_some();
        if ex {
            write_all_configs_locked(&map);
        }
        ex
    };
    if removed {
        CFG_REV.fetch_add(1, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Data types & pure protocol helpers

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpodPlaylistEntry {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub source_label: String,
    pub owner: String,
    pub track_count: i64,
    pub cover_url: String,
    pub is_local_import: bool,
    pub auto_sync: bool,
}

impl IpodPlaylistEntry {
    pub fn subtitle_text(&self) -> String {
        let mut parts = Vec::new();
        if !self.source_label.is_empty() {
            parts.push(self.source_label.clone());
        }
        if self.track_count > 0 {
            parts.push(format!("{} 曲", self.track_count));
        } else if !self.owner.is_empty() {
            parts.push(self.owner.clone());
        }
        if self.auto_sync {
            parts.push("自動同期".to_string());
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IpodTrackEntry {
    pub path: String,
    pub path_raw: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: i64,
    pub live: bool,
    pub art_url: String,
    pub raw_json: Value,
}

impl IpodTrackEntry {
    pub fn display_title(&self) -> String {
        let t = self.title.trim();
        if !t.is_empty() {
            return t.to_string();
        }
        let path = self.path.trim();
        if youtube_id_of(path).is_some() {
            return "YouTube の動画".to_string();
        }
        if path.starts_with("http://") || path.starts_with("https://") {
            let tail = path
                .split(['?', '#'])
                .next()
                .unwrap_or(path)
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("");
            let decoded = percent_decode_str_lossy(tail);
            if !decoded.is_empty() {
                return decoded;
            }
            return path.to_string();
        }
        let local = path.strip_prefix("file://").map(percent_decode_str_lossy).unwrap_or_else(|| path.to_string());
        Path::new(&local)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| if path.is_empty() { "再生中の曲".to_string() } else { path.to_string() })
    }

    pub fn display_artist(&self) -> String {
        let a = self.artist.trim();
        if !a.is_empty() {
            return a.to_string();
        }
        let alb = self.album.trim();
        if !alb.is_empty() {
            return alb.to_string();
        }
        if self.live {
            "ライブストリーム".to_string()
        } else {
            "アーティスト不明".to_string()
        }
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        let k1 = if !self.path_raw.is_empty() {
            self.path_raw.as_str()
        } else {
            self.path.as_str()
        };
        let k2 = if !other.path_raw.is_empty() {
            other.path_raw.as_str()
        } else {
            other.path.as_str()
        };
        !k1.is_empty() && k1 == k2
    }
}

#[derive(Debug, Clone)]
pub struct IpodPlaybackStatus {
    pub connected: bool,
    pub state: String,
    pub buffering: bool,
    pub position: f64,
    pub duration: f64,
    pub volume_db: f64,
    pub index: i64,
    pub total: i64,
    pub gen: i64,
    pub shuffle: bool,
    pub repeat: String,
    pub speed: f64,
    pub seekable: bool,
    pub source_provider: String,
    pub source_id: String,
    pub source_name: String,
    pub track: Option<IpodTrackEntry>,
    pub playback_error: String,
    pub stamp: Instant,
}

impl Default for IpodPlaybackStatus {
    fn default() -> Self {
        Self {
            connected: false,
            state: "offline".to_string(),
            buffering: false,
            position: 0.0,
            duration: 0.0,
            volume_db: -20.0,
            index: -1,
            total: 0,
            gen: 0,
            shuffle: false,
            repeat: "off".to_string(),
            speed: 1.0,
            seekable: false,
            source_provider: String::new(),
            source_id: String::new(),
            source_name: String::new(),
            track: None,
            playback_error: String::new(),
            stamp: Instant::now(),
        }
    }
}

pub(crate) fn ipod_status_changed(prev: &IpodPlaybackStatus, next: &IpodPlaybackStatus) -> bool {
    if prev.connected != next.connected
        || prev.state != next.state
        || prev.buffering != next.buffering
        || prev.index != next.index
        || prev.total != next.total
        || prev.gen != next.gen
        || prev.shuffle != next.shuffle
        || prev.repeat != next.repeat
        || prev.seekable != next.seekable
        || prev.source_provider != next.source_provider
        || prev.source_id != next.source_id
        || prev.source_name != next.source_name
        || prev.playback_error != next.playback_error
        || prev.track != next.track
        || (prev.duration - next.duration).abs() > 0.25
        || (prev.speed - next.speed).abs() > 0.01
        || (prev.volume_db * 10.0).round() != (next.volume_db * 10.0).round()
    {
        return true;
    }

    if prev.state == "playing" && !prev.buffering {
        let dt = next.stamp.saturating_duration_since(prev.stamp).as_secs_f64();
        let speed = if prev.speed > 0.0 && prev.speed.is_finite() {
            prev.speed
        } else {
            1.0
        };
        let mut expected = prev.position + dt * speed;
        let is_live = prev.track.as_ref().is_some_and(|t| t.live);
        if prev.duration > 0.0 && !is_live {
            expected = expected.min(prev.duration);
        }
        (next.position - expected).abs() > 1.2
    } else {
        (prev.position - next.position).abs() > 0.25
    }
}

impl IpodPlaybackStatus {
    pub fn interpolated_position(&self) -> f64 {
        if self.state != "playing" || self.buffering {
            return self.position.max(0.0);
        }
        let speed = if self.speed > 0.0 && self.speed.is_finite() {
            self.speed
        } else {
            1.0
        };
        let mut pos = self.position + self.stamp.elapsed().as_secs_f64() * speed;
        let is_live = self.track.as_ref().is_some_and(|t| t.live);
        if self.duration > 0.0 && !is_live {
            pos = pos.min(self.duration);
        }
        pos.max(0.0)
    }

    pub fn effective_duration(&self) -> f64 {
        if self.duration > 0.0 && self.duration.is_finite() {
            return self.duration;
        }
        self.track
            .as_ref()
            .map(|t| t.duration.max(0) as f64)
            .unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct IpodHubSnapshot {
    pub revision: u64,
    pub status: IpodPlaybackStatus,
    pub playlists: Vec<IpodPlaylistEntry>,
    pub playlists_loading: bool,
    pub playlists_error: Option<String>,
    pub queue_tracks: Vec<IpodTrackEntry>,
    pub queue_index: i64,
    pub history_tracks: Vec<IpodTrackEntry>,
    pub track_cache: HashMap<(String, String), Vec<IpodTrackEntry>>,
    pub loading_playlist: Option<(String, String)>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SpotifyImportMeta {
    pub id: String,
    pub kind: String,
    pub url: String,
    pub cover: String,
    pub count: i64,
    pub auto_sync: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SpotifyImportsIndex {
    pub tracks: HashMap<String, String>,
    pub playlists: HashMap<String, SpotifyImportMeta>,
}

impl SpotifyImportsIndex {
    pub fn from_value(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(tr) = v.get("tracks").and_then(Value::as_object) {
            for (k, val) in tr {
                if let Some(sid) = val.as_str() {
                    if !k.is_empty() && !sid.is_empty() {
                        out.tracks.insert(k.clone(), sid.to_string());
                    }
                }
            }
        }
        if let Some(pls) = v.get("playlists").and_then(Value::as_object) {
            for (name, val) in pls {
                let Some(obj) = val.as_object() else {
                    continue;
                };
                out.playlists.insert(
                    name.clone(),
                    SpotifyImportMeta {
                        id: obj.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                        kind: obj.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
                        url: obj.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
                        cover: obj.get("cover").and_then(Value::as_str).unwrap_or("").to_string(),
                        count: obj.get("count").and_then(Value::as_i64).unwrap_or(0),
                        auto_sync: obj.get("auto_sync").and_then(Value::as_bool).unwrap_or(false),
                    },
                );
            }
        }
        out
    }
}

pub fn default_socket_path() -> String {
    if let Ok(path) = std::env::var("CLIAMP_MUSIC_SOCKET") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.config/cliamp/cliamp.sock")
}

pub fn default_music_state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").unwrap_or_default();
    let root = if Path::new(&base).is_absolute() {
        PathBuf::from(base)
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
    };
    root.join("cliamp-music")
}

fn default_cliamp_config_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CLIAMP_CONFIG_DIR") {
        let t = d.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".config")
        .join("cliamp")
}

pub fn load_spotify_imports_index(state_dir: &Path) -> SpotifyImportsIndex {
    let path = state_dir.join("spotify-imports.json");
    let Ok(bytes) = fs::read(path) else {
        return SpotifyImportsIndex::default();
    };
    if bytes.len() > MAX_IPC_BYTES {
        return SpotifyImportsIndex::default();
    }
    serde_json::from_slice::<Value>(&bytes)
        .map(|v| SpotifyImportsIndex::from_value(&v))
        .unwrap_or_default()
}

fn load_music_state_json(state_dir: &Path) -> Value {
    let path = state_dir.join("state.json");
    let Ok(bytes) = fs::read(path) else {
        return json!({});
    };
    if bytes.len() > MAX_IPC_BYTES {
        return json!({});
    }
    serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}))
}

fn is_spotify_id(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_youtube_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn percent_decode_str_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn split_url(url: &str) -> Option<(&str, &str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host_raw = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("");
    let host = host_raw.strip_prefix("www.").unwrap_or(host_raw);
    let without_frag = path_and_query.split('#').next().unwrap_or(path_and_query);
    let (path, query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, q),
        None => (without_frag, ""),
    };
    Some((scheme, host, path, query))
}

pub fn youtube_id_of(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let (scheme, host, path, query) = split_url(trimmed)?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return None;
    }
    let host_low = host.to_ascii_lowercase();
    let mut video = String::new();
    if host_low == "youtu.be" {
        video = path
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
    } else if matches!(
        host_low.as_str(),
        "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtube-nocookie.com"
    ) {
        if path.trim_end_matches('/') == "/watch" {
            for pair in query.split('&') {
                if let Some(val) = pair.strip_prefix("v=") {
                    video = val.to_string();
                    break;
                }
            }
        } else {
            let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
            if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live" | "v") {
                video = segs[1].to_string();
            }
        }
    }
    if is_youtube_id(&video) {
        Some(video)
    } else {
        None
    }
}

pub fn restore_track_json(raw: &Value, imports: &SpotifyImportsIndex) -> Value {
    let mut track = raw.clone();
    let path = track.get("path").and_then(Value::as_str).unwrap_or("");
    if !path.starts_with("ytsearch1:") {
        return track;
    }
    let Some(sid) = imports.tracks.get(path) else {
        return track;
    };
    if !is_spotify_id(sid) {
        return track;
    }
    let mut meta = track
        .get("meta")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let existing = meta.get("spotify.id").and_then(Value::as_str).unwrap_or("");
    if existing.is_empty() {
        meta.insert("spotify.id".into(), json!(sid));
        meta.insert("spotify.bridge".into(), json!("youtube"));
        if let Some(obj) = track.as_object_mut() {
            obj.insert("meta".into(), Value::Object(meta));
        }
    }
    track
}

pub fn resolve_track_art_url(track: &Value) -> String {
    let meta = track.get("meta").and_then(Value::as_object);
    let art = meta
        .and_then(|m| m.get("art"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if art.starts_with("https://") || art.starts_with("http://") || art.starts_with("file://") {
        return art.to_string();
    }
    if art.starts_with('/') {
        return format!("file://{art}");
    }

    let path = track.get("path").and_then(Value::as_str).unwrap_or("").trim();
    let mut sid = meta
        .and_then(|m| m.get("spotify.id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if let Some(rest) = path.strip_prefix("spotify:track:") {
        sid = rest.trim().to_string();
    }
    if let Some((_, host, url_path, _)) = split_url(path) {
        if host.eq_ignore_ascii_case("open.spotify.com") {
            let segs: Vec<&str> = url_path.split('/').filter(|s| !s.is_empty()).collect();
            if let Some(pos) = segs.iter().position(|&s| s == "track") {
                if let Some(&id) = segs.get(pos + 1) {
                    sid = id.to_string();
                }
            }
        }
    }
    if is_spotify_id(&sid) {
        return format!("https://open.spotify.com/oembed?url=https://open.spotify.com/track/{sid}");
    }
    if let Some(vid) = youtube_id_of(path) {
        return format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg");
    }

    let local = path
        .strip_prefix("file://")
        .map(percent_decode_str_lossy)
        .unwrap_or_else(|| path.to_string());
    if Path::new(&local).is_absolute() {
        if let Some(parent) = Path::new(&local).parent() {
            for name in [
                "cover.jpg",
                "cover.png",
                "folder.jpg",
                "folder.png",
                "front.jpg",
                "Cover.jpg",
                "Folder.jpg",
                "AlbumArt.jpg",
            ] {
                let candidate = parent.join(name);
                if candidate.is_file() {
                    return format!("file://{}", candidate.display());
                }
            }
        }
    }
    String::new()
}

pub fn parse_track_entry(raw: &Value, imports: &SpotifyImportsIndex) -> IpodTrackEntry {
    let restored = restore_track_json(raw, imports);
    let path = restored
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let path_raw = restored
        .get("path_raw")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = restored
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let artist = restored
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let album = restored
        .get("album")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let duration = restored
        .get("duration")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let live = restored
        .get("live")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let art_url = resolve_track_art_url(&restored);
    IpodTrackEntry {
        path,
        path_raw,
        title,
        artist,
        album,
        duration,
        live,
        art_url,
        raw_json: restored,
    }
}

pub fn parse_status_response(val: &Value, imports: &SpotifyImportsIndex) -> IpodPlaybackStatus {
    let state = val
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("stopped")
        .trim()
        .to_ascii_lowercase();
    let buffering = val
        .get("buffering")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = val
        .get("position")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .max(0.0);
    let duration = val
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .max(0.0);
    let volume_db = val
        .get("volume")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(-20.0)
        .clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
    let index = val.get("index").and_then(Value::as_i64).unwrap_or(-1);
    let total = val.get("total").and_then(Value::as_i64).unwrap_or(0);
    let gen = val.get("gen").and_then(Value::as_i64).unwrap_or(0);
    let shuffle = val.get("shuffle").and_then(Value::as_bool).unwrap_or(false);
    let repeat = val
        .get("repeat")
        .and_then(Value::as_str)
        .unwrap_or("off")
        .trim()
        .to_ascii_lowercase();
    let speed = val
        .get("speed")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let seekable = val.get("seekable").and_then(Value::as_bool).unwrap_or(false);
    let src = val.get("source").and_then(Value::as_object);
    let source_provider = src
        .and_then(|m| m.get("provider"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let source_id = src
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let source_name = src
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let track = val
        .get("track")
        .filter(|t| t.is_object())
        .map(|t| parse_track_entry(t, imports));
    let playback_error = val
        .get("playback_error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    IpodPlaybackStatus {
        connected: true,
        state: if state.is_empty() {
            "stopped".to_string()
        } else {
            state
        },
        buffering,
        position,
        duration,
        volume_db,
        index,
        total,
        gen,
        shuffle,
        repeat,
        speed,
        seekable,
        source_provider,
        source_id,
        source_name,
        track,
        playback_error,
        stamp: Instant::now(),
    }
}

fn provider_display_label(key: &str, name: &str) -> String {
    match key {
        "local" => "この PC".to_string(),
        "spotify" => "Spotify".to_string(),
        "cliamp" => "cliamp radio".to_string(),
        "radio" => "ラジオ".to_string(),
        "youtube" | "ytmusic" | "yt" => "YouTube".to_string(),
        _ if !name.trim().is_empty() => name.trim().to_string(),
        _ => key.to_string(),
    }
}

pub fn merge_music_playlists(
    local: &[Value],
    saved_state_json: &Value,
    provider_lists: &[(String, String, Vec<Value>)],
    imports: &SpotifyImportsIndex,
) -> Vec<IpodPlaylistEntry> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    // 1. Local ("この PC") playlists (excluding "Recently Played")
    for raw in local {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let id = obj.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let raw_name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
        let name = if raw_name.is_empty() { id } else { raw_name };
        if id.is_empty() || id == "Recently Played" || name == "Recently Played" {
            continue;
        }
        let key = ("local".to_string(), id.to_string());
        if !seen.insert(key) {
            continue;
        }
        let imp = imports.playlists.get(id).or_else(|| imports.playlists.get(name));
        let raw_count = obj.get("track_count").and_then(Value::as_i64).unwrap_or(0);
        let track_count = if raw_count > 0 {
            raw_count
        } else {
            imp.map(|m| m.count).unwrap_or(0)
        };
        let cover_url = imp.map(|m| m.cover.clone()).unwrap_or_default();
        let is_local_import = imp.is_some();
        let auto_sync = imp.is_some_and(|m| m.auto_sync);
        let source_label = if is_local_import {
            "この PC · Spotify".to_string()
        } else {
            "この PC".to_string()
        };
        out.push(IpodPlaylistEntry {
            provider: "local".to_string(),
            id: id.to_string(),
            name: name.to_string(),
            source_label,
            owner: String::new(),
            track_count,
            cover_url,
            is_local_import,
            auto_sync,
        });
    }

    // 2. Saved playlists from music-rs state.json ("保存済み")
    if let Some(saved_arr) = saved_state_json.get("saved_playlists").and_then(Value::as_array) {
        for raw in saved_arr {
            let Some(obj) = raw.as_object() else {
                continue;
            };
            let provider = obj
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let name = if raw_name.is_empty() {
                id.clone()
            } else {
                raw_name.to_string()
            };
            if provider.is_empty() || id.is_empty() || id == "Recently Played" {
                continue;
            }
            if !seen.insert((provider.clone(), id.clone())) {
                continue;
            }
            let owner = obj
                .get("owner")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let track_count = obj.get("track_count").and_then(Value::as_i64).unwrap_or(0);
            let mut cover_url = obj
                .get("image")
                .or_else(|| obj.get("cover"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if cover_url.is_empty() && provider == "spotify" && is_spotify_id(&id) {
                cover_url =
                    format!("https://open.spotify.com/oembed?url=https://open.spotify.com/playlist/{id}");
            }
            out.push(IpodPlaylistEntry {
                provider: provider.clone(),
                id,
                name,
                source_label: format!("保存済み · {}", provider_display_label(&provider, "")),
                owner,
                track_count,
                cover_url,
                is_local_import: false,
                auto_sync: false,
            });
        }
    }

    // 3. Registered provider playlists (Spotify first, other non-radio providers, cliamp radio last)
    let mut ordered_refs: Vec<&(String, String, Vec<Value>)> = provider_lists
        .iter()
        .filter(|(k, _, _)| k == "spotify")
        .collect();
    for item in provider_lists {
        if item.0 != "spotify" && item.0 != "cliamp" && item.0 != "local" && item.0 != "radio" {
            ordered_refs.push(item);
        }
    }
    for item in provider_lists {
        if item.0 == "cliamp" {
            ordered_refs.push(item);
        }
    }

    for (pkey, pname, list) in ordered_refs {
        let src_lbl = provider_display_label(pkey, pname);
        for raw in list {
            let Some(obj) = raw.as_object() else {
                continue;
            };
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let name = if raw_name.is_empty() {
                id.clone()
            } else {
                raw_name.to_string()
            };
            if id.is_empty() || id == "Recently Played" || name == "Recently Played" {
                continue;
            }
            if !seen.insert((pkey.clone(), id.clone())) {
                continue;
            }
            let owner = obj
                .get("owner")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let track_count = obj.get("track_count").and_then(Value::as_i64).unwrap_or(0);
            let mut cover_url = obj
                .get("image")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if cover_url.is_empty() && pkey == "spotify" && is_spotify_id(&id) {
                cover_url =
                    format!("https://open.spotify.com/oembed?url=https://open.spotify.com/playlist/{id}");
            }
            out.push(IpodPlaylistEntry {
                provider: pkey.clone(),
                id,
                name,
                source_label: src_lbl.clone(),
                owner,
                track_count,
                cover_url,
                is_local_import: false,
                auto_sync: false,
            });
        }
    }

    out
}

/// Pure-Rust string scan locating `<script ... id="__NEXT_DATA__" ...>...</script>` without regex.
pub fn extract_next_data_json(html: &str) -> Option<&str> {
    let lower = html.to_ascii_lowercase();
    let mut search_pos = 0usize;
    while let Some(rel) = lower[search_pos..].find("<script") {
        let tag_start = search_pos + rel;
        let Some(tag_end_rel) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel;
        let open_tag = &html[tag_start..=tag_end];
        if open_tag.contains("id=\"__NEXT_DATA__\"") || open_tag.contains("id='__NEXT_DATA__'") {
            let content_start = tag_end + 1;
            let close_rel = lower[content_start..].find("</script>")?;
            return Some(html[content_start..content_start + close_rel].trim());
        }
        search_pos = tag_end + 1;
    }
    None
}

pub fn parse_spotify_embed_tracks(html: &str) -> Result<Vec<IpodTrackEntry>, String> {
    let json_text = extract_next_data_json(html)
        .ok_or_else(|| "Spotify 公開ページに __NEXT_DATA__ が見つかりません".to_string())?;
    let data: Value = serde_json::from_str(json_text)
        .map_err(|e| format!("Spotify 公開データの解析に失敗しました: {e}"))?;
    let entity = data
        .pointer("/props/pageProps/state/data/entity")
        .and_then(Value::as_object)
        .ok_or_else(|| "Spotify プレイリスト情報が見つかりません".to_string())?;
    let kind = entity
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("playlist")
        .to_ascii_lowercase();
    let album_name = if kind == "album" {
        entity
            .get("name")
            .or_else(|| entity.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    };
    let items = entity
        .get("trackList")
        .and_then(Value::as_array)
        .ok_or_else(|| "Spotify トラック一覧が見つかりません".to_string())?;

    let empty_imports = SpotifyImportsIndex::default();
    let mut tracks = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let uri = obj.get("uri").and_then(Value::as_str).unwrap_or("");
        let Some(tid) = uri.strip_prefix("spotify:track:") else {
            continue;
        };
        if !is_spotify_id(tid) {
            continue;
        }
        let title = obj.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let artist_raw = obj
            .get("subtitle")
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace(",\u{00a0}", ", ")
            .replace('\u{00a0}', " ");
        let artist = artist_raw.trim();
        if title.is_empty() && artist.is_empty() {
            continue;
        }
        let dur_ms = obj.get("duration").and_then(Value::as_i64).unwrap_or(0);
        let duration = if dur_ms > 0 { dur_ms / 1000 } else { 0 };
        let mut wire = Map::new();
        wire.insert("path".to_string(), json!(format!("spotify:track:{tid}")));
        wire.insert("title".to_string(), json!(title));
        wire.insert("artist".to_string(), json!(artist));
        if !album_name.is_empty() {
            wire.insert("album".to_string(), json!(album_name));
        }
        if duration > 0 {
            wire.insert("duration".to_string(), json!(duration));
        }
        let mut meta = Map::new();
        meta.insert("spotify.id".to_string(), json!(tid));
        wire.insert("meta".to_string(), Value::Object(meta));
        tracks.push(parse_track_entry(&Value::Object(wire), &empty_imports));
    }
    if tracks.is_empty() {
        return Err("Spotify 公開ページに再生可能な曲がありません".to_string());
    }
    Ok(tracks)
}

pub fn format_mmss(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_string();
    }
    let total = secs.floor() as u64;
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let s = total % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{s:02}")
    } else {
        format!("{mins}:{s:02}")
    }
}

pub fn format_remaining(pos: f64, dur: f64) -> String {
    if !dur.is_finite() || dur <= 0.0 {
        return "-0:00".to_string();
    }
    let rem = (dur - pos.clamp(0.0, dur)).max(0.0);
    format!("-{}", format_mmss(rem))
}

pub fn db_to_volume_percent(db: f64) -> i32 {
    if !db.is_finite() {
        return 28;
    }
    let clamped = db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
    (((clamped - VOLUME_MIN_DB) / (VOLUME_MAX_DB - VOLUME_MIN_DB)) * 100.0).round() as i32
}

pub fn step_volume_db(cur_db: f64, delta_steps: i32) -> f64 {
    let base = if cur_db.is_finite() { cur_db } else { -20.0 };
    (base + f64::from(delta_steps) * VOLUME_STEP_DB).clamp(VOLUME_MIN_DB, VOLUME_MAX_DB)
}

// ---------------------------------------------------------------------------
// Click Wheel polar hit-testing & rotary accumulation

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelZone {
    Center,
    Menu,
    Next,
    PlayPause,
    Prev,
    Outside,
}

pub fn wheel_hit_test(
    x: f64,
    y: f64,
    cx: f64,
    cy: f64,
    outer_r: f64,
    center_r: f64,
) -> WheelZone {
    if !x.is_finite() || !y.is_finite() || outer_r <= 0.0 {
        return WheelZone::Outside;
    }
    let dx = x - cx;
    let dy = y - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= center_r {
        return WheelZone::Center;
    }
    if dist > outer_r {
        return WheelZone::Outside;
    }
    let angle = dy.atan2(dx);
    if angle >= -0.75 * PI && angle < -0.25 * PI {
        WheelZone::Menu
    } else if (-0.25 * PI..0.25 * PI).contains(&angle) {
        WheelZone::Next
    } else if angle >= 0.25 * PI && angle < 0.75 * PI {
        WheelZone::PlayPause
    } else {
        WheelZone::Prev
    }
}

pub fn unwrap_angle_delta(prev: f64, next: f64) -> f64 {
    let mut d = next - prev;
    while d <= -PI {
        d += TAU;
    }
    while d > PI {
        d -= TAU;
    }
    d
}

#[derive(Debug, Default, Clone)]
pub struct WheelRotaryState {
    active: bool,
    last_angle: f64,
    abs_accum: f64,
    step_accum: f64,
    engaged: bool,
}

impl WheelRotaryState {
    pub fn begin(&mut self, dx: f64, dy: f64) {
        self.active = true;
        self.last_angle = dy.atan2(dx);
        self.abs_accum = 0.0;
        self.step_accum = 0.0;
        self.engaged = false;
    }

    pub fn update(&mut self, dx: f64, dy: f64, min_radius: f64) -> i32 {
        if !self.active {
            return 0;
        }
        if (dx * dx + dy * dy).sqrt() < min_radius {
            return 0;
        }
        let next_angle = dy.atan2(dx);
        let delta = unwrap_angle_delta(self.last_angle, next_angle);
        self.last_angle = next_angle;
        self.abs_accum += delta.abs();
        if !self.engaged && self.abs_accum >= ROTARY_ENGAGE_RAD {
            self.engaged = true;
            // Reset step accumulator from the moment rotary gesture engages
            self.step_accum = delta;
            return 0;
        }
        if !self.engaged {
            return 0;
        }
        self.step_accum += delta;
        let mut ticks = 0i32;
        while self.step_accum >= ROTARY_STEP_RAD {
            self.step_accum -= ROTARY_STEP_RAD;
            ticks += 1;
        }
        while self.step_accum <= -ROTARY_STEP_RAD {
            self.step_accum += ROTARY_STEP_RAD;
            ticks -= 1;
        }
        ticks
    }

    pub fn was_rotary(&self) -> bool {
        self.engaged
    }

    pub fn finish(&mut self) -> bool {
        let was = self.engaged;
        self.active = false;
        self.engaged = false;
        self.abs_accum = 0.0;
        self.step_accum = 0.0;
        was
    }
}

/// Classic iPod Prev-button rule: rewind to 0:00 after >3.5s, otherwise skip to previous track.
pub fn prev_should_restart_track(pos_secs: f64, seekable: bool) -> bool {
    seekable && pos_secs.is_finite() && pos_secs > 3.5
}

// ---------------------------------------------------------------------------
// Background IpodMusicHub & cliamp IPC

#[derive(Debug)]
enum HubCommand {
    Toggle,
    Play,
    Pause,
    Next,
    Prev,
    SeekTo(f64),
    SetVolumeDb(f64),
    SetShuffle(Option<bool>),
    CycleRepeat,
    PlayQueueIndex(usize),
    FetchPlaylistTracks {
        provider: String,
        id: String,
        force: bool,
    },
    PlayPlaylist {
        provider: String,
        id: String,
        name: String,
        start_index: usize,
        shuffle_override: Option<bool>,
    },
    PlayTrackList {
        tracks: Vec<IpodTrackEntry>,
        start_index: usize,
        source_name: String,
    },
    FetchQueue,
    FetchHistory,
    RefreshPlaylists,
}

struct HubShared {
    snap: IpodHubSnapshot,
    leases: usize,
    running: bool,
    threads_started: bool,
    cmd_tx: Option<mpsc::Sender<HubCommand>>,
    test_override: Option<IpodHubSnapshot>,
    refresh_playlists_req: bool,
    last_state_stamp: Option<(Option<SystemTime>, u64)>,
    last_imports_stamp: Option<(Option<SystemTime>, u64)>,
    last_local_pl_fetch: Option<Instant>,
    last_remote_pl_fetch: Option<Instant>,
    last_queue_gen_seen: Option<i64>,
    last_history_fetch: Option<Instant>,
}

impl Default for HubShared {
    fn default() -> Self {
        Self {
            snap: IpodHubSnapshot::default(),
            leases: 0,
            running: false,
            threads_started: false,
            cmd_tx: None,
            test_override: None,
            refresh_playlists_req: false,
            last_state_stamp: None,
            last_imports_stamp: None,
            last_local_pl_fetch: None,
            last_remote_pl_fetch: None,
            last_queue_gen_seen: None,
            last_history_fetch: None,
        }
    }
}

struct IpodMusicHub {
    state: Mutex<HubShared>,
    wake: Condvar,
    rev: AtomicU64,
}

static IPOD_HUB: LazyLock<IpodMusicHub> = LazyLock::new(|| IpodMusicHub {
    state: Mutex::new(HubShared::default()),
    wake: Condvar::new(),
    rev: AtomicU64::new(1),
});

pub struct IpodHubLease {
    _private: (),
}

impl Drop for IpodHubLease {
    fn drop(&mut self) {
        let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
        g.leases = g.leases.saturating_sub(1);
        if g.leases == 0 {
            g.running = false;
            g.threads_started = false;
            g.cmd_tx = None;
            IPOD_HUB.wake.notify_all();
        }
    }
}

pub fn set_test_snapshot_for_test(snap: Option<IpodHubSnapshot>) {
    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    g.test_override = snap;
    IPOD_HUB.rev.fetch_add(1, Ordering::Release);
}

pub fn revision() -> u64 {
    IPOD_HUB.rev.load(Ordering::Acquire)
}

pub fn snapshot() -> IpodHubSnapshot {
    let g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref ov) = g.test_override {
        return ov.clone();
    }
    g.snap.clone()
}

fn bump_hub_revision(g: &mut HubShared) {
    let r = IPOD_HUB.rev.fetch_add(1, Ordering::AcqRel) + 1;
    g.snap.revision = r;
}

pub fn register_widget_lease() -> IpodHubLease {
    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    g.leases += 1;
    if g.test_override.is_none() && (!g.threads_started || !g.running || g.cmd_tx.is_none()) {
        let (tx, rx) = mpsc::channel::<HubCommand>();
        g.running = true;
        g.threads_started = true;
        g.cmd_tx = Some(tx);
        g.refresh_playlists_req = true;

        let _ = std::thread::Builder::new()
            .name("ringo-ipod-poller".to_string())
            .spawn(|| poller_thread_loop());
        let _ = std::thread::Builder::new()
            .name("ringo-ipod-cmd".to_string())
            .spawn(move || cmd_thread_loop(rx));
        IPOD_HUB.wake.notify_all();
    }
    IpodHubLease { _private: () }
}

fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn send_cliamp_request(
    socket_path: &str,
    cmd: &str,
    fields: Map<String, Value>,
    timeout: Duration,
) -> Result<Value, String> {
    let mut msg = fields;
    msg.insert("cmd".to_string(), Value::String(cmd.to_string()));
    let mut payload = serde_json::to_string(&msg).map_err(|e| format!("JSON生成失敗: {e}"))?;
    payload.push('\n');
    if payload.len() > MAX_IPC_BYTES {
        return Err("要求が大きすぎます".to_string());
    }

    let mut stream =
        UnixStream::connect(socket_path).map_err(|e| format!("cliamp 接続不可: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .and_then(|()| stream.set_read_timeout(Some(timeout)))
        .map_err(|e| format!("ソケット設定失敗: {e}"))?;
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| format!("送信失敗: {e}"))?;

    let mut resp_buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 32768];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                resp_buf.extend_from_slice(&chunk[..n]);
                if resp_buf.contains(&b'\n') {
                    break;
                }
                if resp_buf.len() > MAX_IPC_BYTES {
                    return Err("応答が大きすぎます".to_string());
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return Err("cliamp 応答タイムアウト".to_string());
            }
            Err(e) => return Err(format!("受信失敗: {e}")),
        }
    }

    let line = resp_buf.split(|b| *b == b'\n').next().unwrap_or(&[]);
    let val: Value =
        serde_json::from_slice(line).map_err(|e| format!("応答 JSON 解析失敗: {e}"))?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("操作に失敗しました");
        return Err(err.to_string());
    }
    Ok(val)
}

fn fetch_url_text_via_curl(url: &str, timeout_secs: u64, max_bytes: usize) -> Result<String, String> {
    let bytes = fetch_url_bytes_via_curl(url, timeout_secs, max_bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn fetch_url_bytes_via_curl(
    url: &str,
    timeout_secs: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--fail",
            "--max-time",
            &timeout_secs.to_string(),
            "--max-filesize",
            &max_bytes.to_string(),
            "-A",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0 Safari/537.36",
            url,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl 実行失敗: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("HTTP 取得失敗 ({})", out.status)
        } else {
            err
        });
    }
    if out.stdout.len() > max_bytes {
        return Err("レスポンスが大きすぎます".to_string());
    }
    Ok(out.stdout)
}

fn refresh_playlists_blocking(
    sock: &str,
    state_dir: &Path,
    imports: &SpotifyImportsIndex,
    include_remote: bool,
) -> (Vec<IpodPlaylistEntry>, Option<String>) {
    let saved_state = load_music_state_json(state_dir);
    let local_res = send_cliamp_request(
        sock,
        "playlists",
        Map::from_iter([("provider".to_string(), json!("local"))]),
        SOCKET_IO_TIMEOUT,
    );
    let mut err_msg = None;
    let local_list = match local_res {
        Ok(v) => v
            .get("playlists")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(e) => {
            err_msg = Some(e);
            read_local_playlist_names_from_disk()
                .into_iter()
                .map(|name| json!({ "id": name, "name": name }))
                .collect()
        }
    };

    let mut provider_lists: Vec<(String, String, Vec<Value>)> = Vec::new();
    if include_remote {
        if let Ok(provs_val) = send_cliamp_request(sock, "providers", Map::new(), SOCKET_IO_TIMEOUT)
        {
            if let Some(provs) = provs_val.get("providers").and_then(Value::as_array) {
                for p in provs {
                    let key = p.get("key").and_then(Value::as_str).unwrap_or("");
                    let name = p.get("name").and_then(Value::as_str).unwrap_or(key);
                    let has_pl = p.get("playlists").and_then(Value::as_bool).unwrap_or(false);
                    let is_virt = p.get("virtual").and_then(Value::as_bool).unwrap_or(false);
                    if !has_pl || is_virt || key.is_empty() || key == "local" || key == "radio" {
                        continue;
                    }
                    let mut fields = Map::new();
                    fields.insert("provider".to_string(), json!(key));
                    let timeout = if key == "cliamp" {
                        SOCKET_IO_TIMEOUT
                    } else {
                        CATALOG_IO_TIMEOUT
                    };
                    if let Ok(pl_val) = send_cliamp_request(sock, "playlists", fields, timeout) {
                        let arr = pl_val
                            .get("playlists")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        provider_lists.push((key.to_string(), name.to_string(), arr));
                    }
                }
            }
        }
    }

    let merged = merge_music_playlists(&local_list, &saved_state, &provider_lists, imports);
    (merged, err_msg)
}

fn read_local_playlist_names_from_disk() -> Vec<String> {
    let dir = default_cliamp_config_dir().join("playlists");
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty() && *s != "Recently Played")
                    .map(String::from)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

fn fetch_playlist_tracks_blocking(
    sock: &str,
    provider: &str,
    id: &str,
    imports: &SpotifyImportsIndex,
) -> Result<Vec<IpodTrackEntry>, String> {
    let timeout = if provider == "local" || provider == "cliamp" {
        SOCKET_IO_TIMEOUT
    } else {
        CATALOG_IO_TIMEOUT
    };
    let mut fields = Map::new();
    fields.insert("provider".to_string(), json!(provider));
    fields.insert("id".to_string(), json!(id));

    match send_cliamp_request(sock, "tracks", fields, timeout) {
        Ok(val) => {
            let tracks = val
                .get("tracks")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|t| parse_track_entry(t, imports))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(tracks)
        }
        Err(err) => {
            if provider == "spotify" && is_spotify_id(id) {
                let embed_url = format!("https://open.spotify.com/embed/playlist/{id}");
                if let Ok(html) = fetch_url_text_via_curl(&embed_url, 15, MAX_IPC_BYTES) {
                    if let Ok(tracks) = parse_spotify_embed_tracks(&html) {
                        return Ok(tracks);
                    }
                }
            }
            Err(err)
        }
    }
}

fn poller_thread_loop() {
    let sock = default_socket_path();
    let state_dir = default_music_state_dir();
    let mut offline_backoff = Duration::from_secs(2);

    loop {
        let (running, do_playlists, include_remote) = {
            let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.running || g.leases == 0 {
                g.threads_started = false;
                break;
            }
            let st_stamp = file_stamp(&state_dir.join("state.json"));
            let imp_stamp = file_stamp(&state_dir.join("spotify-imports.json"));
            let files_changed =
                st_stamp != g.last_state_stamp || imp_stamp != g.last_imports_stamp;
            if files_changed {
                g.last_state_stamp = st_stamp;
                g.last_imports_stamp = imp_stamp;
            }
            let local_due = g
                .last_local_pl_fetch
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(90));
            let remote_due = g
                .last_remote_pl_fetch
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(180));
            let req_pl = std::mem::take(&mut g.refresh_playlists_req);
            let do_pl = req_pl || files_changed || local_due;
            if do_pl {
                g.snap.playlists_loading = true;
                g.last_local_pl_fetch = Some(Instant::now());
                if req_pl || remote_due {
                    g.last_remote_pl_fetch = Some(Instant::now());
                }
            }
            (g.running, do_pl, req_pl || remote_due)
        };
        if !running {
            break;
        }

        let imports = load_spotify_imports_index(&state_dir);

        // 1. Poll playback status
        let status_res = send_cliamp_request(&sock, "status", Map::new(), SOCKET_IO_TIMEOUT);
        let mut need_queue = false;
        let mut need_history = false;
        let next_sleep = match status_res {
            Ok(val) => {
                offline_backoff = Duration::from_secs(2);
                let parsed = parse_status_response(&val, &imports);
                let sleep_dur = if parsed.state == "playing" || parsed.buffering {
                    Duration::from_millis(500)
                } else {
                    Duration::from_millis(1500)
                };
                let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                let prev_gen = g.last_queue_gen_seen;
                if prev_gen != Some(parsed.gen) {
                    g.last_queue_gen_seen = Some(parsed.gen);
                    need_queue = true;
                }
                if g.last_history_fetch
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                {
                    need_history = true;
                }
                let changed = ipod_status_changed(&g.snap.status, &parsed) || g.snap.last_error.is_some();
                g.snap.status = parsed;
                g.snap.last_error = None;
                if changed {
                    bump_hub_revision(&mut g);
                }
                sleep_dur
            }
            Err(err) => {
                let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                let changed = g.snap.status.connected
                    || g.snap.status.state != "offline"
                    || g.snap.status.buffering
                    || g.snap.last_error.as_deref() != Some(err.as_str());
                g.snap.status.connected = false;
                g.snap.status.state = "offline".to_string();
                g.snap.status.buffering = false;
                g.snap.last_error = Some(err);
                if changed {
                    bump_hub_revision(&mut g);
                }
                let dur = offline_backoff;
                offline_backoff = (offline_backoff * 2).min(Duration::from_secs(6));
                dur
            }
        };

        // 2. Refresh playlists if due or requested
        if do_playlists {
            let (merged, err) =
                refresh_playlists_blocking(&sock, &state_dir, &imports, include_remote);
            let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
            if !merged.is_empty() || err.is_none() {
                g.snap.playlists = merged;
            }
            g.snap.playlists_loading = false;
            g.snap.playlists_error = err;
            bump_hub_revision(&mut g);
        }

        // 3. Refresh current queue when queue generation changes
        if need_queue {
            if let Ok(q_val) = send_cliamp_request(&sock, "playlist", Map::new(), SOCKET_IO_TIMEOUT)
            {
                let q_idx = q_val.get("index").and_then(Value::as_i64).unwrap_or(-1);
                let tracks = q_val
                    .get("tracks")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|t| parse_track_entry(t, &imports))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                g.snap.queue_tracks = tracks;
                g.snap.queue_index = q_idx;
                bump_hub_revision(&mut g);
            }
        }

        // 4. Refresh history periodically
        if need_history {
            let mut fields = Map::new();
            fields.insert("limit".to_string(), json!(40));
            if let Ok(h_val) = send_cliamp_request(&sock, "history", fields, SOCKET_IO_TIMEOUT) {
                let tracks = h_val
                    .get("tracks")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|t| parse_track_entry(t, &imports))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                g.snap.history_tracks = tracks;
                g.last_history_fetch = Some(Instant::now());
                bump_hub_revision(&mut g);
            }
        }

        let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
        if !g.running || g.leases == 0 {
            g.threads_started = false;
            break;
        }
        let _ = IPOD_HUB.wake.wait_timeout(g, next_sleep);
    }
}

fn cmd_thread_loop(rx: mpsc::Receiver<HubCommand>) {
    let sock = default_socket_path();
    let state_dir = default_music_state_dir();

    while let Ok(cmd) = rx.recv() {
        {
            let g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.running {
                break;
            }
        }
        let imports = load_spotify_imports_index(&state_dir);
        let outcome: Result<(), String> = match cmd {
            HubCommand::Toggle => send_cliamp_request(&sock, "toggle", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ()),
            HubCommand::Play => send_cliamp_request(&sock, "play", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ()),
            HubCommand::Pause => send_cliamp_request(&sock, "pause", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ()),
            HubCommand::Next => send_cliamp_request(&sock, "next", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ()),
            HubCommand::Prev => send_cliamp_request(&sock, "prev", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ()),
            HubCommand::SeekTo(pos) => {
                let mut f = Map::new();
                f.insert("value".to_string(), json!(pos.max(0.0)));
                send_cliamp_request(&sock, "seek_to", f, SOCKET_IO_TIMEOUT).map(|_| ())
            }
            HubCommand::SetVolumeDb(db) => {
                let mut f = Map::new();
                f.insert(
                    "value".to_string(),
                    json!(db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB)),
                );
                send_cliamp_request(&sock, "volume", f, SOCKET_IO_TIMEOUT).map(|_| ())
            }
            HubCommand::SetShuffle(explicit) => {
                let mut f = Map::new();
                if let Some(on) = explicit {
                    f.insert("mode".to_string(), json!(if on { "on" } else { "off" }));
                }
                send_cliamp_request(&sock, "shuffle", f, SOCKET_IO_TIMEOUT).map(|_| ())
            }
            HubCommand::CycleRepeat => {
                send_cliamp_request(&sock, "repeat", Map::new(), SOCKET_IO_TIMEOUT).map(|_| ())
            }
            HubCommand::PlayQueueIndex(idx) => {
                let mut f = Map::new();
                f.insert("index".to_string(), json!(idx as i64));
                send_cliamp_request(&sock, "play_index", f, SOCKET_IO_TIMEOUT).map(|_| ())
            }
            HubCommand::FetchPlaylistTracks {
                provider,
                id,
                force,
            } => {
                let already = if !force {
                    let g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.snap
                        .track_cache
                        .contains_key(&(provider.clone(), id.clone()))
                } else {
                    false
                };
                if already {
                    Ok(())
                } else {
                    {
                        let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                        g.snap.loading_playlist = Some((provider.clone(), id.clone()));
                        bump_hub_revision(&mut g);
                    }
                    let res = fetch_playlist_tracks_blocking(&sock, &provider, &id, &imports);
                    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                    if g.snap.loading_playlist.as_ref() == Some(&(provider.clone(), id.clone())) {
                        g.snap.loading_playlist = None;
                    }
                    match res {
                        Ok(tracks) => {
                            let key = (provider, id);
                            if g.snap.track_cache.len() >= 16
                                && !g.snap.track_cache.contains_key(&key)
                            {
                                if let Some(evict) = g
                                    .snap
                                    .track_cache
                                    .keys()
                                    .find(|k| *k != &key)
                                    .cloned()
                                {
                                    g.snap.track_cache.remove(&evict);
                                }
                            }
                            g.snap.track_cache.insert(key, tracks);
                            bump_hub_revision(&mut g);
                            Ok(())
                        }
                        Err(e) => {
                            bump_hub_revision(&mut g);
                            Err(e)
                        }
                    }
                }
            }
            HubCommand::PlayPlaylist {
                provider,
                id,
                name,
                start_index,
                shuffle_override,
            } => {
                let cached = {
                    let g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.snap
                        .track_cache
                        .get(&(provider.clone(), id.clone()))
                        .cloned()
                };
                let tracks_res = match cached {
                    Some(t) if !t.is_empty() => Ok(t),
                    _ => fetch_playlist_tracks_blocking(&sock, &provider, &id, &imports),
                };
                match tracks_res {
                    Ok(tracks) if !tracks.is_empty() => {
                        {
                            let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                            let key = (provider.clone(), id.clone());
                            if g.snap.track_cache.len() >= 16
                                && !g.snap.track_cache.contains_key(&key)
                            {
                                if let Some(evict) = g
                                    .snap
                                    .track_cache
                                    .keys()
                                    .find(|k| *k != &key)
                                    .cloned()
                                {
                                    g.snap.track_cache.remove(&evict);
                                }
                            }
                            g.snap.track_cache.insert(key, tracks.clone());
                            bump_hub_revision(&mut g);
                        }
                        if let Some(shuf) = shuffle_override {
                            let mut sf = Map::new();
                            sf.insert("mode".to_string(), json!(if shuf { "on" } else { "off" }));
                            let _ = send_cliamp_request(&sock, "shuffle", sf, SOCKET_IO_TIMEOUT);
                        }
                        let mut rf = Map::new();
                        rf.insert(
                            "tracks".to_string(),
                            Value::Array(tracks.iter().map(|t| t.raw_json.clone()).collect()),
                        );
                        rf.insert(
                            "index".to_string(),
                            json!(start_index.min(tracks.len().saturating_sub(1)) as i64),
                        );
                        rf.insert(
                            "source".to_string(),
                            json!({
                                "provider": provider,
                                "id": id,
                                "name": if name.is_empty() { "プレイリスト".to_string() } else { name },
                            }),
                        );
                        send_cliamp_request(&sock, "replace", rf, CATALOG_IO_TIMEOUT).map(|_| ())
                    }
                    Ok(_) => Err("プレイリストに曲がありません".to_string()),
                    Err(e) => Err(e),
                }
            }
            HubCommand::PlayTrackList {
                tracks,
                start_index,
                source_name,
            } => {
                if tracks.is_empty() {
                    Err("再生する曲がありません".to_string())
                } else {
                    let mut rf = Map::new();
                    rf.insert(
                        "tracks".to_string(),
                        Value::Array(tracks.iter().map(|t| t.raw_json.clone()).collect()),
                    );
                    rf.insert(
                        "index".to_string(),
                        json!(start_index.min(tracks.len().saturating_sub(1)) as i64),
                    );
                    rf.insert(
                        "source".to_string(),
                        json!({ "provider": "local", "id": source_name, "name": source_name }),
                    );
                    send_cliamp_request(&sock, "replace", rf, CATALOG_IO_TIMEOUT).map(|_| ())
                }
            }
            HubCommand::FetchQueue => {
                match send_cliamp_request(&sock, "playlist", Map::new(), SOCKET_IO_TIMEOUT) {
                    Ok(q_val) => {
                        let q_idx = q_val.get("index").and_then(Value::as_i64).unwrap_or(-1);
                        let tracks = q_val
                            .get("tracks")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .map(|t| parse_track_entry(t, &imports))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                        g.snap.queue_tracks = tracks;
                        g.snap.queue_index = q_idx;
                        bump_hub_revision(&mut g);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            HubCommand::FetchHistory => {
                let mut f = Map::new();
                f.insert("limit".to_string(), json!(40));
                match send_cliamp_request(&sock, "history", f, SOCKET_IO_TIMEOUT) {
                    Ok(h_val) => {
                        let tracks = h_val
                            .get("tracks")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .map(|t| parse_track_entry(t, &imports))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                        g.snap.history_tracks = tracks;
                        g.last_history_fetch = Some(Instant::now());
                        bump_hub_revision(&mut g);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            HubCommand::RefreshPlaylists => {
                {
                    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.refresh_playlists_req = true;
                }
                IPOD_HUB.wake.notify_all();
                Ok(())
            }
        };

        if let Err(err) = outcome {
            let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
            g.snap.last_error = Some(err);
            bump_hub_revision(&mut g);
        } else {
            IPOD_HUB.wake.notify_all();
        }
    }
}

fn dispatch_cmd(cmd: HubCommand) {
    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    if g.test_override.is_some() {
        return;
    }
    // Optimistic state updates for zero-latency Click Wheel feedback
    match &cmd {
        HubCommand::Toggle => {
            if g.snap.status.state == "playing" {
                g.snap.status.position = g.snap.status.interpolated_position();
                g.snap.status.state = "paused".to_string();
                g.snap.status.stamp = Instant::now();
            } else if g.snap.status.track.is_some() {
                g.snap.status.state = "playing".to_string();
                g.snap.status.stamp = Instant::now();
            }
            bump_hub_revision(&mut g);
        }
        HubCommand::Pause => {
            if g.snap.status.state == "playing" {
                g.snap.status.position = g.snap.status.interpolated_position();
                g.snap.status.state = "paused".to_string();
                g.snap.status.stamp = Instant::now();
                bump_hub_revision(&mut g);
            }
        }
        HubCommand::SetVolumeDb(db) => {
            g.snap.status.volume_db = db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
            bump_hub_revision(&mut g);
        }
        HubCommand::SeekTo(pos) => {
            let dur = g.snap.status.effective_duration();
            g.snap.status.position = if dur > 0.0 {
                pos.clamp(0.0, dur)
            } else {
                pos.max(0.0)
            };
            g.snap.status.stamp = Instant::now();
            bump_hub_revision(&mut g);
        }
        HubCommand::SetShuffle(explicit) => {
            g.snap.status.shuffle = explicit.unwrap_or(!g.snap.status.shuffle);
            bump_hub_revision(&mut g);
        }
        HubCommand::CycleRepeat => {
            g.snap.status.repeat = match g.snap.status.repeat.as_str() {
                "off" => "all".to_string(),
                "all" => "one".to_string(),
                _ => "off".to_string(),
            };
            bump_hub_revision(&mut g);
        }
        HubCommand::Prev => {
            let pos = g.snap.status.interpolated_position();
            if g.snap.status.state == "playing"
                && prev_should_restart_track(pos, g.snap.status.seekable)
            {
                // Convert to immediate track restart at 0:00 (second rapid press goes to prev track)
                g.snap.status.position = 0.0;
                g.snap.status.stamp = Instant::now();
                bump_hub_revision(&mut g);
                if let Some(ref tx) = g.cmd_tx {
                    let _ = tx.send(HubCommand::SeekTo(0.0));
                }
                return;
            }
        }
        _ => {}
    }
    if let Some(ref tx) = g.cmd_tx {
        let _ = tx.send(cmd);
    }
}

pub fn open_music_app() {
    if !sysinfo::spawn_detached_app("cliamp-music", &[]) {
        let _ = sysinfo::spawn_detached_app("/run/current-system/sw/bin/cliamp-music", &[]);
    }
}

pub fn request_refresh_playlists() {
    let mut g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    g.refresh_playlists_req = true;
    IPOD_HUB.wake.notify_all();
}

pub fn cached_playlists() -> Vec<IpodPlaylistEntry> {
    let g = IPOD_HUB.state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref ov) = g.test_override {
        return ov.playlists.clone();
    }
    if !g.snap.playlists.is_empty() {
        return g.snap.playlists.clone();
    }
    drop(g);

    // Lightweight disk fallback if no widget has opened a lease yet
    let state_dir = default_music_state_dir();
    let imports = load_spotify_imports_index(&state_dir);
    let saved = load_music_state_json(&state_dir);
    let local: Vec<Value> = read_local_playlist_names_from_disk()
        .into_iter()
        .map(|n| json!({ "id": n, "name": n }))
        .collect();
    merge_music_playlists(&local, &saved, &[], &imports)
}

pub fn play_playlist_now(
    provider: String,
    id: String,
    name: String,
    start_index: usize,
    shuffle_override: Option<bool>,
) {
    let has_tx = IPOD_HUB
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cmd_tx
        .is_some();
    if has_tx {
        dispatch_cmd(HubCommand::PlayPlaylist {
            provider,
            id,
            name,
            start_index,
            shuffle_override,
        });
    } else {
        // Context-menu invocation when no widget worker is active yet
        let _ = std::thread::Builder::new()
            .name("ringo-ipod-oneshot".to_string())
            .spawn(move || {
                let sock = default_socket_path();
                let state_dir = default_music_state_dir();
                let imports = load_spotify_imports_index(&state_dir);
                if let Ok(tracks) = fetch_playlist_tracks_blocking(&sock, &provider, &id, &imports)
                {
                    if !tracks.is_empty() {
                        if let Some(shuf) = shuffle_override {
                            let mut sf = Map::new();
                            sf.insert("mode".to_string(), json!(if shuf { "on" } else { "off" }));
                            let _ = send_cliamp_request(&sock, "shuffle", sf, SOCKET_IO_TIMEOUT);
                        }
                        let mut rf = Map::new();
                        rf.insert(
                            "tracks".to_string(),
                            Value::Array(tracks.iter().map(|t| t.raw_json.clone()).collect()),
                        );
                        rf.insert(
                            "index".to_string(),
                            json!(start_index.min(tracks.len().saturating_sub(1)) as i64),
                        );
                        rf.insert(
                            "source".to_string(),
                            json!({
                                "provider": provider,
                                "id": id,
                                "name": if name.is_empty() { "プレイリスト".to_string() } else { name },
                            }),
                        );
                        let _ = send_cliamp_request(&sock, "replace", rf, CATALOG_IO_TIMEOUT);
                    }
                }
            });
    }
}

pub fn request_playlist_tracks(provider: &str, id: &str, force: bool) {
    dispatch_cmd(HubCommand::FetchPlaylistTracks {
        provider: provider.to_string(),
        id: id.to_string(),
        force,
    });
}

// ---------------------------------------------------------------------------
// Thread-local bounded artwork cache (max 24 decoded 160x160 textures)

static ART_REV: AtomicU64 = AtomicU64::new(1);

struct ArtworkCacheLocal {
    order: VecDeque<String>,
    textures: HashMap<String, Option<gdk::Texture>>,
    inflight: HashSet<String>,
}

impl Default for ArtworkCacheLocal {
    fn default() -> Self {
        Self {
            order: VecDeque::new(),
            textures: HashMap::new(),
            inflight: HashSet::new(),
        }
    }
}

thread_local! {
    static ART_CACHE: RefCell<ArtworkCacheLocal> = RefCell::new(ArtworkCacheLocal::default());
}

fn artwork_revision() -> u64 {
    ART_REV.load(Ordering::Acquire)
}

fn decode_image_bytes_to_texture(bytes: &[u8], max_px: i32) -> Option<gdk::Texture> {
    if bytes.is_empty() {
        return None;
    }
    let loader = gdk_pixbuf::PixbufLoader::new();
    let refused = Rc::new(Cell::new(false));
    let refused_cb = Rc::clone(&refused);
    loader.connect_size_prepared(move |ldr, w, h| {
        if w <= 0 || h <= 0 {
            return;
        }
        let scalable = ldr.format().is_some_and(|f| f.is_scalable());
        if !scalable && (w as i64) * (h as i64) > 25_000_000 {
            refused_cb.set(true);
            ldr.set_size(0, 0);
            return;
        }
        if w.max(h) > max_px {
            let scale = (max_px as f64) / (w.max(h) as f64);
            ldr.set_size(
                ((w as f64) * scale).round().max(1.0) as i32,
                ((h as f64) * scale).round().max(1.0) as i32,
            );
        }
    });
    if loader.write(bytes).and_then(|_| loader.close()).is_err() || refused.get() {
        let _ = loader.close();
        return None;
    }
    let pb = loader.pixbuf()?;
    let oriented = pb.apply_embedded_orientation().unwrap_or(pb);
    let tex = gdk::Texture::for_pixbuf(&oriented);
    drop(oriented);
    trim_process_heap();
    Some(tex)
}

fn store_cached_texture(key: String, tex: Option<gdk::Texture>) {
    ART_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.inflight.remove(&key);
        if !cache.textures.contains_key(&key) {
            cache.order.push_back(key.clone());
        }
        cache.textures.insert(key, tex);
        while cache.order.len() > ART_MAX_CACHE {
            if let Some(old) = cache.order.pop_front() {
                cache.textures.remove(&old);
            }
        }
    });
    ART_REV.fetch_add(1, Ordering::Release);
}

fn lookup_cached_artwork(url: &str) -> Option<gdk::Texture> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.starts_with("test://") {
        return None;
    }
    if IPOD_HUB
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .test_override
        .is_some()
    {
        return None;
    }

    let cached = ART_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(entry) = cache.textures.get(trimmed) {
            return Some(entry.clone());
        }
        if cache.inflight.contains(trimmed) {
            return Some(None);
        }
        cache.inflight.insert(trimmed.to_string());
        None
    });
    if let Some(hit) = cached {
        return hit;
    }

    let req_url = trimmed.to_string();
    let _ = std::thread::Builder::new()
        .name("ringo-ipod-art".to_string())
        .spawn(move || {
            let bytes_opt: Option<Vec<u8>> = if let Some(path_part) = req_url.strip_prefix("file://")
            {
                let decoded = percent_decode_str_lossy(path_part);
                fs::read(decoded)
                    .ok()
                    .filter(|b| !b.is_empty() && b.len() <= ART_MAX_BYTES)
            } else if req_url.starts_with("https://") || req_url.starts_with("http://") {
                if req_url.starts_with("https://open.spotify.com/oembed?") {
                    fetch_url_text_via_curl(&req_url, 6, 256 * 1024)
                        .ok()
                        .and_then(|json_s| serde_json::from_str::<Value>(&json_s).ok())
                        .and_then(|v| {
                            v.get("thumbnail_url")
                                .and_then(Value::as_str)
                                .map(String::from)
                        })
                        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                        .and_then(|thumb| {
                            fetch_url_bytes_via_curl(&thumb, 6, ART_MAX_BYTES).ok()
                        })
                } else {
                    fetch_url_bytes_via_curl(&req_url, 6, ART_MAX_BYTES).ok()
                }
            } else {
                None
            };

            glib::idle_add_once(move || {
                let tex = bytes_opt
                    .as_deref()
                    .and_then(|b| decode_image_bytes_to_texture(b, ART_FIT_PX));
                store_cached_texture(req_url, tex);
            });
        });
    None
}

// ---------------------------------------------------------------------------
// Per-card Navigation State & Interactions

#[derive(Debug, Clone)]
enum IpodScreen {
    RootMenu {
        selected: usize,
        scroll: usize,
    },
    Playlists {
        selected: usize,
        scroll: usize,
    },
    PlaylistTracks {
        playlist: IpodPlaylistEntry,
        selected: usize,
        scroll: usize,
    },
    Queue {
        selected: usize,
        scroll: usize,
    },
    History {
        selected: usize,
        scroll: usize,
    },
    Settings {
        selected: usize,
        scroll: usize,
    },
    NowPlaying,
}

impl IpodScreen {
    fn title(&self) -> String {
        match self {
            Self::RootMenu { .. } => "音楽プレイヤー".to_string(),
            Self::Playlists { .. } => "プレイリスト".to_string(),
            Self::PlaylistTracks { playlist, .. } => playlist.name.clone(),
            Self::Queue { .. } => "再生キュー".to_string(),
            Self::History { .. } => "最近再生した曲".to_string(),
            Self::Settings { .. } => "設定".to_string(),
            Self::NowPlaying => "再生中".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum IpodWheelOverlay {
    None,
    Volume { until: Instant },
    Scrub { until: Instant },
}

#[derive(Debug, Clone, Copy)]
struct SlideAnim {
    started: Instant,
    dir: i8, // +1 forward push, -1 back pop
}

struct IpodMenuRow {
    label: String,
    badge: String,
    has_chevron: bool,
    is_active: bool,
    action: MenuRowAction,
}

#[derive(Clone)]
enum MenuRowAction {
    OpenPlaylists,
    OpenQueue,
    OpenHistory,
    ShufflePlayAll,
    OpenSettings,
    OpenNowPlaying,
    ToggleShuffle,
    CycleRepeat,
    CycleFinish,
    OpenMusicApp,
    RefreshPlaylists,
    OpenPlaylistDetail(IpodPlaylistEntry),
    PlayPlaylistAll(IpodPlaylistEntry, bool),
    PlayPlaylistTrack(IpodPlaylistEntry, usize),
    PlayQueueTrack(usize),
    PlayHistoryTrack(Vec<IpodTrackEntry>, usize),
}

struct IpodUiState {
    widget_id: String,
    size: String,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    snap: IpodHubSnapshot,
    cfg: IpodWidgetConfig,
    screen_stack: Vec<IpodScreen>,
    overlay: IpodWheelOverlay,
    slide: Option<SlideAnim>,
    last_visible_rows: usize,
    lcd_widget: Option<glib::WeakRef<IpodLcdCanvas>>,
    wheel_widget: Option<glib::WeakRef<IpodWheelCanvas>>,
}

impl IpodUiState {
    fn new(
        widget_id: String,
        size: String,
        render_style: Rc<Cell<WidgetRenderStyle>>,
        snap: IpodHubSnapshot,
        cfg: IpodWidgetConfig,
    ) -> Self {
        let mut stack = vec![
            IpodScreen::RootMenu {
                selected: 0,
                scroll: 0,
            },
            IpodScreen::Playlists {
                selected: 0,
                scroll: 0,
            },
        ];
        if snap.status.track.is_some() {
            stack.push(IpodScreen::NowPlaying);
        }
        Self {
            widget_id,
            size,
            render_style,
            snap,
            cfg,
            screen_stack: stack,
            overlay: IpodWheelOverlay::None,
            slide: None,
            last_visible_rows: 5,
            lcd_widget: None,
            wheel_widget: None,
        }
    }

    fn current_screen(&self) -> &IpodScreen {
        self.screen_stack
            .last()
            .unwrap_or(&IpodScreen::RootMenu { selected: 0, scroll: 0 })
    }

    fn current_rows(&self) -> Vec<IpodMenuRow> {
        match self.current_screen() {
            IpodScreen::RootMenu { .. } => {
                let mut rows = vec![
                    IpodMenuRow {
                        label: "プレイリスト".to_string(),
                        badge: if self.snap.playlists.is_empty() {
                            String::new()
                        } else {
                            self.snap.playlists.len().to_string()
                        },
                        has_chevron: true,
                        is_active: false,
                        action: MenuRowAction::OpenPlaylists,
                    },
                    IpodMenuRow {
                        label: "再生キュー".to_string(),
                        badge: if self.snap.queue_tracks.is_empty() {
                            String::new()
                        } else {
                            self.snap.queue_tracks.len().to_string()
                        },
                        has_chevron: true,
                        is_active: false,
                        action: MenuRowAction::OpenQueue,
                    },
                    IpodMenuRow {
                        label: "最近再生した曲".to_string(),
                        badge: if self.snap.history_tracks.is_empty() {
                            String::new()
                        } else {
                            self.snap.history_tracks.len().to_string()
                        },
                        has_chevron: true,
                        is_active: false,
                        action: MenuRowAction::OpenHistory,
                    },
                    IpodMenuRow {
                        label: "曲をシャッフル".to_string(),
                        badge: String::new(),
                        has_chevron: false,
                        is_active: self.snap.status.shuffle,
                        action: MenuRowAction::ShufflePlayAll,
                    },
                    IpodMenuRow {
                        label: "設定".to_string(),
                        badge: String::new(),
                        has_chevron: true,
                        is_active: false,
                        action: MenuRowAction::OpenSettings,
                    },
                ];
                if let Some(ref tr) = self.snap.status.track {
                    rows.push(IpodMenuRow {
                        label: "再生中".to_string(),
                        badge: tr.display_title(),
                        has_chevron: true,
                        is_active: self.snap.status.state == "playing",
                        action: MenuRowAction::OpenNowPlaying,
                    });
                }
                rows
            }
            IpodScreen::Settings { .. } => {
                vec![
                    IpodMenuRow {
                        label: "シャッフル".to_string(),
                        badge: if self.snap.status.shuffle {
                            "オン".to_string()
                        } else {
                            "オフ".to_string()
                        },
                        has_chevron: false,
                        is_active: self.snap.status.shuffle,
                        action: MenuRowAction::ToggleShuffle,
                    },
                    IpodMenuRow {
                        label: "リピート".to_string(),
                        badge: match self.snap.status.repeat.as_str() {
                            "all" => "全曲".to_string(),
                            "one" => "1曲".to_string(),
                            _ => "オフ".to_string(),
                        },
                        has_chevron: false,
                        is_active: self.snap.status.repeat != "off",
                        action: MenuRowAction::CycleRepeat,
                    },
                    IpodMenuRow {
                        label: "外観カラー".to_string(),
                        badge: self.cfg.finish.short_label_ja().to_string(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::CycleFinish,
                    },
                    IpodMenuRow {
                        label: "プレイリストを更新".to_string(),
                        badge: if self.snap.playlists_loading {
                            "更新中".to_string()
                        } else {
                            String::new()
                        },
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::RefreshPlaylists,
                    },
                    IpodMenuRow {
                        label: "Music アプリを開く".to_string(),
                        badge: String::new(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::OpenMusicApp,
                    },
                ]
            }
            IpodScreen::Playlists { .. } => {
                if self.snap.playlists.is_empty() {
                    let mut rows = Vec::new();
                    rows.push(IpodMenuRow {
                        label: "プレイリストを再読込".to_string(),
                        badge: if self.snap.playlists_loading {
                            "読込中…".to_string()
                        } else {
                            String::new()
                        },
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::RefreshPlaylists,
                    });
                    rows.push(IpodMenuRow {
                        label: "Music アプリを開く".to_string(),
                        badge: String::new(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::OpenMusicApp,
                    });
                    return rows;
                }
                self.snap
                    .playlists
                    .iter()
                    .map(|pl| {
                        let is_cur = !self.snap.status.source_id.is_empty()
                            && self.snap.status.source_provider == pl.provider
                            && self.snap.status.source_id == pl.id;
                        let badge = if pl.track_count > 0 {
                            format!("{}", pl.track_count)
                        } else if pl.provider == "cliamp" {
                            "Radio".to_string()
                        } else {
                            String::new()
                        };
                        IpodMenuRow {
                            label: pl.name.clone(),
                            badge,
                            has_chevron: true,
                            is_active: is_cur,
                            action: MenuRowAction::OpenPlaylistDetail(pl.clone()),
                        }
                    })
                    .collect()
            }
            IpodScreen::PlaylistTracks { playlist, .. } => {
                let mut rows = vec![
                    IpodMenuRow {
                        label: "すべて再生".to_string(),
                        badge: "▶".to_string(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::PlayPlaylistAll(playlist.clone(), false),
                    },
                    IpodMenuRow {
                        label: "シャッフル再生".to_string(),
                        badge: "SHF".to_string(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::PlayPlaylistAll(playlist.clone(), true),
                    },
                ];
                let key = (playlist.provider.clone(), playlist.id.clone());
                if let Some(tracks) = self.snap.track_cache.get(&key) {
                    if tracks.is_empty() {
                        rows.push(IpodMenuRow {
                            label: "曲が見つかりません".to_string(),
                            badge: String::new(),
                            has_chevron: false,
                            is_active: false,
                            action: MenuRowAction::OpenMusicApp,
                        });
                    } else {
                        let cur_tr = self.snap.status.track.as_ref();
                        for (idx, tr) in tracks.iter().enumerate() {
                            let is_cur = cur_tr.is_some_and(|c| c.same_identity(tr));
                            let dur_s = if tr.duration > 0 {
                                format_mmss(tr.duration as f64)
                            } else {
                                String::new()
                            };
                            rows.push(IpodMenuRow {
                                label: format!("{}. {}", idx + 1, tr.display_title()),
                                badge: dur_s,
                                has_chevron: false,
                                is_active: is_cur,
                                action: MenuRowAction::PlayPlaylistTrack(playlist.clone(), idx),
                            });
                        }
                    }
                } else {
                    let loading = self.snap.loading_playlist.as_ref() == Some(&key);
                    rows.push(IpodMenuRow {
                        label: if loading {
                            "曲を読み込み中…".to_string()
                        } else {
                            "読み込み待機中…".to_string()
                        },
                        badge: String::new(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::RefreshPlaylists,
                    });
                }
                rows
            }
            IpodScreen::Queue { .. } => {
                if self.snap.queue_tracks.is_empty() {
                    return vec![IpodMenuRow {
                        label: "キューは空です".to_string(),
                        badge: String::new(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::OpenPlaylists,
                    }];
                }
                self.snap
                    .queue_tracks
                    .iter()
                    .enumerate()
                    .map(|(i, tr)| IpodMenuRow {
                        label: format!("{}. {}", i + 1, tr.display_title()),
                        badge: if tr.duration > 0 {
                            format_mmss(tr.duration as f64)
                        } else {
                            String::new()
                        },
                        has_chevron: false,
                        is_active: self.snap.queue_index == i as i64,
                        action: MenuRowAction::PlayQueueTrack(i),
                    })
                    .collect()
            }
            IpodScreen::History { .. } => {
                if self.snap.history_tracks.is_empty() {
                    return vec![IpodMenuRow {
                        label: "最近の再生履歴はありません".to_string(),
                        badge: String::new(),
                        has_chevron: false,
                        is_active: false,
                        action: MenuRowAction::OpenPlaylists,
                    }];
                }
                let list = self.snap.history_tracks.clone();
                let cur_tr = self.snap.status.track.as_ref();
                self.snap
                    .history_tracks
                    .iter()
                    .enumerate()
                    .map(|(i, tr)| IpodMenuRow {
                        label: tr.display_title(),
                        badge: tr.display_artist(),
                        has_chevron: false,
                        is_active: cur_tr.is_some_and(|c| c.same_identity(tr)),
                        action: MenuRowAction::PlayHistoryTrack(list.clone(), i),
                    })
                    .collect()
            }
            IpodScreen::NowPlaying => Vec::new(),
        }
    }

    fn highlighted_playlist(&self) -> Option<IpodPlaylistEntry> {
        match self.current_screen() {
            IpodScreen::Playlists { selected, .. } => self.snap.playlists.get(*selected).cloned(),
            IpodScreen::PlaylistTracks { playlist, .. } => Some(playlist.clone()),
            _ => None,
        }
    }

    fn clamp_current_selection(&mut self) {
        let len = self.current_rows().len();
        let vis = self.last_visible_rows.max(1);
        if let Some(scr) = self.screen_stack.last_mut() {
            match scr {
                IpodScreen::RootMenu { selected, scroll }
                | IpodScreen::Playlists { selected, scroll }
                | IpodScreen::PlaylistTracks {
                    selected, scroll, ..
                }
                | IpodScreen::Queue { selected, scroll }
                | IpodScreen::History { selected, scroll }
                | IpodScreen::Settings { selected, scroll } => {
                    if len == 0 {
                        *selected = 0;
                        *scroll = 0;
                    } else {
                        *selected = (*selected).min(len - 1);
                        if *selected < *scroll {
                            *scroll = *selected;
                        } else if *selected >= *scroll + vis {
                            *scroll = *selected + 1 - vis;
                        }
                        let max_scroll = len.saturating_sub(vis);
                        *scroll = (*scroll).min(max_scroll);
                    }
                }
                IpodScreen::NowPlaying => {}
            }
        }
    }

    fn trigger_slide(&mut self, dir: i8) {
        if self.render_style.get().enable_animations {
            self.slide = Some(SlideAnim {
                started: Instant::now(),
                dir,
            });
        } else {
            self.slide = None;
        }
    }

    fn push_screen(&mut self, scr: IpodScreen) {
        self.overlay = IpodWheelOverlay::None;
        if let IpodScreen::PlaylistTracks { ref playlist, .. } = scr {
            request_playlist_tracks(&playlist.provider, &playlist.id, false);
        } else if matches!(scr, IpodScreen::Queue { .. }) {
            dispatch_cmd(HubCommand::FetchQueue);
        } else if matches!(scr, IpodScreen::History { .. }) {
            dispatch_cmd(HubCommand::FetchHistory);
        }
        self.screen_stack.push(scr);
        self.clamp_current_selection();
        self.trigger_slide(1);
        self.redraw_all();
    }

    fn pop_menu(&mut self) {
        self.overlay = IpodWheelOverlay::None;
        if self.screen_stack.len() > 1 {
            self.screen_stack.pop();
            self.clamp_current_selection();
            self.trigger_slide(-1);
        } else if let Some(IpodScreen::RootMenu { selected, scroll }) = self.screen_stack.first_mut()
        {
            *selected = 0;
            *scroll = 0;
        }
        self.redraw_all();
    }

    fn return_to_root(&mut self) {
        self.overlay = IpodWheelOverlay::None;
        if self.screen_stack.len() > 1 {
            self.screen_stack.truncate(1);
            self.clamp_current_selection();
            self.trigger_slide(-1);
        } else if let Some(IpodScreen::RootMenu { selected, scroll }) = self.screen_stack.first_mut()
        {
            *selected = 0;
            *scroll = 0;
        }
        self.redraw_all();
    }

    fn activate_row_action(&mut self, action: MenuRowAction) {
        match action {
            MenuRowAction::OpenPlaylists => {
                self.push_screen(IpodScreen::Playlists {
                    selected: 0,
                    scroll: 0,
                });
            }
            MenuRowAction::OpenQueue => {
                self.push_screen(IpodScreen::Queue {
                    selected: 0,
                    scroll: 0,
                });
            }
            MenuRowAction::OpenHistory => {
                self.push_screen(IpodScreen::History {
                    selected: 0,
                    scroll: 0,
                });
            }
            MenuRowAction::ShufflePlayAll => {
                let target_pl = self
                    .snap
                    .playlists
                    .iter()
                    .find(|p| {
                        !self.snap.status.source_id.is_empty()
                            && p.provider == self.snap.status.source_provider
                            && p.id == self.snap.status.source_id
                    })
                    .cloned()
                    .or_else(|| self.snap.playlists.first().cloned());
                if let Some(pl) = target_pl {
                    play_playlist_now(pl.provider, pl.id, pl.name, 0, Some(true));
                    self.push_screen(IpodScreen::NowPlaying);
                } else {
                    dispatch_cmd(HubCommand::SetShuffle(Some(true)));
                }
            }
            MenuRowAction::OpenSettings => {
                self.push_screen(IpodScreen::Settings {
                    selected: 0,
                    scroll: 0,
                });
            }
            MenuRowAction::OpenNowPlaying => {
                self.push_screen(IpodScreen::NowPlaying);
            }
            MenuRowAction::ToggleShuffle => {
                dispatch_cmd(HubCommand::SetShuffle(None));
            }
            MenuRowAction::CycleRepeat => {
                dispatch_cmd(HubCommand::CycleRepeat);
            }
            MenuRowAction::CycleFinish => {
                self.cycle_finish();
            }
            MenuRowAction::OpenMusicApp => {
                open_music_app();
            }
            MenuRowAction::RefreshPlaylists => {
                request_refresh_playlists();
            }
            MenuRowAction::OpenPlaylistDetail(pl) => {
                self.push_screen(IpodScreen::PlaylistTracks {
                    playlist: pl,
                    selected: 0,
                    scroll: 0,
                });
            }
            MenuRowAction::PlayPlaylistAll(pl, shuffle) => {
                play_playlist_now(pl.provider, pl.id, pl.name, 0, Some(shuffle));
                self.push_screen(IpodScreen::NowPlaying);
            }
            MenuRowAction::PlayPlaylistTrack(pl, idx) => {
                play_playlist_now(pl.provider, pl.id, pl.name, idx, None);
                self.push_screen(IpodScreen::NowPlaying);
            }
            MenuRowAction::PlayQueueTrack(idx) => {
                dispatch_cmd(HubCommand::PlayQueueIndex(idx));
                self.push_screen(IpodScreen::NowPlaying);
            }
            MenuRowAction::PlayHistoryTrack(tracks, idx) => {
                dispatch_cmd(HubCommand::PlayTrackList {
                    tracks,
                    start_index: idx,
                    source_name: "最近の履歴".to_string(),
                });
                self.push_screen(IpodScreen::NowPlaying);
            }
        }
        self.redraw_all();
    }

    fn press_center(&mut self) {
        if matches!(self.current_screen(), IpodScreen::NowPlaying) {
            let dur = self.snap.status.effective_duration();
            if self.snap.status.seekable && dur > 0.0 {
                self.overlay = match self.overlay {
                    IpodWheelOverlay::Scrub { .. } => IpodWheelOverlay::None,
                    _ => IpodWheelOverlay::Scrub {
                        until: Instant::now() + Duration::from_secs(4),
                    },
                };
            } else {
                self.overlay = IpodWheelOverlay::Volume {
                    until: Instant::now() + OVERLAY_DURATION,
                };
            }
            self.redraw_all();
            return;
        }
        let rows = self.current_rows();
        let sel = match self.current_screen() {
            IpodScreen::RootMenu { selected, .. }
            | IpodScreen::Playlists { selected, .. }
            | IpodScreen::PlaylistTracks { selected, .. }
            | IpodScreen::Queue { selected, .. }
            | IpodScreen::History { selected, .. }
            | IpodScreen::Settings { selected, .. } => *selected,
            IpodScreen::NowPlaying => return,
        };
        if let Some(row) = rows.into_iter().nth(sel) {
            self.activate_row_action(row.action);
        }
    }

    fn press_play_pause(&mut self) {
        if self.snap.status.track.is_none()
            || (self.snap.status.state == "stopped" && self.snap.status.total == 0)
        {
            if let Some(pl) = self.highlighted_playlist() {
                play_playlist_now(pl.provider, pl.id, pl.name, 0, None);
                if !matches!(self.current_screen(), IpodScreen::NowPlaying) {
                    self.push_screen(IpodScreen::NowPlaying);
                }
                return;
            } else if let Some(first) = self.snap.playlists.first().cloned() {
                play_playlist_now(first.provider, first.id, first.name, 0, None);
                if !matches!(self.current_screen(), IpodScreen::NowPlaying) {
                    self.push_screen(IpodScreen::NowPlaying);
                }
                return;
            }
        }
        dispatch_cmd(HubCommand::Toggle);
        self.redraw_all();
    }

    fn press_pause_hold(&mut self) {
        if self.snap.status.track.is_some() {
            dispatch_cmd(HubCommand::Pause);
            self.redraw_all();
        }
    }

    fn press_next(&mut self) {
        dispatch_cmd(HubCommand::Next);
        self.redraw_all();
    }

    fn press_prev(&mut self) {
        let pos = self.snap.status.interpolated_position();
        if self.snap.status.state == "playing"
            && prev_should_restart_track(pos, self.snap.status.seekable)
        {
            self.snap.status.position = 0.0;
            self.snap.status.stamp = Instant::now();
            dispatch_cmd(HubCommand::SeekTo(0.0));
        } else {
            dispatch_cmd(HubCommand::Prev);
        }
        self.redraw_all();
    }

    fn seek_relative(&mut self, delta_secs: f64) {
        let dur = self.snap.status.effective_duration();
        if dur <= 0.0 || !self.snap.status.seekable || self.snap.status.track.is_none() {
            return;
        }
        let cur = self.snap.status.interpolated_position();
        let target = (cur + delta_secs).clamp(0.0, dur);
        self.snap.status.position = target;
        self.snap.status.stamp = Instant::now();
        self.overlay = IpodWheelOverlay::Scrub {
            until: Instant::now() + Duration::from_secs(4),
        };
        dispatch_cmd(HubCommand::SeekTo(target));
        self.redraw_all();
    }

    fn scroll_wheel(&mut self, delta_steps: i32) {
        if delta_steps == 0 {
            return;
        }
        if matches!(self.current_screen(), IpodScreen::NowPlaying) {
            match self.overlay {
                IpodWheelOverlay::Scrub { .. } => {
                    let dur = self.snap.status.effective_duration();
                    if dur > 0.0 && self.snap.status.seekable {
                        let cur = self.snap.status.interpolated_position();
                        let step = (dur * 0.03).clamp(3.0, 12.0);
                        let target = (cur + f64::from(delta_steps) * step).clamp(0.0, dur);
                        self.snap.status.position = target;
                        self.snap.status.stamp = Instant::now();
                        self.overlay = IpodWheelOverlay::Scrub {
                            until: Instant::now() + Duration::from_secs(4),
                        };
                        dispatch_cmd(HubCommand::SeekTo(target));
                        self.redraw_all();
                        return;
                    }
                }
                _ => {
                    let next_db = step_volume_db(self.snap.status.volume_db, delta_steps);
                    self.snap.status.volume_db = next_db;
                    self.overlay = IpodWheelOverlay::Volume {
                        until: Instant::now() + OVERLAY_DURATION,
                    };
                    dispatch_cmd(HubCommand::SetVolumeDb(next_db));
                    self.redraw_all();
                    return;
                }
            }
        }

        let len = self.current_rows().len();
        if len == 0 {
            return;
        }
        let vis = self.last_visible_rows.max(1);
        if let Some(scr) = self.screen_stack.last_mut() {
            match scr {
                IpodScreen::RootMenu { selected, scroll }
                | IpodScreen::Playlists { selected, scroll }
                | IpodScreen::PlaylistTracks {
                    selected, scroll, ..
                }
                | IpodScreen::Queue { selected, scroll }
                | IpodScreen::History { selected, scroll }
                | IpodScreen::Settings { selected, scroll } => {
                    let next_idx = (*selected as isize + delta_steps as isize)
                        .clamp(0, (len - 1) as isize) as usize;
                    *selected = next_idx;
                    if *selected < *scroll {
                        *scroll = *selected;
                    } else if *selected >= *scroll + vis {
                        *scroll = *selected + 1 - vis;
                    }
                }
                IpodScreen::NowPlaying => {}
            }
        }
        self.redraw_all();
    }

    fn cycle_finish(&mut self) {
        self.cfg.finish = self.cfg.finish.cycle();
        save_ipod_config(&self.widget_id, &self.cfg);
        self.redraw_all();
    }

    fn redraw_all(&self) {
        if let Some(lcd) = self.lcd_widget.as_ref().and_then(|w| w.upgrade()) {
            lcd.queue_draw();
        }
        if let Some(wh) = self.wheel_widget.as_ref().and_then(|w| w.upgrade()) {
            wh.queue_draw();
        }
    }
}

fn finish_chassis_classes(card: &gtk::Box, finish: IpodFinish) {
    for f in IpodFinish::ALL {
        if f == finish {
            card.add_css_class(f.css_class());
        } else {
            card.remove_css_class(f.css_class());
        }
    }
}

// ---------------------------------------------------------------------------
// Cairo / Pango drawing helpers

fn set_u8_rgba(cr: &cairo::Context, rgb: [u8; 3], a: f64) {
    cr.set_source_rgba(
        f64::from(rgb[0]) / 255.0,
        f64::from(rgb[1]) / 255.0,
        f64::from(rgb[2]) / 255.0,
        a,
    );
}

fn rgba_u8(rgb: [u8; 3], a: f32) -> gdk::RGBA {
    gdk::RGBA::new(
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
        a,
    )
}

fn draw_pango_text(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    text: &str,
    x: f64,
    y: f64,
    max_w: f64,
    pt: f64,
    bold: bool,
    mono: bool,
    color: gdk::RGBA,
    align: pango::Alignment,
) {
    if max_w <= 2.0 || text.is_empty() {
        return;
    }
    let mut desc = pango::FontDescription::new();
    desc.set_family(if mono {
        "Fira Mono, IBM Plex Sans JP, monospace"
    } else {
        "Geist, IBM Plex Sans JP, sans-serif"
    });
    desc.set_weight(if bold {
        pango::Weight::Bold
    } else {
        pango::Weight::Normal
    });
    desc.set_size((pt * pango::SCALE as f64).round() as i32);

    let layout = widget.create_pango_layout(Some(text));
    layout.set_font_description(Some(&desc));
    layout.set_width((max_w.max(8.0) as i32) * pango::SCALE);
    layout.set_ellipsize(pango::EllipsizeMode::End);
    layout.set_alignment(align);
    layout.set_single_paragraph_mode(true);

    snapshot.save();
    snapshot.translate(&gtk::graphene::Point::new(x as f32, y as f32));
    snapshot.append_layout(&layout, &color);
    snapshot.restore();
}

fn draw_artwork_square(
    snapshot: &gtk::Snapshot,
    cr_fallback_area: (f64, f64, f64, f64),
    art_url: &str,
    seed_label: &str,
    is_pixel: bool,
    accent: [u8; 3],
    dark_lcd: bool,
) {
    let (ax, ay, aw, ah) = cr_fallback_area;
    let tex = lookup_cached_artwork(art_url);
    let rect = gtk::graphene::Rect::new(ax as f32, ay as f32, aw as f32, ah as f32);

    if let Some(texture) = tex {
        snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(
            rect,
            if is_pixel { 0.0 } else { 6.0 },
        ));
        snapshot.append_texture(&texture, &rect);
        snapshot.pop();
        if is_pixel {
            snapshot_mac9_outline(snapshot, ax, ay, aw, ah, 1.5, &rgba_u8([18, 20, 26], 0.90));
        } else {
            let br = rect_f(ax + 0.5, ay + 0.5, aw - 1.0, ah - 1.0);
            let rr = gtk::gsk::RoundedRect::from_rect(br, 6.0);
            let stroke = gdk::RGBA::new(1.0, 1.0, 1.0, 0.28);
            snapshot.append_border(&rr, &[1.0; 4], &[stroke; 4]);
        }
        return;
    }

    // Stylish deterministic music-note / vinyl artwork placeholder via pure GPU GSK.
    let mut hash: u32 = 2166136261;
    for b in seed_label.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    let alt = [
        ((hash & 0xff) as u8).saturating_add(40),
        (((hash >> 8) & 0xff) as u8).saturating_add(30),
        (((hash >> 16) & 0xff) as u8).saturating_add(50),
    ];
    let top_c = mix_u8(accent, alt, 0.42);
    let bot_c = mix_u8(top_c, if dark_lcd { [18, 22, 34] } else { [36, 48, 76] }, 0.52);

    if is_pixel {
        snapshot.append_color(&rgba_u8(top_c, 0.96), &rect);
        snapshot.append_color(&rgba_u8(bot_c, 0.92), &rect_f(ax, ay + ah * 0.55, aw, ah * 0.45));
        let white = gdk::RGBA::new(1.0, 1.0, 1.0, 0.90);
        let cx = (ax + aw * 0.5).floor();
        let cy = (ay + ah * 0.5).floor();
        let s = (aw / 16.0).max(2.0).floor();
        snapshot.append_color(&white, &rect_f(cx - 3.0 * s, cy - 3.0 * s, 6.0 * s, s * 1.4));
        snapshot.append_color(&white, &rect_f(cx - 3.0 * s, cy - 2.0 * s, s, 4.5 * s));
        snapshot.append_color(&white, &rect_f(cx + 2.0 * s, cy - 2.5 * s, s, 4.5 * s));
        snapshot.append_color(&white, &rect_f(cx - 4.5 * s, cy + 1.5 * s, 2.5 * s, 2.0 * s));
        snapshot.append_color(&white, &rect_f(cx + 0.5 * s, cy + 1.0 * s, 2.5 * s, 2.0 * s));
    } else {
        let rr = gtk::gsk::RoundedRect::from_rect(rect, 6.0);
        snapshot.push_rounded_clip(&rr);
        snapshot.append_linear_gradient(
            &rect,
            &gtk::graphene::Point::new(ax as f32, ay as f32),
            &gtk::graphene::Point::new((ax + aw) as f32, (ay + ah) as f32),
            &[
                gtk::gsk::ColorStop::new(0.0, rgba_u8(top_c, 1.0)),
                gtk::gsk::ColorStop::new(1.0, rgba_u8(bot_c, 1.0)),
            ],
        );
        snapshot.pop();
        let border_c = gdk::RGBA::new(1.0, 1.0, 1.0, 0.25);
        snapshot.append_border(&rr, &[1.0; 4], &[border_c; 4]);

        let note_c = gdk::RGBA::new(1.0, 1.0, 1.0, 0.90);
        let cx = (ax + aw * 0.5) as f32;
        let cy = (ay + ah * 0.5) as f32;
        let r = (aw * 0.13) as f32;
        let awf = aw as f32;
        let ahf = ah as f32;
        let heads = gtk::gsk::PathBuilder::new();
        heads.add_circle(&gtk::graphene::Point::new(cx - awf * 0.12, cy + ahf * 0.16), r);
        heads.add_circle(&gtk::graphene::Point::new(cx + awf * 0.12, cy + ahf * 0.10), r);
        snapshot.append_fill(&heads.to_path(), gtk::gsk::FillRule::Winding, &note_c);

        let beam = gtk::gsk::PathBuilder::new();
        beam.move_to(cx - awf * 0.04, cy + ahf * 0.15);
        beam.line_to(cx - awf * 0.04, cy - ahf * 0.20);
        beam.line_to(cx + awf * 0.20, cy - ahf * 0.26);
        beam.line_to(cx + awf * 0.20, cy + ahf * 0.09);
        snapshot.append_stroke(
            &beam.to_path(),
            &gtk::gsk::Stroke::new((awf * 0.07).max(2.0)),
            &note_c,
        );
    }
}

// ---------------------------------------------------------------------------
// Custom GTK4 Widget: IpodLcdCanvas

mod lcd_imp {
    use super::*;

    pub struct IpodLcdPriv {
        pub state: RefCell<Option<Rc<RefCell<IpodUiState>>>>,
    }

    impl Default for IpodLcdPriv {
        fn default() -> Self {
            Self {
                state: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for IpodLcdPriv {
        const NAME: &'static str = "RingoIpodLcdCanvas";
        type Type = super::IpodLcdCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for IpodLcdPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.add_css_class("ringo-ipod-lcd");
        }
    }

    impl WidgetImpl for IpodLcdPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 8 || hi <= 8 {
                return;
            }
            let Some(st_rc) = self.state.borrow().as_ref().cloned() else {
                return;
            };
            let w = wi as f64;
            let h = hi as f64;
            let Ok(mut st) = st_rc.try_borrow_mut() else {
                return;
            };
            render_ipod_lcd(obj.upcast_ref(), snapshot, w, h, &mut st);
        }
    }
}

glib::wrapper! {
    pub struct IpodLcdCanvas(ObjectSubclass<lcd_imp::IpodLcdPriv>)
        @extends gtk::Widget;
}

impl IpodLcdCanvas {
    fn new_preview(state: Rc<RefCell<IpodUiState>>) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().state.borrow_mut() = Some(state);
        obj
    }

    fn new(state: Rc<RefCell<IpodUiState>>) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().state.borrow_mut() = Some(Rc::clone(&state));
        obj.setup_controllers(state);
        obj
    }

    fn setup_controllers(&self, state: Rc<RefCell<IpodUiState>>) {
        // Pure non-touch iPod glass LCD: mouse-wheel scrolls menu/volume while dragging moves the widget.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let st_s = Rc::clone(&state);
            scroll.connect_scroll(move |_, _dx, dy| {
                let step = if dy > 0.05 {
                    1
                } else if dy < -0.05 {
                    -1
                } else {
                    0
                };
                if step != 0 {
                    let wh = st_s.try_borrow_mut().ok().and_then(|mut st| {
                        st.scroll_wheel(step);
                        st.wheel_widget.as_ref().and_then(|w| w.upgrade())
                    });
                    if let Some(wh) = wh {
                        wh.flash_rotary_step(step);
                    }
                }
                glib::Propagation::Stop
            });
        }
        self.add_controller(scroll);
    }
}

fn render_ipod_lcd(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    w: f64,
    h: f64,
    st: &mut IpodUiState,
) {

    let rstyle = st.render_style.get();
    let is_pixel = rstyle.pixel_art;
    let is_dark_sys = rstyle.mode == AppearanceMode::Dark;
    let finish = st.cfg.finish;
    let dark_lcd = is_dark_sys || finish == IpodFinish::Black;
    let pal = icons8_accent_palette(rstyle.accent_rgb);
    let mac9 = macos9_palette(rstyle);
    let [ink, _shadow, accent, tint, _paper] = pal;

    let rect = gtk::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    if is_pixel {
        let p = PIXEL_STEP;
        let bezel_bg = if dark_lcd {
            rgba_u8([18, 24, 32], 0.98)
        } else {
            rgba_u8([226, 234, 222], 0.98)
        };
        snapshot.append_color(&bezel_bg, &rect);
        snapshot_mac9_bevel_rect(
            snapshot,
            p,
            p,
            (w - 2.0 * p).max(4.0),
            (h - 2.0 * p).max(4.0),
            1.5,
            &rgba_u8(mac9.chrome_dark, 0.85),
            &rgba_u8(mac9.chrome_hi, if dark_lcd { 0.35 } else { 0.85 }),
        );
        snapshot_mac9_outline(snapshot, 0.0, 0.0, w, h, p, &rgba_u8(mac9.ink, 0.96));
    } else {
        let rr = gtk::gsk::RoundedRect::from_rect(rect, 8.0);
        let bg = if dark_lcd {
            gdk::RGBA::new(0.05, 0.06, 0.09, 0.96)
        } else {
            gdk::RGBA::new(0.95, 0.97, 0.99, 0.98)
        };
        snapshot.push_rounded_clip(&rr);
        snapshot.append_color(&bg, &rect);
        snapshot.pop();
        let border_c = if dark_lcd {
            gdk::RGBA::new(0.0, 0.0, 0.0, 0.72)
        } else {
            gdk::RGBA::new(0.28, 0.32, 0.38, 0.45)
        };
        let br = rect_f(0.5, 0.5, w - 1.0, h - 1.0);
        snapshot.append_border(
            &gtk::gsk::RoundedRect::from_rect(br, 8.0),
            &[1.2; 4],
            &[border_c; 4],
        );
    }

    let pad = if is_pixel { 3.0 } else { 2.0 };
    let ix = pad;
    let iy = pad;
    let iw = (w - 2.0 * pad).max(16.0);
    let ih = (h - 2.0 * pad).max(16.0);

    // Status bar height
    let bar_h = if st.size == "small" { 16.0 } else { 20.0 };
    {
        let bar_rect = rect_f(ix, iy, iw, bar_h);
        if is_pixel {
            let bar_bg = if dark_lcd {
                mix_u8(mac9.chrome_bg, [26, 32, 46], 0.45)
            } else {
                mac9.chrome_bg
            };
            snapshot.append_color(&rgba_u8(bar_bg, 0.98), &bar_rect);
            snapshot_mac9_bevel_rect(
                snapshot,
                ix,
                iy,
                iw,
                (bar_h - 1.5).max(4.0),
                1.0,
                &rgba_u8(mac9.chrome_hi, if dark_lcd { 0.48 } else { 0.90 }),
                &rgba_u8(mac9.chrome_shade, 0.65),
            );
            snapshot.append_color(&rgba_u8(mac9.ink, 0.92), &rect_f(ix, iy + bar_h - 1.5, iw, 1.5));
        } else {
            let (top_c, bot_c) = if dark_lcd {
                (
                    gdk::RGBA::new(0.20, 0.22, 0.28, 0.96),
                    gdk::RGBA::new(0.11, 0.13, 0.17, 0.96),
                )
            } else {
                (
                    gdk::RGBA::new(0.96, 0.98, 1.0, 0.98),
                    gdk::RGBA::new(0.82, 0.86, 0.91, 0.98),
                )
            };
            snapshot.append_linear_gradient(
                &bar_rect,
                &gtk::graphene::Point::new(ix as f32, iy as f32),
                &gtk::graphene::Point::new(ix as f32, (iy + bar_h) as f32),
                &[
                    gtk::gsk::ColorStop::new(0.0, top_c),
                    gtk::gsk::ColorStop::new(1.0, bot_c),
                ],
            );
            snapshot.append_color(
                &gdk::RGBA::new(0.0, 0.0, 0.0, if dark_lcd { 0.45 } else { 0.16 }),
                &rect_f(ix, iy + bar_h - 1.0, iw, 1.0),
            );
        }

        // Authentic iPod top status bar: Left playback icon, right green battery capsule
        let icon_y = iy + bar_h * 0.5;
        let left_x = ix + 7.0;
        let icon_rgba = if dark_lcd {
            gdk::RGBA::new(0.92, 0.95, 1.0, 0.92)
        } else {
            gdk::RGBA::new(0.14, 0.18, 0.25, 0.92)
        };
        if st.snap.status.state == "playing" {
            let pb = gtk::gsk::PathBuilder::new();
            pb.move_to(left_x as f32, (icon_y - 4.0) as f32);
            pb.line_to((left_x + 6.5) as f32, icon_y as f32);
            pb.line_to(left_x as f32, (icon_y + 4.0) as f32);
            pb.close();
            snapshot.append_fill(&pb.to_path(), gtk::gsk::FillRule::Winding, &icon_rgba);
        } else if st.snap.status.state == "paused" {
            snapshot.append_color(&icon_rgba, &rect_f(left_x, icon_y - 3.5, 2.2, 7.0));
            snapshot.append_color(&icon_rgba, &rect_f(left_x + 3.6, icon_y - 3.5, 2.2, 7.0));
        } else {
            snapshot.append_color(&icon_rgba, &rect_f(left_x, icon_y - 2.6, 5.2, 5.2));
        }

        let bat_w = if st.size == "small" { 11.0 } else { 15.0 };
        let bat_h = if st.size == "small" { 6.0 } else { 8.0 };
        let bat_x = ix + iw - bat_w - 8.0;
        let bat_y = icon_y - bat_h * 0.5;
        if is_pixel {
            let ink_rgba = rgba_u8(ink, 0.88);
            snapshot.append_color(&ink_rgba, &rect_f(bat_x, bat_y, bat_w, bat_h));
            snapshot.append_color(&ink_rgba, &rect_f(bat_x + bat_w, icon_y - 1.5, 2.0, 3.0));
            if st.snap.status.connected {
                snapshot.append_color(
                    &rgba_u8([48, 209, 88], 0.98),
                    &rect_f(bat_x + 1.5, bat_y + 1.5, (bat_w - 3.0).max(2.0), (bat_h - 3.0).max(2.0)),
                );
            } else {
                snapshot.append_color(
                    &rgba_u8([228, 72, 62], 0.92),
                    &rect_f(bat_x + 1.5, bat_y + 1.5, 3.0, (bat_h - 3.0).max(2.0)),
                );
            }
        } else {
            let bat_r = rect_f(bat_x, bat_y, bat_w, bat_h);
            let bat_rr = gtk::gsk::RoundedRect::from_rect(bat_r, 1.8);
            let track_bg = if dark_lcd {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.30)
            } else {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.14)
            };
            snapshot.push_rounded_clip(&bat_rr);
            snapshot.append_color(&track_bg, &bat_r);
            snapshot.pop();
            if st.snap.status.connected {
                let fill_r = rect_f(
                    bat_x + 1.2,
                    bat_y + 1.2,
                    (bat_w - 2.4).max(2.0),
                    (bat_h - 2.4).max(2.0),
                );
                let fill_rr = gtk::gsk::RoundedRect::from_rect(fill_r, 1.0);
                snapshot.push_rounded_clip(&fill_rr);
                snapshot.append_linear_gradient(
                    &fill_r,
                    &gtk::graphene::Point::new(bat_x as f32, bat_y as f32),
                    &gtk::graphene::Point::new(bat_x as f32, (bat_y + bat_h) as f32),
                    &[
                        gtk::gsk::ColorStop::new(0.0, gdk::RGBA::new(0.45, 0.92, 0.54, 0.98)),
                        gtk::gsk::ColorStop::new(1.0, gdk::RGBA::new(0.14, 0.66, 0.28, 0.98)),
                    ],
                );
                snapshot.pop();
            } else {
                let fill_r = rect_f(bat_x + 1.2, bat_y + 1.2, 3.0, (bat_h - 2.4).max(2.0));
                let fill_rr = gtk::gsk::RoundedRect::from_rect(fill_r, 1.0);
                snapshot.push_rounded_clip(&fill_rr);
                snapshot.append_color(&gdk::RGBA::new(0.92, 0.30, 0.26, 0.94), &fill_r);
                snapshot.pop();
            }
            let cap_c = if dark_lcd {
                gdk::RGBA::new(0.85, 0.88, 0.94, 0.78)
            } else {
                gdk::RGBA::new(0.22, 0.26, 0.34, 0.78)
            };
            snapshot.append_border(&bat_rr, &[0.9; 4], &[cap_c; 4]);
            snapshot.append_color(&cap_c, &rect_f(bat_x + bat_w + 0.4, icon_y - 1.6, 1.8, 3.2));
        }
    }

    let bar_fg = if dark_lcd {
        gdk::RGBA::new(0.93, 0.95, 0.99, 0.96)
    } else {
        gdk::RGBA::new(0.10, 0.13, 0.18, 0.96)
    };
    let bar_pt = if st.size == "small" { 7.5 } else { 8.5 };
    let (title_left, title_right) = match st.size.as_str() {
        "small" => (20.0, 20.0),
        "medium" => (18.0, 58.0),
        _ => (52.0, 52.0),
    };
    draw_pango_text(
        widget,
        snapshot,
        &st.current_screen().title(),
        ix + title_left,
        iy + if st.size == "small" { 2.0 } else { 3.0 },
        (iw - title_left - title_right).max(20.0),
        bar_pt,
        true,
        is_pixel,
        bar_fg,
        pango::Alignment::Center,
    );

    if st.size != "small" {
        let right_txt = if matches!(st.overlay, IpodWheelOverlay::Volume { .. }) {
            format!("{}%", db_to_volume_percent(st.snap.status.volume_db))
        } else {
            let now = Local::now();
            now.format("%H:%M").to_string()
        };
        draw_pango_text(
            widget,
            snapshot,
            &right_txt,
            ix + iw - 56.0,
            iy + 3.0,
            30.0,
            7.2,
            true,
            true,
            rgba_u8(if dark_lcd { [190, 200, 220] } else { [70, 82, 102] }, 0.85),
            pango::Alignment::Right,
        );
    }

    // Content area below status bar
    let cy = iy + bar_h;
    let ch = (ih - bar_h).max(12.0);
    let content_rect = gtk::graphene::Rect::new(ix as f32, cy as f32, iw as f32, ch as f32);
    snapshot.push_clip(&content_rect);

    // Optional horizontal slide transition offset
    let slide_dx = if let Some(anim) = st.slide {
        let frac = (anim.started.elapsed().as_secs_f64() / SLIDE_DURATION_SECS).clamp(0.0, 1.0);
        if frac >= 1.0 {
            st.slide = None;
            0.0
        } else {
            let eased = 1.0 - (1.0 - frac).powi(3);
            (1.0 - eased) * (iw * 0.35) * f64::from(anim.dir)
        }
    } else {
        0.0
    };

    if slide_dx.abs() > 0.5 {
        snapshot.save();
        snapshot.translate(&gtk::graphene::Point::new(slide_dx as f32, 0.0));
    }

    if matches!(st.current_screen(), IpodScreen::NowPlaying) {
        render_now_playing_lcd(
            widget,
            snapshot,
            ix,
            cy,
            iw,
            ch,
            st,
            dark_lcd,
            is_pixel,
            accent,
            tint,
        );
    } else {
        render_menu_lcd(
            widget,
            snapshot,
            ix,
            cy,
            iw,
            ch,
            st,
            dark_lcd,
            is_pixel,
            accent,
        );
    }

    if slide_dx.abs() > 0.5 {
        snapshot.restore();
    }
    snapshot.pop();
}

#[allow(clippy::too_many_arguments)]
fn render_menu_lcd(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    st: &mut IpodUiState,
    dark_lcd: bool,
    is_pixel: bool,
    accent: [u8; 3],
) {
    let split = st.size == "large" && w >= 240.0;
    let list_w = if split { (w * 0.58).round() } else { w };
    let row_h = if st.size == "small" {
        15.0
    } else if st.size == "medium" {
        19.0
    } else {
        21.0
    };
    let vis_rows = ((h / row_h).floor() as usize).max(1);
    st.last_visible_rows = vis_rows;
    st.clamp_current_selection();

    let rows = st.current_rows();
    let (selected, scroll) = match st.current_screen() {
        IpodScreen::RootMenu { selected, scroll }
        | IpodScreen::Playlists { selected, scroll }
        | IpodScreen::PlaylistTracks {
            selected, scroll, ..
        }
        | IpodScreen::Queue { selected, scroll }
        | IpodScreen::History { selected, scroll }
        | IpodScreen::Settings { selected, scroll } => (*selected, *scroll),
        IpodScreen::NowPlaying => (0, 0),
    };

    let sb_w = if rows.len() > vis_rows { 5.0 } else { 0.0 };
    let item_w = (list_w - sb_w).max(20.0);

    let sel_top = mix_u8(accent, [62, 168, 255], 0.35);
    let sel_bot = mix_u8(accent, [10, 88, 196], 0.45);
    let text_fg = if dark_lcd {
        gdk::RGBA::new(0.92, 0.94, 0.98, 0.94)
    } else {
        gdk::RGBA::new(0.10, 0.12, 0.16, 0.94)
    };
    let muted_fg = if dark_lcd {
        gdk::RGBA::new(0.68, 0.72, 0.80, 0.82)
    } else {
        gdk::RGBA::new(0.36, 0.40, 0.48, 0.85)
    };

    {
        for v in 0..vis_rows {
            let idx = scroll + v;
            if idx >= rows.len() {
                break;
            }
            let ry = y + (v as f64) * row_h;
            if idx == selected {
                let row_rect = rect_f(x, ry, item_w, row_h);
                if is_pixel {
                    let row_hi = mix_u8(accent, [255, 255, 255], 0.35);
                    let row_sh = mix_u8(accent, [0, 0, 0], 0.35);
                    snapshot.append_color(&rgba_u8(accent, 0.96), &row_rect);
                    snapshot.append_color(&rgba_u8(row_hi, 0.88), &rect_f(x, ry, item_w, 1.0));
                    snapshot.append_color(&rgba_u8(row_sh, 0.82), &rect_f(x, ry + row_h - 1.0, item_w, 1.0));
                } else {
                    snapshot.append_linear_gradient(
                        &row_rect,
                        &gtk::graphene::Point::new(x as f32, ry as f32),
                        &gtk::graphene::Point::new(x as f32, (ry + row_h) as f32),
                        &[
                            gtk::gsk::ColorStop::new(0.0, rgba_u8(sel_top, 1.0)),
                            gtk::gsk::ColorStop::new(1.0, rgba_u8(sel_bot, 1.0)),
                        ],
                    );
                }
            } else if v > 0 {
                let sep_c = if dark_lcd {
                    gdk::RGBA::new(1.0, 1.0, 1.0, 0.06)
                } else {
                    gdk::RGBA::new(0.0, 0.0, 0.0, 0.05)
                };
                snapshot.append_color(&sep_c, &rect_f(x + 4.0, ry, item_w - 8.0, 0.8));
            }
        }

        // Classic thin scrollbar
        if rows.len() > vis_rows && sb_w > 0.0 {
            let track_x = x + list_w - sb_w + 1.0;
            let track_h = (h - 4.0).max(8.0);
            let tr_c = if dark_lcd {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.12)
            } else {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.10)
            };
            snapshot.append_color(&tr_c, &rect_f(track_x, y + 2.0, 2.5, track_h));

            let frac_h = (vis_rows as f64 / rows.len() as f64).clamp(0.14, 1.0);
            let thumb_h = (track_h * frac_h).max(10.0);
            let max_scroll = rows.len().saturating_sub(vis_rows).max(1) as f64;
            let thumb_y = y + 2.0 + (track_h - thumb_h) * (scroll as f64 / max_scroll).clamp(0.0, 1.0);
            snapshot.append_color(&rgba_u8(accent, 0.85), &rect_f(track_x, thumb_y, 2.5, thumb_h));
        }
    }

    let font_pt = if st.size == "small" { 7.5 } else { 8.5 };
    let text_top_off = ((row_h - (font_pt + 4.0)) * 0.5).max(1.0);

    for v in 0..vis_rows {
        let idx = scroll + v;
        if idx >= rows.len() {
            break;
        }
        let row = &rows[idx];
        let ry = y + (v as f64) * row_h;
        let is_sel = idx == selected;
        let fg = if is_sel {
            gdk::RGBA::new(1.0, 1.0, 1.0, 0.99)
        } else {
            text_fg
        };
        let sub_fg = if is_sel {
            gdk::RGBA::new(1.0, 1.0, 1.0, 0.88)
        } else {
            muted_fg
        };

        let left_prefix = if row.is_active { "♪ " } else { "" };
        let title_str = format!("{left_prefix}{}", row.label);
        let right_pad = if row.has_chevron { 14.0 } else { 6.0 };
        let badge_w = if row.badge.is_empty() || st.size == "small" {
            0.0
        } else {
            42.0
        };
        let lbl_w = (item_w - 10.0 - right_pad - badge_w).max(20.0);

        draw_pango_text(
            widget,
            snapshot,
            &title_str,
            x + 6.0,
            ry + text_top_off,
            lbl_w,
            font_pt,
            is_sel || row.is_active,
            is_pixel,
            fg,
            pango::Alignment::Left,
        );
        if badge_w > 0.0 && !row.badge.is_empty() {
            draw_pango_text(
                widget,
                snapshot,
                &row.badge,
                x + item_w - right_pad - badge_w,
                ry + text_top_off + 0.5,
                badge_w - 2.0,
                font_pt - 1.0,
                false,
                true,
                sub_fg,
                pango::Alignment::Right,
            );
        }
        if row.has_chevron {
            draw_pango_text(
                widget,
                snapshot,
                "›",
                x + item_w - 11.0,
                ry + text_top_off - 1.0,
                10.0,
                font_pt + 1.5,
                true,
                is_pixel,
                sub_fg,
                pango::Alignment::Right,
            );
        }
    }

    // Large size split-screen preview pane on right
    if split {
        let px = x + list_w;
        let pw = (w - list_w).max(24.0);
        let pane_rect = rect_f(px, y, pw, h);
        let pane_bg = if dark_lcd {
            gdk::RGBA::new(0.0, 0.0, 0.0, 0.22)
        } else {
            gdk::RGBA::new(0.88, 0.91, 0.95, 0.65)
        };
        snapshot.append_color(&pane_bg, &pane_rect);
        let div_c = if dark_lcd {
            gdk::RGBA::new(1.0, 1.0, 1.0, 0.14)
        } else {
            gdk::RGBA::new(0.0, 0.0, 0.0, 0.12)
        };
        snapshot.append_color(&div_c, &rect_f(px, y, 1.0, h));

        let highlighted_pl = st.highlighted_playlist();
        let in_settings = matches!(st.current_screen(), IpodScreen::Settings { .. });
        let (art_url, seed, title_txt, sub_txt) = if let Some(ref pl) = highlighted_pl {
            (
                pl.cover_url.clone(),
                pl.name.clone(),
                pl.name.clone(),
                pl.subtitle_text(),
            )
        } else if in_settings {
            let (cur_t, cur_s) = if let Some(ref tr) = st.snap.status.track {
                (tr.art_url.clone(), tr.display_title())
            } else {
                (String::new(), "音楽プレイヤー設定".to_string())
            };
            (
                cur_t,
                cur_s,
                format!("外観: {}", st.cfg.finish.label_ja()),
                format!(
                    "SHF {} · RPT {}",
                    if st.snap.status.shuffle { "ON" } else { "OFF" },
                    st.snap.status.repeat.to_uppercase()
                ),
            )
        } else if let Some(ref tr) = st.snap.status.track {
            (
                tr.art_url.clone(),
                tr.display_title(),
                tr.display_title(),
                tr.display_artist(),
            )
        } else {
            (
                String::new(),
                "音楽プレイヤー".to_string(),
                "音楽プレイヤー".to_string(),
                format!("{} プレイリスト", st.snap.playlists.len()),
            )
        };

        let art_sz = (pw - 26.0).min(h - 38.0).clamp(48.0, 84.0);
        let art_x = px + (pw - art_sz) * 0.5;
        let art_y = y + 8.0;
        draw_artwork_square(
            snapshot,
            (art_x, art_y, art_sz, art_sz),
            &art_url,
            &seed,
            is_pixel,
            accent,
            dark_lcd,
        );

        // Subtle iPod Classic glossy cover reflection strip beneath cover art
        if !is_pixel {
            let refl_y = art_y + art_sz + 1.0;
            let refl_h = (h - (refl_y - y) - 28.0).clamp(0.0, 12.0);
            if refl_h > 3.0 {
                let rrect = rect_f(art_x, refl_y, art_sz, refl_h);
                snapshot.append_linear_gradient(
                    &rrect,
                    &gtk::graphene::Point::new(art_x as f32, refl_y as f32),
                    &gtk::graphene::Point::new(art_x as f32, (refl_y + refl_h) as f32),
                    &[
                        gtk::gsk::ColorStop::new(0.0, rgba_u8(accent, 0.22)),
                        gtk::gsk::ColorStop::new(1.0, gdk::RGBA::new(0.0, 0.0, 0.0, 0.0)),
                    ],
                );
            }
        }

        let cap_y = art_y + art_sz + 6.0;
        draw_pango_text(
            widget,
            snapshot,
            &title_txt,
            px + 6.0,
            cap_y,
            pw - 12.0,
            7.8,
            true,
            is_pixel,
            text_fg,
            pango::Alignment::Center,
        );
        if !sub_txt.is_empty() {
            draw_pango_text(
                widget,
                snapshot,
                &sub_txt,
                px + 6.0,
                cap_y + 12.0,
                pw - 12.0,
                6.8,
                false,
                is_pixel,
                muted_fg,
                pango::Alignment::Center,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_now_playing_lcd(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    st: &mut IpodUiState,
    dark_lcd: bool,
    is_pixel: bool,
    accent: [u8; 3],
    tint: [u8; 3],
) {
    let text_fg = if dark_lcd {
        gdk::RGBA::new(0.95, 0.97, 1.0, 0.97)
    } else {
        gdk::RGBA::new(0.08, 0.10, 0.14, 0.96)
    };
    let muted_fg = if dark_lcd {
        gdk::RGBA::new(0.70, 0.75, 0.84, 0.86)
    } else {
        gdk::RGBA::new(0.32, 0.36, 0.44, 0.88)
    };
    let accent_fg = if dark_lcd {
        rgba_u8(mix_u8(accent, [255, 255, 255], 0.35), 0.96)
    } else {
        rgba_u8(accent, 0.96)
    };

    let Some(track) = st.snap.status.track.clone() else {
        let msg = if !st.snap.status.connected {
            "cliamp 待機中…"
        } else {
            "停止中 · MENU でプレイリスト"
        };
        draw_pango_text(
            widget,
            snapshot,
            msg,
            x + 8.0,
            y + h * 0.36,
            w - 16.0,
            if st.size == "small" { 7.5 } else { 9.0 },
            true,
            is_pixel,
            muted_fg,
            pango::Alignment::Center,
        );
        return;
    };

    let title = track.display_title();
    let artist = track.display_artist();
    let pos = st.snap.status.interpolated_position();
    let dur = st.snap.status.effective_duration();
    let frac = if dur > 0.0 && !track.live {
        (pos / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let overlay_active = match st.overlay {
        IpodWheelOverlay::Volume { until } | IpodWheelOverlay::Scrub { until } => {
            if Instant::now() < until {
                Some(st.overlay)
            } else {
                st.overlay = IpodWheelOverlay::None;
                None
            }
        }
        IpodWheelOverlay::None => None,
    };

    // Layout text + artwork based on size
    let pad_x = if st.size == "small" { 6.0 } else { 10.0 };
    let pad_y = if st.size == "small" { 4.0 } else { 8.0 };
    let bar_zone_h = if st.size == "small" { 16.0 } else { 28.0 };
    let info_h = (h - pad_y * 2.0 - bar_zone_h).max(16.0);

    if st.size == "small" {
        draw_pango_text(
            widget,
            snapshot,
            &title,
            x + pad_x,
            y + 2.0,
            w - pad_x * 2.0,
            8.2,
            true,
            is_pixel,
            text_fg,
            pango::Alignment::Left,
        );
        draw_pango_text(
            widget,
            snapshot,
            &artist,
            x + pad_x,
            y + 14.0,
            w - pad_x * 2.0,
            7.0,
            false,
            is_pixel,
            muted_fg,
            pango::Alignment::Left,
        );
    } else {
        let art_sz = if st.size == "large" {
            (info_h - 4.0).clamp(58.0, 88.0)
        } else {
            (info_h - 4.0).clamp(44.0, 62.0)
        };
        let art_x = x + pad_x;
        let art_y = y + pad_y + (info_h - art_sz) * 0.5;
        draw_artwork_square(
            snapshot,
            (art_x, art_y, art_sz, art_sz),
            &track.art_url,
            &title,
            is_pixel,
            accent,
            dark_lcd,
        );

        let tx = art_x + art_sz + 10.0;
        let tw = (x + w - pad_x - tx).max(30.0);
        let mut cy = art_y + 2.0;

        if st.snap.status.total > 0 && st.snap.status.index >= 0 {
            let idx_str = format!("{} / {}", st.snap.status.index + 1, st.snap.status.total);
            let mut badges = idx_str;
            if st.snap.status.shuffle {
                badges.push_str("  SHF");
            }
            if st.snap.status.repeat == "all" {
                badges.push_str("  RPT");
            } else if st.snap.status.repeat == "one" {
                badges.push_str("  RPT1");
            }
            draw_pango_text(
                widget,
                snapshot,
                &badges,
                tx,
                cy,
                tw,
                7.2,
                true,
                true,
                muted_fg,
                pango::Alignment::Left,
            );
            cy += 13.0;
        }

        draw_pango_text(
            widget,
            snapshot,
            &title,
            tx,
            cy,
            tw,
            if st.size == "large" { 10.5 } else { 9.2 },
            true,
            is_pixel,
            text_fg,
            pango::Alignment::Left,
        );
        cy += if st.size == "large" { 17.0 } else { 15.0 };

        draw_pango_text(
            widget,
            snapshot,
            &artist,
            tx,
            cy,
            tw,
            if st.size == "large" { 8.6 } else { 7.8 },
            false,
            is_pixel,
            muted_fg,
            pango::Alignment::Left,
        );
        cy += 14.0;

        if st.size == "large" {
            let sub = if !track.album.trim().is_empty() {
                track.album.clone()
            } else if !st.snap.status.source_name.is_empty() {
                st.snap.status.source_name.clone()
            } else {
                String::new()
            };
            if !sub.is_empty() {
                draw_pango_text(
                    widget,
                    snapshot,
                    &sub,
                    tx,
                    cy,
                    tw,
                    7.5,
                    false,
                    is_pixel,
                    accent_fg,
                    pango::Alignment::Left,
                );
            }
        }
    }

    // Bottom bar: Volume overlay OR glossy scrubber bar
    let bx = x + pad_x;
    let bw = (w - pad_x * 2.0).max(20.0);
        let bh = if is_pixel {
            if st.size == "small" { 8.0 } else { 10.0 }
        } else if st.size == "small" {
            6.0
        } else {
            8.0
        };
        let by = y + h - if st.size == "small" { 11.0 } else { 20.0 };

        let bar_rect = rect_f(bx, by, bw, bh);
        {
            let (fill_frac, is_vol, is_scrub) = match overlay_active {
                Some(IpodWheelOverlay::Volume { .. }) => {
                    let vf = ((st.snap.status.volume_db - VOLUME_MIN_DB)
                        / (VOLUME_MAX_DB - VOLUME_MIN_DB))
                        .clamp(0.0, 1.0);
                    (vf, true, false)
                }
                Some(IpodWheelOverlay::Scrub { .. }) => (frac, false, true),
                _ => (frac, false, false),
            };
            let fill_w = (bw * fill_frac).clamp(0.0, bw);

            if is_pixel {
                let c = if is_vol { tint } else { accent };
                snapshot_mac9_fluted_bar(
                    snapshot,
                    bx,
                    by,
                    bw,
                    bh,
                    fill_frac,
                    c,
                    st.render_style.get(),
                );
            } else {
                let rr = gtk::gsk::RoundedRect::from_rect(bar_rect, (bh * 0.5) as f32);
                let tr_c = if dark_lcd {
                    gdk::RGBA::new(1.0, 1.0, 1.0, 0.14)
                } else {
                    gdk::RGBA::new(0.0, 0.0, 0.0, 0.14)
                };
                snapshot.push_rounded_clip(&rr);
                snapshot.append_color(&tr_c, &bar_rect);
                snapshot.pop();

                if fill_w > 0.5 {
                    let fw = fill_w.max(bh.min(fill_w));
                    let fill_r = rect_f(bx, by, fw, bh);
                    let fill_rr = gtk::gsk::RoundedRect::from_rect(fill_r, (bh * 0.5) as f32);
                    let top_c = mix_u8(accent, [96, 196, 255], if is_vol { 0.45 } else { 0.28 });
                    let bot_c = mix_u8(accent, [14, 92, 200], 0.35);
                    snapshot.push_rounded_clip(&fill_rr);
                    snapshot.append_linear_gradient(
                        &fill_r,
                        &gtk::graphene::Point::new(bx as f32, by as f32),
                        &gtk::graphene::Point::new(bx as f32, (by + bh) as f32),
                        &[
                            gtk::gsk::ColorStop::new(0.0, rgba_u8(top_c, 1.0)),
                            gtk::gsk::ColorStop::new(1.0, rgba_u8(bot_c, 1.0)),
                        ],
                    );
                    snapshot.pop();
                }
            }

            if is_scrub {
                if is_pixel {
                    let mac9 = macos9_palette(st.render_style.get());
                    let sx = (bx + fill_w - 4.0).clamp(bx, bx + bw - 8.0);
                    let sy = by - 1.0;
                    snapshot.append_color(&rgba_u8([246, 247, 250], 0.98), &rect_f(sx, sy, 8.0, bh + 2.0));
                    snapshot_mac9_outline(snapshot, sx, sy, 8.0, bh + 2.0, 1.0, &rgba_u8(mac9.ink, 0.92));
                } else {
                    let sx = (bx + fill_w) as f32;
                    let sy = (by + bh * 0.5) as f32;
                    let pb = gtk::gsk::PathBuilder::new();
                    pb.move_to(sx, sy - 5.0);
                    pb.line_to(sx + 5.0, sy);
                    pb.line_to(sx, sy + 5.0);
                    pb.line_to(sx - 5.0, sy);
                    pb.close();
                    snapshot.append_fill(
                        &pb.to_path(),
                        gtk::gsk::FillRule::Winding,
                        &gdk::RGBA::new(1.0, 1.0, 1.0, 0.98),
                    );
                }
            }
        }

    if st.size != "small" {
        let label_y = by + bh + 2.0;
        match overlay_active {
            Some(IpodWheelOverlay::Volume { .. }) => {
                let pct = db_to_volume_percent(st.snap.status.volume_db);
                draw_pango_text(
                    widget,
                    snapshot,
                    &format!("音量 {pct}%"),
                    bx,
                    label_y,
                    bw,
                    7.2,
                    true,
                    true,
                    accent_fg,
                    pango::Alignment::Center,
                );
            }
            Some(IpodWheelOverlay::Scrub { .. }) => {
                draw_pango_text(
                    widget,
                    snapshot,
                    &format!(
                        "◆ スクラブ: {} / {}",
                        format_mmss(pos),
                        if dur > 0.0 {
                            format_mmss(dur)
                        } else {
                            "--:--".to_string()
                        }
                    ),
                    bx,
                    label_y,
                    bw,
                    7.2,
                    true,
                    true,
                    accent_fg,
                    pango::Alignment::Center,
                );
            }
            _ => {
                let left_s = format_mmss(pos);
                let right_s = if track.live {
                    "LIVE".to_string()
                } else {
                    format_remaining(pos, dur)
                };
                draw_pango_text(
                    widget,
                    snapshot,
                    &left_s,
                    bx,
                    label_y,
                    bw * 0.48,
                    7.0,
                    true,
                    true,
                    muted_fg,
                    pango::Alignment::Left,
                );
                draw_pango_text(
                    widget,
                    snapshot,
                    &right_s,
                    bx + bw * 0.52,
                    label_y,
                    bw * 0.48,
                    7.0,
                    true,
                    true,
                    muted_fg,
                    pango::Alignment::Right,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Custom GTK4 Widget: IpodWheelCanvas (Interactive Click Wheel)

#[derive(Default)]
struct WheelUiState {
    hovered: Option<WheelZone>,
    pressed: Option<WheelZone>,
    drag_start: Option<(f64, f64)>,
    rotary_angle: Option<f64>,
    scroll_flash: Option<(f64, Instant)>,
    hold_gen: u64,
    hold_fired: bool,
    rotary: WheelRotaryState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WheelCacheKey {
    wi: i32,
    hi: i32,
    scale: i32,
    pixel_art: bool,
    is_light: bool,
    finish: IpodFinish,
    palette: [[u8; 3]; 5],
    hovered: Option<WheelZone>,
    pressed: Option<WheelZone>,
}

mod wheel_imp {
    use super::*;

    pub struct IpodWheelPriv {
        pub app_state: RefCell<Option<Rc<RefCell<IpodUiState>>>>,
        pub wheel_state: RefCell<WheelUiState>,
        pub static_cache: RefCell<Option<(WheelCacheKey, gdk::MemoryTexture)>>,
    }

    impl Default for IpodWheelPriv {
        fn default() -> Self {
            Self {
                app_state: RefCell::new(None),
                wheel_state: RefCell::new(WheelUiState::default()),
                static_cache: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for IpodWheelPriv {
        const NAME: &'static str = "RingoIpodWheelCanvas";
        type Type = super::IpodWheelCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for IpodWheelPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(false);
            obj.set_vexpand(false);
            obj.add_css_class("ringo-ipod-wheel");
            obj.add_css_class("ringo-ipod-interactive");
        }
    }

    impl WidgetImpl for IpodWheelPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 8 || hi <= 8 {
                return;
            }
            let Some(app_rc) = self.app_state.borrow().as_ref().cloned() else {
                return;
            };
            let Ok(app) = app_rc.try_borrow() else {
                return;
            };
            let Ok(ws) = self.wheel_state.try_borrow() else {
                return;
            };
            render_click_wheel(
                obj.upcast_ref(),
                snapshot,
                wi,
                hi,
                obj.scale_factor().max(1),
                &app,
                &ws,
                &self.static_cache,
            );
        }
    }
}

glib::wrapper! {
    pub struct IpodWheelCanvas(ObjectSubclass<wheel_imp::IpodWheelPriv>)
        @extends gtk::Widget;
}

impl IpodWheelCanvas {
    fn new_preview(state: Rc<RefCell<IpodUiState>>, size_px: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.set_size_request(size_px, size_px);
        *obj.imp().app_state.borrow_mut() = Some(state);
        obj
    }

    fn new(state: Rc<RefCell<IpodUiState>>, size_px: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.set_size_request(size_px, size_px);
        *obj.imp().app_state.borrow_mut() = Some(Rc::clone(&state));
        obj.setup_controllers(state);
        obj
    }

    fn geom(&self) -> (f64, f64, f64, f64) {
        let w = self.width() as f64;
        let h = self.height() as f64;
        let cx = w * 0.5;
        let cy = h * 0.5;
        let outer_r = (w.min(h) * 0.5 - 1.5).max(12.0);
        let center_r = (outer_r * 0.36).max(8.0);
        (cx, cy, outer_r, center_r)
    }

    fn flash_rotary_step(&self, delta_steps: i32) {
        if let Ok(mut ws) = self.imp().wheel_state.try_borrow_mut() {
            let base = ws.scroll_flash.map(|(a, _)| a).unwrap_or(-0.5 * PI);
            let next_ang = base + f64::from(delta_steps) * ROTARY_STEP_RAD;
            ws.scroll_flash = Some((next_ang, Instant::now() + Duration::from_millis(280)));
        }
        self.queue_draw();
    }

    fn expire_scroll_flash(&self, now: Instant) -> bool {
        let expired = self
            .imp()
            .wheel_state
            .try_borrow_mut()
            .ok()
            .is_some_and(|mut ws| match ws.scroll_flash {
                Some((_, until)) if now >= until => {
                    ws.scroll_flash = None;
                    true
                }
                _ => false,
            });
        if expired {
            self.queue_draw();
        }
        expired
    }

    fn setup_controllers(&self, state: Rc<RefCell<IpodUiState>>) {
        let motion = gtk::EventControllerMotion::new();
        {
            let weak = self.downgrade();
            motion.connect_motion(move |_, x, y| {
                let Some(w) = weak.upgrade() else { return };
                let (cx, cy, outer_r, center_r) = w.geom();
                let zone = wheel_hit_test(x, y, cx, cy, outer_r, center_r);
                let next_hover = (zone != WheelZone::Outside).then_some(zone);
                let changed = {
                    let Ok(mut ws) = w.imp().wheel_state.try_borrow_mut() else {
                        return;
                    };
                    let diff = ws.hovered != next_hover;
                    ws.hovered = next_hover;
                    diff
                };
                if next_hover.is_some() {
                    w.set_cursor_from_name(Some("pointer"));
                } else {
                    w.set_cursor(None);
                }
                if changed {
                    w.queue_draw();
                }
            });
        }
        {
            let weak = self.downgrade();
            motion.connect_leave(move |_| {
                let Some(w) = weak.upgrade() else { return };
                let changed = w
                    .imp()
                    .wheel_state
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut ws| ws.hovered.take())
                    .is_some();
                w.set_cursor(None);
                if changed {
                    w.queue_draw();
                }
            });
        }
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let weak = self.downgrade();
            let st_s = Rc::clone(&state);
            scroll.connect_scroll(move |_, _dx, dy| {
                let step = if dy > 0.05 {
                    1
                } else if dy < -0.05 {
                    -1
                } else {
                    0
                };
                if step != 0 {
                    if let Ok(mut st) = st_s.try_borrow_mut() {
                        st.scroll_wheel(step);
                    }
                    if let Some(w) = weak.upgrade() {
                        w.flash_rotary_step(step);
                    }
                }
                glib::Propagation::Stop
            });
        }
        self.add_controller(scroll);

        let drag = gtk::GestureDrag::builder().button(1).build();
        {
            let weak = self.downgrade();
            let st_b = Rc::clone(&state);
            drag.connect_drag_begin(move |gesture, sx, sy| {
                let Some(w) = weak.upgrade() else { return };
                let (cx, cy, outer_r, center_r) = w.geom();
                let zone = wheel_hit_test(sx, sy, cx, cy, outer_r, center_r);
                if zone == WheelZone::Outside {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let hold_gen = {
                    let Ok(mut ws) = w.imp().wheel_state.try_borrow_mut() else {
                        return;
                    };
                    ws.hold_gen = ws.hold_gen.wrapping_add(1);
                    ws.hold_fired = false;
                    ws.pressed = Some(zone);
                    ws.drag_start = Some((sx, sy));
                    ws.rotary_angle = None;
                    if zone != WheelZone::Center {
                        ws.rotary.begin(sx - cx, sy - cy);
                    }
                    ws.hold_gen
                };
                match zone {
                    WheelZone::Menu => {
                        let w_h = w.downgrade();
                        let st_h = Rc::clone(&st_b);
                        glib::timeout_add_local_once(Duration::from_millis(550), move || {
                            let Some(wh) = w_h.upgrade() else { return };
                            let fire = wh
                                .imp()
                                .wheel_state
                                .try_borrow_mut()
                                .ok()
                                .is_some_and(|mut ws| {
                                    if ws.hold_gen == hold_gen
                                        && ws.pressed == Some(WheelZone::Menu)
                                        && !ws.rotary.was_rotary()
                                    {
                                        ws.hold_fired = true;
                                        ws.pressed = None;
                                        true
                                    } else {
                                        false
                                    }
                                });
                            if fire {
                                if let Ok(mut app) = st_h.try_borrow_mut() {
                                    app.return_to_root();
                                }
                                wh.queue_draw();
                            }
                        });
                    }
                    WheelZone::PlayPause => {
                        let w_h = w.downgrade();
                        let st_h = Rc::clone(&st_b);
                        glib::timeout_add_local_once(Duration::from_millis(650), move || {
                            let Some(wh) = w_h.upgrade() else { return };
                            let fire = wh
                                .imp()
                                .wheel_state
                                .try_borrow_mut()
                                .ok()
                                .is_some_and(|mut ws| {
                                    if ws.hold_gen == hold_gen
                                        && ws.pressed == Some(WheelZone::PlayPause)
                                        && !ws.rotary.was_rotary()
                                    {
                                        ws.hold_fired = true;
                                        ws.pressed = None;
                                        true
                                    } else {
                                        false
                                    }
                                });
                            if fire {
                                if let Ok(mut app) = st_h.try_borrow_mut() {
                                    app.press_pause_hold();
                                }
                                wh.queue_draw();
                            }
                        });
                    }
                    WheelZone::Next | WheelZone::Prev => {
                        let dir_secs = if zone == WheelZone::Next { 5.0 } else { -5.0 };
                        let w_h = w.downgrade();
                        let st_h = Rc::clone(&st_b);
                        glib::timeout_add_local_once(Duration::from_millis(420), move || {
                            let Some(wh) = w_h.upgrade() else { return };
                            let fire = wh
                                .imp()
                                .wheel_state
                                .try_borrow_mut()
                                .ok()
                                .is_some_and(|mut ws| {
                                    if ws.hold_gen == hold_gen
                                        && ws.pressed == Some(zone)
                                        && !ws.rotary.was_rotary()
                                    {
                                        ws.hold_fired = true;
                                        true
                                    } else {
                                        false
                                    }
                                });
                            if fire {
                                if let Ok(mut app) = st_h.try_borrow_mut() {
                                    app.seek_relative(dir_secs);
                                }
                                let w_rep = wh.downgrade();
                                let st_rep = Rc::clone(&st_h);
                                glib::timeout_add_local(Duration::from_millis(220), move || {
                                    let Some(wh2) = w_rep.upgrade() else {
                                        return glib::ControlFlow::Break;
                                    };
                                    let still_held = wh2
                                        .imp()
                                        .wheel_state
                                        .try_borrow()
                                        .ok()
                                        .is_some_and(|ws| {
                                            ws.hold_gen == hold_gen
                                                && ws.pressed == Some(zone)
                                                && !ws.rotary.was_rotary()
                                        });
                                    if !still_held {
                                        return glib::ControlFlow::Break;
                                    }
                                    if let Ok(mut app) = st_rep.try_borrow_mut() {
                                        app.seek_relative(dir_secs);
                                    }
                                    glib::ControlFlow::Continue
                                });
                            }
                        });
                    }
                    WheelZone::Center | WheelZone::Outside => {}
                }
                w.queue_draw();
            });
        }
        {
            let weak = self.downgrade();
            let st_u = Rc::clone(&state);
            drag.connect_drag_update(move |_, dx, dy| {
                let Some(w) = weak.upgrade() else { return };
                let (cx, cy, _outer_r, center_r) = w.geom();
                let ticks = {
                    let Ok(mut ws) = w.imp().wheel_state.try_borrow_mut() else {
                        return;
                    };
                    let Some((sx, sy)) = ws.drag_start else {
                        return;
                    };
                    if ws.pressed == Some(WheelZone::Center) && !ws.rotary.was_rotary() {
                        0
                    } else {
                        let px = sx + dx - cx;
                        let py = sy + dy - cy;
                        let t = ws.rotary.update(px, py, center_r * 0.72);
                        if ws.rotary.was_rotary() {
                            ws.hold_gen = ws.hold_gen.wrapping_add(1);
                            ws.pressed = None;
                            ws.rotary_angle = Some(py.atan2(px));
                        }
                        t
                    }
                };
                if ticks != 0 {
                    if let Ok(mut app) = st_u.try_borrow_mut() {
                        app.scroll_wheel(ticks);
                    }
                }
                w.queue_draw();
            });
        }
        {
            let weak = self.downgrade();
            let st_e = Rc::clone(&state);
            drag.connect_drag_end(move |_, dx, dy| {
                let Some(w) = weak.upgrade() else { return };
                let (cx, cy, outer_r, center_r) = w.geom();
                let action_zone = {
                    let Ok(mut ws) = w.imp().wheel_state.try_borrow_mut() else {
                        return;
                    };
                    ws.hold_gen = ws.hold_gen.wrapping_add(1);
                    let hold_fired = std::mem::replace(&mut ws.hold_fired, false);
                    let was_rot = ws.rotary.finish();
                    let start = ws.drag_start.take();
                    let prev_pressed = ws.pressed.take();
                    ws.rotary_angle = None;
                    if hold_fired || was_rot {
                        None
                    } else if let Some((sx, sy)) = start {
                        let end_zone = wheel_hit_test(sx + dx, sy + dy, cx, cy, outer_r, center_r);
                        if prev_pressed == Some(end_zone) {
                            Some(end_zone)
                        } else if (dx * dx + dy * dy) < 144.0 {
                            prev_pressed
                        } else {
                            None
                        }
                    } else {
                        prev_pressed
                    }
                };
                w.queue_draw();
                if let Some(zone) = action_zone {
                    if let Ok(mut app) = st_e.try_borrow_mut() {
                        match zone {
                            WheelZone::Center => app.press_center(),
                            WheelZone::Menu => app.pop_menu(),
                            WheelZone::Next => app.press_next(),
                            WheelZone::PlayPause => app.press_play_pause(),
                            WheelZone::Prev => app.press_prev(),
                            WheelZone::Outside => {}
                        }
                    }
                }
            });
        }
        {
            let weak = self.downgrade();
            drag.connect_cancel(move |_, _| {
                let Some(w) = weak.upgrade() else { return };
                if let Ok(mut ws) = w.imp().wheel_state.try_borrow_mut() {
                    ws.hold_gen = ws.hold_gen.wrapping_add(1);
                    ws.hold_fired = false;
                    let _ = ws.rotary.finish();
                    ws.drag_start = None;
                    ws.pressed = None;
                    ws.rotary_angle = None;
                }
                w.queue_draw();
            });
        }
        self.add_controller(drag);
    }
}

fn draw_wheel_chevron_skip(
    cr: &cairo::Context,
    cx: f64,
    cy: f64,
    s: f64,
    forward: bool,
    is_pixel: bool,
    rgb: [u8; 3],
) {
    let _ = cr.save();
    if is_pixel {
        cr.set_antialias(cairo::Antialias::None);
    }
    set_u8_rgba(cr, rgb, 0.94);
    let dir = if forward { 1.0 } else { -1.0 };
    let tri_w = s * 0.85;
    let bar_w = (s * 0.28).max(1.4);
    let span = tri_w * 2.0 + bar_w;
    let mut t1x = cx - dir * (span * 0.5);
    let mut t2x = t1x + dir * tri_w;
    let bar_x = if forward {
        cx + span * 0.5 - bar_w
    } else {
        cx - span * 0.5
    };
    if is_pixel {
        t1x = t1x.round();
        t2x = t2x.round();
    }
    for base_x in [t1x, t2x] {
        cr.move_to(base_x, cy - s);
        cr.line_to(base_x + dir * tri_w, cy);
        cr.line_to(base_x, cy + s);
        cr.close_path();
        let _ = cr.fill();
    }
    cr.rectangle(
        if is_pixel { bar_x.round() } else { bar_x },
        if is_pixel { (cy - s).round() } else { cy - s },
        if is_pixel { bar_w.max(2.0).round() } else { bar_w },
        if is_pixel { (s * 2.0).round() } else { s * 2.0 },
    );
    let _ = cr.fill();
    let _ = cr.restore();
}

fn draw_wheel_play_pause(
    cr: &cairo::Context,
    cx: f64,
    cy: f64,
    s: f64,
    is_pixel: bool,
    rgb: [u8; 3],
) {
    let _ = cr.save();
    if is_pixel {
        cr.set_antialias(cairo::Antialias::None);
    }
    set_u8_rgba(cr, rgb, 0.94);
    let tri_x0 = cx - s * 1.25;
    let tri_x1 = cx - s * 0.25;
    cr.move_to(tri_x0, cy - s);
    cr.line_to(tri_x1, cy);
    cr.line_to(tri_x0, cy + s);
    cr.close_path();
    let _ = cr.fill();

    let bar_w = (s * 0.30).max(1.5);
    let b1x = cx + s * 0.20;
    let b2x = cx + s * 0.78;
    for bx in [b1x, b2x] {
        cr.rectangle(
            if is_pixel { bx.round() } else { bx },
            if is_pixel { (cy - s).round() } else { cy - s },
            if is_pixel { bar_w.max(2.0).round() } else { bar_w },
            if is_pixel { (s * 2.0).round() } else { s * 2.0 },
        );
    }
    let _ = cr.fill();
    let _ = cr.restore();
}

#[allow(clippy::too_many_arguments)]
fn draw_click_wheel_base(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    is_pixel: bool,
    finish: IpodFinish,
    ws: &WheelUiState,
    palette: [[u8; 3]; 5],
    wheel_top: [u8; 3],
    wheel_bot: [u8; 3],
    wheel_rim: [u8; 3],
    glyph_rgb: [u8; 3],
    center_top: [u8; 3],
    center_bot: [u8; 3],
) {
    let [_ink, _shadow, accent, _tint, _paper] = palette;
    let cx = w * 0.5;
    let cy = h * 0.5;
    let outer_r = (w.min(h) * 0.5 - 1.5).max(12.0);
    let center_r = (outer_r * 0.36).max(8.0);
    let ring_r = (outer_r + center_r) * 0.5;
    let icon_s = (outer_r * 0.088).clamp(3.6, 6.0);

    if is_pixel {
        cr.set_antialias(cairo::Antialias::None);
        let p = PIXEL_STEP;
        let cols = (w / p).floor() as i32;
        let rows = (h / p).floor() as i32;
        let gcx = cols as f64 * 0.5;
        let gcy = rows as f64 * 0.5;
        let r_out_g = (outer_r / p).floor();
        let r_in_g = (center_r / p).floor();
        let rim_hi = mix_u8(wheel_top, [255, 255, 255], 0.55);
        let rim_sh = mix_u8(wheel_bot, [0, 0, 0], 0.35);

        for gy in 0..rows {
            for gx in 0..cols {
                let dx = (gx as f64 + 0.5) - gcx;
                let dy = (gy as f64 + 0.5) - gcy;
                let d = (dx * dx + dy * dy).sqrt();
                if d > r_out_g {
                    continue;
                }
                let color = if d > r_out_g - 1.1 {
                    wheel_rim
                } else if d > r_out_g - 2.1 {
                    if dx + dy < 0.0 { rim_hi } else { rim_sh }
                } else if d <= r_in_g {
                    if d > r_in_g - 1.1 {
                        wheel_rim
                    } else if d > r_in_g - 2.1 {
                        if dx + dy < 0.0 { rim_hi } else { rim_sh }
                    } else if ws.pressed == Some(WheelZone::Center) {
                        mix_u8(center_bot, accent, 0.28)
                    } else if dy < 0.0 {
                        center_top
                    } else {
                        center_bot
                    }
                } else {
                    let angle = dy.atan2(dx);
                    let zone = if angle >= -0.75 * PI && angle < -0.25 * PI {
                        WheelZone::Menu
                    } else if (-0.25 * PI..0.25 * PI).contains(&angle) {
                        WheelZone::Next
                    } else if angle >= 0.25 * PI && angle < 0.75 * PI {
                        WheelZone::PlayPause
                    } else {
                        WheelZone::Prev
                    };
                    if ws.pressed == Some(zone) {
                        mix_u8(wheel_bot, accent, 0.35)
                    } else if ws.hovered == Some(zone) {
                        mix_u8(wheel_top, accent, 0.14)
                    } else if dy < 0.0 {
                        wheel_top
                    } else {
                        wheel_bot
                    }
                };
                set_u8_rgba(cr, color, 0.98);
                cr.rectangle(gx as f64 * p, gy as f64 * p, p, p);
            }
        }
        let _ = cr.fill();
    } else {
        // Outer recessed shadow groove + wheel ring
        cr.arc(cx, cy, outer_r + 0.6, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, if finish == IpodFinish::Black { 0.45 } else { 0.14 });
        cr.set_line_width(1.6);
        let _ = cr.stroke();

        cr.arc(cx, cy, outer_r, 0.0, TAU);
        let w_grad = cairo::LinearGradient::new(cx, cy - outer_r, cx, cy + outer_r);
        let (r1, g1, b1) = rgb_f(wheel_top);
        let (r2, g2, b2) = rgb_f(wheel_bot);
        w_grad.add_color_stop_rgb(0.0, r1, g1, b1);
        w_grad.add_color_stop_rgb(1.0, r2, g2, b2);
        let _ = cr.set_source(&w_grad);
        let _ = cr.fill_preserve();

        set_u8_rgba(cr, wheel_rim, 0.68);
        cr.set_line_width(1.1);
        let _ = cr.stroke();

        // Subtle inner white specular rim on upper wheel edge
        cr.arc(cx, cy, outer_r - 1.2, -0.85 * PI, -0.15 * PI);
        cr.set_source_rgba(1.0, 1.0, 1.0, if finish == IpodFinish::Black { 0.12 } else { 0.45 });
        cr.set_line_width(0.9);
        let _ = cr.stroke();

        // Quadrant hover / press highlight wedge
        let active_quad = ws.pressed.or(ws.hovered);
        if let Some(zone) = active_quad {
            let arc_span = match zone {
                WheelZone::Menu => Some((-0.75 * PI, -0.25 * PI)),
                WheelZone::Next => Some((-0.25 * PI, 0.25 * PI)),
                WheelZone::PlayPause => Some((0.25 * PI, 0.75 * PI)),
                WheelZone::Prev => Some((0.75 * PI, 1.25 * PI)),
                WheelZone::Center | WheelZone::Outside => None,
            };
            if let Some((a0, a1)) = arc_span {
                let is_press = ws.pressed == Some(zone);
                cr.new_sub_path();
                cr.arc(cx, cy, outer_r - 1.5, a0, a1);
                cr.arc_negative(cx, cy, center_r + 1.5, a1, a0);
                cr.close_path();
                set_u8_rgba(cr, accent, if is_press { 0.26 } else { 0.11 });
                let _ = cr.fill();
            }
        }

        // Recessed center bezel + Select button disc
        cr.arc(cx, cy, center_r + 1.1, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, if finish == IpodFinish::Black { 0.40 } else { 0.12 });
        let _ = cr.fill();

        cr.arc(cx, cy, center_r, 0.0, TAU);
        let c_grad = cairo::LinearGradient::new(cx, cy - center_r, cx, cy + center_r);
        let (ct, cg, cb) = rgb_f(if ws.pressed == Some(WheelZone::Center) {
            mix_u8(center_bot, accent, 0.22)
        } else {
            center_top
        });
        let (c2r, c2g, c2b) = rgb_f(center_bot);
        c_grad.add_color_stop_rgb(0.0, ct, cg, cb);
        c_grad.add_color_stop_rgb(1.0, c2r, c2g, c2b);
        let _ = cr.set_source(&c_grad);
        let _ = cr.fill_preserve();
        set_u8_rgba(
            cr,
            if ws.hovered == Some(WheelZone::Center) {
                accent
            } else {
                wheel_rim
            },
            if ws.hovered == Some(WheelZone::Center) {
                0.85
            } else {
                0.58
            },
        );
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    }

    // Geometric iPod transport icons directly via Cairo (Right: Next, Left: Prev, Bottom: Play/Pause)
    draw_wheel_chevron_skip(cr, cx + ring_r, cy, icon_s * 0.86, true, is_pixel, glyph_rgb);
    draw_wheel_chevron_skip(cr, cx - ring_r, cy, icon_s * 0.86, false, is_pixel, glyph_rgb);
    draw_wheel_play_pause(cr, cx, cy + ring_r, icon_s * 0.86, is_pixel, glyph_rgb);
}

#[allow(clippy::too_many_arguments)]
fn render_click_wheel(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    wi: i32,
    hi: i32,
    scale: i32,
    app: &IpodUiState,
    ws: &WheelUiState,
    static_cache: &RefCell<Option<(WheelCacheKey, gdk::MemoryTexture)>>,
) {
    let w = wi as f64;
    let h = hi as f64;
    let rstyle = app.render_style.get();
    let is_pixel = rstyle.pixel_art;
    let is_light = rstyle.mode == AppearanceMode::Light;
    let finish = app.cfg.finish;
    let pal = icons8_accent_palette(rstyle.accent_rgb);
    let [ink, shadow, accent, tint, paper] = pal;

    let cx = w * 0.5;
    let cy = h * 0.5;
    let outer_r = (w.min(h) * 0.5 - 1.5).max(12.0);
    let center_r = (outer_r * 0.36).max(8.0);
    let ring_r = (outer_r + center_r) * 0.5;

    // Palette per finish
    let (wheel_top, wheel_bot, wheel_rim, glyph_rgb, center_top, center_bot) = match finish {
        IpodFinish::Silver => (
            [244u8, 246, 249],
            [212, 217, 224],
            [148, 155, 166],
            [72, 78, 88],
            [218, 223, 230],
            [176, 182, 192],
        ),
        IpodFinish::Black => (
            [44u8, 46, 52],
            [24, 26, 31],
            [10, 12, 15],
            [216, 222, 234],
            [56, 59, 68],
            [30, 32, 39],
        ),
        IpodFinish::White => (
            [228u8, 232, 238],
            [202, 208, 216],
            [168, 175, 186],
            [92, 98, 110],
            [250, 251, 253],
            [226, 230, 236],
        ),
        IpodFinish::Glass => {
            if is_light {
                (
                    mix_u8(paper, [255, 255, 255], 0.5),
                    mix_u8(tint, paper, 0.45),
                    ink,
                    ink,
                    mix_u8(paper, tint, 0.35),
                    mix_u8(accent, tint, 0.45),
                )
            } else {
                (
                    mix_u8(shadow, [42, 46, 58], 0.55),
                    mix_u8(ink, [20, 24, 34], 0.60),
                    tint,
                    [236, 242, 252],
                    mix_u8(accent, shadow, 0.50),
                    mix_u8(ink, shadow, 0.40),
                )
            }
        }
    };

    let active_glow_angle = ws
        .rotary_angle
        .or_else(|| ws.scroll_flash.filter(|(_, u)| Instant::now() < *u).map(|(a, _)| a));

    let rect = gtk::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let key = WheelCacheKey {
        wi,
        hi,
        scale,
        pixel_art: is_pixel,
        is_light,
        finish,
        palette: pal,
        hovered: ws.hovered,
        pressed: ws.pressed,
    };
    let cached_tex = static_cache
        .try_borrow()
        .ok()
        .and_then(|c| c.as_ref().and_then(|(k, t)| (k == &key).then(|| t.clone())));

    let static_tex = if let Some(tex) = cached_tex {
        Some(tex)
    } else {
        let tex_w = wi.saturating_mul(scale);
        let tex_h = hi.saturating_mul(scale);
        let mut built = None;
        if tex_w > 0 && tex_h > 0 {
            if let Ok(mut surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, tex_w, tex_h) {
                surface.set_device_scale(scale as f64, scale as f64);
                if let Ok(cr) = cairo::Context::new(&surface) {
                    draw_click_wheel_base(
                        &cr,
                        w,
                        h,
                        is_pixel,
                        finish,
                        ws,
                        pal,
                        wheel_top,
                        wheel_bot,
                        wheel_rim,
                        glyph_rgb,
                        center_top,
                        center_bot,
                    );
                }
                surface.flush();
                let stride = surface.stride() as usize;
                if let Ok(data) = surface.data() {
                    let slice: &[u8] = &data;
                    let bytes = glib::Bytes::from(slice);
                    built = Some(gdk::MemoryTexture::new(
                        tex_w,
                        tex_h,
                        gdk::MemoryFormat::B8g8r8a8Premultiplied,
                        &bytes,
                        stride,
                    ));
                }
            }
        }
        if let (Some(ref tex), Ok(mut c)) = (&built, static_cache.try_borrow_mut()) {
            *c = Some((key, tex.clone()));
        }
        built
    };

    if let Some(ref tex) = static_tex {
        snapshot.append_texture(tex, &rect);
    } else {
        let cr = snapshot.append_cairo(&rect);
        draw_click_wheel_base(
            &cr,
            w,
            h,
            is_pixel,
            finish,
            ws,
            pal,
            wheel_top,
            wheel_bot,
            wheel_rim,
            glyph_rgb,
            center_top,
            center_bot,
        );
    }

    // Dynamic rotary finger-tracking or scroll-wheel glow arc via pure GPU GSK.
    if !is_pixel {
        if let Some(ang) = active_glow_angle {
            let mid_r = (outer_r + center_r) * 0.5;
            let a0 = ang - 0.34;
            let a1 = ang + 0.34;
            let x0 = (cx + mid_r * a0.cos()) as f32;
            let y0 = (cy + mid_r * a0.sin()) as f32;
            let x1 = (cx + mid_r * a1.cos()) as f32;
            let y1 = (cy + mid_r * a1.sin()) as f32;
            let pb = gtk::gsk::PathBuilder::new();
            pb.move_to(x0, y0);
            pb.svg_arc_to(mid_r as f32, mid_r as f32, 0.0, false, true, x1, y1);
            let stroke = gtk::gsk::Stroke::new(((outer_r - center_r) * 0.55) as f32);
            stroke.set_line_cap(gtk::gsk::LineCap::Round);
            snapshot.append_stroke(&pb.to_path(), &stroke, &rgba_u8(accent, 0.22));
        }
    }

    // Top engraved Click Wheel label: MENU
    let label_fg = rgba_u8(glyph_rgb, 0.94);
    let menu_pt = if outer_r < 48.0 {
        5.8
    } else if outer_r < 70.0 {
        7.0
    } else {
        8.2
    };
    draw_pango_text(
        widget,
        snapshot,
        "MENU",
        cx - outer_r * 0.5,
        cy - ring_r - menu_pt * 0.72,
        outer_r,
        menu_pt,
        true,
        is_pixel,
        label_fg,
        pango::Alignment::Center,
    );
}

// ---------------------------------------------------------------------------
// Card assembly (`small` / `medium` / `large`) & live timer

fn assemble_ipod_layout(
    card: &gtk::Box,
    size: &str,
    lcd: &IpodLcdCanvas,
    wheel: &IpodWheelCanvas,
) {
    match size {
        "small" => {
            // Leave outer 8px margins & flanks around wheel unobstructed so widget drags easily
            card.set_orientation(gtk::Orientation::Vertical);
            card.set_spacing(6);
            let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
            outer.set_margin_top(6);
            outer.set_margin_bottom(6);
            outer.set_margin_start(8);
            outer.set_margin_end(8);
            outer.set_hexpand(true);
            outer.set_vexpand(true);

            lcd.set_hexpand(true);
            lcd.set_vexpand(false);
            wheel.set_vexpand(true);
            outer.append(lcd);
            outer.append(wheel);
            card.append(&outer);
        }
        "medium" => {
            card.set_orientation(gtk::Orientation::Horizontal);
            card.set_spacing(0);
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            outer.set_margin_top(10);
            outer.set_margin_bottom(10);
            outer.set_margin_start(10);
            outer.set_margin_end(10);
            outer.set_hexpand(true);
            outer.set_vexpand(true);

            lcd.set_hexpand(true);
            lcd.set_vexpand(true);
            outer.append(lcd);
            outer.append(wheel);
            card.append(&outer);
        }
        _ => {
            // Large (352x352): Classic iPod faceplate — split-screen LCD top + pure centered Click Wheel below
            card.set_orientation(gtk::Orientation::Vertical);
            card.set_spacing(0);
            let outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
            outer.set_margin_top(10);
            outer.set_margin_bottom(10);
            outer.set_margin_start(12);
            outer.set_margin_end(12);
            outer.set_hexpand(true);
            outer.set_vexpand(true);

            lcd.set_hexpand(true);
            lcd.set_vexpand(false);
            wheel.set_vexpand(true);
            outer.append(lcd);
            outer.append(wheel);
            card.append(&outer);
        }
    }
}

fn has_cached_artwork_only(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    ART_CACHE.with(|cell| {
        cell.borrow()
            .textures
            .get(trimmed)
            .is_some_and(Option::is_some)
    })
}

fn sample_ipod_preview_snapshot() -> IpodHubSnapshot {
    let playlists = vec![
        IpodPlaylistEntry {
            provider: "local".into(),
            id: "pv-1".into(),
            name: "お気に入り".into(),
            source_label: "保存済み".into(),
            owner: String::new(),
            track_count: 24,
            cover_url: String::new(),
            is_local_import: false,
            auto_sync: false,
        },
        IpodPlaylistEntry {
            provider: "local".into(),
            id: "pv-2".into(),
            name: "作業用BGM".into(),
            source_label: "マイプレイリスト".into(),
            owner: String::new(),
            track_count: 42,
            cover_url: String::new(),
            is_local_import: false,
            auto_sync: false,
        },
        IpodPlaylistEntry {
            provider: "local".into(),
            id: "pv-3".into(),
            name: "ドライブ".into(),
            source_label: "マイプレイリスト".into(),
            owner: String::new(),
            track_count: 18,
            cover_url: String::new(),
            is_local_import: false,
            auto_sync: false,
        },
        IpodPlaylistEntry {
            provider: "cliamp".into(),
            id: "lofi".into(),
            name: "Chill Beats".into(),
            source_label: "cliamp radio".into(),
            owner: String::new(),
            track_count: 0,
            cover_url: String::new(),
            is_local_import: false,
            auto_sync: false,
        },
    ];
    let track = IpodTrackEntry {
        path: "local://midnight-city".into(),
        path_raw: String::new(),
        title: "Midnight Groove".into(),
        artist: "Ringo Radio".into(),
        album: "Night Mix".into(),
        duration: 215,
        live: false,
        art_url: String::new(),
        raw_json: Value::Null,
    };
    IpodHubSnapshot {
        revision: 1,
        status: IpodPlaybackStatus {
            connected: true,
            state: "playing".into(),
            position: 82.0,
            duration: 215.0,
            index: 2,
            total: 24,
            track: Some(track),
            ..IpodPlaybackStatus::default()
        },
        playlists,
        ..IpodHubSnapshot::default()
    }
}

/// Populates a static, timer-free `ipod` preview card matching real `small` / `medium` / `large` layouts.
pub(crate) fn build_ipod_preview_content(
    card: &gtk::Box,
    size: &str,
    finish: IpodFinish,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    let cfg = IpodWidgetConfig { finish };
    card.add_css_class("ringo-widget-ipod");
    finish_chassis_classes(card, cfg.finish);

    let mut snap = snapshot();
    if snap.playlists.is_empty() && snap.status.track.is_none() {
        snap = sample_ipod_preview_snapshot();
    } else {
        // Strip uncached art URLs so static preview rendering never spawns network threads.
        for pl in &mut snap.playlists {
            if !has_cached_artwork_only(&pl.cover_url) {
                pl.cover_url.clear();
            }
        }
        if let Some(ref mut tr) = snap.status.track {
            if !has_cached_artwork_only(&tr.art_url) {
                tr.art_url.clear();
            }
        }
    }

    let state = Rc::new(RefCell::new(IpodUiState::new(
        "preview-ipod".into(),
        size.to_string(),
        render_style,
        snap,
        cfg,
    )));
    let (lcd_w, lcd_h, wheel_sz) = match size {
        "small" => (150, 62, 84),
        "medium" => (186, 146, 132),
        _ => (326, 152, 162),
    };
    let lcd = IpodLcdCanvas::new_preview(Rc::clone(&state));
    lcd.set_size_request(lcd_w, lcd_h);
    let wheel = IpodWheelCanvas::new_preview(Rc::clone(&state), wheel_sz);
    wheel.set_halign(gtk::Align::Center);
    wheel.set_valign(gtk::Align::Center);
    assemble_ipod_layout(card, size, &lcd, &wheel);
}

pub fn build_ipod_card_content(
    widget_id: String,
    size: &str,
    card: &gtk::Box,
    _width: f64,
    _height: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    let cfg = load_ipod_config(&widget_id);
    card.add_css_class("ringo-widget-ipod");
    finish_chassis_classes(card, cfg.finish);

    let mut lease = Some(register_widget_lease());
    let init_snap = snapshot();
    let mut last_hub_rev = revision();
    let mut last_art_rev = artwork_revision();
    let mut last_cfg_rev = ipod_config_revision();

    let state = Rc::new(RefCell::new(IpodUiState::new(
        widget_id.clone(),
        size.to_string(),
        Rc::clone(&render_style),
        init_snap,
        cfg,
    )));

    let (lcd_w, lcd_h, wheel_sz) = match size {
        "small" => (150, 62, 84),
        "medium" => (186, 146, 132),
        _ => (326, 152, 162),
    };

    let lcd = IpodLcdCanvas::new(Rc::clone(&state));
    lcd.set_size_request(lcd_w, lcd_h);
    let wheel = IpodWheelCanvas::new(Rc::clone(&state), wheel_sz);
    wheel.set_halign(gtk::Align::Center);
    wheel.set_valign(gtk::Align::Center);

    {
        let mut st = state.borrow_mut();
        st.lcd_widget = Some(lcd.downgrade());
        st.wheel_widget = Some(wheel.downgrade());
    }

    assemble_ipod_layout(card, size, &lcd, &wheel);

    {
        let lcd_d = lcd.downgrade();
        let wh_d = wheel.downgrade();
        card.connect_destroy(move |_| {
            if let Some(l) = lcd_d.upgrade() {
                if let Ok(mut s) = l.imp().state.try_borrow_mut() {
                    *s = None;
                }
            }
            if let Some(w) = wh_d.upgrade() {
                if let Ok(mut s) = w.imp().app_state.try_borrow_mut() {
                    *s = None;
                }
                if let Ok(mut c) = w.imp().static_cache.try_borrow_mut() {
                    *c = None;
                }
            }
        });
    }

    // 120ms lightweight UI sync loop cleanly bound to card lifetime
    let weak_card = card.downgrade();
    let st_timer: Weak<RefCell<IpodUiState>> = Rc::downgrade(&state);
    let wid_timer = widget_id;
    let mut tick_count: u32 = 0;
    glib::timeout_add_local(Duration::from_millis(120), move || {
        let (Some(card_c), Some(st_arc)) = (weak_card.upgrade(), st_timer.upgrade()) else {
            lease.take();
            return glib::ControlFlow::Break;
        };
        if !card_c.is_mapped()
            || crate::widgets::is_desktop_occluded()
            || crate::sysinfo::is_screen_locked()
        {
            return glib::ControlFlow::Continue;
        }
        tick_count = tick_count.wrapping_add(1);
        let h_rev = revision();
        let a_rev = artwork_revision();
        let c_rev = ipod_config_revision();

        let mut need_lcd_redraw = false;
        let mut need_all_redraw = false;
        if h_rev != last_hub_rev {
            let next_snap = snapshot();
            if let Ok(mut st) = st_arc.try_borrow_mut() {
                last_hub_rev = h_rev;
                let had_track = st.snap.status.track.is_some();
                let has_track = next_snap.status.track.is_some();
                st.snap = next_snap;
                if !had_track && has_track && st.screen_stack.len() <= 2 {
                    st.push_screen(IpodScreen::NowPlaying);
                }
                st.clamp_current_selection();
                need_lcd_redraw = true;
            }
        }
        if a_rev != last_art_rev {
            last_art_rev = a_rev;
            need_lcd_redraw = true;
        }
        if c_rev != last_cfg_rev {
            let next_cfg = load_ipod_config(&wid_timer);
            finish_chassis_classes(&card_c, next_cfg.finish);
            if let Ok(mut st) = st_arc.try_borrow_mut() {
                last_cfg_rev = c_rev;
                st.cfg = next_cfg;
                need_all_redraw = true;
            }
        }

        if let Ok(mut st) = st_arc.try_borrow_mut() {
            let now = Instant::now();
            match st.overlay {
                IpodWheelOverlay::Volume { until } | IpodWheelOverlay::Scrub { until }
                    if now >= until =>
                {
                    st.overlay = IpodWheelOverlay::None;
                    need_lcd_redraw = true;
                }
                _ => {}
            }
            if st.slide.is_some() {
                need_lcd_redraw = true;
            } else if st.snap.status.state == "playing"
                && !st.snap.status.buffering
                && matches!(st.current_screen(), IpodScreen::NowPlaying)
                && tick_count % 8 == 0
            {
                need_lcd_redraw = true;
            }
            if let Some(wh) = st.wheel_widget.as_ref().and_then(|w| w.upgrade()) {
                let _ = wh.expire_scroll_flash(now);
            }
        }

        if need_all_redraw {
            if let Ok(st) = st_arc.try_borrow() {
                st.redraw_all();
            }
        } else if need_lcd_redraw {
            if let Ok(st) = st_arc.try_borrow() {
                if let Some(lcd) = st.lcd_widget.as_ref().and_then(|w| w.upgrade()) {
                    lcd.queue_draw();
                }
            }
        }
        glib::ControlFlow::Continue
    });
}

// ---------------------------------------------------------------------------
// Unit tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_hit_test_distinguishes_center_quadrants_and_outside() {
        let (cx, cy, outer_r, center_r) = (80.0, 80.0, 75.0, 27.0);
        assert_eq!(wheel_hit_test(80.0, 80.0, cx, cy, outer_r, center_r), WheelZone::Center);
        assert_eq!(wheel_hit_test(80.0, 30.0, cx, cy, outer_r, center_r), WheelZone::Menu);
        assert_eq!(wheel_hit_test(132.0, 80.0, cx, cy, outer_r, center_r), WheelZone::Next);
        assert_eq!(wheel_hit_test(80.0, 132.0, cx, cy, outer_r, center_r), WheelZone::PlayPause);
        assert_eq!(wheel_hit_test(28.0, 80.0, cx, cy, outer_r, center_r), WheelZone::Prev);
        assert_eq!(wheel_hit_test(2.0, 2.0, cx, cy, outer_r, center_r), WheelZone::Outside);
    }

    #[test]
    fn angle_unwrap_and_rotary_ticks_discriminate_tap_vs_drag() {
        let d_wrap = unwrap_angle_delta(PI - 0.1, -PI + 0.1);
        assert!((d_wrap - 0.2).abs() < 1e-6);
        let d_ccw = unwrap_angle_delta(-PI + 0.1, PI - 0.1);
        assert!((d_ccw + 0.2).abs() < 1e-6);

        let mut rot = WheelRotaryState::default();
        rot.begin(50.0, 0.0);
        assert_eq!(rot.update(50.0, 2.0, 20.0), 0);
        assert!(!rot.was_rotary(), "small jitter must remain a button tap");

        let mut ticks = 0;
        for step in 1..=12 {
            let a = (step as f64) * 0.15;
            ticks += rot.update(50.0 * a.cos(), 50.0 * a.sin(), 20.0);
        }
        assert!(rot.was_rotary(), "clockwise sweep must engage rotary state");
        assert!(ticks >= 3, "clockwise sweep should emit positive ticks, got {ticks}");
        assert!(rot.finish());
        assert!(!rot.was_rotary());
    }

    #[test]
    fn merges_and_dedups_local_saved_and_provider_playlists() {
        let local = vec![
            json!({"id": "Recently Played", "name": "Recently Played", "track_count": 20}),
            json!({"id": "作業用BGM", "name": "作業用BGM", "track_count": 0}),
            json!({"id": "ドライブ", "name": "ドライブ", "track_count": 14}),
        ];
        let state = json!({
            "saved_playlists": [
                {"provider": "spotify", "id": "37i9dQZF1DXcBWIGoYBM5M", "name": "Today's Top Hits", "owner": "Spotify"},
                {"provider": "local", "id": "ドライブ", "name": "ドライブ"}
            ]
        });
        let providers = vec![
            (
                "spotify".to_string(),
                "Spotify".to_string(),
                vec![
                    json!({"id": "37i9dQZF1DXcBWIGoYBM5M", "name": "Today's Top Hits", "track_count": 50}),
                    json!({"id": "1234567890123456789012", "name": "Night Vibes", "track_count": 32}),
                ],
            ),
            (
                "cliamp".to_string(),
                "cliamp radio".to_string(),
                vec![json!({"id": "lofi", "name": "Lofi"})],
            ),
        ];
        let imports = SpotifyImportsIndex::from_value(&json!({
            "playlists": {
                "作業用BGM": {
                    "id": "abcdef1234567890123456",
                    "kind": "playlist",
                    "url": "https://open.spotify.com/playlist/abcdef1234567890123456",
                    "cover": "https://i.scdn.co/image/test",
                    "count": 42,
                    "auto_sync": true
                }
            }
        }));

        let merged = merge_music_playlists(&local, &state, &providers, &imports);
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0].name, "作業用BGM");
        assert_eq!(merged[0].track_count, 42);
        assert!(merged[0].auto_sync);
        assert_eq!(merged[0].cover_url, "https://i.scdn.co/image/test");
        assert_eq!(merged[1].name, "ドライブ");
        assert_eq!(merged[2].name, "Today's Top Hits");
        assert_eq!(merged[2].source_label, "保存済み · Spotify");
        assert_eq!(merged[3].name, "Night Vibes");
        assert_eq!(merged[4].provider, "cliamp");
    }

    #[test]
    fn restores_ytsearch_bridge_and_resolves_artwork() {
        let imports = SpotifyImportsIndex::from_value(&json!({
            "tracks": {
                "ytsearch1:artist song": "4GvJskA0Jn4NorP2YWxuaf"
            }
        }));
        let raw = json!({
            "path": "ytsearch1:artist song",
            "title": "Test Song",
            "artist": "Test Artist"
        });
        let restored = restore_track_json(&raw, &imports);
        assert_eq!(restored["meta"]["spotify.id"], "4GvJskA0Jn4NorP2YWxuaf");
        assert_eq!(restored["meta"]["spotify.bridge"], "youtube");
        assert_eq!(
            resolve_track_art_url(&restored),
            "https://open.spotify.com/oembed?url=https://open.spotify.com/track/4GvJskA0Jn4NorP2YWxuaf"
        );
        let yt = json!({"path": "https://youtu.be/dQw4w9WgXcQ"});
        assert_eq!(
            resolve_track_art_url(&yt),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
    }

    #[test]
    fn extracts_and_parses_spotify_embed_next_data_without_regex() {
        let html = r#"<!doctype html><html><head></head><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"type":"playlist","name":"Chill","trackList":[{"uri":"spotify:track:4GvJskA0Jn4NorP2YWxuaf","title":"Blue Sky","subtitle":"Artist A,\u00a0Artist B","duration":185000},{"uri":"spotify:episode:123","title":"Skip"}]}}}}}}</script></body></html>"#;
        let tracks = parse_spotify_embed_tracks(html).expect("must parse __NEXT_DATA__");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Blue Sky");
        assert_eq!(tracks[0].artist, "Artist A, Artist B");
        assert_eq!(tracks[0].duration, 185);
        assert_eq!(tracks[0].path, "spotify:track:4GvJskA0Jn4NorP2YWxuaf");
    }

    #[test]
    fn volume_and_time_formatting_match_cliamp_protocol() {
        assert_eq!(db_to_volume_percent(-30.0), 0);
        assert_eq!(db_to_volume_percent(6.0), 100);
        assert_eq!(db_to_volume_percent(-12.0), 50);
        assert_eq!(step_volume_db(5.5, 2), 6.0);
        assert_eq!(step_volume_db(-29.5, -2), -30.0);
        assert_eq!(format_mmss(0.0), "0:00");
        assert_eq!(format_mmss(185.4), "3:05");
        assert_eq!(format_mmss(3665.0), "1:01:05");
        assert_eq!(format_remaining(65.0, 185.0), "-2:00");
    }

    #[test]
    fn prev_should_restart_track_matches_ipod_3_5s_rule() {
        assert!(!prev_should_restart_track(0.0, true));
        assert!(!prev_should_restart_track(3.5, true));
        assert!(prev_should_restart_track(3.51, true));
        assert!(prev_should_restart_track(42.0, true));
        assert!(!prev_should_restart_track(42.0, false));
        assert!(!prev_should_restart_track(f64::NAN, true));
    }

    #[test]
    fn root_menu_and_settings_operate_without_side_buttons() {
        let style = Rc::new(Cell::new(WidgetRenderStyle {
            enable_animations: false,
            ..WidgetRenderStyle::default()
        }));
        let snap = IpodHubSnapshot {
            playlists: vec![IpodPlaylistEntry {
                provider: "local".into(),
                id: "pl-1".into(),
                name: "ドライブ".into(),
                source_label: "マイプレイリスト".into(),
                owner: String::new(),
                track_count: 8,
                cover_url: String::new(),
                is_local_import: false,
                auto_sync: false,
            }],
            ..Default::default()
        };
        let mut st = IpodUiState::new(
            "test-ipod-widget".into(),
            "large".into(),
            style,
            snap,
            IpodWidgetConfig::default(),
        );
        assert_eq!(st.current_screen().title(), "プレイリスト");
        st.pop_menu();
        assert_eq!(st.current_screen().title(), "音楽プレイヤー");
        let root_labels: Vec<String> = st.current_rows().into_iter().map(|r| r.label).collect();
        assert_eq!(
            root_labels,
            vec!["プレイリスト", "再生キュー", "最近再生した曲", "曲をシャッフル", "設定"]
        );

        st.scroll_wheel(4);
        st.press_center();
        assert_eq!(st.current_screen().title(), "設定");
        let settings_labels: Vec<String> = st.current_rows().into_iter().map(|r| r.label).collect();
        assert_eq!(
            settings_labels,
            vec![
                "シャッフル",
                "リピート",
                "外観カラー",
                "プレイリストを更新",
                "Music アプリを開く"
            ]
        );

        st.return_to_root();
        assert_eq!(st.current_screen().title(), "音楽プレイヤー");
        delete_ipod_config("test-ipod-widget");
    }

    #[test]
    fn ipod_status_changed_ignores_expected_playback_progression_and_detects_real_changes() {
        let t0 = Instant::now();
        let track = IpodTrackEntry {
            path: "/music/test.flac".into(),
            path_raw: "/music/test.flac".into(),
            title: "Track One".into(),
            artist: "Ringo".into(),
            album: "Mix".into(),
            duration: 240,
            live: false,
            art_url: String::new(),
            raw_json: Value::Null,
        };
        let prev = IpodPlaybackStatus {
            connected: true,
            state: "playing".into(),
            buffering: false,
            position: 10.0,
            duration: 240.0,
            volume_db: -18.0,
            index: 0,
            total: 5,
            gen: 1,
            shuffle: false,
            repeat: "off".into(),
            speed: 1.0,
            seekable: true,
            source_provider: "local".into(),
            source_id: "pl-1".into(),
            source_name: "Mix".into(),
            track: Some(track.clone()),
            playback_error: String::new(),
            stamp: t0,
        };

        // Smooth 2s playback + sub-0.05 dB jitter -> no revision bump needed.
        let mut steady = prev.clone();
        steady.position = 12.1;
        steady.volume_db = -18.02;
        steady.stamp = t0 + Duration::from_secs(2);
        assert!(!ipod_status_changed(&prev, &steady));

        // Large seek jump -> changed.
        let mut seeked = steady.clone();
        seeked.position = 85.0;
        assert!(ipod_status_changed(&prev, &seeked));

        // State transition playing -> paused -> changed.
        let mut paused = steady.clone();
        paused.state = "paused".into();
        assert!(ipod_status_changed(&prev, &paused));

        // Track metadata change -> changed.
        let mut next_track = steady.clone();
        let mut t2 = track;
        t2.title = "Track Two".into();
        next_track.track = Some(t2);
        assert!(ipod_status_changed(&prev, &next_track));

        // Offline/connected flip -> changed.
        let mut offline = steady.clone();
        offline.connected = false;
        offline.state = "offline".into();
        assert!(ipod_status_changed(&prev, &offline));

        // Significant volume change -> changed.
        let mut louder = steady.clone();
        louder.volume_db = -14.0;
        assert!(ipod_status_changed(&prev, &louder));
    }
}
