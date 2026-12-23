//! 再生中のローカル音源と同じリリースの曲を、アルバムのフォルダから順に読み込む。

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use lofty::prelude::*;
use lofty::probe::Probe;
use regex::Regex;
use url::Url;

use crate::protocol::Track;

const AUDIO_SUFFIXES: &[&str] = &[
    "mp3", "wav", "flac", "ogg", "m4a", "mp4", "aac", "aacp", "m4b", "alac", "wma", "opus", "webm",
];

fn re_disc() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:cd|disc|disk)[\s._-]*(\d{1,3})$").unwrap())
}

fn has_audio_suffix(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_SUFFIXES.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn can_resolve_local(track: &Track) -> bool {
    if !track.is_local_file() || track.live || track.stream || track.unplayable {
        return false;
    }
    if track.path.starts_with("file://") {
        let Ok(parts) = Url::parse(&track.path) else {
            return false;
        };
        let host = parts.host_str().unwrap_or("");
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return false;
        }
    }
    let Some(p) = track.local_path() else {
        return false;
    };
    p.is_absolute() && has_audio_suffix(&p)
}

fn album_directories(current: &Path) -> Vec<PathBuf> {
    let Some(parent) = current.parent() else {
        return Vec::new();
    };
    let parent_name = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let root = if re_disc().is_match(parent_name) {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    };
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_symlink() || !p.is_dir() {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                if re_disc().is_match(name) {
                    dirs.push(p);
                }
            }
        }
    }
    dirs
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleaseKey {
    album: String,
    album_artists: Vec<String>,
    mbid: String,
    date: String,
}

fn read_track(path: &Path) -> Option<(ReleaseKey, u32, u32, Track)> {
    if path.is_symlink() || !path.is_file() || !has_audio_suffix(path) {
        return None;
    }
    let tagged = Probe::open(path).ok()?.read().ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let duration = tagged.properties().duration().as_secs() as i64;

    let artist = tag.artist().map(|s| s.trim().to_string()).unwrap_or_default();
    let album = tag.album().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut album_artists: Vec<String> = tag
        .get_strings(&ItemKey::AlbumArtist)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if album_artists.is_empty() && !artist.is_empty() {
        album_artists.push(artist.clone());
    }
    if album.is_empty() || album_artists.is_empty() {
        return None;
    }
    let mbid = tag
        .get_string(&ItemKey::MusicBrainzReleaseId)
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let date = tag
        .get_string(&ItemKey::RecordingDate)
        .or_else(|| tag.get_string(&ItemKey::Year))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let key = ReleaseKey {
        album: album.to_lowercase(),
        album_artists: album_artists.iter().map(|a| a.to_lowercase()).collect(),
        mbid,
        date,
    };

    let mut disc = tag.disk().unwrap_or(0);
    if disc == 0 {
        if let Some(pname) = path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) {
            if let Some(caps) = re_disc().captures(pname) {
                disc = caps[1].parse().unwrap_or(1);
            } else {
                disc = 1;
            }
        } else {
            disc = 1;
        }
    }
    let track_no = tag.track().unwrap_or(0);

    let raw = path.as_os_str().as_bytes();
    let display = String::from_utf8_lossy(raw).into_owned();
    let raw64 = if std::str::from_utf8(raw).is_err() {
        base64::engine::general_purpose::STANDARD.encode(raw)
    } else {
        String::new()
    };
    let title = tag
        .title()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            Path::new(&display)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string()
        });

    let track = Track {
        path: display,
        path_raw: raw64,
        title,
        artist,
        album,
        track_number: track_no as i64,
        duration,
        ..Default::default()
    };
    Some((key, disc, track_no, track))
}

pub fn resolve_local_album(track: &Track) -> Result<Vec<Track>, String> {
    if !can_resolve_local(track) {
        return Err("ローカルファイルとして解決できません".to_string());
    }
    let current = track
        .local_path()
        .ok_or_else(|| "ローカルファイルとして解決できません".to_string())?;
    if current.parent().map(|p| p.is_symlink()).unwrap_or(false) {
        return Err("リンク先のフォルダからはアルバムを追加できません".to_string());
    }
    let (target_key, _, _, _) = read_track(&current)
        .ok_or_else(|| "音源のアルバム名とアルバムアーティストを確認できませんでした".to_string())?;

    let mut matched: Vec<(u32, u32, String, Track)> = Vec::new();
    for dir in album_directories(&current) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if let Some((key, disc, num, tr)) = read_track(&p) {
                if key == target_key {
                    let fname = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    matched.push((disc, num, fname, tr));
                }
            }
        }
    }
    if matched.is_empty() {
        return Err("同じアルバムの曲が見つかりませんでした".to_string());
    }
    matched.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    Ok(matched.into_iter().map(|(_, _, _, t)| t).collect())
}
