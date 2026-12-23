//! YouTube Music InnerTube API クライアント (ytmusicapi の Rust 置換)。
//!
//! 以下の 3 つの用途を担う:
//! 1. 曲検索 (`search_songs`)
//! 2. 動画 ID からアルバム ID を解決し、アルバム全曲を取得 (`get_album_by_video`)
//! 3. プレイリストを YouTube Music ライブラリへ保存 (`rate_playlist_like` + `has_library_playlist`)

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::protocol::{youtube_id_of, Track};

const INNERTUBE_BASE: &str = "https://music.youtube.com/youtubei/v1";
const CLIENT_NAME: &str = "WEB_REMIX";
const CLIENT_VERSION: &str = "1.20250101.01.00";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:128.0) Gecko/20100101 Firefox/128.0";

fn yt_context() -> Value {
    json!({
        "client": {
            "clientName": CLIENT_NAME,
            "clientVersion": CLIENT_VERSION,
            "hl": "ja",
            "gl": "JP"
        }
    })
}

fn post_innertube(endpoint: &str, body: Value, bearer_token: Option<&str>) -> Result<Value, String> {
    let url = format!("{INNERTUBE_BASE}/{endpoint}?prettyPrint=false");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .redirects(0)
        .build();
    let mut req = agent
        .post(&url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "*/*")
        .set("Content-Type", "application/json")
        .set("Origin", "https://music.youtube.com")
        .set("Referer", "https://music.youtube.com/")
        .set("X-YouTube-Client-Name", "67")
        .set("X-YouTube-Client-Version", CLIENT_VERSION);
    if let Some(tok) = bearer_token {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        req = req
            .set("Authorization", &format!("Bearer {tok}"))
            .set("X-Goog-Request-Time", &now.to_string());
    }
    let resp = req
        .send_json(body)
        .map_err(|e| format!("YouTube Music への接続に失敗しました: {e}"))?;
    resp.into_json::<Value>()
        .map_err(|e| format!("YouTube Music の応答を読めません: {e}"))
}

fn parse_duration_text(text: &str) -> i64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(secs) = trimmed.parse::<i64>() {
        return secs.max(0);
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return 0;
    }
    let mut total: i64 = 0;
    for p in parts {
        let Ok(n) = p.parse::<i64>() else {
            return 0;
        };
        total = total * 60 + n;
    }
    total
}

fn collect_runs_text(val: &Value) -> String {
    val.get("runs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
}

/// YouTube Music で曲 (filter="songs") を検索する。
pub fn search_songs(query: &str, limit: usize) -> Result<Vec<Track>, String> {
    let body = json!({
        "context": yt_context(),
        "query": query,
        "params": "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D"
    });
    let root = post_innertube("search", body, None)?;
    let mut tracks = Vec::new();
    collect_search_renderers(&root, &mut tracks, limit);
    Ok(tracks)
}

fn collect_search_renderers(val: &Value, out: &mut Vec<Track>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(renderer) = map.get("musicResponsiveListItemRenderer") {
                if let Some(track) = parse_song_renderer(renderer) {
                    out.push(track);
                    if out.len() >= limit {
                        return;
                    }
                }
            }
            for v in map.values() {
                collect_search_renderers(v, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_search_renderers(v, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn parse_song_renderer(renderer: &Value) -> Option<Track> {
    let video_id = renderer
        .pointer("/playlistItemData/videoId")
        .or_else(|| {
            renderer.pointer(
                "/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId",
            )
        })
        .and_then(Value::as_str)?
        .trim();
    if video_id.len() != 11
        || youtube_id_of(&format!("https://music.youtube.com/watch?v={video_id}")).as_deref()
            != Some(video_id)
    {
        return None;
    }
    let flex = renderer.get("flexColumns").and_then(Value::as_array)?;
    let title = flex
        .first()
        .and_then(|c| c.pointer("/musicResponsiveListItemFlexColumnRenderer/text"))
        .map(collect_runs_text)
        .unwrap_or_default();
    if title.trim().is_empty() {
        return None;
    }
    let mut artists = Vec::new();
    let mut album = String::new();
    let mut duration = 0;
    if let Some(runs) = flex
        .get(1)
        .and_then(|c| c.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs"))
        .and_then(Value::as_array)
    {
        for r in runs {
            let text = r.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if text.is_empty() || text == "•" || text == "・" || text == "," || text == "&" {
                continue;
            }
            let page_type = r
                .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                .and_then(Value::as_str)
                .unwrap_or("");
            if page_type == "MUSIC_PAGE_TYPE_ALBUM" {
                album = text.to_string();
            } else if page_type == "MUSIC_PAGE_TYPE_ARTIST" {
                artists.push(text.to_string());
            } else if text.contains(':') && parse_duration_text(text) > 0 {
                duration = parse_duration_text(text);
            }
        }
        if artists.is_empty() {
            if let Some(first) = runs
                .first()
                .and_then(|r| r.get("text"))
                .and_then(Value::as_str)
            {
                let t = first.trim();
                if !t.is_empty() && t != "曲" && t != "Song" {
                    artists.push(t.to_string());
                }
            }
        }
    }
    Some(Track {
        path: format!("https://music.youtube.com/watch?v={video_id}"),
        title: title.trim().to_string(),
        artist: artists.join(", "),
        album,
        duration,
        ..Default::default()
    })
}

/// 動画 ID からウォッチプレイリスト経由でアルバム ID を取得し、そのアルバムの全曲を返す。
pub fn resolve_youtube_album(video_id: &str) -> Result<Vec<Track>, String> {
    let next_body = json!({
        "context": yt_context(),
        "videoId": video_id,
        "playlistId": format!("RDAMVM{video_id}"),
        "enablePersistentPlaylistPanel": true,
        "isAudioOnly": true
    });
    let next_root = post_innertube("next", next_body, None)
        .map_err(|_| "YouTube アルバムの取得に失敗しました".to_string())?;
    let album_id = find_album_browse_id(&next_root, video_id)
        .ok_or_else(|| "アルバム ID がありません".to_string())?;

    let browse_body = json!({
        "context": yt_context(),
        "browseId": album_id
    });
    let album_root = post_innertube("browse", browse_body, None)
        .map_err(|_| "YouTube アルバムの取得に失敗しました".to_string())?;

    let album_title = album_root
        .pointer("/header/musicDetailHeaderRenderer/title")
        .or_else(|| album_root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/title"))
        .map(collect_runs_text)
        .unwrap_or_default();
    let album_artist = album_root
        .pointer("/header/musicDetailHeaderRenderer/subtitle")
        .or_else(|| album_root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/straplineTextOne"))
        .map(collect_runs_text)
        .unwrap_or_default();

    let mut raw_tracks = Vec::new();
    collect_search_renderers(&album_root, &mut raw_tracks, 200);
    if raw_tracks.is_empty() {
        return Err("トラックがありません".to_string());
    }
    let out: Vec<Track> = raw_tracks
        .into_iter()
        .enumerate()
        .map(|(idx, mut t)| {
            if t.album.is_empty() {
                t.album = album_title.clone();
            }
            if t.artist.is_empty() {
                t.artist = album_artist.clone();
            }
            t.track_number = (idx + 1) as i64;
            t.stream = true;
            t
        })
        .collect();
    Ok(out)
}

fn find_album_browse_id(val: &Value, video_id: &str) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(panel) = map.get("playlistPanelVideoRenderer") {
                if panel.get("videoId").and_then(Value::as_str) == Some(video_id) {
                    if let Some(runs) = panel
                        .pointer("/longBylineText/runs")
                        .and_then(Value::as_array)
                    {
                        for r in runs {
                            let pt = r
                                .pointer("/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                                .and_then(Value::as_str);
                            if pt == Some("MUSIC_PAGE_TYPE_ALBUM") {
                                if let Some(bid) = r
                                    .pointer("/navigationEndpoint/browseEndpoint/browseId")
                                    .and_then(Value::as_str)
                                {
                                    return Some(bid.to_string());
                                }
                            }
                        }
                    }
                }
            }
            for v in map.values() {
                if let Some(found) = find_album_browse_id(v, video_id) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(found) = find_album_browse_id(v, video_id) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// プレイリストを YouTube Music のライブラリに保存し、保存を確認する。
pub fn save_playlist_to_library(playlist_id: &str, access_token: &str) -> Result<(), String> {
    let like_body = json!({
        "context": yt_context(),
        "target": {
            "playlistId": playlist_id
        }
    });
    let resp = post_innertube("like/like", like_body, Some(access_token))
        .map_err(|_| "YouTube Music で保存結果を確認してください".to_string())?;
    if resp.get("error").is_some() {
        return Err("YouTube Music で保存結果を確認してください".to_string());
    }

    let browse_body = json!({
        "context": yt_context(),
        "browseId": "FEmusic_liked_playlists"
    });
    let lib = post_innertube("browse", browse_body, Some(access_token))
        .map_err(|_| "YouTube Music で保存結果を確認してください".to_string())?;
    if contains_playlist_id(&lib, playlist_id) {
        Ok(())
    } else {
        Err("YouTube Music で保存結果を確認してください".to_string())
    }
}

fn contains_playlist_id(val: &Value, playlist_id: &str) -> bool {
    match val {
        Value::String(s) => s == playlist_id || *s == format!("VL{playlist_id}"),
        Value::Object(map) => map.values().any(|v| contains_playlist_id(v, playlist_id)),
        Value::Array(arr) => arr.iter().any(|v| contains_playlist_id(v, playlist_id)),
        _ => false,
    }
}
