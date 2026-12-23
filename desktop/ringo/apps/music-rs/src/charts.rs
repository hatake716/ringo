//! Spotify 公式日本トップ50プレイリストの取得とキャッシュ。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;
use std::thread;

use base64::Engine as _;
use chrono::Local;
use regex::Regex;
use serde_json::Value;

use crate::common::{log, Listeners};
use crate::protocol::Track;
use crate::spotify_import::{fetch_text, page_user_agent, SpotifyImportError, FETCH_TIMEOUT};

pub const CHART_URL: &str = "https://open.spotify.com/playlist/37i9dQZEVXbKXQ4mDTEBXq";
pub const CHART_DISPLAY_LIMIT: usize = 12;

const PLAYLIST_KEY: &str = "spotify:playlist:37i9dQZEVXbKXQ4mDTEBXq";
const PLAYLIST_ID: &str = "37i9dQZEVXbKXQ4mDTEBXq";
const PLAYLIST_URI: &str = "spotify:playlist:37i9dQZEVXbKXQ4mDTEBXq";
const OWNER_URI: &str = "spotify:user:spotify";

#[derive(Clone, Debug)]
pub struct ChartEntry {
    pub rank: usize,
    pub track: Track,
}

#[derive(Clone, Debug)]
pub struct ChartSnapshot {
    pub entries: Vec<ChartEntry>,
}

fn clean_text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|&c| (c as u32) >= 0x20)
        .collect::<String>()
        .trim()
        .to_string()
}

fn valid_image(url: Option<&Value>) -> String {
    static RE_IMG: OnceLock<Regex> = OnceLock::new();
    let re = RE_IMG.get_or_init(|| {
        Regex::new(
            r"^https://(?:i\.scdn\.co|mosaic\.scdn\.co|charts-images\.scdn\.co|image-cdn-[a-z0-9\-]+\.spotifycdn\.com)/image/[A-Za-z0-9._~%\-]+$",
        )
        .unwrap()
    });
    let s = url.and_then(Value::as_str).unwrap_or("");
    if re.is_match(s) {
        s.to_string()
    } else {
        String::new()
    }
}

fn parse_chart_item_v2(raw: &Value, re_uri: &Regex) -> Option<Track> {
    let data = raw.pointer("/itemV2/data")?;
    if data.get("__typename").and_then(Value::as_str) != Some("Track") {
        return None;
    }
    let uri = data.get("uri").and_then(Value::as_str)?;
    if !re_uri.is_match(uri) {
        return None;
    }
    let title = clean_text(data.get("name"));
    if title.is_empty() {
        return None;
    }
    let names: Vec<String> = data
        .pointer("/artists/items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| clean_text(a.pointer("/profile/name")))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        return None;
    }
    let duration = data
        .pointer("/duration/totalMilliseconds")
        .and_then(Value::as_i64)
        .filter(|&ms| ms > 0)
        .map(|ms| ms / 1000)
        .unwrap_or(0);
    let album = clean_text(data.pointer("/albumOfTrack/name"));
    let mut img = String::new();
    if let Some(sources) = data
        .pointer("/albumOfTrack/coverArt/sources")
        .and_then(Value::as_array)
    {
        let mut best_w = -1i64;
        for src in sources {
            let w = src.get("width").and_then(Value::as_i64).unwrap_or(-1);
            let safe = valid_image(src.get("url"));
            if !safe.is_empty() && w > best_w {
                best_w = w;
                img = safe;
            }
        }
        if !sources.is_empty() && img.is_empty() {
            return None;
        }
    }
    let mut meta = BTreeMap::new();
    if !img.is_empty() {
        meta.insert("art".to_string(), img);
    }
    if let Some(sid) = uri.strip_prefix("spotify:track:") {
        meta.insert("spotify.id".to_string(), sid.to_string());
    }
    Some(Track {
        path: uri.to_string(),
        title,
        artist: names.join(", "),
        album,
        duration,
        meta,
        ..Default::default()
    })
}

fn parse_chart_item_v3(raw: &Value, re_uri: &Regex) -> Option<Track> {
    let data = raw.pointer("/itemV3/data")?;
    let is_track = data
        .pointer("/entityTypeTrait/type")
        .and_then(Value::as_str)
        == Some("ENTITY_TYPE_TRACK")
        || data
            .pointer("/typedEntity/data/__typename")
            .and_then(Value::as_str)
            == Some("Track");
    if !is_track {
        return None;
    }
    let uri = data.get("uri").and_then(Value::as_str)?;
    if !re_uri.is_match(uri) {
        return None;
    }
    let title = clean_text(data.pointer("/identityTrait/name"));
    if title.is_empty() {
        return None;
    }
    let names: Vec<String> = data
        .pointer("/identityTrait/contributors/items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| clean_text(a.get("name")))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        return None;
    }
    let duration = data
        .pointer("/consumptionExperienceTrait/duration/seconds")
        .and_then(Value::as_i64)
        .filter(|&s| s > 0)
        .unwrap_or(0);
    let album = clean_text(data.pointer("/identityTrait/contentHierarchyParent/identityTrait/name"));
    let mut img = String::new();
    if let Some(sources) = data
        .pointer("/visualIdentityTrait/squareCoverImage/image/data/sources")
        .and_then(Value::as_array)
    {
        let mut best_w = -1i64;
        for src in sources {
            let w = src
                .get("maxWidth")
                .or_else(|| src.get("width"))
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let safe = valid_image(src.get("url"));
            if !safe.is_empty() && w > best_w {
                best_w = w;
                img = safe;
            }
        }
        if !sources.is_empty() && img.is_empty() {
            return None;
        }
    }
    let mut meta = BTreeMap::new();
    if !img.is_empty() {
        meta.insert("art".to_string(), img);
    }
    if let Some(sid) = uri.strip_prefix("spotify:track:") {
        meta.insert("spotify.id".to_string(), sid.to_string());
    }
    Some(Track {
        path: uri.to_string(),
        title,
        artist: names.join(", "),
        album,
        duration,
        meta,
        ..Default::default()
    })
}

pub fn parse_chart_html(page: &str) -> Result<ChartSnapshot, SpotifyImportError> {
    static RE_SCRIPT: OnceLock<Regex> = OnceLock::new();
    let re = RE_SCRIPT.get_or_init(|| {
        Regex::new(r#"(?is)<script[^>]*id\s*=\s*["']initialState["'][^>]*>(.*?)</script>"#).unwrap()
    });
    let caps = re
        .captures(page)
        .ok_or_else(|| SpotifyImportError::new("チャートデータのスクリプトが見つかりません", "shape", ""))?;
    let b64_raw = caps[1].trim();
    if b64_raw.is_empty() {
        return Err(SpotifyImportError::new("チャートデータが空です", "shape", ""));
    }
    let decoded_bytes = base64::engine::general_purpose::STANDARD
        .decode(b64_raw)
        .map_err(|_| SpotifyImportError::new("チャートデータのエンコードが不正です", "shape", ""))?;
    let decoded: Value = serde_json::from_slice(&decoded_bytes)
        .map_err(|_| SpotifyImportError::new("チャートデータの形式が不正です", "shape", ""))?;
    parse_chart_json(&decoded)
}

pub fn parse_chart_json(decoded: &Value) -> Result<ChartSnapshot, SpotifyImportError> {
    static RE_URI: OnceLock<Regex> = OnceLock::new();
    let re_uri = RE_URI.get_or_init(|| Regex::new(r"^spotify:track:[A-Za-z0-9]{22}$").unwrap());

    let playlist = decoded
        .pointer(&format!("/entities/items/{PLAYLIST_KEY}"))
        .and_then(Value::as_object)
        .ok_or_else(|| SpotifyImportError::new("該当するプレイリストが見つかりません", "shape", ""))?;

    if playlist.get("__typename").and_then(Value::as_str) != Some("Playlist") {
        return Err(SpotifyImportError::new("プレイリストの型が不正です", "shape", ""));
    }
    if playlist.get("id").and_then(Value::as_str) != Some(PLAYLIST_ID) {
        return Err(SpotifyImportError::new("プレイリストのIDが一致しません", "shape", ""));
    }
    if playlist.get("uri").and_then(Value::as_str) != Some(PLAYLIST_URI) {
        return Err(SpotifyImportError::new("プレイリストのURIが一致しません", "shape", ""));
    }
    let owner_data = playlist
        .get("ownerV2")
        .and_then(|v| v.get("data"))
        .and_then(Value::as_object)
        .ok_or_else(|| SpotifyImportError::new("プレイリストの所有者情報が不正です", "shape", ""))?;
    if owner_data.get("__typename").and_then(Value::as_str) != Some("User")
        || owner_data.get("uri").and_then(Value::as_str) != Some(OWNER_URI)
    {
        return Err(SpotifyImportError::new("プレイリストの所有者が公式ではありません", "shape", ""));
    }

    let content = playlist
        .get("content")
        .and_then(Value::as_object)
        .ok_or_else(|| SpotifyImportError::new("プレイリストの内容が不正です", "shape", ""))?;
    let raw_items = content
        .get("items")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| SpotifyImportError::new("プレイリストに曲がありません", "empty", ""))?;

    let mut seen_uris: HashSet<String> = HashSet::new();
    let mut entries = Vec::new();
    for (idx, raw) in raw_items.iter().enumerate() {
        let pos = idx + 1;
        let Some(track) = parse_chart_item_v3(raw, re_uri)
            .or_else(|| parse_chart_item_v2(raw, re_uri))
        else {
            continue;
        };
        if !seen_uris.insert(track.path.clone()) {
            continue;
        }
        entries.push(ChartEntry { rank: pos, track });
        if entries.len() >= CHART_DISPLAY_LIMIT {
            break;
        }
    }
    if entries.is_empty() {
        return Err(SpotifyImportError::new("有効なチャート曲がありません", "empty", ""));
    }
    Ok(ChartSnapshot { entries })
}

struct ChartsInner {
    snapshot: Option<ChartSnapshot>,
    error: String,
    fetching: bool,
    started: bool,
    stopped: bool,
    generation: u64,
    fetched_at: String,
    listeners: Listeners<dyn Fn()>,
}

#[derive(Clone)]
pub struct TopCharts {
    inner: Rc<RefCell<ChartsInner>>,
}

impl TopCharts {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(ChartsInner {
                snapshot: None,
                error: String::new(),
                fetching: false,
                started: false,
                stopped: false,
                generation: 0,
                fetched_at: String::new(),
                listeners: Listeners::default(),
            })),
        }
    }

    pub fn connect_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().listeners.add(Box::new(f))
    }

    fn emit_changed(&self) {
        let cbs = self.inner.borrow().listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    pub fn entries(&self) -> Vec<ChartEntry> {
        self.inner
            .borrow()
            .snapshot
            .as_ref()
            .map(|s| s.entries.clone())
            .unwrap_or_default()
    }

    pub fn tracks(&self) -> Vec<Track> {
        self.entries().into_iter().map(|e| e.track).collect()
    }

    pub fn fetched_at(&self) -> String {
        self.inner.borrow().fetched_at.clone()
    }

    pub fn has_data(&self) -> bool {
        self.inner
            .borrow()
            .snapshot
            .as_ref()
            .map(|s| !s.entries.is_empty())
            .unwrap_or(false)
    }

    pub fn fetching(&self) -> bool {
        self.inner.borrow().fetching
    }

    pub fn error(&self) -> String {
        self.inner.borrow().error.clone()
    }

    pub fn start_fetch(&self) {
        let gen = {
            let mut b = self.inner.borrow_mut();
            if b.started || b.stopped {
                return;
            }
            b.started = true;
            b.fetching = true;
            b.error.clear();
            b.generation += 1;
            b.generation
        };
        self.emit_changed();

        let weak = Rc::downgrade(&self.inner);
        struct SendWeak(std::rc::Weak<RefCell<ChartsInner>>);
        unsafe impl Send for SendWeak {}
        let holder = SendWeak(weak);

        let _ = thread::Builder::new()
            .name("cliamp-music-charts".to_string())
            .spawn(move || {
                let res = fetch_text(CHART_URL, &page_user_agent(), FETCH_TIMEOUT)
                    .and_then(|raw| parse_chart_html(&raw));
                glib::idle_add_once(move || {
                    let h = holder;
                    let Some(rc) = h.0.upgrade() else {
                        return;
                    };
                    let charts = TopCharts { inner: rc };
                    {
                        let mut b = charts.inner.borrow_mut();
                        if gen != b.generation || b.stopped {
                            return;
                        }
                        b.fetching = false;
                        match res {
                            Ok(snap) => {
                                b.snapshot = Some(snap);
                                b.error.clear();
                                b.fetched_at = Local::now().format("%Y-%m-%d %H:%M").to_string();
                            }
                            Err(exc) => {
                                log(&format!(
                                    "トップチャートの取得に失敗 ({}): {}",
                                    exc.kind, exc.message
                                ));
                                b.error = exc.message;
                            }
                        }
                    }
                    charts.emit_changed();
                });
            });
    }

    pub fn stop(&self) {
        let mut b = self.inner.borrow_mut();
        b.stopped = true;
        b.generation += 1;
        b.fetching = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_chart_json_v3() {
        let doc = json!({
            "entities": {
                "items": {
                    "spotify:playlist:37i9dQZEVXbKXQ4mDTEBXq": {
                        "__typename": "Playlist",
                        "id": "37i9dQZEVXbKXQ4mDTEBXq",
                        "uri": "spotify:playlist:37i9dQZEVXbKXQ4mDTEBXq",
                        "ownerV2": {
                            "data": {
                                "__typename": "User",
                                "uri": "spotify:user:spotify"
                            }
                        },
                        "content": {
                            "items": [
                                {
                                    "itemV3": {
                                        "data": {
                                            "__typename": "Entity",
                                            "entityTypeTrait": { "type": "ENTITY_TYPE_TRACK" },
                                            "uri": "spotify:track:2j0mQg77Ivev2aIksyiiqc",
                                            "consumptionExperienceTrait": {
                                                "duration": { "seconds": 206 }
                                            },
                                            "identityTrait": {
                                                "name": "結び",
                                                "contributors": {
                                                    "items": [{ "name": "Ayumu Imazu" }]
                                                },
                                                "contentHierarchyParent": {
                                                    "identityTrait": { "name": "結び" }
                                                }
                                            },
                                            "visualIdentityTrait": {
                                                "squareCoverImage": {
                                                    "image": {
                                                        "data": {
                                                            "sources": [
                                                                {
                                                                    "maxWidth": 640,
                                                                    "url": "https://image-cdn-ak.spotifycdn.com/image/ab67616d0000b27395133adae7e60650f2b6b4b9"
                                                                }
                                                            ]
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });
        let snap = parse_chart_json(&doc).expect("v3 chart should parse");
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].rank, 1);
        assert_eq!(snap.entries[0].track.title, "結び");
        assert_eq!(snap.entries[0].track.artist, "Ayumu Imazu");
        assert_eq!(snap.entries[0].track.duration, 206);
        assert_eq!(
            snap.entries[0].track.meta_get("art"),
            "https://image-cdn-ak.spotifycdn.com/image/ab67616d0000b27395133adae7e60650f2b6b4b9"
        );
    }
}
