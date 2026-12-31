//! プロバイダー一覧・YouTube (yt-dlp)・ラジオ (RadioBrowser)・ポッドキャスト・歌詞 (LRCLIB)。

use std::process::Command;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::config::{list_local_playlists, load_local_playlist_tracks, search_local_library, AppPaths, SpotifyImports};
use crate::protocol::{LyricLine, PlaylistHit, PlaylistInfo, ProviderEntry, Track};
use crate::spotify::{SpotifyClient, SpotifyError};

const CLIAMP_RADIO_STATIONS: &[(&str, &str, &str)] = &[
    (
        "lofi",
        "Lofi",
        "https://play.ilovemusic.de/iloveradio17.mp3",
    ),
    (
        "meditative",
        "Meditative",
        "https://stream.radioparadise.com/mellow-128",
    ),
    (
        "synthwave",
        "Synthwave",
        "https://radio.plaza.one/mp3",
    ),
    (
        "edm",
        "EDM",
        "https://play.ilovemusic.de/iloveradio2.mp3",
    ),
    (
        "jazz",
        "Jazz",
        "https://stream.radioparadise.com/eclectic-128",
    ),
    (
        "classical",
        "Classical",
        "https://stream.radioparadise.com/world-etc-128",
    ),
];

pub fn list_providers(soloist_enabled: bool, soloist_ready: bool) -> Vec<ProviderEntry> {
    vec![
        ProviderEntry {
            key: "cliamp".into(),
            name: "cliamp radio".into(),
            search: false,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "radio".into(),
            name: "Radio".into(),
            search: false,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "local".into(),
            name: "Local".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "podcast".into(),
            name: "Podcasts".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "spotify".into(),
            name: "Spotify".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: if !soloist_enabled {
                None
            } else if soloist_ready {
                Some("soloist".into())
            } else {
                Some("soloist-setup".into())
            },
        },
        ProviderEntry {
            key: "yt".into(),
            name: "YouTube (All)".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "youtube".into(),
            name: "YouTube".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
        ProviderEntry {
            key: "ytmusic".into(),
            name: "YouTube Music".into(),
            search: true,
            playlists: true,
            is_virtual: false,
            playback: None,
        },
    ]
}

pub enum CatalogError {
    NeedsAuth(String),
    Message(String),
}

impl From<SpotifyError> for CatalogError {
    fn from(value: SpotifyError) -> Self {
        match value {
            SpotifyError::NeedsAuth(m) => CatalogError::NeedsAuth(m),
            SpotifyError::Message(m) => CatalogError::Message(m),
        }
    }
}

pub fn fetch_playlists(
    provider: &str,
    paths: &AppPaths,
    imports: &SpotifyImports,
    spotify: &SpotifyClient,
) -> Result<Vec<PlaylistInfo>, CatalogError> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(list_local_playlists(paths, imports)),
        "cliamp" => Ok(CLIAMP_RADIO_STATIONS
            .iter()
            .map(|(id, name, _)| PlaylistInfo {
                id: (*id).into(),
                name: (*name).into(),
                section: String::new(),
                track_count: 1,
                duration: 0,
                ..Default::default()
            })
            .collect()),
        "radio" => Ok(vec![PlaylistInfo {
            id: "l:0".into(),
            name: "cliamp radio".into(),
            section: String::new(),
            track_count: 0,
            duration: 0,
            ..Default::default()
        }]),
        "spotify" => spotify.playlists().map_err(CatalogError::from),
        _ => Ok(Vec::new()),
    }
}

pub fn fetch_tracks(
    provider: &str,
    id: &str,
    paths: &AppPaths,
    imports: &SpotifyImports,
    spotify: &SpotifyClient,
    cookies_from: &str,
) -> Result<Vec<Track>, CatalogError> {
    let key = provider.trim().to_ascii_lowercase();
    if key == "url" {
        return ytdlp_tracks_from_url(id, cookies_from, 100).map_err(CatalogError::Message);
    }
    if id.starts_with("http://") || id.starts_with("https://") {
        return ytdlp_tracks_from_url(id, cookies_from, 100).map_err(CatalogError::Message);
    }
    match key.as_str() {
        "local" => load_local_playlist_tracks(paths, imports, id).map_err(CatalogError::Message),
        "cliamp" => {
            if let Some((_, name, url)) = CLIAMP_RADIO_STATIONS.iter().find(|(k, _, _)| *k == id) {
                Ok(vec![Track {
                    path: (*url).into(),
                    title: (*name).into(),
                    artist: "cliamp radio".into(),
                    stream: true,
                    live: true,
                    ..Default::default()
                }])
            } else {
                Err(CatalogError::Message(format!("未知のステーション: {id}")))
            }
        }
        "radio" => fetch_radiobrowser_top().map_err(CatalogError::Message),
        "spotify" => spotify.tracks(id).map_err(CatalogError::from),
        "yt" | "youtube" | "ytmusic" => {
            ytdlp_tracks_from_url(id, cookies_from, 100).map_err(CatalogError::Message)
        }
        _ => Err(CatalogError::Message(format!(
            "未知のプロバイダー: {provider}"
        ))),
    }
}

pub fn search_catalog(
    provider: &str,
    query: &str,
    limit: usize,
    paths: &AppPaths,
    imports: &SpotifyImports,
    spotify: &SpotifyClient,
    cookies_from: &str,
) -> Result<Vec<Track>, CatalogError> {
    let lim = limit.clamp(1, 50);
    match provider.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(search_local_library(paths, imports, query, lim)),
        "spotify" => spotify
            .search_tracks(query, lim)
            .map_err(CatalogError::from),
        "yt" | "youtube" | "ytmusic" => {
            let prefix = if provider.eq_ignore_ascii_case("ytmusic") {
                format!("ytsearch{lim}:{query}")
            } else {
                format!("ytsearch{lim}:{query}")
            };
            ytdlp_tracks_from_url(&prefix, cookies_from, lim).map_err(CatalogError::Message)
        }
        "radio" => search_radiobrowser(query, lim).map_err(CatalogError::Message),
        "podcast" => search_podcasts(query, lim).map_err(CatalogError::Message),
        other => Err(CatalogError::Message(format!(
            "検索非対応プロバイダー: {other}"
        ))),
    }
}

pub fn search_playlists_catalog(
    provider: &str,
    query: &str,
    limit: usize,
    spotify: &SpotifyClient,
    cookies_from: &str,
) -> Result<Vec<PlaylistHit>, CatalogError> {
    let lim = limit.clamp(1, 30);
    match provider.trim().to_ascii_lowercase().as_str() {
        "spotify" => spotify
            .search_playlists(query, lim)
            .map_err(CatalogError::from),
        "yt" | "youtube" | "ytmusic" => {
            search_youtube_playlists(query, lim, cookies_from).map_err(CatalogError::Message)
        }
        other => Err(CatalogError::Message(format!(
            "プレイリスト検索非対応: {other}"
        ))),
    }
}

fn ytdlp_tracks_from_url(
    target: &str,
    cookies_from: &str,
    limit: usize,
) -> Result<Vec<Track>, String> {
    let mut cmd = Command::new("yt-dlp");
    cmd.args(["--flat-playlist", "-J", "--no-warnings", "--ignore-errors"]);
    if !cookies_from.trim().is_empty() {
        cmd.args(["--cookies-from-browser", cookies_from.trim()]);
    }
    cmd.arg(target);
    let out = cmd
        .output()
        .map_err(|e| format!("yt-dlp 実行失敗: {e}"))?;
    if !out.status.success() && out.stdout.is_empty() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("yt-dlp JSON 解析失敗: {e}"))?;

    let mut tracks = Vec::new();
    if let Some(entries) = val["entries"].as_array() {
        for e in entries.iter().take(limit) {
            if let Some(tr) = ytdlp_entry_to_track(e) {
                tracks.push(tr);
            }
        }
    } else if let Some(tr) = ytdlp_entry_to_track(&val) {
        tracks.push(tr);
    }
    Ok(tracks)
}

fn ytdlp_entry_to_track(v: &Value) -> Option<Track> {
    let id = v["id"].as_str().unwrap_or("");
    let raw_url = v["webpage_url"]
        .as_str()
        .or_else(|| v["url"].as_str())
        .unwrap_or("");
    let path = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url.to_string()
    } else if !id.is_empty() {
        format!("https://www.youtube.com/watch?v={id}")
    } else {
        return None;
    };
    let title = v["title"].as_str().unwrap_or("").to_string();
    let artist = v["artist"]
        .as_str()
        .or_else(|| v["uploader"].as_str())
        .or_else(|| v["channel"].as_str())
        .unwrap_or("")
        .to_string();
    let duration = v["duration"]
        .as_f64()
        .map(|d| d.round() as i64)
        .unwrap_or(0);
    let mut meta = std::collections::BTreeMap::new();
    if let Some(thumb) = v["thumbnail"]
        .as_str()
        .or_else(|| v["thumbnails"].as_array()?.first()?["url"].as_str())
    {
        if !thumb.is_empty() {
            meta.insert("art".to_string(), thumb.to_string());
        }
    }
    Some(Track {
        path,
        title,
        artist,
        duration,
        meta,
        ..Default::default()
    })
}

fn search_youtube_playlists(
    query: &str,
    limit: usize,
    cookies_from: &str,
) -> Result<Vec<PlaylistHit>, String> {
    let encoded = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
    let search_url = format!("https://www.youtube.com/results?search_query={encoded}&sp=EgIQAw%3D%3D");
    let mut cmd = Command::new("yt-dlp");
    cmd.args(["--flat-playlist", "-J", "--no-warnings", "--playlist-end", &limit.to_string()]);
    if !cookies_from.trim().is_empty() {
        cmd.args(["--cookies-from-browser", cookies_from.trim()]);
    }
    cmd.arg(&search_url);
    let out = cmd
        .output()
        .map_err(|e| format!("yt-dlp 実行失敗: {e}"))?;
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("yt-dlp JSON 解析失敗: {e}"))?;
    let entries = val["entries"].as_array().cloned().unwrap_or_default();
    let mut out_hits = Vec::new();
    for e in entries {
        let id_url = e["url"]
            .as_str()
            .or_else(|| e["webpage_url"].as_str())
            .unwrap_or("")
            .to_string();
        if id_url.is_empty() {
            continue;
        }
        out_hits.push(PlaylistHit {
            provider: "url".into(),
            id: id_url,
            name: e["title"].as_str().unwrap_or("").to_string(),
            owner: e["uploader"]
                .as_str()
                .or_else(|| e["channel"].as_str())
                .unwrap_or("")
                .to_string(),
            track_count: e["playlist_count"].as_i64().unwrap_or(0),
            image: e["thumbnails"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|t| t["url"].as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out_hits)
}

pub fn test_ytmusic_cookies(cookies_from: &str) -> Result<String, String> {
    let trimmed = cookies_from.trim();
    let mut cmd = Command::new("yt-dlp");
    cmd.args([
        "--flat-playlist",
        "--playlist-end",
        "1",
        "-J",
        "--no-warnings",
        "--ignore-errors",
    ]);
    if !trimmed.is_empty() {
        cmd.args(["--cookies-from-browser", trimmed]);
    }
    cmd.arg("ytsearch1:music");
    let out = cmd
        .output()
        .map_err(|e| format!("yt-dlp を起動できませんでした: {e}"))?;

    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() && out.stdout.is_empty() {
        return Err(format_ytdlp_cookie_error(&stderr, !trimmed.is_empty()));
    }

    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| format_ytdlp_cookie_error(&stderr, !trimmed.is_empty()))?;
    let has_entry = val["entries"]
        .as_array()
        .map(|a| !a.is_empty())
        .unwrap_or(false)
        || val["id"].as_str().is_some_and(|s| !s.is_empty());

    if !has_entry {
        return Err(format_ytdlp_cookie_error(&stderr, !trimmed.is_empty()));
    }

    if trimmed.is_empty() {
        Ok("標準モード（ログイン不要）での YouTube Music 取得に成功しました".to_string())
    } else {
        Ok("ブラウザ Cookie を使った YouTube Music 取得に成功しました".to_string())
    }
}

fn format_ytdlp_cookie_error(stderr: &str, with_cookies: bool) -> String {
    let low = stderr.to_ascii_lowercase();
    if with_cookies {
        if low.contains("could not find") && low.contains("cookies") {
            return "指定したブラウザの Cookie データベースが見つかりませんでした。別のブラウザを選ぶか「使わない」を選択してください".to_string();
        }
        if low.contains("failed to decrypt") || low.contains("keyring") || low.contains("secretstorage") {
            return "ブラウザ Cookie の復号に失敗しました。ブラウザを一度起動した状態でお試しください".to_string();
        }
        if low.contains("database is locked") || low.contains("locked") {
            return "ブラウザが Cookie ファイルをロックしています。ブラウザを閉じてから再試行するか、別のブラウザをお試しください".to_string();
        }
    }
    if stderr.is_empty() {
        "YouTube Music への接続確認に失敗しました".to_string()
    } else {
        let first_line = stderr.lines().next().unwrap_or(stderr).trim();
        format!("YouTube Music の接続確認に失敗しました: {first_line}")
    }
}

#[derive(Deserialize)]
struct RadioStation {
    name: Option<String>,
    url_resolved: Option<String>,
    url: Option<String>,
    country: Option<String>,
    tags: Option<String>,
}

fn fetch_radiobrowser_top() -> Result<Vec<Track>, String> {
    let stations: Vec<RadioStation> = ureq::get("https://de1.api.radio-browser.info/json/stations/topvote/50")
        .set("User-Agent", "cliamp/2.4.0")
        .call()
        .map_err(|e| format!("RadioBrowser 取得失敗: {e}"))?
        .into_json()
        .map_err(|e| format!("RadioBrowser JSON 失敗: {e}"))?;
    Ok(stations_to_tracks(stations))
}

fn search_radiobrowser(query: &str, limit: usize) -> Result<Vec<Track>, String> {
    let q = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
    let url = format!("https://de1.api.radio-browser.info/json/stations/search?name={q}&limit={limit}");
    let stations: Vec<RadioStation> = ureq::get(&url)
        .set("User-Agent", "cliamp/2.4.0")
        .call()
        .map_err(|e| format!("RadioBrowser 検索失敗: {e}"))?
        .into_json()
        .map_err(|e| format!("RadioBrowser JSON 失敗: {e}"))?;
    Ok(stations_to_tracks(stations))
}

fn stations_to_tracks(stations: Vec<RadioStation>) -> Vec<Track> {
    stations
        .into_iter()
        .filter_map(|s| {
            let path = s
                .url_resolved
                .or(s.url)
                .unwrap_or_default()
                .trim()
                .to_string();
            if path.is_empty() {
                return None;
            }
            Some(Track {
                path,
                title: s.name.unwrap_or_default().trim().to_string(),
                artist: s.country.unwrap_or_default().trim().to_string(),
                genre: s.tags.unwrap_or_default().trim().to_string(),
                stream: true,
                live: true,
                ..Default::default()
            })
        })
        .collect()
}

fn search_podcasts(query: &str, limit: usize) -> Result<Vec<Track>, String> {
    let q = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
    let url = format!("https://itunes.apple.com/search?media=podcast&entity=podcast&term={q}&limit={limit}");
    let val: Value = ureq::get(&url)
        .call()
        .map_err(|e| format!("Podcast 検索失敗: {e}"))?
        .into_json()
        .map_err(|e| format!("Podcast JSON 異常: {e}"))?;
    let mut out = Vec::new();
    for item in val["results"].as_array().cloned().unwrap_or_default() {
        let Some(feed_url) = item["feedUrl"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(Track {
            path: feed_url.to_string(),
            title: item["collectionName"].as_str().unwrap_or("").to_string(),
            artist: item["artistName"].as_str().unwrap_or("").to_string(),
            feed: true,
            ..Default::default()
        });
    }
    Ok(out)
}

pub fn fetch_lyrics(artist: &str, title: &str) -> Result<(Vec<LyricLine>, bool), String> {
    let a = utf8_percent_encode(artist.trim(), NON_ALPHANUMERIC).to_string();
    let t = utf8_percent_encode(title.trim(), NON_ALPHANUMERIC).to_string();
    let url = format!("https://lrclib.net/api/get?artist_name={a}&track_name={t}");
    let val: Value = match ureq::get(&url).set("User-Agent", "cliamp/2.4.0").call() {
        Ok(r) => r.into_json().map_err(|e| format!("LRCLIB JSON 異常: {e}"))?,
        Err(_) => {
            let s_url = format!("https://lrclib.net/api/search?artist_name={a}&track_name={t}");
            let arr: Vec<Value> = ureq::get(&s_url)
                .set("User-Agent", "cliamp/2.4.0")
                .call()
                .map_err(|e| format!("LRCLIB 検索失敗: {e}"))?
                .into_json()
                .map_err(|e| format!("LRCLIB JSON 異常: {e}"))?;
            arr.into_iter()
                .next()
                .ok_or_else(|| "歌詞が見つかりませんでした".to_string())?
        }
    };
    if let Some(synced) = val["syncedLyrics"].as_str().filter(|s| !s.trim().is_empty()) {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Ok((lines, true));
        }
    }
    if let Some(plain) = val["plainLyrics"].as_str().filter(|s| !s.trim().is_empty()) {
        let lines = plain
            .lines()
            .map(|l| LyricLine {
                sec: 0.0,
                text: l.to_string(),
            })
            .collect();
        return Ok((lines, false));
    }
    Err("歌詞が見つかりませんでした".to_string())
}

pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let re = Regex::new(r"\[(\d+):(\d+(?:\.\d+)?)\]").unwrap();
    let mut out = Vec::new();
    for line in raw.lines() {
        let mut last_end = 0usize;
        let mut stamps = Vec::new();
        for cap in re.captures_iter(line) {
            let m = cap.get(0).unwrap();
            last_end = m.end();
            let mins: f64 = cap[1].parse().unwrap_or(0.0);
            let secs: f64 = cap[2].parse().unwrap_or(0.0);
            stamps.push(mins * 60.0 + secs);
        }
        if stamps.is_empty() {
            continue;
        }
        let text = line[last_end..].trim().to_string();
        for sec in stamps {
            out.push(LyricLine {
                sec,
                text: text.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.sec.partial_cmp(&b.sec).unwrap_or(std::cmp::Ordering::Equal));
    out
}
