//! Spotify と YouTube Music から、利用者が選ぶための候補を取得する。

use std::collections::HashSet;
use std::thread;

use crate::catalog::Catalog;
use crate::protocol::{lyrics_query, Track};
use crate::ytmusic;

fn candidates(tracks: Vec<Track>, provider: &str) -> Vec<Track> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for t in tracks {
        if t.title.trim().is_empty() || t.live || t.unplayable {
            continue;
        }
        let id = if provider == "spotify" {
            t.spotify_id()
        } else {
            t.youtube_id()
        };
        let Some(id) = id else { continue };
        if !seen.insert(id) {
            continue;
        }
        out.push(t);
        if out.len() >= 5 {
            break;
        }
    }
    out
}

pub fn search_candidates<F: FnOnce(Vec<Track>, String) + 'static>(
    catalog: &Catalog,
    track: &Track,
    provider: &str,
    callback: F,
) {
    let mut title = track.title.trim().to_string();
    if title.is_empty() || (provider != "spotify" && provider != "youtube") {
        glib::idle_add_local_once(move || {
            callback(Vec::new(), "曲名がないか、検索先に対応していません。".to_string());
        });
        return;
    }
    let mut artist = track.artist.trim().to_string();
    if track.youtube_id().is_some() && track.spotify_id().is_none() {
        if let Some((a, t)) = lyrics_query(Some(track), "") {
            artist = a;
            title = t;
        }
    }
    let query = format!("{artist} {title}").trim().to_string();
    if provider == "spotify" {
        catalog.search("spotify", &query, 10, false, None, move |res| match res {
            Ok(list) => callback(candidates(list, "spotify"), String::new()),
            Err(resp) => callback(Vec::new(), resp.message()),
        });
        return;
    }

    struct SendCb(Option<Box<dyn FnOnce(Vec<Track>, String) + 'static>>);
    unsafe impl Send for SendCb {}
    let cb_wrap = SendCb(Some(Box::new(callback)));
    let _ = thread::Builder::new()
        .name("yt-track-match".to_string())
        .spawn(move || {
            let res = ytmusic::search_songs(&query, 10);
            glib::idle_add_once(move || {
                let mut w = cb_wrap;
                if let Some(cb) = w.0.take() {
                    match res {
                        Ok(list) => cb(candidates(list, "youtube"), String::new()),
                        Err(_) => cb(
                            Vec::new(),
                            "YouTube検索に失敗しました。ネットワークを確認して再試行してください。"
                                .to_string(),
                        ),
                    }
                }
            });
        });
}
