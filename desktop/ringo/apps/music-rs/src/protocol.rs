//! cliamp の IPC (PROTOCOL.md) を扱う純粋な部品。
//!
//! GTK・GLib に依存しない。データ型、応答の解析、要求の組み立て、表示用の
//! 小道具 (時間・音量の換算、相対時刻など) を提供する。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use chrono::{DateTime, FixedOffset, Utc};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;
use url::Url;

pub const API_VERSION: i64 = 1;

pub const LEGACY_COMMANDS: &[&str] = &[
    "play",
    "pause",
    "toggle",
    "stop",
    "next",
    "prev",
    "volume",
    "seek",
    "load",
    "queue",
    "theme",
    "vis",
    "shuffle",
    "repeat",
    "mono",
    "speed",
    "eq",
    "device",
    "status",
    "bands",
    "plugin.call",
    "plugin.commands",
];

pub const STATE_COMMANDS: &[&str] = &[
    "play",
    "pause",
    "toggle",
    "stop",
    "next",
    "prev",
    "volume",
    "seek",
    "load",
    "queue",
    "theme",
    "vis",
    "shuffle",
    "repeat",
    "mono",
    "speed",
    "eq",
    "device",
    "status",
    "bands",
    "plugin.commands",
    "capabilities",
    "seek_to",
    "playlist",
    "play_index",
    "replace",
    "enqueue",
    "queue_edit",
    "remove",
];

pub const CATALOG_COMMANDS: &[&str] = &[
    "providers",
    "playlists",
    "tracks",
    "search",
    "load_provider",
    "lyrics",
    "history",
    "playlist_add",
    "playlist_delete",
    "playlist_remove_track",
    "search_playlists",
    "spotify_destinations",
    "spotify_save",
    "connect_spotify_playback",
    "save_playlist_to_library",
    "integrations_status",
    "integrations_set",
    "spotify_connect",
    "spotify_cancel_connect",
    "spotify_disconnect",
    "spotify_test",
    "soloist_release",
    "ytmusic_test_cookies",
    "plugin.call",
];

pub const ORDERED_COMMANDS: &[&str] = &[
    "play",
    "pause",
    "toggle",
    "stop",
    "next",
    "prev",
    "seek",
    "seek_to",
    "volume",
    "shuffle",
    "repeat",
    "mono",
    "speed",
    "eq",
    "device",
    "play_index",
    "replace",
    "enqueue",
    "queue_edit",
    "remove",
    "load",
    "queue",
];

pub fn is_legacy_command(cmd: &str) -> bool {
    LEGACY_COMMANDS.contains(&cmd)
}

pub fn is_catalog_command(cmd: &str) -> bool {
    CATALOG_COMMANDS.contains(&cmd)
}

pub fn is_all_command(cmd: &str) -> bool {
    STATE_COMMANDS.contains(&cmd) || CATALOG_COMMANDS.contains(&cmd)
}

pub fn is_ordered_command(cmd: &str) -> bool {
    ORDERED_COMMANDS.contains(&cmd)
}

pub const EQ_BANDS: [&str; 10] = [
    "70", "180", "320", "600", "1K", "3K", "6K", "12K", "14K", "16K",
];

pub const VOLUME_MIN_DB: f64 = -30.0;
pub const VOLUME_MAX_DB: f64 = 6.0;
pub const EQ_MIN_DB: f64 = -12.0;
pub const EQ_MAX_DB: f64 = 12.0;
pub const REPEAT_MODES: [&str; 3] = ["off", "all", "one"];

pub const STALE: &str = "stale";
pub const RECENTLY_PLAYED: &str = "Recently Played";
pub const PLAYBACK_YOUTUBE: &str = "youtube";

pub const SPOTIFY_STREAMING_UNAVAILABLE: &str = "spotify: streaming unavailable";
pub const SPOTIFY_PREMIUM_REQUIRED: &str = "Spotify の曲の再生には Premium が必要です";
pub const SPOTIFY_PREMIUM_PROPAGATION: &str =
    "Premium にした直後は、Spotify が反映するまで数時間かかることがあります";
pub const SPOTIFY_SEARCH_BLOCKED_TITLE: &str = "Spotify では検索できません";
pub const SPOTIFY_SEARCH_BLOCKED: &str = "Spotify が 1 回の検索の件数を断りました。自分で登録したアプリ (開発モードの client_id) の検索は 1 回 10 件までで、パッチを当てた cliamp は 10 件ずつに分けて頼みます (断られたのは、cliamp が古いか、Spotify が上限をさらに下げたためです)。検索そのものが止められるのは、アプリの持ち主が Premium でないときと、開発者向けの利用枠を使い切ったときだけです。プレイリストと保存した曲はそのまま使えます。その間は YouTube で検索してください。";
pub const SPOTIFY_QUOTA_EXCEEDED: &str = "Spotify の開発者向けの利用枠を使い切りました";
pub const SPOTIFY_OWNER_PREMIUM: &str = "Spotify の開発者アプリの持ち主が Premium でないため、Spotify のライブラリは読めません。Premium にした直後は、Spotify が反映するまで数時間かかることがあります。公開プレイリストは「Spotify から取り込む」で使えます";
pub const SPOTIFY_NOT_A_USER: &str = "サインインした Spotify のアカウントが、開発者アプリの利用者に登録されていません。developer.spotify.com/dashboard のアプリの「User Management」で足してください (開発モードのアプリの利用者は 5 人まで)";
pub const SPOTIFY_NOT_ACCESSIBLE: &str = "このプレイリストは Spotify のライブラリから読めません (読めるのは自分のと共同編集のプレイリストだけ)。公開プレイリストなら「Spotify から取り込む」で使えます";

pub const PLAYBACK_ERROR_SHORT_MAX: usize = 80;
pub const PLAYBACK_ERROR_DETAIL_MAX: usize = 1200;
const CLASSIFY_MAX: usize = 8000;
pub const PLAYLIST_NAME_MAX_BYTES: usize = 255 - ".toml".len();

fn re_yt_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap())
}

fn re_spotify_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{22}$").unwrap())
}

fn re_scheme() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]*:").unwrap())
}

// ---------------------------------------------------------------------------
// JSON 型の変換 (壊れていても 0 / "" / false で読む)

pub fn as_i64(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(u) = n.as_u64() {
                u as i64
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() { f as i64 } else { 0 }
            } else {
                0
            }
        }
        Some(Value::String(s)) => s
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f as i64)
            .unwrap_or(0),
        _ => 0,
    }
}

pub fn as_f64(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Bool(b)) => if *b { 1.0 } else { 0.0 },
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s.parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

pub fn as_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

pub fn as_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "true".to_string() } else { "false".to_string() },
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// URL の小道具

pub fn youtube_id_of(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let candidate = if host == "youtu.be" {
        parsed
            .path()
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    } else if matches!(
        host,
        "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtube-nocookie.com"
    ) {
        let path = parsed.path().trim_end_matches('/');
        if path == "/watch" {
            parsed
                .query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default()
        } else {
            let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
            if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live" | "v") {
                segs[1].to_string()
            } else {
                String::new()
            }
        }
    } else {
        return None;
    };
    if re_yt_id().is_match(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

pub fn spotify_id_of(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("spotify:track:") {
        return if re_spotify_id().is_match(rest) {
            Some(rest.to_string())
        } else {
            None
        };
    }
    let parsed = Url::parse(trimmed).ok()?;
    if (parsed.scheme() == "http" || parsed.scheme() == "https")
        && parsed
            .host_str()
            .map(|h| h.eq_ignore_ascii_case("open.spotify.com"))
            .unwrap_or(false)
    {
        let segs: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
        if let Some(pos) = segs.iter().position(|&s| s == "track") {
            if let Some(&cand) = segs.get(pos + 1) {
                if re_spotify_id().is_match(cand) {
                    return Some(cand.to_string());
                }
            }
        }
    }
    None
}

pub fn is_url(path: &str) -> bool {
    path.starts_with("http://") || path.starts_with("https://")
}

pub fn mix_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}&list=RD{video_id}")
}

// ---------------------------------------------------------------------------
// データ型

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Track {
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub year: i64,
    #[serde(default)]
    pub track_number: i64,
    #[serde(default)]
    pub duration: i64,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub feed: bool,
    #[serde(default)]
    pub unplayable: bool,
    #[serde(default)]
    pub bookmark: bool,
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
    #[serde(default)]
    pub queued: i64,
    #[serde(default)]
    pub played_at: String,
    #[serde(default)]
    pub path_raw: String,
}

impl Track {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Default::default()
        }
    }

    pub fn display_title(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.clone();
        }
        let mut path = self.path.clone();
        if youtube_id_of(&path).is_some() {
            return "YouTube の動画".to_string();
        }
        if is_url(&path) {
            if let Ok(parts) = Url::parse(&path) {
                let tail_raw = parts.path().trim_end_matches('/').rsplit('/').next().unwrap_or("");
                let tail = percent_decode_str(tail_raw).decode_utf8_lossy().into_owned();
                if !tail.is_empty() {
                    return tail;
                }
                if let Some(host) = parts.host_str() {
                    return host.to_string();
                }
            }
            return path;
        }
        if path.starts_with("file://") {
            if let Ok(parts) = Url::parse(&path) {
                path = percent_decode_str(parts.path()).decode_utf8_lossy().into_owned();
            }
        }
        let tail = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        if let Some((stem, ext)) = tail.rsplit_once('.') {
            if !stem.is_empty() && (1..=5).contains(&ext.len()) && !ext.contains(' ') {
                return stem.to_string();
            }
        }
        if !tail.is_empty() {
            tail.to_string()
        } else {
            self.path.clone()
        }
    }

    pub fn subtitle(&self) -> String {
        let a = self.artist.trim();
        let b = self.album.trim();
        match (a.is_empty(), b.is_empty()) {
            (false, false) => format!("{a} — {b}"),
            (false, true) => a.to_string(),
            (true, false) => b.to_string(),
            (true, true) => String::new(),
        }
    }

    pub fn meta_get(&self, key: &str) -> &str {
        self.meta.get(key).map(|s| s.as_str()).unwrap_or("")
    }

    pub fn youtube_id(&self) -> Option<String> {
        youtube_id_of(&self.path)
    }

    pub fn spotify_id(&self) -> Option<String> {
        if let Some(sid) = spotify_id_of(&self.path) {
            return Some(sid);
        }
        let meta_id = self.meta_get("spotify.id").trim();
        if re_spotify_id().is_match(meta_id) {
            Some(meta_id.to_string())
        } else {
            None
        }
    }

    pub fn for_playback(&self) -> Track {
        let path = &self.path;
        if !path.starts_with("ytsearch1:")
            && !path.starts_with("https://open.spotify.com/")
            && !path.starts_with("http://open.spotify.com/")
        {
            return self.clone();
        }
        let sid = if path.starts_with("ytsearch1:") {
            self.spotify_id()
        } else {
            spotify_id_of(path)
        };
        let Some(sid) = sid else {
            return self.clone();
        };
        let mut out = self.clone();
        out.meta.remove("spotify.bridge");
        out.meta.insert("spotify.id".to_string(), sid.clone());
        out.path = format!("spotify:track:{sid}");
        out.path_raw.clear();
        out.stream = false;
        out
    }

    pub fn is_local_file(&self) -> bool {
        if self.path.starts_with("file://") {
            return true;
        }
        !self.path.is_empty() && !re_scheme().is_match(&self.path)
    }

    pub fn local_path(&self) -> Option<PathBuf> {
        if !self.is_local_file() {
            return None;
        }
        if !self.path_raw.is_empty() {
            if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&self.path_raw) {
                return Some(PathBuf::from(OsStr::from_bytes(&raw)));
            }
        }
        if self.path.starts_with("file://") {
            if let Ok(parts) = Url::parse(&self.path) {
                let decoded = percent_decode_str(parts.path()).collect::<Vec<u8>>();
                return Some(PathBuf::from(OsStr::from_bytes(&decoded)));
            }
        }
        Some(PathBuf::from(&self.path))
    }

    pub fn web_url(&self) -> Option<String> {
        if let Some(sid) = self.spotify_id() {
            return Some(format!("https://open.spotify.com/track/{sid}"));
        }
        if is_url(&self.path) {
            return Some(self.path.clone());
        }
        None
    }

    pub fn to_wire(&self) -> Value {
        let mut map = Map::new();
        map.insert("path".to_string(), Value::String(self.path.clone()));
        if !self.title.is_empty() {
            map.insert("title".to_string(), Value::String(self.title.clone()));
        }
        if !self.artist.is_empty() {
            map.insert("artist".to_string(), Value::String(self.artist.clone()));
        }
        if !self.album.is_empty() {
            map.insert("album".to_string(), Value::String(self.album.clone()));
        }
        if !self.genre.is_empty() {
            map.insert("genre".to_string(), Value::String(self.genre.clone()));
        }
        if self.year != 0 {
            map.insert("year".to_string(), Value::from(self.year));
        }
        if self.track_number != 0 {
            map.insert("track_number".to_string(), Value::from(self.track_number));
        }
        if self.duration != 0 {
            map.insert("duration".to_string(), Value::from(self.duration));
        }
        if self.stream {
            map.insert("stream".to_string(), Value::Bool(true));
        }
        if self.live {
            map.insert("live".to_string(), Value::Bool(true));
        }
        if self.feed {
            map.insert("feed".to_string(), Value::Bool(true));
        }
        if self.unplayable {
            map.insert("unplayable".to_string(), Value::Bool(true));
        }
        if self.bookmark {
            map.insert("bookmark".to_string(), Value::Bool(true));
        }
        if !self.meta.is_empty() {
            let m: Map<String, Value> = self
                .meta
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            map.insert("meta".to_string(), Value::Object(m));
        }
        if self.queued != 0 {
            map.insert("queued".to_string(), Value::from(self.queued));
        }
        if !self.played_at.is_empty() {
            map.insert("played_at".to_string(), Value::String(self.played_at.clone()));
        }
        if !self.path_raw.is_empty() {
            map.insert("path_raw".to_string(), Value::String(self.path_raw.clone()));
        }
        Value::Object(map)
    }

    pub fn from_wire(v: &Value) -> Self {
        let Some(d) = v.as_object() else {
            return Self::default();
        };
        let mut meta = BTreeMap::new();
        if let Some(m) = d.get("meta").and_then(Value::as_object) {
            for (k, val) in m {
                meta.insert(k.clone(), as_str(Some(val)));
            }
        }
        Self {
            path: as_str(d.get("path")),
            title: as_str(d.get("title")),
            artist: as_str(d.get("artist")),
            album: as_str(d.get("album")),
            genre: as_str(d.get("genre")),
            year: as_i64(d.get("year")),
            track_number: as_i64(d.get("track_number")),
            duration: as_i64(d.get("duration")).max(0),
            stream: as_bool(d.get("stream")),
            live: as_bool(d.get("live")),
            feed: as_bool(d.get("feed")),
            unplayable: as_bool(d.get("unplayable")),
            bookmark: as_bool(d.get("bookmark")),
            meta,
            queued: as_i64(d.get("queued")),
            played_at: as_str(d.get("played_at")),
            path_raw: as_str(d.get("path_raw")),
        }
    }
}

pub fn is_youtube_bridge(track: Option<&Track>) -> bool {
    track
        .map(|t| t.meta_get("spotify.bridge").trim().eq_ignore_ascii_case("youtube"))
        .unwrap_or(false)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Source {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

impl Source {
    pub fn is_empty(&self) -> bool {
        self.provider.is_empty() && self.id.is_empty() && self.name.is_empty()
    }

    pub fn to_wire(&self) -> Value {
        let mut map = Map::new();
        if !self.provider.is_empty() {
            map.insert("provider".to_string(), Value::String(self.provider.clone()));
        }
        if !self.id.is_empty() {
            map.insert("id".to_string(), Value::String(self.id.clone()));
        }
        if !self.name.is_empty() {
            map.insert("name".to_string(), Value::String(self.name.clone()));
        }
        Value::Object(map)
    }

    pub fn from_wire(v: Option<&Value>) -> Self {
        let Some(d) = v.and_then(Value::as_object) else {
            return Self::default();
        };
        Self {
            provider: as_str(d.get("provider")),
            id: as_str(d.get("id")),
            name: as_str(d.get("name")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: String,
    pub track: Option<Track>,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub index: i64,
    pub total: i64,
    pub shuffle: bool,
    pub repeat: String,
    pub mono: bool,
    pub speed: f64,
    pub eq_preset: String,
    pub eq: Vec<f64>,
    pub gen: i64,
    pub source: Source,
    pub stream_title: String,
    pub buffering: bool,
    pub playback_error: String,
    pub api: i64,
    pub seq: u64,
    pub stamp: f64,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: "offline".to_string(),
            track: None,
            position: 0.0,
            duration: 0.0,
            volume: 0.0,
            index: 0,
            total: 0,
            shuffle: false,
            repeat: "off".to_string(),
            mono: false,
            speed: 1.0,
            eq_preset: String::new(),
            eq: vec![0.0; EQ_BANDS.len()],
            gen: 0,
            source: Source::default(),
            stream_title: String::new(),
            buffering: false,
            playback_error: String::new(),
            api: 0,
            seq: 0,
            stamp: 0.0,
        }
    }
}

impl Status {
    pub fn is_live(&self) -> bool {
        self.track.as_ref().map(|t| t.live).unwrap_or(false)
    }

    pub fn display_title(&self) -> String {
        if !self.stream_title.trim().is_empty() {
            return self.stream_title.trim().to_string();
        }
        self.track
            .as_ref()
            .map(Track::display_title)
            .unwrap_or_default()
    }

    pub fn playback_problem(&self) -> Option<(String, String)> {
        if self.buffering || self.track.is_none() || self.playback_error.trim().is_empty() {
            return None;
        }
        Some(describe_playback_error(&self.playback_error))
    }

    pub fn display_subtitle(&self) -> String {
        if self.buffering {
            return "読み込み中…".to_string();
        }
        let Some(track) = &self.track else {
            return String::new();
        };
        if let Some((short, _)) = self.playback_problem() {
            return short;
        }
        if !self.stream_title.trim().is_empty() {
            return track.display_title();
        }
        track.subtitle()
    }
}

#[derive(Clone, Debug)]
pub struct PlaylistState {
    pub tracks: Vec<Track>,
    pub index: i64,
    pub total: i64,
    pub queue: Vec<usize>,
    pub up_next: Vec<usize>,
    pub gen: i64,
    pub source: Source,
}

impl Default for PlaylistState {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            index: -1,
            total: 0,
            queue: Vec::new(),
            up_next: Vec::new(),
            gen: 0,
            source: Source::default(),
        }
    }
}

impl PlaylistState {
    pub fn track_at(&self, i: usize) -> Option<&Track> {
        self.tracks.get(i)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProviderInfo {
    pub key: String,
    pub name: String,
    pub search: bool,
    pub playlists: bool,
    pub virtual_provider: bool,
    pub playback: String,
}

impl ProviderInfo {
    pub fn plays_via_youtube(&self) -> bool {
        self.playback == PLAYBACK_YOUTUBE
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaylistInfo {
    pub provider: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub track_count: i64,
    #[serde(default)]
    pub duration: i64,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub image: String,
}

pub fn public_playlist_key(provider: &str, identifier: &str) -> Option<(String, String)> {
    if provider == "spotify" {
        if !identifier.is_empty()
            && identifier.is_ascii()
            && identifier.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Some(("spotify".to_string(), identifier.to_string()));
        }
        return None;
    }

    if provider == "url" {
        let parsed = Url::parse(identifier).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed.host_str()?;
        if !matches!(
            host,
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
        ) {
            return None;
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return None;
        }
        if !matches!(parsed.port(), None | Some(443)) {
            return None;
        }
        let path = parsed.path().trim_end_matches('/');
        if path != "/playlist" && path != "/watch" {
            return None;
        }
        let list_vals: Vec<String> = parsed
            .query_pairs()
            .filter(|(k, _)| k == "list")
            .map(|(_, v)| v.into_owned())
            .collect();
        if list_vals.len() != 1 {
            return None;
        }
        let list_id = &list_vals[0];
        if list_id.is_empty()
            || !list_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        return Some(("url".to_string(), list_id.clone()));
    }

    None
}

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub t: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub synced: bool,
}

impl Lyrics {
    pub fn index_at(&self, position: f64) -> isize {
        if !self.synced {
            return -1;
        }
        let mut current: isize = -1;
        for (i, line) in self.lines.iter().enumerate() {
            if line.t <= position + 1e-6 {
                current = i as isize;
            } else {
                break;
            }
        }
        current
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub ok: bool,
    pub data: Map<String, Value>,
    pub error: String,
    pub kind: String,
}

impl Response {
    pub fn ok_empty() -> Self {
        Self {
            ok: true,
            data: Map::new(),
            error: String::new(),
            kind: "ok".to_string(),
        }
    }

    pub fn ok(data: Map<String, Value>) -> Self {
        Self {
            ok: true,
            data,
            error: String::new(),
            kind: "ok".to_string(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.data.get(key)
    }

    pub fn needs_auth(&self) -> bool {
        as_bool(self.data.get("needs_auth"))
    }

    pub fn message(&self) -> String {
        if self.ok {
            return String::new();
        }
        match self.kind.as_str() {
            "offline" => return "cliamp に接続できません".to_string(),
            "timeout" => return "cliamp の応答がありません".to_string(),
            "unsupported" => return "この cliamp は拡張 IPC に対応していません".to_string(),
            "cancelled" => return "取り消しました".to_string(),
            _ => {}
        }
        if self.needs_auth() {
            return "サインインが必要です。サービス連携画面からログインしてください".to_string();
        }
        if self.error == "not found" {
            return "見つかりません".to_string();
        }
        if self.error == STALE {
            return "リストが変わっていたので、もう一度選んでください".to_string();
        }
        let desc = describe_catalog_error(&self.error);
        if !desc.is_empty() {
            return desc;
        }
        if !self.error.is_empty() {
            self.error.clone()
        } else {
            "失敗しました".to_string()
        }
    }

    pub fn offline(detail: impl Into<String>) -> Self {
        let d = detail.into();
        Self {
            ok: false,
            data: Map::new(),
            error: if d.is_empty() {
                "cliamp に接続できません".to_string()
            } else {
                d
            },
            kind: "offline".to_string(),
        }
    }

    pub fn timeout(detail: impl Into<String>) -> Self {
        let d = detail.into();
        Self {
            ok: false,
            data: Map::new(),
            error: if d.is_empty() {
                "時間切れ".to_string()
            } else {
                d
            },
            kind: "timeout".to_string(),
        }
    }

    pub fn cancelled(detail: impl Into<String>) -> Self {
        let d = detail.into();
        Self {
            ok: false,
            data: Map::new(),
            error: if d.is_empty() {
                "取り消しました".to_string()
            } else {
                d
            },
            kind: "cancelled".to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// 要求の組み立てと応答の解析

pub fn encode_request(cmd: &str, fields: Map<String, Value>) -> Vec<u8> {
    let mut request = Map::new();
    request.insert("cmd".to_string(), Value::String(cmd.to_string()));
    for (k, v) in fields {
        if !v.is_null() {
            request.insert(k, v);
        }
    }
    let mut out = serde_json::to_vec(&Value::Object(request)).unwrap_or_default();
    out.push(b'\n');
    out
}

pub fn decode_response(line: &[u8]) -> Response {
    let text = match std::str::from_utf8(line) {
        Ok(s) => s,
        Err(exc) => {
            return Response {
                ok: false,
                data: Map::new(),
                error: format!("応答を読めません: {exc}"),
                kind: "error".to_string(),
            }
        }
    };
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(exc) => {
            return Response {
                ok: false,
                data: Map::new(),
                error: format!("応答を読めません: {exc}"),
                kind: "error".to_string(),
            }
        }
    };
    let Some(data) = parsed.as_object().cloned() else {
        return Response {
            ok: false,
            data: Map::new(),
            error: "応答の形が違います".to_string(),
            kind: "error".to_string(),
        };
    };
    if data.get("ok") == Some(&Value::Bool(true)) {
        return Response::ok(data);
    }
    let error = as_str(data.get("error"));
    let kind = if error.starts_with("unknown command") {
        "unsupported"
    } else {
        "error"
    };
    Response {
        ok: false,
        data,
        error,
        kind: kind.to_string(),
    }
}

fn parse_repeat(value: Option<&Value>) -> String {
    let mode = as_str(value).trim().to_ascii_lowercase();
    if REPEAT_MODES.contains(&mode.as_str()) {
        mode
    } else {
        "off".to_string()
    }
}

fn parse_eq(value: Option<&Value>) -> Vec<f64> {
    let mut bands: Vec<f64> = value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(EQ_BANDS.len())
                .map(|v| as_f64(Some(v)))
                .collect()
        })
        .unwrap_or_default();
    bands.resize(EQ_BANDS.len(), 0.0);
    bands
}

fn track_or_none(value: Option<&Value>) -> Option<Track> {
    let v = value?;
    let obj = v.as_object()?;
    if as_str(obj.get("path")).is_empty() {
        return None;
    }
    Some(Track::from_wire(v))
}

pub fn parse_status(d: &Map<String, Value>) -> Status {
    let track = track_or_none(d.get("track"));
    let mut state = as_str(d.get("state")).trim().to_ascii_lowercase();
    if state.is_empty() || !matches!(state.as_str(), "playing" | "paused" | "stopped") {
        state = "stopped".to_string();
    }
    let mut duration = as_f64(d.get("duration")).max(0.0);
    if duration <= 0.0 {
        if let Some(ref t) = track {
            if t.duration > 0 {
                duration = t.duration as f64;
            }
        }
    }
    let speed = as_f64(d.get("speed"));
    Status {
        state,
        track,
        position: as_f64(d.get("position")).max(0.0),
        duration,
        volume: as_f64(d.get("volume")),
        index: as_i64(d.get("index")),
        total: as_i64(d.get("total")).max(0),
        shuffle: as_bool(d.get("shuffle")),
        repeat: parse_repeat(d.get("repeat")),
        mono: as_bool(d.get("mono")),
        speed: if speed > 0.0 { speed } else { 1.0 },
        eq_preset: as_str(d.get("eq_preset")),
        eq: parse_eq(d.get("eq")),
        gen: as_i64(d.get("gen")).max(0),
        source: Source::from_wire(d.get("source")),
        stream_title: as_str(d.get("stream_title")),
        buffering: as_bool(d.get("buffering")),
        playback_error: as_str(d.get("playback_error")),
        api: as_i64(d.get("api")),
        seq: 0,
        stamp: 0.0,
    }
}

// ---------------------------------------------------------------------------
// Spotify の断り & 再生の失敗

pub fn parse_go_duration(text: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([0-9]+(?:\.[0-9]*)?)(ns|us|µs|μs|ms|h|m|s)").unwrap());
    let trimmed = text.trim();
    let mut total = 0.0_f64;
    let mut pos = 0;
    for caps in re.captures_iter(trimmed) {
        let m = caps.get(0)?;
        if m.start() != pos {
            return None;
        }
        let num: f64 = caps[1].parse().ok()?;
        let unit = match &caps[2] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "us" | "µs" | "μs" => 1e-6,
            "ns" => 1e-9,
            _ => return None,
        };
        total += num * unit;
        pos = m.end();
    }
    if pos == 0 || pos != trimmed.len() || !total.is_finite() {
        return None;
    }
    Some(total)
}

pub fn format_wait(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return String::new();
    }
    let total = seconds.ceil() as i64;
    if total < 60 {
        return format!("{total} 秒");
    }
    let minutes = (total + 59) / 60;
    let hours = minutes / 60;
    let rem = minutes % 60;
    if hours == 0 {
        return format!("{rem} 分");
    }
    if rem > 0 {
        format!("{hours} 時間 {rem} 分")
    } else {
        format!("{hours} 時間")
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

pub fn spotify_rate_limit_wait(text: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?im)(?:^|:\s)spotify: rate limited by spotify(?:;\s*retry after\s+([0-9][0-9.a-zµμ]*))?|(?:^|:\s)spotify: web api rate-limited\b",
        )
        .unwrap()
    });
    let slice = truncate_chars(text, CLASSIFY_MAX);
    let caps = re.captures(slice)?;
    let dur = caps
        .get(1)
        .map(|m| m.as_str().trim_end_matches('.'))
        .unwrap_or("");
    Some(parse_go_duration(dur).unwrap_or(0.0))
}

pub fn spotify_rate_limit_message(wait: f64) -> String {
    let span = format_wait(wait);
    if span.is_empty() {
        "Spotify から回数の制限を受けています。しばらく待ってから、もう一度試してください"
            .to_string()
    } else {
        format!("Spotify から回数の制限を受けています。{span}ほど待ってから、もう一度試してください")
    }
}

pub fn is_spotify_error(text: &str) -> bool {
    text.trim_start().to_ascii_lowercase().starts_with("spotify:")
}

pub fn spotify_quota_wait(text: &str) -> Option<f64> {
    static RE_QUOTA: OnceLock<Regex> = OnceLock::new();
    static RE_BARE: OnceLock<Regex> = OnceLock::new();
    static RE_REASON: OnceLock<Regex> = OnceLock::new();
    let re_quota = RE_QUOTA.get_or_init(|| {
        Regex::new(r"(?im)(?:^|:\s)spotify: (?:spotify |web api )?quota exceeded\b(?:[^\n]*?\bretry after\s+([0-9][0-9.a-zµμ]*))?").unwrap()
    });
    let re_bare = RE_BARE.get_or_init(|| {
        Regex::new(r"(?im)(?:^|:\s)spotify quota exceeded\b(?:[^\n]*?\bretry after\s+([0-9][0-9.a-zµμ]*))?").unwrap()
    });
    let re_reason = RE_REASON.get_or_init(|| {
        Regex::new(r#"(?i)"reason"\s*:\s*"quota_exceeded""#).unwrap()
    });
    let slice = truncate_chars(text, CLASSIFY_MAX);
    let spotify = is_spotify_error(slice);
    let caps = re_quota
        .captures(slice)
        .or_else(|| if spotify { re_bare.captures(slice) } else { None });
    if let Some(c) = caps {
        let dur = c
            .get(1)
            .map(|m| m.as_str().trim_end_matches('.'))
            .unwrap_or("");
        return Some(parse_go_duration(dur).unwrap_or(0.0));
    }
    if spotify && re_reason.is_match(slice) {
        return Some(0.0);
    }
    None
}

pub fn is_spotify_quota_exceeded(text: &str) -> bool {
    spotify_quota_wait(text).is_some()
}

pub fn spotify_quota_message(wait: f64) -> String {
    let span = format_wait(wait);
    if span.is_empty() {
        format!("{SPOTIFY_QUOTA_EXCEEDED}。しばらくしてから試してください")
    } else {
        format!("{SPOTIFY_QUOTA_EXCEEDED}。{span}ほどしてから試してください")
    }
}

pub fn is_spotify_search_blocked(text: &str) -> bool {
    static RE_BLOCKED: OnceLock<Regex> = OnceLock::new();
    static RE_FAILED: OnceLock<Regex> = OnceLock::new();
    let re_blocked = RE_BLOCKED.get_or_init(|| {
        Regex::new(r"(?im)(?:^|:\s)spotify: search blocked\b").unwrap()
    });
    let re_failed = RE_FAILED.get_or_init(|| {
        Regex::new(r"(?im)(?:^|:\s)spotify: search:").unwrap()
    });
    let slice = truncate_chars(text, CLASSIFY_MAX);
    if !is_spotify_error(slice) {
        return false;
    }
    if re_blocked.is_match(slice) {
        return true;
    }
    re_failed.is_match(slice) && slice.to_ascii_lowercase().contains("invalid limit")
}

pub fn is_spotify_owner_premium_required(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)active premium subscription required for the owner of the app").unwrap()
    });
    let slice = truncate_chars(text, CLASSIFY_MAX);
    is_spotify_error(slice) && re.is_match(slice)
}

pub fn is_spotify_not_a_user(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)\bnot a user of the developer app\b|\bthe user may not be registered\b")
            .unwrap()
    });
    let slice = truncate_chars(text, CLASSIFY_MAX);
    is_spotify_error(slice) && re.is_match(slice)
}

pub fn is_spotify_not_accessible(text: &str) -> bool {
    static RE_ACC: OnceLock<Regex> = OnceLock::new();
    static RE_OWNED: OnceLock<Regex> = OnceLock::new();
    static RE_FORB: OnceLock<Regex> = OnceLock::new();
    let re_acc = RE_ACC.get_or_init(|| {
        Regex::new(r"(?i)^spotify: playlist not accessible(?:: only playlists you own or collaborate on can be loaded)?$").unwrap()
    });
    let re_owned = RE_OWNED.get_or_init(|| {
        Regex::new(r"(?is)^spotify: Spotify lets apps read only playlists you own or collaborate on\..*: http status 403: Forbidden$").unwrap()
    });
    let re_forb = RE_FORB.get_or_init(|| {
        Regex::new(r"(?is)^spotify: list tracks: http status 403 Forbidden:\s*(\{.*\})$").unwrap()
    });
    let trimmed = text.trim();
    if trimmed.chars().count() > CLASSIFY_MAX {
        return false;
    }
    if re_acc.is_match(trimmed) || re_owned.is_match(trimmed) {
        return true;
    }
    let Some(caps) = re_forb.captures(trimmed) else {
        return false;
    };
    let Ok(body) = serde_json::from_str::<Value>(&caps[1]) else {
        return false;
    };
    let Some(err) = body.get("error").and_then(Value::as_object) else {
        return false;
    };
    err.get("status").and_then(Value::as_i64) == Some(403)
        && err.get("message").and_then(Value::as_str) == Some("Forbidden")
        && err.get("reason").map(|v| v.is_null() || v.as_str() == Some("")).unwrap_or(true)
}

fn re_spotify_streaming() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)(?:^|:\s)spotify: streaming unavailable\b").unwrap()
    })
}

pub fn describe_catalog_error(text: &str) -> String {
    if text.is_empty() || !is_spotify_error(text) {
        return String::new();
    }
    if let Some(quota) = spotify_quota_wait(text) {
        return spotify_quota_message(quota);
    }
    if let Some(wait) = spotify_rate_limit_wait(text) {
        return spotify_rate_limit_message(wait);
    }
    if is_spotify_owner_premium_required(text) {
        return SPOTIFY_OWNER_PREMIUM.to_string();
    }
    if is_spotify_not_a_user(text) {
        return SPOTIFY_NOT_A_USER.to_string();
    }
    if is_spotify_not_accessible(text) {
        return SPOTIFY_NOT_ACCESSIBLE.to_string();
    }
    if is_spotify_search_blocked(text) {
        return format!("{SPOTIFY_SEARCH_BLOCKED_TITLE}。{SPOTIFY_SEARCH_BLOCKED}");
    }
    if re_spotify_streaming().is_match(truncate_chars(text, CLASSIFY_MAX)) {
        return SPOTIFY_PREMIUM_REQUIRED.to_string();
    }
    String::new()
}

fn any_in(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

fn service_of(plain: &str, hosts: &str) -> &'static str {
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    let re_tag = RE_TAG.get_or_init(|| Regex::new(r"\[([a-z][a-z0-9_.-]*)(?::[\w.-]+)?\]").unwrap());
    const SERVICES: &[(&str, &str)] = &[
        ("youtube", "YouTube"),
        ("soundcloud", "SoundCloud"),
        ("spotify", "Spotify"),
        ("bandcamp", "Bandcamp"),
        ("vimeo", "Vimeo"),
    ];
    if let Some(caps) = re_tag.captures(plain) {
        let name = &caps[1];
        for &(k, label) in SERVICES {
            if name.starts_with(k) {
                return label;
            }
        }
        return "";
    }
    let both = format!("{plain} {hosts}");
    if both.contains("spotify") {
        return "Spotify";
    }
    if both.contains("soundcloud") {
        return "SoundCloud";
    }
    if any_in(&both, &["youtube", "youtu.be", "ytsearch", "yt-dlp"]) {
        return "YouTube";
    }
    ""
}

fn classify_text(text: &str) -> (String, String) {
    static RE_URL: OnceLock<Regex> = OnceLock::new();
    static RE_QUOTED: OnceLock<Regex> = OnceLock::new();
    static RE_PATH: OnceLock<Regex> = OnceLock::new();
    let re_url = RE_URL.get_or_init(|| Regex::new(r#"\b[a-z][a-z0-9+.-]*://([^\s"'<>/?#]*)[^\s"'<>]*"#).unwrap());
    let re_quoted = RE_QUOTED.get_or_init(|| Regex::new(r#""[^"\n]*""#).unwrap());
    let re_path = RE_PATH.get_or_init(|| Regex::new(r"(?m)(?:^|[\s(])(~?/[^\s/:][^\n]*?)(?::\s|:?$)").unwrap());

    let low = truncate_chars(text, CLASSIFY_MAX)
        .to_lowercase()
        .replace('\u{2019}', "'");
    let hosts: Vec<&str> = re_url
        .captures_iter(&low)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    let plain = re_url.replace_all(&low, " ");
    let plain = re_quoted.replace_all(&plain, " ");
    let plain = re_path.replace_all(&plain, " ");
    (plain.into_owned(), hosts.join(" "))
}

fn clean_error_line(lines: &[String]) -> String {
    static RE_YTDL: OnceLock<Regex> = OnceLock::new();
    static RE_ERR: OnceLock<Regex> = OnceLock::new();
    static RE_EXT: OnceLock<Regex> = OnceLock::new();
    let re_ytdl = RE_YTDL.get_or_init(|| Regex::new(r"(?i)^(?:yt-dlp(?: seek)?:\s*)+").unwrap());
    let re_err = RE_ERR.get_or_init(|| Regex::new(r"(?i)^(?:error|fatal):\s*").unwrap());
    let re_ext = RE_EXT.get_or_init(|| Regex::new(r"^\[[^\]\s]+\]\s*(?:[\w-]{1,64}:\s+)?").unwrap());

    if lines.is_empty() {
        return String::new();
    }
    let pick = lines
        .iter()
        .find(|l| l.to_lowercase().contains("error:"))
        .unwrap_or(&lines[0]);
    let s = re_ytdl.replace(pick, "");
    let s = re_err.replace(&s, "");
    let s = re_ext.replace(&s, "");
    let mut line = s.trim().to_string();
    if line.is_empty() {
        line = pick.clone();
    }
    if line.chars().count() > PLAYBACK_ERROR_SHORT_MAX {
        let cut = truncate_chars(&line, PLAYBACK_ERROR_SHORT_MAX - 1).trim_end();
        return format!("{cut}…");
    }
    line
}

pub fn describe_playback_error(text: &str) -> (String, String) {
    static RE_HTTP_DENIED: OnceLock<Regex> = OnceLock::new();
    static RE_HTTP_GONE: OnceLock<Regex> = OnceLock::new();
    static RE_MISSING: OnceLock<Regex> = OnceLock::new();
    let re_denied = RE_HTTP_DENIED.get_or_init(|| {
        Regex::new(r"\b(?:http(?: error| status)?\s*(?:403|429)|403 forbidden|429 too many requests)\b|too many requests|rate.?limit").unwrap()
    });
    let re_gone = RE_HTTP_GONE.get_or_init(|| {
        Regex::new(r"\bhttp(?: error| status)?\s*(?:404|410)\b|404 not found|410 gone").unwrap()
    });
    let re_missing = RE_MISSING.get_or_init(|| {
        Regex::new(r#"exec: "([^"\n]+)": executable file not found"#).unwrap()
    });

    let lines: Vec<String> = text
        .replace('\r', "\n")
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return (String::new(), String::new());
    }
    let whole = lines.join("\n");
    let detail = if whole.chars().count() > PLAYBACK_ERROR_DETAIL_MAX {
        let cut = truncate_chars(&whole, PLAYBACK_ERROR_DETAIL_MAX - 1).trim_end();
        format!("{cut}…")
    } else {
        whole.clone()
    };
    let full = truncate_chars(&whole, CLASSIFY_MAX).to_lowercase();
    let (low, hosts) = classify_text(&whole);
    let service = service_of(&low, &hosts);

    if re_spotify_streaming().is_match(&low) {
        return (SPOTIFY_PREMIUM_REQUIRED.to_string(), detail);
    }
    if let Some(quota) = spotify_quota_wait(&low) {
        let span = format_wait(quota);
        let msg = if span.is_empty() {
            format!("{SPOTIFY_QUOTA_EXCEEDED} (しばらく待つ)")
        } else {
            format!("{SPOTIFY_QUOTA_EXCEEDED} ({span}ほど待つ)")
        };
        return (msg, detail);
    }
    if let Some(wait) = spotify_rate_limit_wait(&low) {
        let span = format_wait(wait);
        let msg = if span.is_empty() {
            "Spotify から回数の制限を受けています (しばらく待つ)".to_string()
        } else {
            format!("Spotify から回数の制限を受けています ({span}ほど待つ)")
        };
        return (msg, detail);
    }
    if low.contains("spotify soloist") {
        if low.contains("期限切れ") {
            return (
                "Spotify Soloist の更新が必要です。Spotify の再生設定を開いてください".to_string(),
                detail,
            );
        }
        if low.contains("未接続") || low.contains("インストールされていません") {
            return (
                "Spotify の再生設定でこのPCを接続してください".to_string(),
                detail,
            );
        }
        return ("Spotify Soloist で再生できませんでした".to_string(), detail);
    }
    if service == "Spotify"
        && any_in(
            &low,
            &[
                "sign-in required",
                "auth",
                "credential",
                "token",
                "login",
                "log in",
                "401",
                "cliamp spotify reset",
            ],
        )
    {
        return ("Spotify へのサインインが必要です (cliamp の端末で)".to_string(), detail);
    }
    if low.contains("sign-in required") {
        return ("サインインが必要です (cliamp の端末で)".to_string(), detail);
    }
    if any_in(
        &low,
        &[
            "private video",
            "video is private",
            "this video has been removed",
            "has been removed by the uploader",
            "account associated with this video has been terminated",
            "video has been removed",
            "no longer available",
        ],
    ) {
        return ("この動画は再生できません (非公開か削除)".to_string(), detail);
    }
    if any_in(
        &low,
        &[
            "confirm your age",
            "age-restricted",
            "age restricted",
            "inappropriate for some users",
            "not a bot",
            "sign in to confirm",
            "--cookies",
            "cookies-from-browser",
            "members-only",
            "join this channel",
            "login required",
            "requires authentication",
        ],
    ) {
        let prefix = if !service.is_empty() && service != "Spotify" {
            format!("{service} の")
        } else {
            "配信元の".to_string()
        };
        return (
            format!("{prefix}サインインが必要な曲です (cliamp の設定で Cookie を使う)"),
            detail,
        );
    }
    if any_in(
        &low,
        &[
            "in your country",
            "geo restrict",
            "geo-restrict",
            "not available in your region",
        ],
    ) {
        return ("この地域では再生できない動画です".to_string(), detail);
    }
    if any_in(
        &low,
        &[
            "video unavailable",
            "this video is not available",
            "this video is unavailable",
            "content isn't available",
            "content is not available",
        ],
    ) {
        return ("この動画は再生できません (非公開か削除)".to_string(), detail);
    }
    if re_denied.is_match(&low) {
        let prefix = if !service.is_empty() {
            format!("{service} に")
        } else {
            "配信元に".to_string()
        };
        return (format!("{prefix}一時的に拒否されました"), detail);
    }
    if re_gone.is_match(&low) {
        if service == "YouTube" {
            return ("この動画は再生できません (非公開か削除)".to_string(), detail);
        }
        return ("見つかりません (リンクが切れています)".to_string(), detail);
    }
    if any_in(
        &low,
        &[
            "no such host",
            "name resolution",
            "name or service not known",
            "nodename nor servname",
            "network is unreachable",
            "network is down",
            "no route to host",
            "connection refused",
            "connection reset",
            "i/o timeout",
            "tls handshake timeout",
            "unable to download webpage",
            "failed to resolve",
            "getaddrinfo",
            "errno -2]",
            "errno -3]",
            "urlopen error",
            "connection timed out",
            "dial tcp",
            "dial udp",
            "server misbehaving",
            "unable to connect",
            "network error",
        ],
    ) {
        return ("ネットワークに繋がりません".to_string(), detail);
    }
    if any_in(&low, &["timed out", "timeout", "deadline exceeded"]) {
        return ("読み込みが時間切れになりました".to_string(), detail);
    }
    let missing_tool = re_missing
        .captures(&full)
        .and_then(|c| {
            Path::new(&c[1])
                .file_name()
                .and_then(|s| s.to_str())
                .map(String::from)
        })
        .unwrap_or_default();
    if full.contains("yt-dlp is required") || missing_tool == "yt-dlp" {
        return ("再生に yt-dlp が要ります".to_string(), detail);
    }
    if full.contains("ffmpeg is required") || matches!(missing_tool.as_str(), "ffmpeg" | "ffprobe") {
        return ("再生に ffmpeg が要ります".to_string(), detail);
    }
    if low.contains("no episodes found in feed") {
        return ("このフィードにはエピソードがありません".to_string(), detail);
    }
    if low.contains("no such file or directory") || low.contains("cannot find the file") {
        return ("ファイルが見つかりません".to_string(), detail);
    }
    if low.contains("permission denied") {
        return ("ファイルを読めません (アクセス権がありません)".to_string(), detail);
    }
    if low.contains("unsupported url") {
        return ("この URL は再生できません".to_string(), detail);
    }
    if any_in(
        &low,
        &[
            "decode",
            "unsupported",
            "unknown format",
            "invalid data found",
            "not a valid",
            "no audio",
            "could not find codec",
            "format not recognized",
            "ffmpeg",
            "unexpected eof",
            "bad header",
            "invalid header",
            "no decoder",
            "moov atom not found",
            "end of file",
        ],
    ) {
        return ("このファイルは再生できません".to_string(), detail);
    }
    (clean_error_line(&lines), detail)
}

pub fn playback_error_headline(short: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\s*\([^()]*\)\s*$").unwrap());
    let head = re.replace(short, "").trim().to_string();
    if head.is_empty() {
        short.trim().to_string()
    } else {
        head
    }
}

pub fn playback_error_tooltip(short: &str, detail: &str) -> String {
    let short = short.trim();
    let detail = detail.trim();
    if detail.is_empty() || detail == short {
        return short.to_string();
    }
    if short.is_empty() {
        detail.to_string()
    } else {
        format!("{short}\n\n{detail}")
    }
}

// ---------------------------------------------------------------------------
// 各種パーサ

pub fn parse_tracks(d: &Map<String, Value>) -> Vec<Track> {
    let Some(items) = d.get("tracks").and_then(Value::as_array) else {
        return Vec::new();
    };
    parse_tracks_array(items)
}

pub fn parse_tracks_array(items: &[Value]) -> Vec<Track> {
    items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            if as_str(obj.get("path")).is_empty() {
                return None;
            }
            Some(Track::from_wire(item))
        })
        .collect()
}

fn parse_usize_list(value: Option<&Value>) -> Vec<usize> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            if v.is_boolean() {
                return None;
            }
            let n = as_i64(Some(v));
            usize::try_from(n).ok()
        })
        .collect()
}

pub fn parse_playlist(d: &Map<String, Value>) -> PlaylistState {
    let tracks = parse_tracks(d);
    let total = {
        let t = as_i64(d.get("total"));
        if t != 0 { t } else { tracks.len() as i64 }
    };
    let index = if d.contains_key("index") {
        as_i64(d.get("index"))
    } else if !tracks.is_empty() {
        0
    } else {
        -1
    };
    PlaylistState {
        tracks,
        index,
        total,
        queue: parse_usize_list(d.get("queue")),
        up_next: parse_usize_list(d.get("up_next")),
        gen: as_i64(d.get("gen")).max(0),
        source: Source::from_wire(d.get("source")),
    }
}

pub fn parse_providers(d: &Map<String, Value>) -> Vec<ProviderInfo> {
    let Some(items) = d.get("providers").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let key = as_str(obj.get("key"));
        if key.is_empty() {
            continue;
        }
        let name = {
            let n = as_str(obj.get("name"));
            if n.is_empty() { key.clone() } else { n }
        };
        out.push(ProviderInfo {
            key,
            name,
            search: as_bool(obj.get("search")),
            playlists: as_bool(obj.get("playlists")),
            virtual_provider: as_bool(obj.get("virtual")),
            playback: as_str(obj.get("playback")).trim().to_ascii_lowercase(),
        });
    }
    out
}

pub fn parse_playlists(d: &Map<String, Value>, provider: &str) -> Vec<PlaylistInfo> {
    let Some(items) = d.get("playlists").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let pid = as_str(obj.get("id"));
        let name = as_str(obj.get("name"));
        if pid.is_empty() && name.is_empty() {
            continue;
        }
        out.push(PlaylistInfo {
            provider: provider.to_string(),
            id: if pid.is_empty() { name.clone() } else { pid },
            name: if name.is_empty() { as_str(obj.get("id")) } else { name },
            track_count: as_i64(obj.get("track_count")).max(0),
            duration: as_i64(obj.get("duration")).max(0),
            section: as_str(obj.get("section")),
            owner: as_str(obj.get("owner")),
            image: as_str(obj.get("image")),
        });
    }
    out
}

pub fn parse_playlist_hits(d: &Map<String, Value>) -> Vec<PlaylistInfo> {
    let Some(items) = d.get("playlists").and_then(Value::as_array) else {
        return Vec::new();
    };
    parse_playlist_hits_array(items)
}

pub fn parse_playlist_hits_array(items: &[Value]) -> Vec<PlaylistInfo> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let provider = as_str(obj.get("provider"));
        let pid = as_str(obj.get("id"));
        if provider.is_empty() || pid.is_empty() || !seen.insert((provider.clone(), pid.clone())) {
            continue;
        }
        let image = as_str(obj.get("image"));
        let image = if image.starts_with("https://") || image.starts_with("http://") {
            image
        } else {
            String::new()
        };
        let name = as_str(obj.get("name"));
        out.push(PlaylistInfo {
            provider,
            id: pid.clone(),
            name: if name.is_empty() { pid } else { name },
            track_count: as_i64(obj.get("track_count")).max(0),
            duration: 0,
            section: String::new(),
            owner: as_str(obj.get("owner")),
            image,
        });
    }
    out
}

pub fn split_icy_title(text: &str) -> (String, String) {
    let trimmed = text.trim();
    for sep in [" - ", " – ", " — ", " / "] {
        if let Some((artist, title)) = trimmed.split_once(sep) {
            let a = artist.trim();
            let t = title.trim();
            if !a.is_empty() && !t.is_empty() {
                return (a.to_string(), t.to_string());
            }
        }
    }
    (String::new(), trimmed.to_string())
}

fn youtube_lyrics_query(artist: &str, title: &str) -> (String, String) {
    static RE_TOPIC: OnceLock<Regex> = OnceLock::new();
    static RE_LABEL: OnceLock<Regex> = OnceLock::new();
    static RE_LIVE: OnceLock<Regex> = OnceLock::new();
    let re_topic = RE_TOPIC.get_or_init(|| Regex::new(r"(?i)\s+[-–—]\s+Topic$").unwrap());
    let re_label = RE_LABEL.get_or_init(|| {
        Regex::new(r"(?i)\s*[\(\[【]\s*(?:(?:official\s+)?(?:music\s+)?video|official\s+audio|(?:official\s+)?lyrics?\s+video|mv|公式mv|lyrics)\s*[\)\]】]").unwrap()
    });
    let re_live = RE_LIVE.get_or_init(|| Regex::new(r"(?i)\b(live|remix|remastered|version)\b").unwrap());

    let had_topic = re_topic.is_match(artist);
    let clean_artist = re_topic.replace(artist, "").trim().to_string();
    let clean_title = re_label.replace_all(title, "").trim().to_string();
    let (prefix, suffix) = split_icy_title(&clean_title);
    if !prefix.is_empty()
        && (clean_artist.is_empty() || prefix.to_lowercase() == clean_artist.to_lowercase())
    {
        return (prefix, suffix);
    }
    if !had_topic && !prefix.is_empty() && !re_live.is_match(&suffix) {
        return (prefix, suffix);
    }
    (clean_artist, clean_title)
}

pub fn lyrics_query(track: Option<&Track>, stream_title: &str) -> Option<(String, String)> {
    let track = track?;
    if track.live || (track.stream && !stream_title.is_empty()) {
        let (artist, title) = split_icy_title(stream_title);
        return if !artist.is_empty() && !title.is_empty() {
            Some((artist, title))
        } else {
            None
        };
    }
    let artist = track.artist.trim().to_string();
    let mut title = track.title.trim().to_string();
    if title.is_empty() {
        if track.is_local_file() {
            title = track.display_title().trim().to_string();
        } else {
            return None;
        }
    }
    if track.spotify_id().is_some() {
        return Some((artist, title));
    }
    let is_yt = track.youtube_id().is_some() || track.path.starts_with("ytsearch");
    if is_yt {
        let (a, t) = youtube_lyrics_query(&artist, &title);
        return if !t.is_empty() { Some((a, t)) } else { None };
    }
    if artist.is_empty() {
        let (ga, gt) = split_icy_title(&title);
        if !ga.is_empty() {
            return Some((ga, gt));
        }
    }
    Some((artist, title))
}

pub fn parse_lyrics(d: &Map<String, Value>) -> Lyrics {
    let mut lines = Vec::new();
    if let Some(arr) = d.get("lyrics").and_then(Value::as_array) {
        for item in arr {
            if let Some(obj) = item.as_object() {
                lines.push(LyricLine {
                    t: as_f64(obj.get("t")).max(0.0),
                    text: as_str(obj.get("text")),
                });
            }
        }
    }
    let synced = as_bool(d.get("synced"));
    if synced {
        lines.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    }
    Lyrics { lines, synced }
}

pub fn parse_devices(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() {
            continue;
        }
        let active = raw.starts_with("* ");
        let name = if let Some(rest) = raw.strip_prefix("* ") {
            rest
        } else if let Some(rest) = raw.strip_prefix("  ") {
            rest
        } else {
            raw
        }
        .trim();
        if !name.is_empty() {
            out.push((name.to_string(), active));
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub label: String,
    pub active: bool,
}

pub fn device_label(name: &str) -> String {
    static RE_EXTRA: OnceLock<Regex> = OnceLock::new();
    let re_extra = RE_EXTRA.get_or_init(|| Regex::new(r"-extra(\d+)$").unwrap());
    const SINK_KINDS: &[(&str, &str)] = &[
        ("analog-stereo", "アナログ出力"),
        ("analog-surround", "アナログ出力 (サラウンド)"),
        ("iec958", "デジタル出力 (S/PDIF)"),
        ("hdmi", "HDMI / DisplayPort"),
        ("usb", "USB オーディオ"),
    ];
    let name = name.trim();
    let lowered = name.to_ascii_lowercase();
    if lowered.starts_with("bluez_output.") || lowered.starts_with("bluez_sink.") {
        let addr = name
            .split_once('.')
            .map(|(_, rest)| rest.split('.').next().unwrap_or("").replace('_', ":"))
            .unwrap_or_default();
        return if !addr.is_empty() {
            format!("Bluetooth ({addr})")
        } else {
            "Bluetooth".to_string()
        };
    }
    if !lowered.starts_with("alsa_output.") && !lowered.starts_with("alsa_sink.") {
        return name.to_string();
    }
    let profile = lowered.rsplit('.').next().unwrap_or("");
    for &(key, label) in SINK_KINDS {
        if profile.contains(key) {
            if key == "hdmi" {
                if let Some(caps) = re_extra.captures(profile) {
                    if let Ok(n) = caps[1].parse::<i64>() {
                        return format!("{label} {}", n + 1);
                    }
                }
            }
            if lowered.contains("usb") && key != "usb" {
                return format!("USB オーディオ ({label})");
            }
            return label.to_string();
        }
    }
    name.to_string()
}

pub fn parse_device_list(data: &Map<String, Value>) -> Vec<Device> {
    let mut out = Vec::new();
    if let Some(items) = data.get("devices").and_then(Value::as_array) {
        if !items.is_empty() {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let name = as_str(obj.get("name")).trim().to_string();
                if name.is_empty() {
                    continue;
                }
                let desc = as_str(obj.get("description")).trim().to_string();
                let label = if desc.is_empty() {
                    device_label(&name)
                } else {
                    desc
                };
                out.push(Device {
                    name,
                    label,
                    active: as_bool(obj.get("active")),
                });
            }
        }
    }
    if out.is_empty() {
        for (name, active) in parse_devices(&as_str(data.get("device"))) {
            let label = device_label(&name);
            out.push(Device {
                name,
                label,
                active,
            });
        }
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for d in &out {
        *counts.entry(d.label.clone()).or_insert(0) += 1;
    }
    out.into_iter()
        .map(|d| {
            if counts.get(&d.label).copied().unwrap_or(0) > 1 && d.label != d.name {
                Device {
                    label: format!("{} — {}", d.label, d.name),
                    ..d
                }
            } else {
                d
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 表示の小道具

pub fn db_to_linear(db: f64) -> f64 {
    if !db.is_finite() || db <= VOLUME_MIN_DB {
        return 0.0;
    }
    if db >= VOLUME_MAX_DB {
        return 1.0;
    }
    10.0_f64.powf((db - VOLUME_MAX_DB) / 20.0)
}

pub fn linear_to_db(x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return VOLUME_MIN_DB;
    }
    if x >= 1.0 {
        return VOLUME_MAX_DB;
    }
    (20.0 * x.log10() + VOLUME_MAX_DB).max(VOLUME_MIN_DB)
}

pub fn clamp_volume(db: f64) -> f64 {
    if !db.is_finite() {
        return 0.0;
    }
    db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB)
}

pub fn volume_fraction(db: f64) -> f64 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - VOLUME_MIN_DB) / (VOLUME_MAX_DB - VOLUME_MIN_DB)).clamp(0.0, 1.0)
}

pub fn fraction_to_volume(fraction: f64) -> f64 {
    if !fraction.is_finite() {
        return VOLUME_MIN_DB;
    }
    VOLUME_MIN_DB + fraction.clamp(0.0, 1.0) * (VOLUME_MAX_DB - VOLUME_MIN_DB)
}

pub fn format_time(secs: Option<f64>) -> String {
    let Some(value) = secs else {
        return "--:--".to_string();
    };
    if !value.is_finite() || value < 0.0 {
        return "--:--".to_string();
    }
    let total = value as i64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn format_total(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::new();
    }
    let minutes = ((secs / 60.0).round() as i64).max(1);
    let hours = minutes / 60;
    let rem = minutes % 60;
    if hours > 0 && rem > 0 {
        format!("{hours} 時間 {rem} 分")
    } else if hours > 0 {
        format!("{hours} 時間")
    } else {
        format!("{rem} 分")
    }
}

pub fn track_key(track: Option<&Track>) -> String {
    let Some(track) = track else {
        return String::new();
    };
    if is_youtube_bridge(Some(track)) {
        if let Some(sid) = track.spotify_id() {
            return format!("spotify:{sid}");
        }
    }
    if let Some(yid) = track.youtube_id() {
        return format!("youtube:{yid}");
    }
    if let Some(sid) = track.spotify_id() {
        return format!("spotify:{sid}");
    }
    format!("path:{}", track.path)
}

pub fn fold_text(text: &str) -> String {
    text.nfkc().collect::<String>().to_lowercase()
}

pub fn playlist_name_problem(name: &str) -> &'static str {
    let name = name.trim();
    if name.is_empty() {
        return "名前を入れてください";
    }
    if name == "." || name == ".." {
        return "この名前は使えません";
    }
    if name == RECENTLY_PLAYED {
        return "この名前は cliamp が履歴に使っています";
    }
    if name.contains('/') || name.contains('\\') {
        return "この名前は使えません (「/」と「\\」は入れられません)";
    }
    if name.len() > PLAYLIST_NAME_MAX_BYTES {
        return "名前が長すぎます (日本語ならおよそ 80 文字まで)";
    }
    ""
}

pub fn valid_playlist_name(name: &str) -> bool {
    playlist_name_problem(name).is_empty()
}

pub fn fit_playlist_name(name: &str, suffix: &str) -> String {
    let limit = PLAYLIST_NAME_MAX_BYTES.saturating_sub(suffix.len());
    if name.len() <= limit {
        return format!("{name}{suffix}");
    }
    let ellipsis = "…";
    let room = limit.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (idx, ch) in name.char_indices() {
        if idx + ch.len_utf8() <= room {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let cut = name[..end].trim_end();
    format!("{cut}{ellipsis}{suffix}")
}

fn parse_iso(iso: &str) -> Option<DateTime<Utc>> {
    let trimmed = iso.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::<FixedOffset>::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

pub fn relative_time(iso: &str, now: Option<DateTime<Utc>>) -> String {
    let Some(moment) = parse_iso(iso) else {
        return String::new();
    };
    let now_dt = now.unwrap_or_else(Utc::now);
    let seconds = (now_dt - moment).num_seconds();
    if seconds < 60 {
        return "たった今".to_string();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes} 分前");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours} 時間前");
    }
    let days = hours / 24;
    if days == 1 {
        return "昨日".to_string();
    }
    if days < 7 {
        return format!("{days} 日前");
    }
    if days < 30 {
        return format!("{} 週間前", days / 7);
    }
    if days < 365 {
        return format!("{} か月前", (days / 30).max(1));
    }
    format!("{} 年前", days / 365)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_youtube_and_spotify_ids() {
        assert_eq!(
            youtube_id_of("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            youtube_id_of("https://youtu.be/dQw4w9WgXcQ?t=10"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            spotify_id_of("spotify:track:4cOdK2wGLETKBW3PvgPWqT"),
            Some("4cOdK2wGLETKBW3PvgPWqT".to_string())
        );
        assert_eq!(
            spotify_id_of("https://open.spotify.com/intl-ja/track/4cOdK2wGLETKBW3PvgPWqT?si=1"),
            Some("4cOdK2wGLETKBW3PvgPWqT".to_string())
        );
    }

    #[test]
    fn test_format_time_and_total() {
        assert_eq!(format_time(None), "--:--");
        assert_eq!(format_time(Some(187.9)), "3:07");
        assert_eq!(format_time(Some(3723.0)), "1:02:03");
        assert_eq!(format_total(0.0), "");
        assert_eq!(format_total(2880.0), "48 分");
        assert_eq!(format_total(4320.0), "1 時間 12 分");
    }

    #[test]
    fn test_go_duration_and_wait() {
        assert_eq!(parse_go_duration("24h0m0s"), Some(86400.0));
        assert_eq!(parse_go_duration("1m30.5s"), Some(90.5));
        assert_eq!(format_wait(86400.0), "24 時間");
        assert_eq!(format_wait(5400.0), "1 時間 30 分");
    }

    #[test]
    fn test_playlist_name_validation() {
        assert!(valid_playlist_name("お気に入り"));
        assert!(!valid_playlist_name(""));
        assert!(!valid_playlist_name("a/b"));
        assert!(!valid_playlist_name(RECENTLY_PLAYED));
    }

    #[test]
    fn test_public_playlist_key() {
        assert_eq!(
            public_playlist_key("spotify", "37i9dQZF1DXcBWIGoYBM5M"),
            Some(("spotify".to_string(), "37i9dQZF1DXcBWIGoYBM5M".to_string()))
        );
        assert_eq!(
            public_playlist_key("url", "https://www.youtube.com/playlist?list=PL12345"),
            Some(("url".to_string(), "PL12345".to_string()))
        );
        assert_eq!(public_playlist_key("url", "http://youtube.com/playlist?list=PL1"), None);
    }
}
