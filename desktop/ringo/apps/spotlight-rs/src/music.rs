//! Music (cliamp) の IPC クライアント。Python 版 apps/spotlight/music.py の
//! Rust 移植。
//!
//! プロトコルは UNIX ソケット 1 接続 1 往復の改行区切り JSON:
//!   送信 {"cmd": "...", ...}+"\n" → 受信 {"ok": true, ...}\n
//! 公開メソッドは同期。UI スレッドでは呼ばず、検索ワーカーから使う。

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const CONTROLS: [&str; 6] = ["play", "pause", "toggle", "next", "prev", "stop"];

fn default_socket_path() -> String {
    match std::env::var("CLIAMP_MUSIC_SOCKET") {
        Ok(path) if !path.is_empty() => path,
        _ => format!(
            "{}/.config/cliamp/cliamp.sock",
            std::env::var("HOME").unwrap_or_default()
        ),
    }
}

fn default_state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").unwrap_or_default();
    let base = if Path::new(&base).is_absolute() {
        PathBuf::from(base)
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
    };
    base.join("cliamp-music")
}

fn text(value: Option<&Value>) -> String {
    value.and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

fn rows(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(|v| v.as_array())
        .map(|array| array.iter().filter(|item| item.is_object()).cloned().collect())
        .unwrap_or_default()
}

fn fold(value: &str) -> String {
    // Python の unicodedata.normalize("NFKC", ...).casefold() 相当。
    // Rust の NFKC は crate を増やさないため、ここは Nfkc 化せず
    // 大文字小文字だけ揃える (JIS 全角英数字は CLI 側が半角で持つ)。
    value.to_lowercase()
}

fn query(terms: &[String]) -> String {
    terms.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn read_json(path: &Path) -> Value {
    std::fs::read(path)
        .ok()
        .filter(|data| data.len() <= MAX_MESSAGE)
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_else(|| json!({}))
}

fn is_spotify_id(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_youtube_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// URL から (scheme, host, path, query) を素朴に取り出す。
fn split_url(url: &str) -> Option<(&str, &str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .strip_prefix("www.")
        .unwrap_or_else(|| {
            authority
                .rsplit('@')
                .next()
                .unwrap_or(authority)
                .split(':')
                .next()
                .unwrap_or("")
        });
    let without_frag = path_and_query.split('#').next().unwrap_or(path_and_query);
    let (path, query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, q),
        None => (without_frag, ""),
    };
    Some((scheme, host, path, query))
}

/// アルバム画像の URI。Spotify oEmbed / YouTube サムネイル / ローカル cover.*。
pub fn artwork_uri(track: &Value) -> String {
    let meta = track.get("meta").cloned().unwrap_or(json!({}));
    let art = text(meta.get("art")).trim().to_string();
    if art.starts_with("https://") || art.starts_with("http://") || art.starts_with("file://") {
        return art;
    }
    if art.starts_with('/') {
        return format!("file://{art}");
    }
    let path = text(track.get("path"));
    let mut sid = text(meta.get("spotify.id"));
    if let Some(rest) = path.strip_prefix("spotify:track:") {
        sid = rest.to_string();
    }
    if let Some((scheme, host, url_path, url_query)) = split_url(&path) {
        if host == "open.spotify.com" {
            let segments: Vec<&str> = url_path.split('/').collect();
            if let Some(pos) = segments.iter().position(|&s| s == "track") {
                if let Some(&id) = segments.get(pos + 1) {
                    sid = id.to_string();
                }
            }
        }
        if is_spotify_id(&sid) {
            return format!(
                "https://open.spotify.com/oembed?url=https://open.spotify.com/track/{sid}"
            );
        }
        let mut video = String::new();
        if host == "youtu.be" {
            video = url_path
                .trim_start_matches('/')
                .split('/')
                .next()
                .unwrap_or_default()
                .to_string();
        } else if matches!(
            host,
            "youtube.com" | "music.youtube.com" | "m.youtube.com" | "youtube-nocookie.com"
        ) {
            for pair in url_query.split('&') {
                if let Some(val) = pair.strip_prefix("v=") {
                    video = val.to_string();
                    break;
                }
            }
            let segments: Vec<&str> = url_path
                .trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            if segments.len() >= 2 && matches!(segments[0], "shorts" | "embed" | "live" | "v") {
                video = segments[1].to_string();
            }
        }
        if matches!(scheme, "http" | "https") && is_youtube_id(&video) {
            return format!("https://i.ytimg.com/vi/{video}/hqdefault.jpg");
        }
    } else if is_spotify_id(&sid) {
        return format!("https://open.spotify.com/oembed?url=https://open.spotify.com/track/{sid}");
    }

    let local = if let Some(rest) = path.strip_prefix("file://") {
        crate::recent::percent_decode(rest)
    } else {
        path
    };
    let covers = [
        "cover.jpg",
        "cover.png",
        "folder.jpg",
        "folder.png",
        "front.jpg",
        "Cover.jpg",
        "Folder.jpg",
        "AlbumArt.jpg",
    ];
    if Path::new(&local).is_absolute() {
        if let Some(parent) = Path::new(&local).parent() {
            for name in covers {
                let cover = parent.join(name);
                if cover.is_file() {
                    return format!("file://{}", cover.display());
                }
            }
        }
    }
    String::new()
}

pub struct MusicClient {
    socket_path: String,
    state_dir: PathBuf,
    timeout: Duration,
    catalog_timeout: Duration,
    /// providers / playlists の短時間キャッシュ (15 秒)。入力のたびに
    /// カタログを読み直さないため (Python 版 cache_ttl と同じ趣旨)。
    cache: std::sync::Mutex<std::collections::HashMap<String, (Instant, Value)>>,
}

impl Default for MusicClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicClient {
    pub fn new() -> Self {
        MusicClient {
            socket_path: default_socket_path(),
            state_dir: default_state_dir(),
            timeout: Duration::from_secs_f64(3.0),
            catalog_timeout: Duration::from_secs_f64(20.0),
            cache: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn request(&self, command: &str, fields: Value, timeout: Duration) -> Result<Value, String> {
        if command != "status" && !CONTROLS.contains(&command) && fields.get("_").is_none() {
            // fields は cmd 以外の要求フィールド {"provider": ..., ...}
        }
        let mut message = fields.as_object().cloned().unwrap_or_default();
        message.insert("cmd".into(), json!(command));
        let mut data = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        data.push('\n');
        if data.len() > MAX_MESSAGE {
            return Err("ミュージックへの要求が大きすぎます".into());
        }

        let mut stream = UnixStream::connect(&self.socket_path)
            .map_err(|_| "ミュージックの再生サービスに接続できません".to_string())?;
        stream
            .set_write_timeout(Some(timeout))
            .and_then(|()| stream.set_read_timeout(Some(timeout)))
            .map_err(|e| format!("ミュージックとの接続を待ちきれませんでした: {e}"))?;
        stream
            .write_all(data.as_bytes())
            .map_err(|_| "ミュージックの再生サービスに接続できません".to_string())?;

        let mut response = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => return Err("ミュージックとの接続が閉じられました".into()),
                Ok(size) => {
                    response.extend_from_slice(&chunk[..size]);
                    if response.contains(&b'\n') {
                        break;
                    }
                    if response.len() > MAX_MESSAGE {
                        return Err("ミュージックからの応答が大きすぎます".into());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err("ミュージックの応答を待つ時間を超えました".into())
                }
                Err(_) => return Err("ミュージックの再生サービスに接続できません".into()),
            }
        }
        let first = response.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
        let value: Value =
            serde_json::from_slice(first).map_err(|_| "ミュージックの応答を読み取れません".to_string())?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            let detail = value.get("error").and_then(Value::as_str).unwrap_or_default();
            return Err(if detail.is_empty() {
                "ミュージックの操作に失敗しました".into()
            } else {
                detail.to_string()
            });
        }
        Ok(value)
    }

    /// providers / playlists / search など、カタログ系の短時間キャッシュ付き。
    fn catalog(&self, command: &str, fields: Value) -> Result<Value, String> {
        let local = command == "providers"
            || command == "history"
            || fields.get("provider").and_then(Value::as_str) == Some("local");
        let key = format!("{command}{}", fields);
        if let Some((expires, value)) = self.cache.lock().unwrap().get(&key) {
            if *expires > Instant::now() {
                if let Some(error) = value.get("__error").and_then(Value::as_str) {
                    return Err(error.to_string());
                }
                return Ok(value.clone());
            }
        }
        let timeout = if local { self.timeout } else { self.catalog_timeout };
        let result = self.request(command, fields.clone(), timeout);
        let mut guard = self.cache.lock().unwrap();
        let value = match &result {
            Ok(value) => {
                guard.insert(key.clone(), (Instant::now() + Duration::from_secs(15), value.clone()));
                drop(guard);
                Ok(value.clone())
            }
            Err(error) => {
                // 失敗も 30 秒覚える (打鍵ごとに失敗し続けないため)。
                guard.insert(
                    key.clone(),
                    (Instant::now() + Duration::from_secs(30), json!({"__error": error})),
                );
                drop(guard);
                Err(error.clone())
            }
        };
        value
    }

    fn providers(&self) -> Result<Vec<Value>, String> {
        Ok(rows(self.catalog("providers", json!({}))?.get("providers")))
    }

    fn playlists(&self, provider: &str) -> Result<Vec<Value>, String> {
        Ok(rows(
            self.catalog("playlists", json!({"provider": provider}))?
                .get("playlists"),
        ))
    }

    fn imports(&self) -> Value {
        read_json(&self.state_dir.join("spotify-imports.json"))
    }

    fn restore_track(raw: &Value, imports: &Value) -> Value {
        let mut track = raw.clone();
        let path = text(track.get("path"));
        if !path.starts_with("ytsearch1:") {
            return track;
        }
        let sid = text(
            imports
                .get("tracks")
                .and_then(|t| t.get(&path)),
        );
        if !is_spotify_id(&sid) {
            return track;
        }
        let mut meta = track
            .get("meta")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if text(meta.get("spotify.id")).is_empty() {
            meta.insert("spotify.id".into(), json!(sid));
            meta.insert("spotify.bridge".into(), json!("youtube"));
            if let Some(obj) = track.as_object_mut() {
                obj.insert("meta".into(), Value::Object(meta));
            }
        }
        track
    }

    fn library(&self) -> Vec<Value> {
        let mut tracks: Vec<Value> = rows(
            self.catalog("history", json!({"limit": 200}))
                .unwrap_or(json!({}))
                .get("tracks"),
        );
        if let Ok(playlists) = self.playlists("local") {
            let deadline = Instant::now() + self.catalog_timeout;
            for playlist in playlists {
                if Instant::now() >= deadline {
                    break;
                }
                let id = text(playlist.get("id"));
                if id.is_empty() || id == "Recently Played" {
                    continue;
                }
                if let Ok(response) = self.request(
                    "tracks",
                    json!({"provider": "local", "id": id}),
                    self.timeout,
                ) {
                    tracks.extend(rows(response.get("tracks")));
                }
            }
        }
        tracks
    }

    /// 楽曲検索。スコープ (youtube / spotify / library) は Music の設定に
    /// 従う (state.json の search_scope)。
    pub fn search_tracks(&self, terms: &[String], limit: usize) -> Result<Vec<Value>, String> {
        let query = query(terms);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 50);
        let scope = {
            let scope = text(read_json(&self.state_dir.join("state.json")).get("search_scope"));
            if ["youtube", "spotify", "library"].contains(&scope.as_str()) {
                scope
            } else {
                "youtube".to_string()
            }
        };
        let mut remote: Option<Value> = None;
        let mut errors: Vec<String> = Vec::new();
        if scope != "library" {
            match self.catalog(
                "search",
                json!({"provider": scope, "query": query, "limit": limit}),
            ) {
                Ok(response) => remote = Some(response),
                Err(error) => errors.push(error),
            }
        }
        let library = self.library();
        let terms_folded: Vec<String> = fold(&query).split_whitespace().map(str::to_string).collect();
        let first = terms_folded.first().cloned().unwrap_or_default();
        let mut matched: Vec<&Value> = library
            .iter()
            .filter(|track| {
                let haystack = fold(
                    &["title", "artist", "album", "path"]
                        .iter()
                        .map(|key| text(track.get(*key)))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                terms_folded.iter().all(|term| haystack.contains(term))
            })
            .collect();
        matched.sort_by_key(|track| {
            let title = fold(&text(track.get("title")));
            (!title.starts_with(&first), !title.contains(&first))
        });

        let mut candidates: Vec<(Value, &str)> =
            matched.into_iter().cloned().map(|track| (track, "ライブラリ")).collect();
        if let Some(response) = remote {
            let source = if scope == "spotify" { "Spotify" } else { "YouTube" };
            candidates.extend(rows(response.get("tracks")).into_iter().map(|t| (t, source)));
        }

        let imports = self.imports();
        let mut results: Vec<Value> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for (raw, source) in candidates {
            let path = text(raw.get("path"));
            let key = {
                let raw_key = text(raw.get("path_raw"));
                if raw_key.is_empty() { path.clone() } else { raw_key }
            };
            if path.is_empty()
                || seen.contains(&key)
                || raw.get("unplayable").is_some()
                || raw.get("feed").is_some()
                || raw.get("bookmark").is_some()
            {
                continue;
            }
            seen.push(key);
            let track = Self::restore_track(&raw, &imports);
            let title = {
                let t = text(track.get("title"));
                if t.is_empty() {
                    path.rsplit('/').next().unwrap_or(&path).to_string()
                } else {
                    t
                }
            };
            let subtitle = [
                text(track.get("artist")),
                text(track.get("album")),
                source.to_string(),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            results.push(json!({
                "title": title,
                "subtitle": subtitle,
                "artwork": artwork_uri(&track),
                "track": track,
            }));
            if results.len() >= limit {
                break;
            }
        }
        if results.is_empty() && !errors.is_empty() {
            return Err(errors.pop().unwrap());
        }
        Ok(results)
    }

    /// プレイリスト検索。Music のプレイリスト一覧ページと同じ順
    /// (ローカル → 登録プロバイダー)。
    pub fn search_playlists(&self, terms: &[String], limit: usize) -> Result<Vec<Value>, String> {
        let query = query(terms);
        let terms_folded: Vec<String> = fold(&query).split_whitespace().map(str::to_string).collect();
        let providers = match self.providers() {
            Ok(providers) => providers,
            Err(_) => Vec::new(),
        };
        let mut targets = vec![json!({"key": "local", "name": "ライブラリ"})];
        targets.extend(providers.into_iter().filter(|provider| {
            provider.get("playlists").is_some()
                && provider.get("virtual").is_none()
                && provider.get("key").and_then(Value::as_str).is_some_and(|key| key != "local" && key != "radio")
        }));
        let imports = self.imports();
        let mut results: Vec<Value> = Vec::new();
        let mut succeeded = false;
        let mut errors: Vec<String> = Vec::new();
        for provider in targets {
            let key = text(provider.get("key"));
            match self.playlists(&key) {
                Ok(playlists) => {
                    succeeded = true;
                    for playlist in playlists {
                        let id = text(playlist.get("id"));
                        let title = {
                            let name = text(playlist.get("name"));
                            if name.is_empty() { id.clone() } else { name }
                        };
                        if id.is_empty() || !terms_folded.iter().all(|term| fold(&title).contains(term)) {
                            continue;
                        }
                        let count = playlist
                            .get("track_count")
                            .and_then(Value::as_i64)
                            .filter(|count| *count > 0)
                            .unwrap_or(0);
                        let subtitle = [
                            if count > 0 { format!("{count} 曲") } else { String::new() },
                            {
                                let name = text(provider.get("name"));
                                if name.is_empty() { key.clone() } else { name }
                            },
                        ]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                        let artwork = if key == "local" {
                            text(
                                imports
                                    .get("playlists")
                                    .and_then(|pls| pls.get(&id))
                                    .and_then(|rec| rec.get("cover")),
                            )
                        } else if key == "spotify" && is_spotify_id(&id) {
                            format!("https://open.spotify.com/oembed?url=https://open.spotify.com/playlist/{id}")
                        } else {
                            String::new()
                        };
                        results.push(json!({
                            "title": title,
                            "subtitle": subtitle,
                            "artwork": artwork,
                            "provider": key,
                            "id": id,
                        }));
                    }
                }
                Err(error) => errors.push(error),
            }
        }
        if !succeeded && !errors.is_empty() {
            return Err(errors.swap_remove(0));
        }
        let folded_query = fold(&query);
        results.sort_by_key(|item| !fold(&text(item.get("title"))).starts_with(&folded_query));
        results.truncate(limit.clamp(1, 50));
        Ok(results)
    }

    pub fn control(&self, command: &str) -> Result<(), String> {
        if !CONTROLS.contains(&command) {
            return Err("未対応のミュージック操作です".into());
        }
        self.request(command, json!({}), self.timeout)?;
        Ok(())
    }

    /// 行を開く。track は検索時の JSON をそのまま返す (非 UTF-8 含むパスが
    /// ラウンドトリップするため、Python 版も path_raw で同じことをしている)。
    pub fn activate(&self, payload: &Value) -> Result<(), String> {
        match payload.get("kind").and_then(Value::as_str) {
            Some("track") => {
                let track = payload.get("track").cloned().unwrap_or(json!({}));
                if text(track.get("path")).is_empty() {
                    return Err("再生する曲がありません".into());
                }
                self.request(
                    "replace",
                    json!({"tracks": [track], "index": 0, "source": {"name": "Ringo Spotlight"}}),
                    self.timeout,
                )?;
                Ok(())
            }
            Some("playlist") => {
                let provider = text(payload.get("provider"));
                let id = text(payload.get("id"));
                if provider.is_empty() || id.is_empty() {
                    return Err("再生する曲またはプレイリストがありません".into());
                }
                let response = self.request(
                    "tracks",
                    json!({"provider": provider, "id": id}),
                    self.catalog_timeout,
                )?;
                let tracks = rows(response.get("tracks"));
                if tracks.is_empty() {
                    return Err("このプレイリストに曲がありません".into());
                }
                self.request(
                    "replace",
                    json!({
                        "tracks": tracks,
                        "index": 0,
                        "source": {"provider": provider, "id": id, "name": text(payload.get("name"))},
                    }),
                    self.catalog_timeout,
                )?;
                Ok(())
            }
            _ => Err("再生する曲またはプレイリストがありません".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_the_documented_set() {
        assert_eq!(CONTROLS, ["play", "pause", "toggle", "next", "prev", "stop"]);
    }

    #[test]
    fn fold_lowercases_and_query_joins() {
        assert_eq!(fold("Firefox BROWSE"), "firefox browse");
        let terms = vec!["  fire  ".to_string(), "fox".to_string()];
        assert_eq!(query(&terms), "fire fox");
    }

    #[test]
    fn artwork_prefers_meta_art() {
        let track = json!({"meta": {"art": "https://example.test/a.jpg"}, "path": "x"});
        assert_eq!(artwork_uri(&track), "https://example.test/a.jpg");
        let local = json!({"meta": {"art": "/tmp/a.png"}});
        assert_eq!(artwork_uri(&local), "file:///tmp/a.png");
    }

    #[test]
    fn artwork_resolves_spotify_and_youtube() {
        let sp = json!({"path": "spotify:track:4GvJskA0Jn4NorP2YWxuaf"});
        assert_eq!(
            artwork_uri(&sp),
            "https://open.spotify.com/oembed?url=https://open.spotify.com/track/4GvJskA0Jn4NorP2YWxuaf"
        );
        let yt = json!({"path": "https://www.youtube.com/watch?v=dQw4w9WgXcQ"});
        assert_eq!(
            artwork_uri(&yt),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
        let yt_short = json!({"path": "https://youtu.be/dQw4w9WgXcQ"});
        assert_eq!(
            artwork_uri(&yt_short),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
        let restored = MusicClient::restore_track(
            &json!({"path": "ytsearch1:foo bar"}),
            &json!({"tracks": {"ytsearch1:foo bar": "4GvJskA0Jn4NorP2YWxuaf"}}),
        );
        assert_eq!(
            artwork_uri(&restored),
            "https://open.spotify.com/oembed?url=https://open.spotify.com/track/4GvJskA0Jn4NorP2YWxuaf"
        );
    }
}
