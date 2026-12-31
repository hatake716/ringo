//! cliamp IPC API 1 / CLI V2 プロトコル定義とデータ型。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const GUI_IPC_API: i64 = 1;
pub const VOLUME_MIN_DB: f64 = -30.0;
pub const VOLUME_MAX_DB: f64 = 6.0;
pub const SPEED_MIN: f64 = 0.25;
pub const SPEED_MAX: f64 = 4.0;
pub const MAX_LEGACY_REQUEST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_V2_FRAME_BYTES: usize = 1024 * 1024;

pub const ALL_COMMANDS: &[&str] = &[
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
    "capabilities",
    "seek_to",
    "playlist",
    "play_index",
    "replace",
    "enqueue",
    "queue_edit",
    "remove",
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
    "connect_spotify_playback",
    "spotify_destinations",
    "spotify_save",
    "save_playlist_to_library",
    "integrations_status",
    "integrations_set",
    "spotify_connect",
    "spotify_cancel_connect",
    "spotify_disconnect",
    "spotify_test",
    "soloist_release",
    "ytmusic_test_cookies",
];

pub const EQ_CENTER_FREQS_HZ: [f32; 10] = [
    70.0, 180.0, 320.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
];

pub const EQ_PRESETS: [(&str, [f64; 10]); 16] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Rock", [4.0, 3.0, 1.0, -1.0, -1.5, 0.5, 2.5, 3.5, 4.0, 4.0]),
    ("Pop", [-1.5, 1.5, 3.5, 4.0, 2.5, 0.0, -1.5, -1.5, 1.0, 2.0]),
    ("Jazz", [3.0, 2.0, 1.0, 1.5, -1.0, -1.0, 0.0, 1.5, 2.5, 3.0]),
    ("Classical", [3.5, 2.5, 1.5, 0.0, -1.0, -1.0, 0.0, 2.0, 3.0, 3.5]),
    ("Bass Boost", [6.0, 5.0, 3.5, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble Boost", [0.0, 0.0, 0.0, 0.0, 0.0, 1.5, 3.5, 5.0, 5.5, 6.0]),
    ("Vocal", [-2.0, -1.0, 1.0, 3.5, 4.5, 3.5, 1.5, 0.0, -1.0, -1.5]),
    ("Electronic", [4.5, 3.5, 1.0, 0.0, -1.5, 1.5, 1.0, 3.0, 4.0, 4.5]),
    ("Acoustic", [3.0, 2.0, 1.0, 0.5, 1.5, 1.5, 2.5, 3.0, 2.0, 1.0]),
    ("Hip-Hop", [5.0, 4.0, 1.5, 2.5, -1.0, -0.5, 1.0, 1.5, 2.0, 2.5]),
    ("R&B", [3.0, 5.0, 3.0, -1.0, -1.5, 1.5, 2.0, 1.5, 2.5, 3.0]),
    ("Loudness", [4.5, 3.0, 0.0, -1.0, -2.0, -0.5, 1.0, 3.0, 4.0, 3.5]),
    ("Late Night", [2.0, 1.0, 0.0, 0.5, 1.5, 1.0, 0.0, -1.5, -2.0, -2.5]),
    ("Podcast", [-3.0, -2.0, 0.0, 3.0, 4.5, 3.5, 1.0, -1.0, -2.0, -3.0]),
    ("Small Speakers", [5.0, 4.0, 2.5, 1.0, 0.0, 1.0, 2.0, 2.5, 2.0, 1.0]),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn as_api_str(self) -> &'static str {
        match self {
            RepeatMode::Off => "Off",
            RepeatMode::All => "All",
            RepeatMode::One => "One",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "all" | "playlist" => Some(Self::All),
            "one" | "track" => Some(Self::One),
            _ => None,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Track {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artist: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub genre: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub year: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub track_number: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub duration: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub feed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unplayable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bookmark: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub queued: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub played_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_raw: String,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub name: String,
    pub description: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub section: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub track_count: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub duration: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistHit {
    pub provider: String,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub track_count: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub key: String,
    pub name: String,
    pub search: bool,
    pub playlists: bool,
    #[serde(rename = "virtual")]
    pub is_virtual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    #[serde(rename = "t")]
    pub sec: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LegacyRequest {
    #[serde(default)]
    pub cmd: String,
    #[serde(default)]
    pub value: Option<f64>,
    #[serde(default)]
    pub playlist: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub band: Option<i64>,
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub to: Option<i64>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub tracks: Option<Vec<Track>>,
    #[serde(default)]
    pub uris: Vec<String>,
    #[serde(default)]
    pub playlist_id: Option<String>,
    #[serde(default)]
    pub new_name: Option<String>,
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub cookies_from: Option<String>,
    #[serde(default)]
    pub reset_client_id: Option<bool>,
}

pub fn db_to_percent(db: f64) -> i32 {
    let clamped = db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
    (((clamped - VOLUME_MIN_DB) / (VOLUME_MAX_DB - VOLUME_MIN_DB)) * 100.0).round() as i32
}

/// Spotify Soloist の音量曲線 (0..100%): `100 * 10^(dB / 60)` (`-20 dB` -> `46`)。
pub fn soloist_volume_percent(db: f64) -> i32 {
    if db <= -60.0 {
        return 0;
    }
    let clamped = db.clamp(-60.0, 6.0);
    (100.0 * 10.0_f64.powf(clamped / 60.0))
        .round()
        .clamp(0.0, 100.0) as i32
}

pub fn is_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn is_spotify_uri(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.starts_with("spotify:track:") || trimmed.starts_with("spotify:episode:")
}

pub fn is_ytdl_url(path: &str) -> bool {
    let Ok(parsed) = url::Url::parse(path.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    matches!(
        host.strip_prefix("www.").unwrap_or(&host),
        "youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtu.be"
            | "youtube-nocookie.com"
            | "soundcloud.com"
            | "m.soundcloud.com"
            | "bandcamp.com"
    ) || host.ends_with(".bandcamp.com")
}

pub fn find_eq_preset(name: &str) -> Option<(&'static str, [f64; 10])> {
    let trimmed = name.trim();
    EQ_PRESETS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(trimmed))
        .map(|(n, bands)| (*n, *bands))
}

pub fn err_response(msg: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "error": msg.into(),
    })
}

pub fn needs_auth_response(msg: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "error": msg.into(),
        "needs_auth": true,
    })
}
