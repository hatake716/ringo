//! ~/.config/cliamp と関連データ/状態ディレクトリの設定・履歴・ローカルプレイリスト管理。

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::{Table, Value as TomlValue};

use crate::protocol::{PlaylistInfo, RepeatMode, SPEED_MAX, SPEED_MIN, Track, VOLUME_MAX_DB, VOLUME_MIN_DB};

const RESERVED_LOCAL_NAMES: [&str; 2] = ["recently played", "favorites"];
const MAX_HISTORY_ENTRIES: usize = 500;

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let config_dir = env::var("CLIAMP_CONFIG_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&home).join(".config").join("cliamp"));
        let data_home = env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&home).join(".local").join("share"));
        let state_home = env::var("XDG_STATE_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&home).join(".local").join("state"));
        Self {
            config_dir,
            data_dir: data_home.join("cliamp-music"),
            state_dir: state_home.join("cliamp-music"),
        }
    }

    pub fn config_toml(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn history_toml(&self) -> PathBuf {
        self.config_dir.join("history.toml")
    }

    pub fn favorites_toml(&self) -> PathBuf {
        self.config_dir.join("favorites.toml")
    }

    pub fn playlists_dir(&self) -> PathBuf {
        self.config_dir.join("playlists")
    }

    pub fn spotify_creds_json(&self) -> PathBuf {
        self.config_dir.join("spotify_credentials.json")
    }

    pub fn spotify_imports_json(&self) -> PathBuf {
        self.state_dir.join("spotify-imports.json")
    }

    pub fn soloist_session_dir(&self) -> PathBuf {
        self.data_dir.join("soloist-session")
    }

    pub fn default_socket_path(&self) -> PathBuf {
        if let Ok(sock) = env::var("CLIAMP_MUSIC_SOCKET") {
            let trimmed = sock.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        self.config_dir.join("cliamp.sock")
    }
}

#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub provider: String,
    pub volume: f64,
    pub speed: f64,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub mono: bool,
    pub eq_preset: String,
    pub eq: [f64; 10],
    pub audio_device: String,
    pub theme: String,
    pub visualizer: String,
    pub spotify_client_id: String,
    pub ytmusic_cookies_from: String,
    raw_table: Table,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            provider: "spotify".to_string(),
            volume: -20.0,
            speed: 1.0,
            shuffle: false,
            repeat: RepeatMode::Off,
            mono: false,
            eq_preset: "Custom".to_string(),
            eq: [0.0; 10],
            audio_device: String::new(),
            theme: "Default - Terminal colors".to_string(),
            visualizer: "Bars".to_string(),
            spotify_client_id: String::new(),
            ytmusic_cookies_from: String::new(),
            raw_table: Table::new(),
        }
    }
}

impl DaemonConfig {
    pub fn load(paths: &AppPaths) -> Self {
        let Ok(raw) = fs::read_to_string(paths.config_toml()) else {
            return Self::default();
        };
        let Ok(TomlValue::Table(tbl)) = toml::from_str::<TomlValue>(&raw) else {
            return Self::default();
        };
        let mut cfg = Self {
            raw_table: tbl.clone(),
            ..Self::default()
        };
        if let Some(s) = tbl.get("provider").and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                cfg.provider = s.trim().to_string();
            }
        }
        if let Some(v) = tbl.get("volume").and_then(as_f64) {
            cfg.volume = v.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
        }
        if let Some(v) = tbl.get("speed").and_then(as_f64) {
            cfg.speed = v.clamp(SPEED_MIN, SPEED_MAX);
        }
        if let Some(b) = tbl.get("shuffle").and_then(|v| v.as_bool()) {
            cfg.shuffle = b;
        }
        if let Some(s) = tbl.get("repeat").and_then(|v| v.as_str()) {
            if let Some(r) = RepeatMode::parse_str(s) {
                cfg.repeat = r;
            }
        }
        if let Some(b) = tbl.get("mono").and_then(|v| v.as_bool()) {
            cfg.mono = b;
        }
        if let Some(s) = tbl.get("eq_preset").and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                cfg.eq_preset = s.trim().to_string();
            }
        }
        if let Some(arr) = tbl.get("eq").and_then(|v| v.as_array()) {
            for (i, item) in arr.iter().take(10).enumerate() {
                if let Some(val) = as_f64(item) {
                    cfg.eq[i] = val.clamp(-12.0, 12.0);
                }
            }
        }
        if let Some(s) = tbl
            .get("audio_device")
            .or_else(|| tbl.get("device"))
            .and_then(|v| v.as_str())
        {
            cfg.audio_device = s.trim().to_string();
        }
        if let Some(s) = tbl.get("theme").and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                cfg.theme = s.trim().to_string();
            }
        }
        if let Some(s) = tbl
            .get("visualizer")
            .or_else(|| tbl.get("vis"))
            .and_then(|v| v.as_str())
        {
            if !s.trim().is_empty() {
                cfg.visualizer = s.trim().to_string();
            }
        }
        if let Some(TomlValue::Table(sp)) = tbl.get("spotify") {
            if let Some(cid) = sp.get("client_id").and_then(|v| v.as_str()) {
                cfg.spotify_client_id = cid.trim().to_string();
            }
        }
        if let Some(TomlValue::Table(yt)) = tbl.get("ytmusic") {
            if let Some(cf) = yt.get("cookies_from").and_then(|v| v.as_str()) {
                cfg.ytmusic_cookies_from = cf.trim().to_string();
            }
        }
        cfg
    }

    pub fn save(&mut self, paths: &AppPaths) -> Result<(), String> {
        let mut tbl = self.raw_table.clone();
        tbl.insert("provider".into(), TomlValue::String(self.provider.clone()));
        tbl.insert("volume".into(), TomlValue::Float(self.volume));
        tbl.insert("speed".into(), TomlValue::Float(self.speed));
        tbl.insert("shuffle".into(), TomlValue::Boolean(self.shuffle));
        tbl.insert(
            "repeat".into(),
            TomlValue::String(self.repeat.as_api_str().to_ascii_lowercase()),
        );
        tbl.insert("mono".into(), TomlValue::Boolean(self.mono));
        tbl.insert("eq_preset".into(), TomlValue::String(self.eq_preset.clone()));
        tbl.insert(
            "eq".into(),
            TomlValue::Array(self.eq.iter().map(|v| TomlValue::Float(*v)).collect()),
        );
        tbl.insert("theme".into(), TomlValue::String(self.theme.clone()));
        if !self.audio_device.is_empty() {
            tbl.insert(
                "audio_device".into(),
                TomlValue::String(self.audio_device.clone()),
            );
        } else {
            tbl.remove("audio_device");
        }
        {
            let mut sp = match tbl.get("spotify").cloned() {
                Some(TomlValue::Table(t)) => t,
                _ => Table::new(),
            };
            let cid = self.spotify_client_id.trim();
            if cid.is_empty() {
                sp.remove("client_id");
            } else {
                sp.insert("client_id".into(), TomlValue::String(cid.to_string()));
            }
            if sp.is_empty() {
                tbl.remove("spotify");
            } else {
                tbl.insert("spotify".into(), TomlValue::Table(sp));
            }
        }
        {
            let mut yt = match tbl.get("ytmusic").cloned() {
                Some(TomlValue::Table(t)) => t,
                _ => Table::new(),
            };
            let cf = self.ytmusic_cookies_from.trim();
            if cf.is_empty() {
                yt.remove("cookies_from");
            } else {
                yt.insert("cookies_from".into(), TomlValue::String(cf.to_string()));
                yt.entry("enabled".to_string())
                    .or_insert(TomlValue::Boolean(true));
            }
            if yt.is_empty() {
                tbl.remove("ytmusic");
            } else {
                tbl.insert("ytmusic".into(), TomlValue::Table(yt));
            }
        }
        self.raw_table = tbl.clone();
        let body = toml::to_string_pretty(&TomlValue::Table(tbl))
            .map_err(|e| format!("config.toml シリアライズ失敗: {e}"))?;
        atomic_write_private(&paths.config_toml(), body.as_bytes())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SpotifyImportsFile {
    #[serde(default)]
    playlists: HashMap<String, SpotifyImportMeta>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SpotifyImportMeta {
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    url: String,
}

#[derive(Clone, Debug, Default)]
pub struct SpotifyImports {
    playlists: HashMap<String, SpotifyImportMeta>,
}

impl SpotifyImports {
    pub fn load(paths: &AppPaths) -> Self {
        let Ok(raw) = fs::read_to_string(paths.spotify_imports_json()) else {
            return Self::default();
        };
        let Ok(parsed) = serde_json::from_str::<SpotifyImportsFile>(&raw) else {
            return Self::default();
        };
        Self {
            playlists: parsed.playlists,
        }
    }

    pub fn restore_track(&self, mut track: Track) -> Track {
        if let Some(id) = track.meta.get("spotify.id").filter(|s| !s.is_empty()) {
            if !track.path.starts_with("spotify:") {
                track.path = format!("spotify:track:{id}");
            }
        } else if let Some(id) = track.path.strip_prefix("spotify:track:") {
            if !id.is_empty() {
                track.meta.insert("spotify.id".to_string(), id.to_string());
            }
        }
        track
    }

    #[allow(dead_code)]
    pub fn playlist_url(&self, name: &str) -> Option<(&str, &str, &str)> {
        self.playlists
            .get(name)
            .map(|m| (m.kind.as_str(), m.id.as_str(), m.url.as_str()))
    }
}

fn as_f64(v: &TomlValue) -> Option<f64> {
    match v {
        TomlValue::Float(f) => Some(*f),
        TomlValue::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

fn flatten_meta_table(prefix: &str, val: &TomlValue, out: &mut BTreeMap<String, String>) {
    match val {
        TomlValue::Table(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_meta_table(&next, v, out);
            }
        }
        TomlValue::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        TomlValue::Integer(i) => {
            out.insert(prefix.to_string(), i.to_string());
        }
        TomlValue::Float(f) => {
            out.insert(prefix.to_string(), f.to_string());
        }
        TomlValue::Boolean(b) => {
            out.insert(prefix.to_string(), b.to_string());
        }
        _ => {}
    }
}

fn unflatten_meta(meta: &BTreeMap<String, String>) -> Table {
    let mut root = Table::new();
    for (key, val) in meta {
        let parts: Vec<&str> = key.split('.').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        insert_nested(&mut root, &parts, val);
    }
    root
}

fn insert_nested(tbl: &mut Table, parts: &[&str], val: &str) {
    if parts.len() == 1 {
        tbl.insert(parts[0].to_string(), TomlValue::String(val.to_string()));
        return;
    }
    let entry = tbl
        .entry(parts[0].to_string())
        .or_insert_with(|| TomlValue::Table(Table::new()));
    if !matches!(entry, TomlValue::Table(_)) {
        *entry = TomlValue::Table(Table::new());
    }
    if let TomlValue::Table(sub) = entry {
        insert_nested(sub, &parts[1..], val);
    }
}

fn track_from_toml(tbl: &Table) -> Option<Track> {
    let path = tbl
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if path.is_empty() {
        return None;
    }
    let mut meta = BTreeMap::new();
    if let Some(pm) = tbl.get("provider_meta") {
        flatten_meta_table("", pm, &mut meta);
    }
    Some(Track {
        path,
        title: tbl
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        artist: tbl
            .get("artist")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        album: tbl
            .get("album")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        genre: tbl
            .get("genre")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        year: tbl.get("year").and_then(|v| v.as_integer()).unwrap_or(0),
        track_number: tbl
            .get("track_number")
            .and_then(|v| v.as_integer())
            .unwrap_or(0),
        duration: tbl
            .get("duration_secs")
            .or_else(|| tbl.get("duration"))
            .and_then(|v| v.as_integer())
            .unwrap_or(0),
        stream: tbl.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
        live: tbl.get("realtime").and_then(|v| v.as_bool()).unwrap_or(false),
        feed: tbl.get("feed").and_then(|v| v.as_bool()).unwrap_or(false),
        unplayable: tbl
            .get("unplayable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        bookmark: tbl
            .get("bookmark")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        meta,
        queued: 0,
        played_at: tbl
            .get("played_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        path_raw: String::new(),
    })
}

fn track_to_toml(track: &Track, include_played_at: bool) -> Table {
    let mut tbl = Table::new();
    if include_played_at && !track.played_at.is_empty() {
        tbl.insert(
            "played_at".into(),
            TomlValue::String(track.played_at.clone()),
        );
    }
    tbl.insert("path".into(), TomlValue::String(track.path.clone()));
    if !track.title.is_empty() {
        tbl.insert("title".into(), TomlValue::String(track.title.clone()));
    }
    if !track.artist.is_empty() {
        tbl.insert("artist".into(), TomlValue::String(track.artist.clone()));
    }
    if !track.album.is_empty() {
        tbl.insert("album".into(), TomlValue::String(track.album.clone()));
    }
    if !track.genre.is_empty() {
        tbl.insert("genre".into(), TomlValue::String(track.genre.clone()));
    }
    if track.year != 0 {
        tbl.insert("year".into(), TomlValue::Integer(track.year));
    }
    if track.track_number != 0 {
        tbl.insert(
            "track_number".into(),
            TomlValue::Integer(track.track_number),
        );
    }
    if track.duration > 0 {
        tbl.insert("duration_secs".into(), TomlValue::Integer(track.duration));
    }
    if track.stream {
        tbl.insert("stream".into(), TomlValue::Boolean(true));
    }
    if track.live {
        tbl.insert("realtime".into(), TomlValue::Boolean(true));
    }
    if track.feed {
        tbl.insert("feed".into(), TomlValue::Boolean(true));
    }
    if !track.meta.is_empty() {
        tbl.insert(
            "provider_meta".into(),
            TomlValue::Table(unflatten_meta(&track.meta)),
        );
    }
    tbl
}

fn parse_track_array(path: &Path, key: &str, imports: &SpotifyImports) -> Vec<Track> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(TomlValue::Table(root)) = toml::from_str::<TomlValue>(&raw) else {
        return Vec::new();
    };
    let Some(TomlValue::Array(arr)) = root.get(key) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| match v {
            TomlValue::Table(t) => track_from_toml(t).map(|tr| imports.restore_track(tr)),
            _ => None,
        })
        .collect()
}

fn write_track_array(
    path: &Path,
    key: &str,
    tracks: &[Track],
    include_played_at: bool,
) -> Result<(), String> {
    let mut root = Table::new();
    let arr = tracks
        .iter()
        .map(|t| TomlValue::Table(track_to_toml(t, include_played_at)))
        .collect();
    root.insert(key.to_string(), TomlValue::Array(arr));
    let serialized =
        toml::to_string_pretty(&TomlValue::Table(root)).map_err(|e| format!("TOML 変換失敗: {e}"))?;
    atomic_write_private(path, serialized.as_bytes())
}

pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("ディレクトリ作成失敗: {e}"))?;
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("一時ファイル書き込み失敗: {e}"))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("ファイル置換失敗: {e}")
    })
}

pub fn validate_playlist_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("プレイリスト名が空です".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err("プレイリスト名に不正なパス文字が含まれています".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("プレイリスト名に制御文字は使えません".to_string());
    }
    if RESERVED_LOCAL_NAMES.contains(&trimmed.to_ascii_lowercase().as_str()) {
        return Err(format!("'{trimmed}' は予約されたプレイリスト名です"));
    }
    Ok(trimmed.to_string())
}

pub fn load_history(paths: &AppPaths, imports: &SpotifyImports) -> Vec<Track> {
    parse_track_array(&paths.history_toml(), "entry", imports)
}

pub fn append_history(paths: &AppPaths, imports: &SpotifyImports, track: &Track) -> Result<(), String> {
    let mut entries = load_history(paths, imports);
    let mut item = track.clone();
    item.played_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    entries.insert(0, item);
    entries.truncate(MAX_HISTORY_ENTRIES);
    write_track_array(&paths.history_toml(), "entry", &entries, true)
}

pub fn load_favorites(paths: &AppPaths, imports: &SpotifyImports) -> Vec<Track> {
    parse_track_array(&paths.favorites_toml(), "entry", imports)
}

pub fn list_local_playlists(paths: &AppPaths, imports: &SpotifyImports) -> Vec<PlaylistInfo> {
    let mut out = Vec::new();

    let hist = load_history(paths, imports);
    let hist_dur: i64 = hist.iter().map(|t| t.duration.max(0)).sum();
    out.push(PlaylistInfo {
        id: "Recently Played".to_string(),
        name: "Recently Played".to_string(),
        section: String::new(),
        track_count: hist.len() as i64,
        duration: hist_dur,
        ..Default::default()
    });

    out.push(PlaylistInfo {
        id: "Favorites".to_string(),
        name: "Favorites".to_string(),
        section: "Favorites".to_string(),
        track_count: 0,
        duration: 0,
        ..Default::default()
    });

    let mut files: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(paths.playlists_dir()) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("toml") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    files.push(stem.to_string());
                }
            }
        }
    }
    files.sort_by_key(|s| s.to_ascii_lowercase());
    for stem in files {
        let p = paths.playlists_dir().join(format!("{stem}.toml"));
        let tracks = parse_track_array(&p, "track", imports);
        let dur: i64 = tracks.iter().map(|t| t.duration.max(0)).sum();
        out.push(PlaylistInfo {
            id: stem.clone(),
            name: stem,
            section: String::new(),
            track_count: tracks.len() as i64,
            duration: dur,
            ..Default::default()
        });
    }
    out
}

pub fn load_local_playlist_tracks(
    paths: &AppPaths,
    imports: &SpotifyImports,
    id: &str,
) -> Result<Vec<Track>, String> {
    if id == "Recently Played" {
        return Ok(load_history(paths, imports));
    }
    if id == "Favorites" {
        return Ok(load_favorites(paths, imports));
    }
    let clean = validate_playlist_name(id)?;
    let p = paths.playlists_dir().join(format!("{clean}.toml"));
    if !p.is_file() {
        return Err(format!("プレイリスト '{clean}' が見つかりません"));
    }
    Ok(parse_track_array(&p, "track", imports))
}

pub fn add_tracks_to_local_playlist(
    paths: &AppPaths,
    imports: &SpotifyImports,
    name: &str,
    incoming: &[Track],
) -> Result<(usize, usize), String> {
    let clean = validate_playlist_name(name)?;
    let file = paths.playlists_dir().join(format!("{clean}.toml"));
    let mut existing = if file.is_file() {
        parse_track_array(&file, "track", imports)
    } else {
        Vec::new()
    };
    let mut added = 0usize;
    let mut skipped = 0usize;
    for tr in incoming {
        if tr.path.trim().is_empty() {
            skipped += 1;
            continue;
        }
        if existing.iter().any(|e| e.path == tr.path) {
            skipped += 1;
            continue;
        }
        existing.push(tr.clone());
        added += 1;
    }
    write_track_array(&file, "track", &existing, false)?;
    Ok((added, skipped))
}

pub fn delete_local_playlist(paths: &AppPaths, name: &str) -> Result<(), String> {
    let clean = validate_playlist_name(name)?;
    let file = paths.playlists_dir().join(format!("{clean}.toml"));
    if !file.is_file() {
        return Err(format!("プレイリスト '{clean}' が見つかりません"));
    }
    fs::remove_file(&file).map_err(|e| format!("プレイリスト削除に失敗: {e}"))
}

pub fn remove_track_from_local_playlist(
    paths: &AppPaths,
    imports: &SpotifyImports,
    name: &str,
    index: usize,
    expected_path: Option<&str>,
) -> Result<(), String> {
    let clean = validate_playlist_name(name)?;
    let file = paths.playlists_dir().join(format!("{clean}.toml"));
    if !file.is_file() {
        return Err(format!("プレイリスト '{clean}' が見つかりません"));
    }
    let mut tracks = parse_track_array(&file, "track", imports);
    if index >= tracks.len() {
        return Err("index out of range".to_string());
    }
    if let Some(want) = expected_path {
        if !want.is_empty() && tracks[index].path != want {
            return Err("stale".to_string());
        }
    }
    tracks.remove(index);
    if tracks.is_empty() {
        fs::remove_file(&file).map_err(|e| format!("空プレイリスト削除失敗: {e}"))
    } else {
        write_track_array(&file, "track", &tracks, false)
    }
}

pub fn search_local_library(
    paths: &AppPaths,
    imports: &SpotifyImports,
    query: &str,
    limit: usize,
) -> Vec<Track> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();

    for pl in list_local_playlists(paths, imports) {
        if pl.id == "Recently Played" || pl.id == "Favorites" {
            continue;
        }
        if let Ok(tracks) = load_local_playlist_tracks(paths, imports, &pl.id) {
            for t in tracks {
                let hay = format!("{} {} {} {}", t.title, t.artist, t.album, t.path).to_ascii_lowercase();
                if hay.contains(&needle) && seen.insert(t.path.clone()) {
                    out.push(t);
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
    }
    for t in load_history(paths, imports) {
        let hay = format!("{} {} {} {}", t.title, t.artist, t.album, t.path).to_ascii_lowercase();
        if hay.contains(&needle) && seen.insert(t.path.clone()) {
            out.push(t);
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EnrichedFileMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: i64,
}

pub fn probe_local_audio_tags(path: &str) -> Option<EnrichedFileMeta> {
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::Accessor;
    let tagged = lofty::read_from_path(p).ok()?;
    let dur = tagged.properties().duration().as_secs() as i64;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    let (title, artist, album) = if let Some(t) = tag {
        (
            t.title().map(|s| s.to_string()).unwrap_or_default(),
            t.artist().map(|s| s.to_string()).unwrap_or_default(),
            t.album().map(|s| s.to_string()).unwrap_or_default(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    Some(EnrichedFileMeta {
        title,
        artist,
        album,
        duration: dur,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_playlist_toml_and_nested_spotify_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir: tmp.path().join("data"),
            state_dir: tmp.path().join("state"),
        };
        let imports = SpotifyImports::default();

        let mut meta = BTreeMap::new();
        meta.insert("spotify.id".into(), "6ys0JJGcNwFPI4oALyGBFq".into());
        let tracks = vec![Track {
            path: "spotify:track:6ys0JJGcNwFPI4oALyGBFq".into(),
            title: "紅蓮華".into(),
            artist: "LiSA".into(),
            duration: 238,
            meta,
            ..Default::default()
        }];

        let (added, skipped) =
            add_tracks_to_local_playlist(&paths, &imports, "Anime", &tracks).unwrap();
        assert_eq!((added, skipped), (1, 0));

        let raw = fs::read_to_string(paths.playlists_dir().join("Anime.toml")).unwrap();
        assert!(raw.contains("[track.provider_meta.spotify]") || raw.contains("provider_meta"));

        let loaded = load_local_playlist_tracks(&paths, &imports, "Anime").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].meta.get("spotify.id").map(String::as_str),
            Some("6ys0JJGcNwFPI4oALyGBFq")
        );

        let pls = list_local_playlists(&paths, &imports);
        assert_eq!(pls[0].name, "Recently Played");
        assert_eq!(pls[1].name, "Favorites");
        assert_eq!(pls[1].section, "Favorites");
        assert_eq!(pls[2].name, "Anime");

        assert!(validate_playlist_name("Recently Played").is_err());
        assert!(validate_playlist_name("../bad").is_err());

        remove_track_from_local_playlist(
            &paths,
            &imports,
            "Anime",
            0,
            Some("spotify:track:999"),
        )
        .unwrap_err();
        remove_track_from_local_playlist(
            &paths,
            &imports,
            "Anime",
            0,
            Some("spotify:track:6ys0JJGcNwFPI4oALyGBFq"),
        )
        .unwrap();
        assert!(!paths.playlists_dir().join("Anime.toml").exists());
    }

    #[test]
    fn daemon_config_save_preserves_subtables_and_updates_integrations() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir: tmp.path().join("data"),
            state_dir: tmp.path().join("state"),
        };
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(
            paths.config_toml(),
            r#"
provider = "spotify"

[spotify]
bitrate = 320
client_id = "old_client"

[ytmusic]
enabled = true
cookies_from = "chrome:/tmp/prof"
"#,
        )
        .unwrap();

        let mut cfg = DaemonConfig::load(&paths);
        assert_eq!(cfg.spotify_client_id, "old_client");
        assert_eq!(cfg.ytmusic_cookies_from, "chrome:/tmp/prof");

        cfg.spotify_client_id = "new_client_123".to_string();
        cfg.ytmusic_cookies_from = "chromium".to_string();
        cfg.save(&paths).unwrap();

        let saved_raw = fs::read_to_string(paths.config_toml()).unwrap();
        assert!(saved_raw.contains("bitrate = 320"));
        assert!(saved_raw.contains("enabled = true"));
        let reloaded = DaemonConfig::load(&paths);
        assert_eq!(reloaded.spotify_client_id, "new_client_123");
        assert_eq!(reloaded.ytmusic_cookies_from, "chromium");

        let mut cleared = reloaded;
        cleared.spotify_client_id.clear();
        cleared.ytmusic_cookies_from.clear();
        cleared.save(&paths).unwrap();

        let saved_raw2 = fs::read_to_string(paths.config_toml()).unwrap();
        assert!(saved_raw2.contains("bitrate = 320"));
        assert!(saved_raw2.contains("enabled = true"));
        let reloaded2 = DaemonConfig::load(&paths);
        assert!(reloaded2.spotify_client_id.is_empty());
        assert!(reloaded2.ytmusic_cookies_from.is_empty());
    }
}
