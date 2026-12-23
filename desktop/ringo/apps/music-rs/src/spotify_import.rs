//! Spotify の公開プレイリスト・アルバムを取り込む (純粋な部品)。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};
use url::Url;

use crate::common::{log, monotonic_secs, xdg_state_home, VERSION};
use crate::protocol::{fit_playlist_name, Track, PLAYBACK_YOUTUBE, RECENTLY_PLAYED};

pub const EMBED_TRACK_CAP: usize = 100;
pub const FETCH_TIMEOUT: f64 = 15.0;
pub const FETCH_DEADLINE: f64 = 30.0;
pub const MAX_PAGE_BYTES: usize = 4 << 20;
pub const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

pub fn page_user_agent() -> String {
    format!("cliamp-music/{VERSION}")
}

pub const META_ID: &str = "spotify.id";
pub const META_BRIDGE: &str = "spotify.bridge";
pub const BRIDGE_PREFIX: &str = "ytsearch1:";
pub const ARTIST_SEPARATOR: &str = ",\u{00a0}";

pub const LIKED_SONGS_REASON: &str =
    "「お気に入りの曲」は Spotify の外からは読めません。公開のプレイリストに入れてから取り込んでください";
pub const TRUNCATED_NOTE: &str =
    "Spotify の公開ページは 100 曲までです。最初の 100 曲を取り込みました";

pub const INDEX_VERSION: i64 = 1;
pub const MAX_TRACKS: usize = 10000;
pub const MAX_PLAYLISTS: usize = 500;
pub const PRUNE_GRACE: f64 = 120.0;
pub const BACKUP_DIR: &str = "playlist-backups";
pub const MAX_BACKUPS: usize = 20;

#[derive(Clone, Debug)]
pub struct SpotifyImportError {
    pub message: String,
    pub kind: String,
    pub detail: String,
}

impl SpotifyImportError {
    pub fn new(message: impl Into<String>, kind: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: kind.into(),
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for SpotifyImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpotifyRef {
    pub kind: String,
    pub id: String,
}

impl SpotifyRef {
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
        }
    }

    pub fn url(&self) -> String {
        format!("https://open.spotify.com/{}/{}", self.kind, self.id)
    }

    pub fn embed_url(&self) -> String {
        format!("https://open.spotify.com/embed/{}/{}", self.kind, self.id)
    }

    pub fn uri(&self) -> String {
        format!("spotify:{}:{}", self.kind, self.id)
    }

    pub fn kind_label(&self) -> &str {
        kind_label(&self.kind)
    }
}

pub fn kind_label(kind: &str) -> &str {
    match kind {
        "playlist" => "プレイリスト",
        "album" => "アルバム",
        _ => kind,
    }
}

pub fn is_spotify_id(text: &str) -> bool {
    text.len() == 22 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn trim_trailing_punct(s: &str) -> &str {
    s.trim_end_matches(|c: char| ".,、。，．)）」』>］]!！?？\"'”’".contains(c))
}

fn pick_token(text: &str) -> String {
    static RE_TOKEN: OnceLock<Regex> = OnceLock::new();
    let re = RE_TOKEN.get_or_init(|| {
        Regex::new(r"(?i)(?:https?://|open\.spotify\.com/|spotify:)\S+").unwrap()
    });
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(first) = trimmed.split_whitespace().next() {
        let low = first.to_ascii_lowercase();
        if low.starts_with("http://")
            || low.starts_with("https://")
            || low.starts_with("spotify:")
            || low.starts_with("open.spotify.com")
            || low.starts_with("play.spotify.com")
        {
            return trim_trailing_punct(first).to_string();
        }
    }
    for m in re.find_iter(trimmed) {
        let tok = trim_trailing_punct(m.as_str());
        if tok.to_ascii_lowercase().contains("spotify") {
            return tok.to_string();
        }
    }
    trimmed.to_string()
}

fn make_ref(kind: &str, rest: &[String]) -> Result<SpotifyRef, SpotifyImportError> {
    let kind = kind.to_ascii_lowercase();
    if kind == "playlist" || kind == "album" {
        let sid = rest.first().map(String::as_str).unwrap_or("");
        if sid.is_empty() {
            return Err(SpotifyImportError::new("リンクに ID がありません", "url", ""));
        }
        if !is_spotify_id(sid) {
            return Err(SpotifyImportError::new(
                "リンクの ID が Spotify の形 (英数字 22 文字) ではありません",
                "url",
                "",
            ));
        }
        return Ok(SpotifyRef::new(kind, sid));
    }
    if kind == "collection" {
        return Err(SpotifyImportError::new(LIKED_SONGS_REASON, "url", ""));
    }
    let reason = match kind.as_str() {
        "track" => "曲のリンクです。プレイリストかアルバムのリンクを貼ってください",
        "artist" => "アーティストのリンクです。プレイリストかアルバムのリンクを貼ってください",
        "show" | "episode" => {
            "ポッドキャストのリンクです。プレイリストかアルバムのリンクを貼ってください"
        }
        _ => "プレイリストかアルバムのリンクではありません",
    };
    Err(SpotifyImportError::new(reason, "url", ""))
}

pub fn parse_spotify_url(text: &str) -> Result<SpotifyRef, SpotifyImportError> {
    let mut token = pick_token(text);
    if token.is_empty() {
        return Err(SpotifyImportError::new("リンクを貼り付けてください", "url", ""));
    }
    if token.to_ascii_lowercase().starts_with("spotify:") {
        let mut parts: Vec<String> = token
            .split(':')
            .skip(1)
            .map(|p| percent_decode_str(p).decode_utf8_lossy().into_owned())
            .collect();
        if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("user") {
            if parts[2].eq_ignore_ascii_case("collection") {
                return Err(SpotifyImportError::new(LIKED_SONGS_REASON, "url", ""));
            }
            parts = parts[2..].to_vec();
        }
        if parts.is_empty() {
            return Err(SpotifyImportError::new(
                "Spotify のリンクの形ではありません",
                "url",
                "",
            ));
        }
        return make_ref(&parts[0], &parts[1..]);
    }
    if !token.contains("://") {
        token = format!("https://{token}");
    }
    let parsed = Url::parse(&token)
        .map_err(|_| SpotifyImportError::new("リンクの形ではありません", "url", ""))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(SpotifyImportError::new("リンクの形ではありません", "url", ""));
    }
    let host = parsed
        .host_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err(SpotifyImportError::new("リンクの形ではありません", "url", ""));
    }
    if matches!(host.as_str(), "spotify.link" | "spoti.fi" | "spotify.app.link") {
        return Err(SpotifyImportError::new(
            "短縮リンク (spotify.link) は使えません。Spotify の「共有」→「リンクをコピー」で出る open.spotify.com のリンクを貼ってください",
            "url",
            "",
        ));
    }
    if host != "open.spotify.com" && host != "play.spotify.com" {
        return Err(SpotifyImportError::new(
            "Spotify のリンクではありません。open.spotify.com のプレイリストかアルバムのリンクを貼ってください",
            "url",
            "",
        ));
    }
    let mut segs: Vec<String> = parsed
        .path()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
        .collect();
    while !segs.is_empty() {
        let low = segs[0].to_ascii_lowercase();
        if low.starts_with("intl-") || low == "embed" || low == "embed-podcast" {
            segs.remove(0);
        } else {
            break;
        }
    }
    if segs.len() >= 3 && segs[0].eq_ignore_ascii_case("user") {
        if segs[2].eq_ignore_ascii_case("collection") {
            return Err(SpotifyImportError::new(LIKED_SONGS_REASON, "url", ""));
        }
        segs = segs[2..].to_vec();
    }
    if segs.is_empty() {
        return Err(SpotifyImportError::new(
            "プレイリストかアルバムのリンクではありません",
            "url",
            "",
        ));
    }
    make_ref(&segs[0], &segs[1..])
}

pub fn check_spotify_url(text: &str) -> (Option<SpotifyRef>, String) {
    if text.trim().is_empty() {
        return (None, String::new());
    }
    match parse_spotify_url(text) {
        Ok(r) => (Some(r), String::new()),
        Err(e) => (None, e.message),
    }
}

pub fn split_artists(subtitle: &str) -> Vec<String> {
    if subtitle.is_empty() {
        return Vec::new();
    }
    subtitle.split(ARTIST_SEPARATOR).map(String::from).collect()
}

pub fn spotify_track(
    spotify_id: &str,
    title: &str,
    artists: &[String],
    duration: i64,
    album: &str,
) -> Track {
    let mut meta = BTreeMap::new();
    meta.insert(META_ID.to_string(), spotify_id.to_string());
    Track {
        path: format!("spotify:track:{spotify_id}"),
        title: title.to_string(),
        artist: artists.join(", "),
        album: album.to_string(),
        duration: duration.max(0),
        meta,
        ..Default::default()
    }
}

#[derive(Clone, Debug)]
pub struct ImportedList {
    pub kind: String,
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub cover_url: String,
    pub tracks: Vec<Track>,
    pub truncated: bool,
    pub total: usize,
    pub skipped: usize,
    pub listed: usize,
}

impl ImportedList {
    pub fn spotify_ref(&self) -> SpotifyRef {
        SpotifyRef::new(&self.kind, &self.id)
    }

    pub fn url(&self) -> String {
        self.spotify_ref().url()
    }

    pub fn count(&self) -> usize {
        self.tracks.len()
    }

    pub fn kind_label(&self) -> &str {
        kind_label(&self.kind)
    }
}

fn shape_err(detail: impl Into<String>) -> SpotifyImportError {
    SpotifyImportError::new(
        "Spotify の頁の形が変わったため読めません (アプリの更新が要ります)",
        "shape",
        detail,
    )
}

fn best_image(items: Option<&Value>, width_key: &str) -> String {
    let Some(arr) = items.and_then(Value::as_array) else {
        return String::new();
    };
    let mut best = String::new();
    let mut best_w = -1_i64;
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let url = obj.get("url").and_then(Value::as_str).unwrap_or("");
        if !url.starts_with("https://") {
            continue;
        }
        let w = obj.get(width_key).and_then(Value::as_i64).unwrap_or(0);
        if w > best_w {
            best_w = w;
            best = url.to_string();
        }
    }
    best
}

pub fn parse_embed_html(page: &str, ref_opt: Option<&SpotifyRef>) -> Result<ImportedList, SpotifyImportError> {
    static RE_NEXT: OnceLock<Regex> = OnceLock::new();
    let re_next = RE_NEXT.get_or_init(|| {
        Regex::new(r#"(?is)<script\b[^>]*\bid=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#).unwrap()
    });
    let caps = re_next
        .captures(page)
        .ok_or_else(|| shape_err("__NEXT_DATA__ がありません"))?;
    let data: Value = serde_json::from_str(&caps[1])
        .map_err(|e| shape_err(format!("__NEXT_DATA__ を読めません: {e}")))?;
    let props = data
        .pointer("/props/pageProps")
        .and_then(Value::as_object)
        .ok_or_else(|| shape_err("props.pageProps がありません"))?;
    let status = props.get("status").and_then(Value::as_i64).unwrap_or(0);
    if status == 404 {
        return Err(SpotifyImportError::new(
            "見つかりません。リンクが正しいか、公開されているかを確かめてください (非公開のプレイリストは取り込めません)",
            "not-found",
            format!("status {status}"),
        ));
    }
    if status >= 400 {
        return Err(SpotifyImportError::new(
            format!("Spotify が頁を返しませんでした ({status})。しばらくしてからもう一度試してください"),
            "unavailable",
            format!("status {status}"),
        ));
    }
    let entity = data
        .pointer("/props/pageProps/state/data/entity")
        .and_then(Value::as_object)
        .ok_or_else(|| shape_err("state.data.entity がありません"))?;
    let items = entity
        .get("trackList")
        .and_then(Value::as_array)
        .ok_or_else(|| shape_err("trackList がありません"))?;

    let mut kind = entity
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind != "playlist" && kind != "album" {
        kind = ref_opt
            .map(|r| r.kind.clone())
            .unwrap_or_else(|| "playlist".to_string());
    }
    let mut sid = entity
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !is_spotify_id(&sid) {
        sid = ref_opt.map(|r| r.id.clone()).unwrap_or_default();
    }
    let name = entity
        .get("name")
        .or_else(|| entity.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let album = if kind == "album" {
        name.clone()
    } else {
        String::new()
    };

    let subtitle = {
        let sub = entity
            .get("subtitle")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !sub.is_empty() {
            sub.replace(ARTIST_SEPARATOR, ", ")
        } else {
            entity
                .get("authors")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(Value::as_str).map(str::trim))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        }
    };

    let cover_url = {
        let c1 = best_image(
            entity.get("coverArt").and_then(|v| v.get("sources")),
            "width",
        );
        if !c1.is_empty() {
            c1
        } else {
            best_image(
                entity.get("visualIdentity").and_then(|v| v.get("image")),
                "maxWidth",
            )
        }
    };

    let mut tracks = Vec::new();
    let mut skipped = 0;
    for item in items {
        let Some(obj) = item.as_object() else {
            skipped += 1;
            continue;
        };
        let uri = obj.get("uri").and_then(Value::as_str).unwrap_or("");
        let track_id = uri.strip_prefix("spotify:track:").unwrap_or("");
        let title = obj.get("title").and_then(Value::as_str).unwrap_or("");
        let artists = split_artists(obj.get("subtitle").and_then(Value::as_str).unwrap_or(""));
        let has_name = !title.trim().is_empty() || artists.iter().any(|a| !a.trim().is_empty());
        if !is_spotify_id(track_id) || !has_name {
            skipped += 1;
            continue;
        }
        let dur_ms = obj.get("duration").and_then(Value::as_i64).unwrap_or(0);
        let dur = if dur_ms > 0 { dur_ms / 1000 } else { 0 };
        tracks.push(spotify_track(track_id, title, &artists, dur, &album));
    }
    if tracks.is_empty() {
        return Err(SpotifyImportError::new(
            format!("この{}には取り込める曲がありません", kind_label(&kind)),
            "empty",
            "",
        ));
    }

    Ok(ImportedList {
        kind: kind.clone(),
        id: sid,
        name: if name.is_empty() {
            kind_label(&kind).to_string()
        } else {
            name
        },
        subtitle,
        cover_url,
        tracks,
        truncated: items.len() >= EMBED_TRACK_CAP,
        total: 0,
        skipped,
        listed: items.len(),
    })
}

fn parse_number(text: &str) -> usize {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 7 {
        return 0;
    }
    digits.parse().unwrap_or(0)
}

pub fn parse_total_count(page: &str) -> usize {
    static RE_SC: OnceLock<Regex> = OnceLock::new();
    static RE_CONTENT: OnceLock<Regex> = OnceLock::new();
    static RE_DESC: OnceLock<Regex> = OnceLock::new();
    static RE_WORDS: OnceLock<Regex> = OnceLock::new();
    let re_sc = RE_SC.get_or_init(|| {
        Regex::new(r#"(?i)<meta\b[^>]*\b(?:name|property)=["']music:song_count["'][^>]*>"#).unwrap()
    });
    let re_content = RE_CONTENT.get_or_init(|| Regex::new(r#"(?i)\bcontent=["']([^"']*)["']"#).unwrap());
    let re_desc = RE_DESC.get_or_init(|| {
        Regex::new(r#"(?i)<meta\b[^>]*\b(?:name|property)=["'](?:og:description|description|twitter:description)["'][^>]*>"#).unwrap()
    });
    let re_words = RE_WORDS.get_or_init(|| {
        Regex::new(r"(?i)(\d[\d,.\u{00a0} ]*)\s*(?:items?|songs?|tracks?|曲)\b").unwrap()
    });

    if let Some(m) = re_sc.find(page) {
        if let Some(c) = re_content.captures(m.as_str()) {
            let n = parse_number(&c[1]);
            if n > 0 {
                return n;
            }
        }
    }
    for m in re_desc.find_iter(page) {
        if let Some(c) = re_content.captures(m.as_str()) {
            if let Some(w) = re_words.captures(&c[1]) {
                let n = parse_number(&w[1]);
                if n > 0 {
                    return n;
                }
            }
        }
    }
    0
}

pub fn fetch_text(url: &str, user_agent: &str, timeout: f64) -> Result<String, SpotifyImportError> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs_f64(timeout))
        .build();
    let started = monotonic_secs();
    let resp = agent
        .get(url)
        .set("User-Agent", user_agent)
        .set("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
        .set("Accept-Language", "en")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404 | 410, _) => SpotifyImportError::new(
                "見つかりません。リンクが正しいか、公開されているかを確かめてください",
                "not-found",
                "HTTP 404",
            ),
            ureq::Error::Status(429, _) => SpotifyImportError::new(
                "Spotify から回数の制限を受けています。しばらく待ってから、もう一度試してください",
                "rate-limited",
                "HTTP 429",
            ),
            ureq::Error::Status(code, _) => SpotifyImportError::new(
                format!("Spotify が頁を返しませんでした (HTTP {code})。しばらくしてからもう一度試してください"),
                "unavailable",
                format!("HTTP {code}"),
            ),
            ureq::Error::Transport(t) => {
                let msg = t.to_string();
                if msg.contains("timed out") || msg.contains("Timeout") {
                    SpotifyImportError::new("Spotify の応答がありません (時間切れ)", "network", msg)
                } else {
                    SpotifyImportError::new("ネットワークに繋がりません", "network", msg)
                }
            }
        })?;

    let mut reader = resp.into_reader();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        if monotonic_secs() - started > FETCH_DEADLINE {
            return Err(SpotifyImportError::new(
                "Spotify の応答がありません (時間切れ)",
                "network",
                "deadline",
            ));
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|e| SpotifyImportError::new("ネットワークに繋がりません", "network", e.to_string()))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_PAGE_BYTES {
            return Err(SpotifyImportError::new(
                "Spotify の頁が大きすぎます",
                "shape",
                format!("{} バイトを超えました", buf.len()),
            ));
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn fetch_list(target: &SpotifyRef) -> Result<ImportedList, SpotifyImportError> {
    let page = fetch_text(&target.embed_url(), BROWSER_USER_AGENT, FETCH_TIMEOUT)?;
    let mut result = parse_embed_html(&page, Some(target))?;
    if result.listed >= EMBED_TRACK_CAP {
        let total = match fetch_text(&target.url(), &page_user_agent(), FETCH_TIMEOUT) {
            Ok(p) => parse_total_count(&p),
            Err(exc) => {
                log(&format!("{} の曲数を読めません: {}", target.url(), exc.message));
                0
            }
        };
        if total == 0 {
            result.truncated = true;
            result.total = 0;
        } else {
            result.truncated = total > result.listed;
            result.total = total;
        }
    }
    Ok(result)
}

pub fn summary_line(result: &ImportedList) -> String {
    let mut parts = vec![result.kind_label().to_string()];
    if !result.subtitle.is_empty() {
        parts.push(result.subtitle.clone());
    }
    if result.truncated && result.total > result.count() {
        parts.push(format!("{} 曲 (全 {} 曲)", result.count(), result.total));
    } else {
        parts.push(format!("{} 曲", result.count()));
    }
    parts.join(" · ")
}

pub fn playlist_name_for(result: &ImportedList) -> String {
    let replaced = result.name.replace('/', "\u{ff0f}").replace('\\', "\u{ff3c}");
    let mut name = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name == "." || name == ".." {
        name = format!("Spotify の{}", result.kind_label());
    }
    if name == RECENTLY_PLAYED {
        name.push_str(" (Spotify)");
    }
    fit_playlist_name(&name, "")
}

pub fn suggest_name(name: &str, existing: &[String]) -> String {
    let taken: HashSet<&str> = existing.iter().map(String::as_str).collect();
    if !taken.contains(name) {
        return name.to_string();
    }
    let mut n = 2usize;
    loop {
        let cand = fit_playlist_name(name, &format!(" {n}"));
        if !taken.contains(cand.as_str()) {
            return cand;
        }
        n += 1;
    }
}

pub fn truncated_note(truncated: bool, count: usize, total: usize) -> String {
    if !truncated {
        return String::new();
    }
    let base = if count == EMBED_TRACK_CAP {
        TRUNCATED_NOTE.to_string()
    } else {
        format!("Spotify の公開ページは {EMBED_TRACK_CAP} 曲までです。読めた {count} 曲を取り込みました")
    };
    if total > count {
        format!("{base} (全 {total} 曲)")
    } else {
        base
    }
}

// ---------------------------------------------------------------------------
// ImportIndex (spotify-imports.json)

#[derive(Clone, Debug)]
pub struct ImportRecord {
    pub name: String,
    pub url: String,
    pub kind: String,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cover_url: String,
    pub imported_at: String,
    pub count: usize,
    pub truncated: bool,
    pub total: usize,
    pub auto_sync: bool,
    pub synced_at: String,
}

impl ImportRecord {
    pub fn kind_label(&self) -> &str {
        kind_label(&self.kind)
    }

    pub fn imported_at_epoch(&self) -> f64 {
        DateTime::parse_from_rfc3339(&self.imported_at)
            .map(|dt| dt.timestamp() as f64)
            .unwrap_or(0.0)
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("url".into(), Value::String(self.url.clone()));
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        obj.insert("id".into(), Value::String(self.id.clone()));
        obj.insert("title".into(), Value::String(self.title.clone()));
        obj.insert("subtitle".into(), Value::String(self.subtitle.clone()));
        obj.insert("cover".into(), Value::String(self.cover_url.clone()));
        obj.insert("imported_at".into(), Value::String(self.imported_at.clone()));
        obj.insert("count".into(), Value::from(self.count as i64));
        if self.truncated {
            obj.insert("truncated".into(), Value::Bool(true));
        }
        if self.total > 0 {
            obj.insert("total".into(), Value::from(self.total as i64));
        }
        if self.auto_sync {
            obj.insert("auto_sync".into(), Value::Bool(true));
        }
        if !self.synced_at.is_empty() {
            obj.insert("synced_at".into(), Value::String(self.synced_at.clone()));
        }
        Value::Object(obj)
    }

    fn from_json(name: &str, data: &Value) -> Option<Self> {
        let obj = data.as_object()?;
        let url = obj.get("url").and_then(Value::as_str)?;
        let r = parse_spotify_url(url).ok()?;
        Some(Self {
            name: name.to_string(),
            url: r.url(),
            kind: r.kind,
            id: r.id,
            title: obj.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
            subtitle: obj.get("subtitle").and_then(Value::as_str).unwrap_or("").to_string(),
            cover_url: obj.get("cover").and_then(Value::as_str).unwrap_or("").to_string(),
            imported_at: obj.get("imported_at").and_then(Value::as_str).unwrap_or("").to_string(),
            count: obj.get("count").and_then(Value::as_u64).unwrap_or(0) as usize,
            truncated: obj.get("truncated").and_then(Value::as_bool).unwrap_or(false),
            total: obj.get("total").and_then(Value::as_u64).unwrap_or(0) as usize,
            auto_sync: obj.get("auto_sync").and_then(Value::as_bool).unwrap_or(false),
            synced_at: obj.get("synced_at").and_then(Value::as_str).unwrap_or("").to_string(),
        })
    }
}

pub fn default_index_path(state_path: Option<&Path>) -> PathBuf {
    if let Some(p) = state_path {
        if let Some(dir) = p.parent() {
            return dir.join("spotify-imports.json");
        }
    }
    PathBuf::from(xdg_state_home())
        .join("cliamp-music")
        .join("spotify-imports.json")
}

fn rfc3339_now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn write_json_atomic(path: &Path, payload: &Value, prefix: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{prefix}{}.tmp", std::process::id()));
        let mut data = serde_json::to_vec(payload)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        data.push(b'\n');
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&data)?;
            f.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        return res;
    }
    Ok(())
}

pub struct ImportIndex {
    pub path: PathBuf,
    loaded: bool,
    tracks: Vec<(String, String)>,
    playlists: Vec<(String, ImportRecord)>,
}

impl ImportIndex {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path: path.unwrap_or_else(|| default_index_path(None)),
            loaded: false,
            tracks: Vec::new(),
            playlists: Vec::new(),
        }
    }

    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                log(&format!("{} を読めないので空で始めます: {e}", self.path.display()));
                return;
            }
        };
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let Some(obj) = raw.as_object() else {
            return;
        };
        if let Some(tracks) = obj.get("tracks").and_then(Value::as_object) {
            for (path, sid_val) in tracks {
                if let Some(sid) = sid_val.as_str() {
                    if is_spotify_id(sid)
                        && (path.starts_with(BRIDGE_PREFIX)
                            || *path == format!("spotify:track:{sid}"))
                    {
                        self.tracks.push((path.clone(), sid.to_string()));
                    }
                }
            }
        }
        if let Some(pls) = obj.get("playlists").and_then(Value::as_object) {
            for (name, item) in pls {
                if !name.is_empty() {
                    if let Some(rec) = ImportRecord::from_json(name, item) {
                        self.playlists.push((name.clone(), rec));
                    }
                }
            }
        }
        self.trim();
    }

    fn trim(&mut self) {
        if self.tracks.len() > MAX_TRACKS {
            let drain = self.tracks.len() - MAX_TRACKS;
            self.tracks.drain(..drain);
        }
        if self.playlists.len() > MAX_PLAYLISTS {
            let drain = self.playlists.len() - MAX_PLAYLISTS;
            self.playlists.drain(..drain);
        }
    }

    pub fn save(&mut self) -> bool {
        self.ensure_loaded();
        let tracks_map: Map<String, Value> = self
            .tracks
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let pls_map: Map<String, Value> = self
            .playlists
            .iter()
            .map(|(k, v)| (k.clone(), v.to_json()))
            .collect();
        let payload = json!({
            "version": INDEX_VERSION,
            "tracks": tracks_map,
            "playlists": pls_map,
        });
        if let Err(e) = write_json_atomic(&self.path, &payload, ".spotify-imports-") {
            log(&format!("{} に保存できません: {e}", self.path.display()));
            return false;
        }
        true
    }

    pub fn lookup(&mut self, path: &str) -> Option<String> {
        self.ensure_loaded();
        self.tracks
            .iter()
            .rev()
            .find(|(k, _)| k == path)
            .map(|(_, v)| v.clone())
    }

    pub fn restore(&mut self, track: &Track) -> Track {
        if !track.path.starts_with(BRIDGE_PREFIX) || !track.meta_get(META_ID).is_empty() {
            return track.clone();
        }
        let Some(sid) = self.lookup(&track.path) else {
            return track.clone();
        };
        let mut out = track.clone();
        out.meta.insert(META_ID.to_string(), sid);
        out.meta
            .entry(META_BRIDGE.to_string())
            .or_insert_with(|| PLAYBACK_YOUTUBE.to_string());
        out
    }

    pub fn restore_all(&mut self, tracks: Vec<Track>) -> Vec<Track> {
        if !tracks.iter().any(|t| t.path.starts_with(BRIDGE_PREFIX)) {
            return tracks;
        }
        tracks.iter().map(|t| self.restore(t)).collect()
    }

    pub fn known_count(&mut self, tracks: &[Track]) -> usize {
        self.ensure_loaded();
        let paths: HashSet<&str> = self.tracks.iter().map(|(p, _)| p.as_str()).collect();
        let ids: HashSet<&str> = self.tracks.iter().map(|(_, id)| id.as_str()).collect();
        tracks
            .iter()
            .filter(|t| {
                paths.contains(t.path.as_str())
                    || t.spotify_id().map(|s| ids.contains(s.as_str())).unwrap_or(false)
            })
            .count()
    }

    pub fn get(&mut self, name: &str) -> Option<ImportRecord> {
        if name.is_empty() {
            return None;
        }
        self.ensure_loaded();
        self.playlists
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    pub fn names(&mut self) -> Vec<String> {
        self.ensure_loaded();
        self.playlists.iter().map(|(k, _)| k.clone()).collect()
    }

    pub fn auto_sync_names(&mut self) -> Vec<String> {
        self.ensure_loaded();
        self.playlists
            .iter()
            .filter(|(_, r)| r.auto_sync)
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn set_auto_sync(&mut self, name: &str, enabled: bool, save: bool) -> bool {
        self.ensure_loaded();
        let Some((_, rec)) = self.playlists.iter_mut().find(|(k, _)| k == name) else {
            return false;
        };
        if rec.auto_sync == enabled {
            return false;
        }
        rec.auto_sync = enabled;
        if save {
            self.save();
        }
        true
    }

    pub fn set_auto_sync_all(&mut self, enabled: bool) -> usize {
        self.ensure_loaded();
        let mut changed = 0;
        for (_, rec) in &mut self.playlists {
            if rec.auto_sync != enabled {
                rec.auto_sync = enabled;
                changed += 1;
            }
        }
        if changed > 0 {
            self.save();
        }
        changed
    }

    pub fn mark_synced(&mut self, name: &str, save: bool) -> bool {
        self.ensure_loaded();
        let Some((_, rec)) = self.playlists.iter_mut().find(|(k, _)| k == name) else {
            return false;
        };
        rec.synced_at = rfc3339_now();
        if save {
            self.save();
        }
        true
    }

    pub fn record(&mut self, name: &str, result: &ImportedList, save: bool) -> ImportRecord {
        self.ensure_loaded();
        for track in &result.tracks {
            let sid = track.meta_get(META_ID);
            if !sid.is_empty()
                && (track.path.starts_with(BRIDGE_PREFIX)
                    || track.path == format!("spotify:track:{sid}"))
            {
                self.tracks.retain(|(p, _)| p != &track.path);
                self.tracks.push((track.path.clone(), sid.to_string()));
            }
        }
        let rec = ImportRecord {
            name: name.to_string(),
            url: result.url(),
            kind: result.kind.clone(),
            id: result.id.clone(),
            title: result.name.clone(),
            subtitle: result.subtitle.clone(),
            cover_url: result.cover_url.clone(),
            imported_at: rfc3339_now(),
            count: result.count(),
            truncated: result.truncated,
            total: result.total,
            auto_sync: false,
            synced_at: String::new(),
        };
        self.playlists.retain(|(k, _)| k != name);
        self.playlists.push((name.to_string(), rec.clone()));
        self.trim();
        if save {
            self.save();
        }
        rec
    }

    pub fn confirm(&mut self, name: &str, tracks: &[Track]) -> Option<ImportRecord> {
        let rec = self.get(name)?;
        if tracks.is_empty() {
            return None;
        }
        let known = self.known_count(tracks);
        if known > 0 && known * 2 >= tracks.len() {
            return Some(rec);
        }
        if epoch_now() - rec.imported_at_epoch() > PRUNE_GRACE {
            log(&format!(
                "「{name}」の曲は Spotify から取り込んだものではなくなったので、取り込みの記録を忘れます ({known}/{} 曲)",
                tracks.len()
            ));
            self.forget(name);
        }
        None
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(BACKUP_DIR)
    }

    pub fn backup(&self, name: &str, tracks: &[Track]) -> Option<PathBuf> {
        let mut hasher = Sha1::new();
        hasher.update(name.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
        let path = self.backup_dir().join(format!("{stamp}-{}.json", &digest[..10]));
        let payload = json!({
            "version": 1,
            "name": name,
            "saved_at": rfc3339_now(),
            "tracks": tracks.iter().map(Track::to_wire).collect::<Vec<_>>(),
        });
        if let Err(e) = write_json_atomic(&path, &payload, ".backup-") {
            log(&format!("「{name}」の曲を控えられません: {e}"));
            return None;
        }
        self.trim_backups();
        Some(path)
    }

    pub fn drop_backup(&self, path: Option<&Path>) {
        let Some(p) = path else { return };
        if let Err(e) = fs::remove_file(p) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log(&format!("{} を消せません: {e}", p.display()));
            }
        }
    }

    pub fn backups(&self) -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(self.backup_dir()) else {
            return Vec::new();
        };
        let mut names: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                fname.ends_with(".json") && !fname.starts_with('.')
            })
            .collect();
        names.sort();
        names
    }

    fn trim_backups(&self) {
        let list = self.backups();
        if list.len() > MAX_BACKUPS {
            for p in &list[..list.len() - MAX_BACKUPS] {
                self.drop_backup(Some(p));
            }
        }
    }

    pub fn forget(&mut self, name: &str) -> bool {
        self.ensure_loaded();
        let before = self.playlists.len();
        self.playlists.retain(|(k, _)| k != name);
        if self.playlists.len() != before {
            self.save();
            return true;
        }
        false
    }

    pub fn prune(&mut self, existing: &[String]) -> Vec<String> {
        self.ensure_loaded();
        if self.playlists.is_empty() {
            return Vec::new();
        }
        let keep: HashSet<&str> = existing.iter().map(String::as_str).collect();
        let now = epoch_now();
        let gone: Vec<String> = self
            .playlists
            .iter()
            .filter(|(name, rec)| {
                !keep.contains(name.as_str()) && now - rec.imported_at_epoch() > PRUNE_GRACE
            })
            .map(|(name, _)| name.clone())
            .collect();
        if !gone.is_empty() {
            let gone_set: HashSet<&str> = gone.iter().map(String::as_str).collect();
            self.playlists.retain(|(k, _)| !gone_set.contains(k.as_str()));
            self.save();
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_spotify_url_variants() {
        let r1 = parse_spotify_url(
            "https://open.spotify.com/intl-ja/playlist/31RW8PliFB0onX1mcs3pDT?si=abc",
        )
        .unwrap();
        assert_eq!(r1, SpotifyRef::new("playlist", "31RW8PliFB0onX1mcs3pDT"));

        let r2 = parse_spotify_url("https://open.spotify.com/embed/playlist/5owyv4Sj63Z6O2xUAIPeHp")
            .unwrap();
        assert_eq!(r2, SpotifyRef::new("playlist", "5owyv4Sj63Z6O2xUAIPeHp"));

        let r3 = parse_spotify_url("spotify:album:1A2B3C4D5E6F7G8H9I0J1K").unwrap();
        assert_eq!(r3, SpotifyRef::new("album", "1A2B3C4D5E6F7G8H9I0J1K"));
    }

    #[test]
    fn test_import_index_sync_persistence_and_bridge_compare() {
        let dir = std::env::temp_dir().join(format!(
            "cliamp-music-rs-sync-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let idx_path = dir.join("spotify-imports.json");

        let sid = "31RW8PliFB0onX1mcs3pDT";
        let trk = spotify_track(sid, "序曲", &["すぎやまこういち".to_string()], 120, "DQ");
        let list = ImportedList {
            kind: "playlist".to_string(),
            id: sid.to_string(),
            name: "ドラゴンクエスト".to_string(),
            subtitle: "Spotify".to_string(),
            cover_url: "https://image-cdn-ak.spotifycdn.com/image/ab67706c0000da84test".to_string(),
            tracks: vec![trk.clone()],
            truncated: false,
            total: 1,
            skipped: 0,
            listed: 1,
        };

        {
            let mut idx = ImportIndex::new(Some(idx_path.clone()));
            idx.record("DQ", &list, false);
            assert!(idx.set_auto_sync("DQ", true, false));
            assert!(idx.mark_synced("DQ", true));
            assert_eq!(idx.names(), vec!["DQ".to_string()]);
            assert_eq!(idx.auto_sync_names(), vec!["DQ".to_string()]);
        }

        // 再読み込みしても auto_sync / synced_at / cover_url が保持されること
        let mut reloaded = ImportIndex::new(Some(idx_path));
        assert_eq!(reloaded.auto_sync_names(), vec!["DQ".to_string()]);
        let rec = reloaded.get("DQ").unwrap();
        assert!(rec.auto_sync);
        assert!(!rec.synced_at.is_empty());
        assert_eq!(rec.cover_url, list.cover_url);

        // 旧 ytsearch1: ブリッジ保存の曲も restore + for_playback で spotify:track:<id> と一致すること
        let mut legacy = Track {
            path: "ytsearch1:すぎやまこういち 序曲".to_string(),
            title: "序曲".to_string(),
            ..Default::default()
        };
        legacy.meta.insert(META_ID.to_string(), sid.to_string());
        legacy
            .meta
            .insert(META_BRIDGE.to_string(), PLAYBACK_YOUTUBE.to_string());
        assert_eq!(legacy.for_playback().path, trk.for_playback().path);

        assert_eq!(reloaded.set_auto_sync_all(false), 1);
        assert!(reloaded.auto_sync_names().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
