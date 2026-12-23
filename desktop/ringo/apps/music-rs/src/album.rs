//! アルバム解決 (ローカル / Spotify / YouTube Music)。

use std::sync::OnceLock;

use regex::Regex;

use crate::local_album::{can_resolve_local, resolve_local_album};
use crate::protocol::Track;
use crate::spotify_import::{
    fetch_list, fetch_text, is_spotify_id, page_user_agent, parse_spotify_url, SpotifyRef,
    FETCH_TIMEOUT,
};
use crate::ytmusic;

pub fn can_resolve_album(track: &Track) -> bool {
    if track.unplayable || track.live {
        return false;
    }
    if is_spotify_id(track.meta_get("spotify.album_id")) {
        return true;
    }
    can_resolve_local(track)
        || (!track.path.is_empty() && (track.spotify_id().is_some() || track.youtube_id().is_some()))
}

fn extract_music_album_meta(html: &str) -> Option<String> {
    static RE_META: OnceLock<Regex> = OnceLock::new();
    static RE_CONTENT: OnceLock<Regex> = OnceLock::new();
    let re_meta = RE_META.get_or_init(|| {
        Regex::new(r#"(?i)<meta\b[^>]*\b(?:name|property)=["']music:album["'][^>]*>"#).unwrap()
    });
    let re_content = RE_CONTENT.get_or_init(|| Regex::new(r#"(?i)\bcontent=["']([^"']*)["']"#).unwrap());
    let tag = re_meta.find(html)?;
    let caps = re_content.captures(tag.as_str())?;
    Some(caps[1].to_string())
}

fn resolve_spotify_ref(track: &Track) -> Result<SpotifyRef, String> {
    let aid = track.meta_get("spotify.album_id");
    if is_spotify_id(aid) {
        return Ok(SpotifyRef::new("album", aid));
    }
    let sid = track
        .spotify_id()
        .ok_or_else(|| "アルバムを特定できません".to_string())?;
    let url = format!("https://open.spotify.com/track/{sid}");
    let html = fetch_text(&url, &page_user_agent(), FETCH_TIMEOUT)
        .map_err(|_| "Spotify ページの取得に失敗しました".to_string())?;
    let album_url = extract_music_album_meta(&html)
        .ok_or_else(|| "アルバム情報を特定できません".to_string())?;
    let r = parse_spotify_url(&album_url).map_err(|_| "アルバム URL が不正です".to_string())?;
    if r.kind != "album" {
        return Err("アルバムではありません".to_string());
    }
    Ok(r)
}

pub fn resolve_album(track: &Track) -> Result<Vec<Track>, String> {
    if can_resolve_local(track) {
        return resolve_local_album(track);
    }
    if let Some(vid) = track.youtube_id() {
        if track.spotify_id().is_none() {
            return ytmusic::resolve_youtube_album(&vid);
        }
    }
    let r = resolve_spotify_ref(track)?;
    let listed = fetch_list(&r).map_err(|e| e.message)?;
    if listed.id != r.id
        || listed.kind != "album"
        || listed.truncated
        || listed.skipped > 0
        || listed.tracks.is_empty()
    {
        return Err("アルバムを正しく取得できませんでした".to_string());
    }
    if let Some(sid) = track.spotify_id() {
        if !listed.tracks.iter().any(|t| t.spotify_id().as_deref() == Some(sid.as_str())) {
            return Err("アルバムを正しく取得できませんでした".to_string());
        }
    }
    Ok(listed.tracks)
}
