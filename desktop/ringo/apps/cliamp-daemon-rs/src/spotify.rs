//! Spotify OAuth2 (refresh / PKCE) と Web API クライアント。

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::{atomic_write_private, AppPaths};
use crate::protocol::{PlaylistHit, PlaylistInfo, Track};

pub const DEFAULT_SPOTIFY_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT_URI: &str = "http://127.0.0.1:19872/login";
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const AUTH_URL: &str = "https://accounts.spotify.com/authorize";
const API_BASE: &str = "https://api.spotify.com/v1";
const OAUTH_SCOPES: &str = "user-read-private user-read-email playlist-read-private playlist-read-collaborative playlist-modify-public playlist-modify-private user-library-read user-library-modify user-read-playback-position streaming";
const SPOTIFY_SEARCH_PAGE_LIMIT: usize = 10;
const SPOTIFY_SEARCH_MAX_PAGES: usize = 5;

#[derive(Clone, Debug)]
pub enum SpotifyError {
    NeedsAuth(String),
    Message(String),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredCredentials {
    #[serde(default)]
    username: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    data: Value,
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

pub struct SpotifyClient {
    paths: AppPaths,
    configured_client_id: Mutex<String>,
    cache: Mutex<Option<CachedToken>>,
    creds_lock: Mutex<()>,
    oauth_cancel: Arc<AtomicBool>,
    oauth_in_progress: Arc<AtomicBool>,
}

impl SpotifyClient {
    pub fn new(paths: AppPaths, configured_client_id: &str) -> Self {
        Self {
            paths,
            configured_client_id: Mutex::new(configured_client_id.trim().to_string()),
            cache: Mutex::new(None),
            creds_lock: Mutex::new(()),
            oauth_cancel: Arc::new(AtomicBool::new(false)),
            oauth_in_progress: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn effective_client_id(&self) -> String {
        let custom = self.configured_client_id.lock().unwrap();
        if custom.is_empty() {
            DEFAULT_SPOTIFY_CLIENT_ID.to_string()
        } else {
            custom.clone()
        }
    }

    pub fn set_client_id(&self, configured: &str) {
        *self.configured_client_id.lock().unwrap() = configured.trim().to_string();
        *self.cache.lock().unwrap() = None;
    }

    pub fn status(&self) -> Value {
        let custom = self.configured_client_id.lock().unwrap().clone();
        let creds = self.load_creds();
        let connected = creds
            .as_ref()
            .map(|c| !c.refresh_token.trim().is_empty())
            .unwrap_or(false);
        let username = creds.map(|c| c.username).unwrap_or_default();
        json!({
            "connected": connected,
            "username": username,
            "custom_client_id": custom,
            "using_default_client_id": custom.is_empty(),
            "redirect_uri": REDIRECT_URI,
            "oauth_in_progress": self.oauth_in_progress.load(Ordering::SeqCst),
        })
    }

    pub fn cancel_connect(&self) {
        self.oauth_cancel.store(true, Ordering::SeqCst);
    }

    pub fn disconnect(&self) -> Result<(), String> {
        *self.cache.lock().unwrap() = None;
        let _lock = self.creds_lock.lock().unwrap();
        match std::fs::remove_file(self.paths.spotify_creds_json()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("spotify_credentials.json 削除失敗: {e}")),
        }
    }

    pub fn test_connection(&self) -> Result<Value, SpotifyError> {
        let me = self.api_get("/me")?;
        let username = me["id"].as_str().unwrap_or("").to_string();
        let display_name = me["display_name"].as_str().unwrap_or("").to_string();
        let product = me["product"].as_str().unwrap_or("").to_string();
        if !username.is_empty() {
            let _lock = self.creds_lock.lock().unwrap();
            if let Some(mut creds) = self.load_creds() {
                if creds.username != username {
                    creds.username = username.clone();
                    let _ = self.save_creds(&creds);
                }
            }
        }
        Ok(json!({
            "username": username,
            "display_name": display_name,
            "product": product,
        }))
    }

    fn load_creds(&self) -> Option<StoredCredentials> {
        let raw = std::fs::read_to_string(self.paths.spotify_creds_json()).ok()?;
        serde_json::from_str::<StoredCredentials>(&raw).ok()
    }

    fn save_creds(&self, creds: &StoredCredentials) -> Result<(), String> {
        let json_bytes = serde_json::to_vec_pretty(creds)
            .map_err(|e| format!("spotify_credentials.json 変換失敗: {e}"))?;
        atomic_write_private(&self.paths.spotify_creds_json(), &json_bytes)
    }

    fn access_token(&self) -> Result<String, SpotifyError> {
        {
            let guard = self.cache.lock().unwrap();
            if let Some(ref cached) = *guard {
                if Instant::now() + Duration::from_secs(30) < cached.expires_at {
                    return Ok(cached.access_token.clone());
                }
            }
        }

        let _lock = self.creds_lock.lock().unwrap();
        let mut creds = self.load_creds().ok_or_else(|| {
            SpotifyError::NeedsAuth(
                "Spotify アカウントが未連携です。ログインしてください".to_string(),
            )
        })?;
        if creds.refresh_token.trim().is_empty() {
            return Err(SpotifyError::NeedsAuth(
                "Spotify の Refresh Token がありません。再ログインしてください".to_string(),
            ));
        }

        let client_id = self.effective_client_id();
        let resp = ureq::post(TOKEN_URL)
            .set("Accept", "application/json")
            .send_form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", creds.refresh_token.trim()),
                ("client_id", &client_id),
            ]);

        let token_val: Value = match resp {
            Ok(r) => r
                .into_json()
                .map_err(|e| SpotifyError::Message(format!("Spotify トークン JSON 異常: {e}")))?,
            Err(ureq::Error::Status(code, r)) => {
                let txt = r.into_string().unwrap_or_default();
                if code == 400 || code == 401 || txt.contains("invalid_grant") {
                    return Err(SpotifyError::NeedsAuth(
                        "Spotify の認証期限が切れました。再度ログインしてください".to_string(),
                    ));
                }
                return Err(SpotifyError::Message(format!(
                    "Spotify トークン更新失敗 ({code}): {txt}"
                )));
            }
            Err(e) => {
                return Err(SpotifyError::Message(format!(
                    "Spotify トークン更新通信失敗: {e}"
                )));
            }
        };

        let access = token_val["access_token"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if access.is_empty() {
            return Err(SpotifyError::NeedsAuth(
                "Spotify access_token が取得できませんでした".to_string(),
            ));
        }
        if let Some(new_rt) = token_val["refresh_token"].as_str() {
            if !new_rt.trim().is_empty() && new_rt != creds.refresh_token {
                creds.refresh_token = new_rt.trim().to_string();
                let _ = self.save_creds(&creds);
            }
        }
        let expires_in = token_val["expires_in"].as_u64().unwrap_or(3600);
        let mut guard = self.cache.lock().unwrap();
        *guard = Some(CachedToken {
            access_token: access.clone(),
            expires_at: Instant::now() + Duration::from_secs(expires_in),
        });
        Ok(access)
    }

    fn api_get(&self, path_and_query: &str) -> Result<Value, SpotifyError> {
        let token = self.access_token()?;
        let url = format!("{API_BASE}{path_and_query}");
        match ureq::get(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Accept", "application/json")
            .call()
        {
            Ok(r) => r
                .into_json()
                .map_err(|e| SpotifyError::Message(format!("Spotify JSON 異常: {e}"))),
            Err(ureq::Error::Status(401, _)) => {
                *self.cache.lock().unwrap() = None;
                let token2 = self.access_token()?;
                ureq::get(&url)
                    .set("Authorization", &format!("Bearer {token2}"))
                    .set("Accept", "application/json")
                    .call()
                    .map_err(|e| SpotifyError::Message(format!("Spotify API エラー: {e}")))?
                    .into_json()
                    .map_err(|e| SpotifyError::Message(format!("Spotify JSON 異常: {e}")))
            }
            Err(ureq::Error::Status(429, r)) => {
                let retry = r.header("Retry-After").unwrap_or("30");
                let secs: u64 = retry.trim().parse().unwrap_or(30);
                Err(SpotifyError::Message(format!(
                    "spotify: web api rate-limited on {path_and_query}; retry after {secs}s"
                )))
            }
            Err(ureq::Error::Status(403, r)) => {
                let body = r.into_string().unwrap_or_default();
                if path_and_query.starts_with("/playlists/")
                    && (path_and_query.contains("/items") || path_and_query.contains("/tracks"))
                {
                    Err(SpotifyError::Message(
                        "spotify: playlist not accessible: only playlists you own or collaborate on can be loaded"
                            .to_string(),
                    ))
                } else {
                    Err(SpotifyError::Message(format!(
                        "spotify: web api http status 403 Forbidden on {path_and_query}: {body}"
                    )))
                }
            }
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(SpotifyError::Message(format!(
                    "spotify: web api ({code}) on {path_and_query}: {body}"
                )))
            }
            Err(e) => Err(SpotifyError::Message(format!("spotify: 通信エラー: {e}"))),
        }
    }

    fn send_write_once(
        method: &str,
        url: &str,
        token: &str,
        json_body: Option<&Value>,
    ) -> Result<ureq::Response, ureq::Error> {
        let req = ureq::request(method, url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Accept", "application/json");
        match json_body {
            Some(v) => req.send_json(v.clone()),
            None if method.eq_ignore_ascii_case("PUT") || method.eq_ignore_ascii_case("POST") => {
                req.set("Content-Length", "0").send_bytes(&[])
            }
            None => req.call(),
        }
    }

    fn api_write_json(
        &self,
        method: &str,
        path: &str,
        json_body: Option<Value>,
    ) -> Result<Value, SpotifyError> {
        let token = self.access_token()?;
        let url = format!("{API_BASE}{path}");
        let resp = match Self::send_write_once(method, &url, &token, json_body.as_ref()) {
            Err(ureq::Error::Status(401, _)) => {
                *self.cache.lock().unwrap() = None;
                let token2 = self.access_token()?;
                Self::send_write_once(method, &url, &token2, json_body.as_ref())
            }
            other => other,
        };
        match resp {
            Ok(r) => Ok(r.into_json().unwrap_or(Value::Null)),
            Err(ureq::Error::Status(401, _)) => Err(SpotifyError::NeedsAuth(
                "spotify: 認証が必要です".to_string(),
            )),
            Err(ureq::Error::Status(code, r)) => Err(SpotifyError::Message(format!(
                "spotify: API ({code}) 失敗: {}",
                r.into_string().unwrap_or_default()
            ))),
            Err(e) => Err(SpotifyError::Message(format!("spotify: API 通信失敗: {e}"))),
        }
    }

    fn api_write(&self, method: &str, path: &str, json_body: Option<Value>) -> Result<(), SpotifyError> {
        self.api_write_json(method, path, json_body).map(|_| ())
    }

    pub fn playlists(&self) -> Result<Vec<PlaylistInfo>, SpotifyError> {
        let mut out = Vec::new();
        let liked_count = self
            .api_get("/me/tracks?limit=1")
            .ok()
            .and_then(|v| v["total"].as_i64())
            .unwrap_or(0);
        out.push(PlaylistInfo {
            id: "liked".to_string(),
            name: "Liked Songs".to_string(),
            section: "Library".to_string(),
            track_count: liked_count,
            duration: 0,
            ..Default::default()
        });

        let mut offset = 0usize;
        for _ in 0..4 {
            let v = self.api_get(&format!("/me/playlists?limit=50&offset={offset}"))?;
            let items = v["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                break;
            }
            for item in &items {
                let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let name = item["name"].as_str().unwrap_or(id).to_string();
                let track_count = playlist_total_count(item);
                let owner = item["owner"]["display_name"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let image = first_image_url(&item["images"]);
                out.push(PlaylistInfo {
                    id: id.to_string(),
                    name,
                    section: String::new(),
                    track_count,
                    duration: 0,
                    owner,
                    image,
                });
            }
            if v["next"].is_null() {
                break;
            }
            offset += items.len();
        }
        Ok(out)
    }

    pub fn tracks(&self, id: &str) -> Result<Vec<Track>, SpotifyError> {
        let clean = id.trim();
        let mut tracks = Vec::new();
        if clean == "liked" {
            let mut offset = 0usize;
            for _ in 0..6 {
                let v = self.api_get(&format!("/me/tracks?limit=50&offset={offset}"))?;
                let items = v["items"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    break;
                }
                for item in &items {
                    if let Some(tr) = extract_playlist_item_track(item) {
                        tracks.push(tr);
                    }
                }
                if v["next"].is_null() {
                    break;
                }
                offset += items.len();
            }
            return Ok(tracks);
        }

        if let Some(alb_id) = clean.strip_prefix("album:") {
            let alb = self.api_get(&format!("/albums/{alb_id}"))?;
            let alb_name = alb["name"].as_str().unwrap_or("").to_string();
            let alb_art = first_image_url(&alb["images"]);
            let items = alb["tracks"]["items"].as_array().cloned().unwrap_or_default();
            for item in &items {
                if let Some(mut tr) = parse_spotify_track(item, &alb_art) {
                    if tr.album.is_empty() {
                        tr.album = alb_name.clone();
                    }
                    tracks.push(tr);
                }
            }
            return Ok(tracks);
        }

        let pl_id = clean.strip_prefix("playlist:").unwrap_or(clean);
        let mut offset = 0usize;
        for _ in 0..6 {
            let v = self.api_get(&format!("/playlists/{pl_id}/items?limit=50&offset={offset}"))?;
            let items = v["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                break;
            }
            for item in &items {
                if let Some(tr) = extract_playlist_item_track(item) {
                    tracks.push(tr);
                }
            }
            if v["next"].is_null() {
                break;
            }
            offset += items.len();
        }
        Ok(tracks)
    }

    pub fn search_tracks(&self, query: &str, limit: usize) -> Result<Vec<Track>, SpotifyError> {
        let q = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
        let target = limit.clamp(1, 50);
        paginate_spotify_search(
            target,
            "tracks",
            |page_lim, offset| self.api_get(&spotify_search_path(&q, "track", page_lim, offset)),
            |item| {
                let tr = parse_spotify_track(item, "")?;
                let id = tr
                    .meta
                    .get("spotify.id")
                    .cloned()
                    .unwrap_or_else(|| tr.path.clone());
                Some((id, tr))
            },
        )
    }

    pub fn search_playlists(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PlaylistHit>, SpotifyError> {
        let q = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
        let target = limit.clamp(1, 30);
        paginate_spotify_search(
            target,
            "playlists",
            |page_lim, offset| {
                self.api_get(&spotify_search_path(&q, "playlist", page_lim, offset))
            },
            |item| {
                if item.is_null() {
                    return None;
                }
                let id = item["id"].as_str().filter(|s| !s.is_empty())?;
                Some((
                    id.to_string(),
                    PlaylistHit {
                        provider: "spotify".to_string(),
                        id: id.to_string(),
                        name: item["name"].as_str().unwrap_or(id).to_string(),
                        owner: item["owner"]["display_name"]
                            .as_str()
                            .unwrap_or("")
                            .to_string(),
                        track_count: playlist_total_count(item),
                        image: first_image_url(&item["images"]),
                    },
                ))
            },
        )
    }

    pub fn destinations(&self) -> Result<Vec<Value>, SpotifyError> {
        let me = self.api_get("/me")?;
        let my_id = me["id"].as_str().unwrap_or("").to_string();
        let mut out = Vec::new();
        let mut offset = 0usize;
        for _ in 0..4 {
            let v = self.api_get(&format!("/me/playlists?limit=50&offset={offset}"))?;
            let items = v["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                break;
            }
            for item in &items {
                let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let owner_id = item["owner"]["id"].as_str().unwrap_or("");
                let collaborative = item["collaborative"].as_bool().unwrap_or(false);
                if (!my_id.is_empty() && owner_id == my_id) || collaborative {
                    out.push(json!({
                        "id": id,
                        "name": item["name"].as_str().unwrap_or(id),
                    }));
                }
            }
            if v["next"].is_null() {
                break;
            }
            offset += items.len();
        }
        Ok(out)
    }

    pub fn create_playlist(&self, name: &str) -> Result<String, SpotifyError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(SpotifyError::Message("spotify: プレイリスト名が空です".to_string()));
        }
        let created = self.api_write_json(
            "POST",
            "/me/playlists",
            Some(json!({ "name": trimmed, "public": false })),
        )?;
        let id = created["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                SpotifyError::Message("spotify: 作成したプレイリストの ID が取得できません".to_string())
            })?;
        Ok(id.to_string())
    }

    pub fn save_tracks(&self, dest_id: &str, track_uris_or_ids: &[String]) -> Result<usize, SpotifyError> {
        let mut ids = Vec::new();
        let mut uris = Vec::new();
        for raw in track_uris_or_ids {
            let id = raw
                .trim()
                .strip_prefix("spotify:track:")
                .unwrap_or(raw.trim())
                .to_string();
            if !id.is_empty() {
                uris.push(format!("spotify:track:{id}"));
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err(SpotifyError::Message("spotify: 保存対象の曲がありません".to_string()));
        }
        if dest_id == "liked" {
            for chunk in uris.chunks(40) {
                self.api_write("PUT", &me_library_path(chunk), None)?;
            }
        } else {
            for chunk in uris.chunks(100) {
                self.api_write(
                    "POST",
                    &format!("/playlists/{dest_id}/items"),
                    Some(json!({ "uris": chunk })),
                )?;
            }
        }
        Ok(ids.len())
    }

    pub fn save_playlist_to_library(&self, id: &str) -> Result<(), SpotifyError> {
        let clean = id.trim();
        let uri = if let Some(alb) = clean
            .strip_prefix("spotify:album:")
            .or_else(|| clean.strip_prefix("album:"))
        {
            format!("spotify:album:{alb}")
        } else {
            let pl = clean
                .strip_prefix("spotify:playlist:")
                .or_else(|| clean.strip_prefix("playlist:"))
                .unwrap_or(clean);
            format!("spotify:playlist:{pl}")
        };
        self.api_write("PUT", &me_library_path(&[uri]), None)
    }

    pub fn connect_playback_pkce(&self) -> Result<Value, String> {
        if self
            .oauth_in_progress
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("すでに Spotify のログイン待機中です".to_string());
        }
        struct OAuthInProgressGuard<'a>(&'a AtomicBool);
        impl Drop for OAuthInProgressGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _guard = OAuthInProgressGuard(&self.oauth_in_progress);
        self.oauth_cancel.store(false, Ordering::SeqCst);

        let client_id = self.effective_client_id();
        let mut verifier_raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut verifier_raw);
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_raw);
        let challenge =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        let mut state_raw = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut state_raw);
        let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(state_raw);

        let listener = TcpListener::bind("127.0.0.1:19872")
            .map_err(|e| format!("OAuth コールバック待機ポート (19872) を開けません: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("OAuth ソケット設定失敗: {e}"))?;

        let auth_url = format!(
            "{AUTH_URL}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}&code_challenge_method=S256&code_challenge={}",
            utf8_percent_encode(&client_id, NON_ALPHANUMERIC),
            utf8_percent_encode(REDIRECT_URI, NON_ALPHANUMERIC),
            utf8_percent_encode(OAUTH_SCOPES, NON_ALPHANUMERIC),
            utf8_percent_encode(&state, NON_ALPHANUMERIC),
            utf8_percent_encode(&challenge, NON_ALPHANUMERIC),
        );

        Command::new("xdg-open")
            .arg(&auth_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("ブラウザを開けませんでした: {e}"))?;

        let deadline = Instant::now() + Duration::from_secs(240);
        let code = loop {
            if self.oauth_cancel.load(Ordering::SeqCst) {
                return Err("Spotify ログインをキャンセルしました".to_string());
            }
            if Instant::now() >= deadline {
                return Err("Spotify ログインがタイムアウトしました".to_string());
            }
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(e) => return Err(format!("OAuth 受信失敗: {e}")),
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
            let mut req_line = String::new();
            let _ = reader.read_line(&mut req_line);
            let path = req_line.split_whitespace().nth(1).unwrap_or("");
            if !path.starts_with("/login") {
                let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let parsed = url::Url::parse(&format!("http://127.0.0.1:19872{path}"))
                .map_err(|e| format!("URL 解析失敗: {e}"))?;
            let mut got_code = String::new();
            let mut got_state = String::new();
            let mut got_err = String::new();
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => got_code = v.into_owned(),
                    "state" => got_state = v.into_owned(),
                    "error" => got_err = v.into_owned(),
                    _ => {}
                }
            }
            let html = if !got_err.is_empty() || got_code.is_empty() || got_state != state {
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>ミュージック</title></head><body><h1>Spotify の接続に失敗しました</h1><p>ミュージックアプリに戻ってもう一度お試しください。</p></body></html>"
            } else {
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>ミュージック</title></head><body><h1>Spotify と接続しました</h1><p>ミュージックアプリに戻ってください。このタブは閉じてかまいません。</p></body></html>"
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{html}",
                html.len()
            );
            if !got_err.is_empty() {
                return Err(format!("Spotify が認証を拒否しました: {got_err}"));
            }
            if got_state != state {
                return Err("OAuth state が一致しません".to_string());
            }
            if !got_code.is_empty() {
                break got_code;
            }
        };

        let token_val: Value = ureq::post(TOKEN_URL)
            .set("Accept", "application/json")
            .send_form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT_URI),
                ("client_id", &client_id),
                ("code_verifier", &verifier),
            ])
            .map_err(|e| format!("トークン交換失敗: {e}"))?
            .into_json()
            .map_err(|e| format!("トークン応答 JSON 異常: {e}"))?;

        let access = token_val["access_token"].as_str().unwrap_or("").to_string();
        let refresh = token_val["refresh_token"].as_str().unwrap_or("").to_string();
        if refresh.is_empty() {
            return Err("refresh_token を取得できませんでした".to_string());
        }

        let me: Value = ureq::get(&format!("{API_BASE}/me"))
            .set("Authorization", &format!("Bearer {access}"))
            .call()
            .ok()
            .and_then(|r| r.into_json().ok())
            .unwrap_or(Value::Null);
        let username = me["id"].as_str().unwrap_or("").to_string();
        let display_name = me["display_name"].as_str().unwrap_or("").to_string();
        let product = me["product"].as_str().unwrap_or("").to_string();

        let _lock = self.creds_lock.lock().unwrap();
        let mut creds = self.load_creds().unwrap_or_default();
        if !username.is_empty() {
            creds.username = username.clone();
        }
        creds.refresh_token = refresh.clone();
        if creds.device_id.is_empty() {
            let mut dev = [0u8; 20];
            rand::thread_rng().fill_bytes(&mut dev);
            creds.device_id = dev.iter().map(|b| format!("{b:02x}")).collect();
        }
        self.save_creds(&creds)?;

        let expires_in = token_val["expires_in"].as_u64().unwrap_or(3600);
        *self.cache.lock().unwrap() = Some(CachedToken {
            access_token: access,
            expires_at: Instant::now() + Duration::from_secs(expires_in),
        });
        Ok(json!({
            "username": username,
            "display_name": display_name,
            "product": product,
        }))
    }
}

fn first_image_url(images: &Value) -> String {
    images
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|img| img["url"].as_str())
        .unwrap_or("")
        .to_string()
}

fn playlist_total_count(item: &Value) -> i64 {
    item.get("items")
        .and_then(|v| v.get("total"))
        .and_then(Value::as_i64)
        .or_else(|| {
            item.get("tracks")
                .and_then(|v| v.get("total"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(0)
}

fn extract_playlist_item_track(entry: &Value) -> Option<Track> {
    let raw = entry
        .get("item")
        .filter(|v| !v.is_null())
        .or_else(|| entry.get("track").filter(|v| !v.is_null()))?;
    parse_spotify_track(raw, "")
}

fn me_library_path(uris: &[String]) -> String {
    let joined = uris.join(",");
    let encoded = utf8_percent_encode(&joined, NON_ALPHANUMERIC).to_string();
    format!("/me/library?uris={encoded}")
}

fn parse_spotify_track(v: &Value, fallback_art: &str) -> Option<Track> {
    if v.is_null() {
        return None;
    }
    let id = v["id"].as_str().filter(|s| !s.is_empty())?;
    let title = v["name"].as_str().unwrap_or("").to_string();
    let artists: Vec<&str> = v["artists"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a["name"].as_str())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let artist = artists.join(", ");
    let album = v["album"]["name"].as_str().unwrap_or("").to_string();
    let duration = v["duration_ms"].as_i64().unwrap_or(0) / 1000;
    let track_number = v["track_number"].as_i64().unwrap_or(0);
    let art = {
        let u = first_image_url(&v["album"]["images"]);
        if u.is_empty() {
            fallback_art.to_string()
        } else {
            u
        }
    };

    let mut meta = BTreeMap::new();
    meta.insert("spotify.id".to_string(), id.to_string());
    if !art.is_empty() {
        meta.insert("art".to_string(), art);
    }

    Some(Track {
        path: format!("spotify:track:{id}"),
        title,
        artist,
        album,
        track_number,
        duration,
        meta,
        ..Default::default()
    })
}

fn spotify_search_path(encoded_query: &str, kind: &str, limit: usize, offset: usize) -> String {
    let lim = limit.clamp(1, SPOTIFY_SEARCH_PAGE_LIMIT);
    if offset == 0 {
        format!("/search?q={encoded_query}&type={kind}&limit={lim}")
    } else {
        format!("/search?q={encoded_query}&type={kind}&limit={lim}&offset={offset}")
    }
}

fn paginate_spotify_search<T, Fetch, Parse>(
    target: usize,
    section_key: &str,
    mut fetch_page: Fetch,
    mut parse_item: Parse,
) -> Result<Vec<T>, SpotifyError>
where
    Fetch: FnMut(usize, usize) -> Result<Value, SpotifyError>,
    Parse: FnMut(&Value) -> Option<(String, T)>,
{
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0usize;
    let mut pages = 0usize;

    while offset < target && pages < SPOTIFY_SEARCH_MAX_PAGES {
        let page_lim = (target - offset).min(SPOTIFY_SEARCH_PAGE_LIMIT);
        let v = match fetch_page(page_lim, offset) {
            Ok(val) => val,
            Err(e) => {
                if pages == 0 {
                    return Err(e);
                }
                break;
            }
        };
        pages += 1;
        let section = &v[section_key];
        let Some(items) = section["items"].as_array() else {
            break;
        };
        if items.is_empty() {
            break;
        }
        for item in items {
            if let Some((id, parsed)) = parse_item(item) {
                if seen.insert(id) {
                    out.push(parsed);
                }
            }
        }
        offset += items.len();
        if section["next"].is_null() || items.len() < page_lim {
            break;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_search_path_clamps_limit_and_handles_offset() {
        assert_eq!(
            spotify_search_path("yoasobi", "track", 25, 0),
            "/search?q=yoasobi&type=track&limit=10"
        );
        assert_eq!(
            spotify_search_path("yoasobi", "track", 0, 0),
            "/search?q=yoasobi&type=track&limit=1"
        );
        assert_eq!(
            spotify_search_path("yoasobi", "playlist", 5, 20),
            "/search?q=yoasobi&type=playlist&limit=5&offset=20"
        );
    }

    #[test]
    fn paginate_spotify_search_splits_pages_dedups_and_handles_null_items() {
        let mut calls = Vec::new();
        let res = paginate_spotify_search(
            25,
            "tracks",
            |lim, offset| {
                calls.push((lim, offset));
                let items: Vec<Value> = match offset {
                    0 => {
                        let mut v: Vec<Value> = (0..9)
                            .map(|i| json!({ "id": format!("t{i}") }))
                            .collect();
                        v.insert(3, Value::Null); // 10 raw items (9 valid + 1 null)
                        v
                    }
                    10 => {
                        let mut v: Vec<Value> = (9..18)
                            .map(|i| json!({ "id": format!("t{i}") }))
                            .collect();
                        v.push(json!({ "id": "t0" })); // duplicate across pages
                        v
                    }
                    20 => (18..23)
                        .map(|i| json!({ "id": format!("t{i}") }))
                        .collect(),
                    _ => vec![],
                };
                Ok(json!({
                    "tracks": {
                        "items": items,
                        "next": "https://api.spotify.com/v1/search?next=1"
                    }
                }))
            },
            |item| {
                let id = item["id"].as_str()?.to_string();
                Some((id.clone(), id))
            },
        )
        .unwrap();

        assert_eq!(calls, vec![(10, 0), (10, 10), (5, 20)]);
        assert_eq!(res.len(), 23);
        assert_eq!(res.first().map(String::as_str), Some("t0"));
        assert_eq!(res.last().map(String::as_str), Some("t22"));
    }

    #[test]
    fn paginate_spotify_search_stops_on_null_next_or_partial_error() {
        let mut calls = Vec::new();
        let res = paginate_spotify_search(
            25,
            "playlists",
            |lim, offset| {
                calls.push((lim, offset));
                if offset == 0 {
                    Ok(json!({
                        "playlists": {
                            "items": (0..10).map(|i| json!({ "id": format!("p{i}") })).collect::<Vec<_>>(),
                            "next": Value::Null
                        }
                    }))
                } else {
                    unreachable!("should stop when next is null");
                }
            },
            |item| {
                let id = item["id"].as_str()?.to_string();
                Some((id.clone(), id))
            },
        )
        .unwrap();
        assert_eq!(calls, vec![(10, 0)]);
        assert_eq!(res.len(), 10);

        // Error on page 0 propagates
        let err = paginate_spotify_search::<String, _, _>(
            25,
            "tracks",
            |_, _| Err(SpotifyError::Message("boom".into())),
            |_| None,
        )
        .unwrap_err();
        assert!(matches!(err, SpotifyError::Message(m) if m == "boom"));

        // Error on page >= 1 keeps already fetched items
        let partial = paginate_spotify_search(
            25,
            "tracks",
            |_, offset| {
                if offset == 0 {
                    Ok(json!({
                        "tracks": {
                            "items": (0..10).map(|i| json!({ "id": format!("t{i}") })).collect::<Vec<_>>(),
                            "next": "more"
                        }
                    }))
                } else {
                    Err(SpotifyError::Message("rate limited".into()))
                }
            },
            |item| {
                let id = item["id"].as_str()?.to_string();
                Some((id.clone(), id))
            },
        )
        .unwrap();
        assert_eq!(partial.len(), 10);
    }

    #[test]
    fn client_id_status_and_disconnect_work_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir: tmp.path().join("data"),
            state_dir: tmp.path().join("state"),
        };
        let sp = SpotifyClient::new(paths.clone(), "");
        assert_eq!(sp.effective_client_id(), DEFAULT_SPOTIFY_CLIENT_ID);
        let st0 = sp.status();
        assert_eq!(st0["connected"], false);
        assert_eq!(st0["using_default_client_id"], true);

        sp.set_client_id("  custom_abc123  ");
        assert_eq!(sp.effective_client_id(), "custom_abc123");
        let st1 = sp.status();
        assert_eq!(st1["custom_client_id"], "custom_abc123");
        assert_eq!(st1["using_default_client_id"], false);

        sp.save_creds(&StoredCredentials {
            username: "takeshi".into(),
            refresh_token: "rt_dummy".into(),
            ..Default::default()
        })
        .unwrap();
        let st2 = sp.status();
        assert_eq!(st2["connected"], true);
        assert_eq!(st2["username"], "takeshi");

        sp.disconnect().unwrap();
        assert!(!paths.spotify_creds_json().exists());
        assert_eq!(sp.status()["connected"], false);
    }

    #[test]
    fn parses_2026_items_and_legacy_tracks_schemas() {
        let modern_pl = json!({
            "id": "pl_2026",
            "name": "Modern Playlist",
            "items": { "href": "https://api.spotify.com/v1/playlists/pl_2026/items", "total": 42 }
        });
        assert_eq!(playlist_total_count(&modern_pl), 42);

        let legacy_pl = json!({
            "id": "pl_old",
            "name": "Legacy Playlist",
            "tracks": { "total": 17 }
        });
        assert_eq!(playlist_total_count(&legacy_pl), 17);

        let modern_entry = json!({
            "added_at": "2026-12-30T00:00:00Z",
            "item": {
                "id": "73rdU71fLEd0nW7HENRhKF",
                "name": "キュートなキューたい",
                "artists": [{ "name": "CUTIE STREET" }],
                "album": {
                    "name": "キュートなキューたい / ナイスだね",
                    "images": [{ "url": "https://i.scdn.co/image/abc" }]
                },
                "duration_ms": 236000,
                "track_number": 1
            }
        });
        let tr = extract_playlist_item_track(&modern_entry).expect("modern item should parse");
        assert_eq!(tr.path, "spotify:track:73rdU71fLEd0nW7HENRhKF");
        assert_eq!(tr.title, "キュートなキューたい");
        assert_eq!(tr.artist, "CUTIE STREET");
        assert_eq!(tr.duration, 236);

        let legacy_entry = json!({
            "item": null,
            "track": {
                "id": "78W4mTLIh4qoLu92W4IQhO",
                "name": "ライラック",
                "artists": [{ "name": "Mrs. GREEN APPLE" }],
                "album": { "name": "ライラック", "images": [] },
                "duration_ms": 288000,
                "track_number": 1
            }
        });
        let tr2 = extract_playlist_item_track(&legacy_entry).expect("legacy track should parse");
        assert_eq!(tr2.path, "spotify:track:78W4mTLIh4qoLu92W4IQhO");
        assert_eq!(tr2.title, "ライラック");

        assert_eq!(
            me_library_path(&[
                "spotify:track:AAA".to_string(),
                "spotify:album:BBB".to_string()
            ]),
            "/me/library?uris=spotify%3Atrack%3AAAA%2Cspotify%3Aalbum%3ABBB"
        );
    }
}
