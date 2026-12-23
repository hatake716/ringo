//! YouTube アカウント連携 (Google OAuth2 PKCE + YouTube Data API v3 + InnerTube)。

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use rand::RngCore;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::common::{monotonic_secs, xdg_config_home};
use crate::protocol::Track;
use crate::ytmusic;

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const YOUTUBE_API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const YOUTUBE_SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";
const CRED_FILENAME: &str = "credentials.json";
const ACCESS_TOKEN_SAFETY_MARGIN: f64 = 60.0;
const HTTP_TIMEOUT: u64 = 15;
const AUTHORIZE_TIMEOUT: f64 = 150.0;
const MAX_PAGES: usize = 1000;

const CALLBACK_HTML: &str = "<!doctype html><html><head><meta charset='utf-8'><title>ミュージック</title></head><body><h1>ミュージックに戻ってください</h1><p>接続結果はアプリに表示されます。このタブは閉じてかまいません。</p></body></html>";

#[derive(Clone, Debug)]
pub struct YouTubeAccountError {
    pub message: String,
    pub added: usize,
}

impl YouTubeAccountError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            added: 0,
        }
    }

    pub fn with_added(msg: impl Into<String>, added: usize) -> Self {
        Self {
            message: msg.into(),
            added,
        }
    }
}

impl std::fmt::Display for YouTubeAccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn re_video_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap())
}

fn credentials_path() -> PathBuf {
    PathBuf::from(xdg_config_home())
        .join("cliamp-music")
        .join("youtube-account")
        .join(CRED_FILENAME)
}

pub fn is_connected() -> bool {
    credentials_path().is_file()
}

fn load_credentials() -> Option<serde_json::Map<String, Value>> {
    let text = fs::read_to_string(credentials_path()).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()?
        .as_object()
        .cloned()
}

fn save_credentials(data: &Value) -> Result<(), YouTubeAccountError> {
    let path = credentials_path();
    let dir = path
        .parent()
        .ok_or_else(|| YouTubeAccountError::new("認証情報を保存できませんでした"))?;
    fs::create_dir_all(dir)
        .map_err(|_| YouTubeAccountError::new("認証情報を保存できませんでした"))?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let tmp = dir.join(format!(".cred-{}.tmp", std::process::id()));
    let json = serde_json::to_vec(data)
        .map_err(|_| YouTubeAccountError::new("認証情報を保存できませんでした"))?;
    fs::write(&tmp, json)
        .and_then(|_| fs::rename(&tmp, &path))
        .map_err(|_| {
            let _ = fs::remove_file(&tmp);
            YouTubeAccountError::new("認証情報を保存できませんでした")
        })
}

struct TokenCache {
    access_token: Option<String>,
    expires_at: f64,
    path: Option<PathBuf>,
}

fn token_cache() -> &'static Mutex<TokenCache> {
    static CACHE: OnceLock<Mutex<TokenCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(TokenCache {
            access_token: None,
            expires_at: 0.0,
            path: None,
        })
    })
}

fn http_error(code: u16, body: &str) -> YouTubeAccountError {
    let mut reason = String::new();
    let mut error_code = String::new();
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        if let Some(err) = parsed.get("error") {
            if let Some(obj) = err.as_object() {
                reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                error_code = obj
                    .get("code")
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                if let Some(first) = obj.get("errors").and_then(Value::as_array).and_then(|a| a.first()) {
                    if let Some(r) = first.get("reason").and_then(Value::as_str) {
                        reason = r.to_string();
                    }
                }
            } else if let Some(s) = err.as_str() {
                error_code = s.to_string();
            }
        }
    }
    if code == 400 && error_code == "invalid_grant" {
        return YouTubeAccountError::new("YouTube Music に再接続してください");
    }
    if code == 401 {
        return YouTubeAccountError::new("認証が切れました。再認証してください");
    }
    if code == 403 {
        if matches!(
            reason.as_str(),
            "quotaExceeded" | "dailyLimitExceeded" | "rateLimitExceeded"
        ) {
            return YouTubeAccountError::new("API利用枠を超過しました");
        }
        if reason == "accessNotConfigured" {
            return YouTubeAccountError::new("APIが有効になっていません");
        }
        return YouTubeAccountError::new("権限がありません");
    }
    if code == 404 {
        return YouTubeAccountError::new("対象が見つかりません");
    }
    if code == 429 {
        return YouTubeAccountError::new("API利用枠を超過しました");
    }
    if code >= 500 {
        return YouTubeAccountError::new("サーバーエラーが発生しました");
    }
    YouTubeAccountError::new("リクエストに失敗しました")
}

fn send_req(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    json_body: Option<&Value>,
    form_body: Option<&[(&str, &str)]>,
) -> Result<Value, YouTubeAccountError> {
    let is_write = url.starts_with(YOUTUBE_API_BASE) && method == "POST";
    let suffix = if is_write {
        "。再試行する前にプレイリストを確認してください"
    } else {
        ""
    };
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(HTTP_TIMEOUT))
        .redirects(0)
        .build();
    let mut req = agent.request(method, url);
    if let Some(tok) = bearer {
        req = req.set("Authorization", &format!("Bearer {tok}"));
    }
    let res = if let Some(jb) = json_body {
        req.send_json(jb.clone())
    } else if let Some(fb) = form_body {
        req.send_form(fb)
    } else {
        req.call()
    };
    let resp = match res {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            let mut err = http_error(code, &body);
            if is_write && (code >= 500 || code == 408) {
                err.message.push_str(suffix);
            }
            return Err(err);
        }
        Err(ureq::Error::Transport(_)) => {
            return Err(YouTubeAccountError::new(format!(
                "ネットワーク接続に失敗しました{suffix}"
            )));
        }
    };
    let val = resp
        .into_json::<Value>()
        .map_err(|_| YouTubeAccountError::new(format!("不正な応答です{suffix}")))?;
    if !val.is_object() {
        return Err(YouTubeAccountError::new(format!("不正な応答です{suffix}")));
    }
    Ok(val)
}

fn get_access_token() -> Result<String, YouTubeAccountError> {
    let path = credentials_path();
    {
        let mut cache = token_cache().lock().unwrap();
        if cache.path.as_ref() != Some(&path) {
            cache.access_token = None;
            cache.expires_at = 0.0;
            cache.path = Some(path.clone());
        }
        if let Some(ref tok) = cache.access_token {
            if monotonic_secs() < cache.expires_at {
                return Ok(tok.clone());
            }
        }
    }
    let mut creds = load_credentials()
        .ok_or_else(|| YouTubeAccountError::new("認証情報がありません。再認証してください"))?;
    let refresh = creds
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client_id = creds
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client_secret = creds
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if refresh.is_empty() || client_id.is_empty() || client_secret.is_empty() {
        return Err(YouTubeAccountError::new(
            "認証情報がありません。再認証してください",
        ));
    }
    let form = [
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("refresh_token", refresh.as_str()),
        ("grant_type", "refresh_token"),
    ];
    let data = send_req("POST", GOOGLE_TOKEN_URL, None, None, Some(&form))?;
    let access = data
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| YouTubeAccountError::new("アクセストークンの取得に失敗しました"))?
        .to_string();
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .unwrap_or(3600.0);
    {
        let mut cache = token_cache().lock().unwrap();
        cache.path = Some(path);
        cache.access_token = Some(access.clone());
        cache.expires_at = monotonic_secs() + (expires_in - ACCESS_TOKEN_SAFETY_MARGIN).max(0.0);
    }
    if let Some(new_ref) = data.get("refresh_token").and_then(Value::as_str) {
        if !new_ref.is_empty() && new_ref != refresh {
            creds.insert("refresh_token".into(), Value::String(new_ref.to_string()));
            let _ = save_credentials(&Value::Object(creds));
        }
    }
    Ok(access)
}

fn api_call(
    resource: &str,
    params: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Value, YouTubeAccountError> {
    let token = get_access_token()?;
    let mut url = Url::parse(&format!("{YOUTUBE_API_BASE}/{resource}"))
        .map_err(|_| YouTubeAccountError::new("リクエストに失敗しました"))?;
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in params {
            qp.append_pair(k, v);
        }
    }
    let method = if body.is_some() { "POST" } else { "GET" };
    send_req(method, url.as_str(), Some(&token), body, None)
}

fn api_pages(resource: &str, params: &[(&str, &str)]) -> Result<Vec<Value>, YouTubeAccountError> {
    let mut items = Vec::new();
    let mut page_token: Option<String> = None;
    let mut seen: HashSet<String> = HashSet::new();
    for _ in 0..MAX_PAGES {
        let mut req_params: Vec<(&str, String)> = params
            .iter()
            .map(|(k, v)| (*k, (*v).to_string()))
            .collect();
        if let Some(ref tok) = page_token {
            req_params.push(("pageToken", tok.clone()));
        }
        let refs: Vec<(&str, &str)> = req_params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let data = api_call(resource, &refs, None)?;
        if let Some(arr) = data.get("items").and_then(Value::as_array) {
            items.extend(arr.iter().cloned());
        }
        match data.get("nextPageToken").and_then(Value::as_str) {
            Some(tok) if !tok.is_empty() => {
                if !seen.insert(tok.to_string()) {
                    return Err(YouTubeAccountError::new("ページトークンが重複しています"));
                }
                page_token = Some(tok.to_string());
            }
            _ => return Ok(items),
        }
    }
    Err(YouTubeAccountError::new("ページ数が多すぎます"))
}

pub fn authorize(client_json_path: &Path) -> Result<(), YouTubeAccountError> {
    if !client_json_path.is_file() {
        return Err(YouTubeAccountError::new("クライアントJSONが見つかりません"));
    }
    let text = fs::read_to_string(client_json_path)
        .map_err(|_| YouTubeAccountError::new("クライアントJSONが不正です"))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|_| YouTubeAccountError::new("クライアントJSONが不正です"))?;
    let installed = raw
        .get("installed")
        .and_then(Value::as_object)
        .ok_or_else(|| YouTubeAccountError::new("クライアントJSONが不正です"))?;
    let client_id = installed
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("クライアントJSONが不正です"))?;
    let client_secret = installed
        .get("client_secret")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("クライアントJSONが不正です"))?;

    let (redirect_uri, code, verifier) = run_oauth_flow(client_id)?;
    let form = [
        ("code", code.as_str()),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier.as_str()),
    ];
    let data = send_req("POST", GOOGLE_TOKEN_URL, None, None, Some(&form))?;
    let refresh = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("リフレッシュトークンの取得に失敗しました"))?;
    let access = data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("アクセストークンの取得に失敗しました"))?;
    let scope = data.get("scope").and_then(Value::as_str).unwrap_or("");
    if !scope.is_empty() && !scope.split_whitespace().any(|s| s == YOUTUBE_SCOPE) {
        return Err(YouTubeAccountError::new("必要な権限が許可されていません"));
    }
    save_credentials(&json!({
        "client_id": client_id,
        "client_secret": client_secret,
        "refresh_token": refresh,
    }))?;
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .unwrap_or(3600.0);
    let mut cache = token_cache().lock().unwrap();
    cache.path = Some(credentials_path());
    cache.access_token = Some(access.to_string());
    cache.expires_at = monotonic_secs() + (expires_in - ACCESS_TOKEN_SAFETY_MARGIN).max(0.0);
    Ok(())
}

fn run_oauth_flow(client_id: &str) -> Result<(String, String, String), YouTubeAccountError> {
    let mut verifier_bytes = [0u8; 32];
    let mut state_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let verifier = b64.encode(verifier_bytes);
    let challenge = b64.encode(Sha256::digest(verifier.as_bytes()));
    let state = b64.encode(state_bytes);

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|_| YouTubeAccountError::new("認証サーバーの起動に失敗しました"))?;
    let port = listener
        .local_addr()
        .map_err(|_| YouTubeAccountError::new("認証サーバーの起動に失敗しました"))?
        .port();
    let _ = listener.set_nonblocking(true);

    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let mut auth_url = Url::parse(GOOGLE_AUTH_URL).unwrap();
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", YOUTUBE_SCOPE)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");

    Command::new("xdg-open")
        .arg(auth_url.as_str())
        .spawn()
        .map_err(|_| YouTubeAccountError::new("ブラウザの起動に失敗しました"))?;

    let deadline = monotonic_secs() + AUTHORIZE_TIMEOUT;
    while monotonic_secs() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("");
                let full = format!("http://127.0.0.1{target}");
                if let Ok(parsed) = Url::parse(&full) {
                    if parsed.path() != "/callback" {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                    let got_state = parsed
                        .query_pairs()
                        .find(|(k, _)| k == "state")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default();
                    if got_state != state {
                        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
                        CALLBACK_HTML.len(),
                        CALLBACK_HTML
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    if parsed.query_pairs().any(|(k, _)| k == "error") {
                        return Err(YouTubeAccountError::new("認証がキャンセルされました"));
                    }
                    let code = parsed
                        .query_pairs()
                        .find(|(k, _)| k == "code")
                        .map(|(_, v)| v.into_owned())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| YouTubeAccountError::new("認証に失敗しました"))?;
                    return Ok((redirect_uri, code, verifier));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(YouTubeAccountError::new("認証がタイムアウトしました"))
}

pub fn list_playlists() -> Result<Vec<(String, String)>, YouTubeAccountError> {
    let items = api_pages(
        "playlists",
        &[("part", "snippet"), ("mine", "true"), ("maxResults", "50")],
    )?;
    let mut out = Vec::new();
    for it in items {
        let Some(pid) = it.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let title = it
            .pointer("/snippet/title")
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push((pid.to_string(), title.to_string()));
    }
    Ok(out)
}

pub fn list_tracks(playlist_id: &str) -> Result<Vec<Track>, YouTubeAccountError> {
    if playlist_id.is_empty() {
        return Err(YouTubeAccountError::new("プレイリストIDが不正です"));
    }
    let items = api_pages(
        "playlistItems",
        &[
            ("part", "snippet,contentDetails"),
            ("playlistId", playlist_id),
            ("maxResults", "50"),
        ],
    )?;
    let mut tracks = Vec::new();
    for it in items {
        let vid = it
            .pointer("/snippet/resourceId/videoId")
            .or_else(|| it.pointer("/contentDetails/videoId"))
            .and_then(Value::as_str)
            .filter(|s| re_video_id().is_match(s));
        let Some(vid) = vid else { continue };
        let title = it
            .pointer("/snippet/title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let low = title.to_lowercase();
        if matches!(low.as_str(), "deleted video" | "private video" | "unavailable video") {
            continue;
        }
        let artist = it
            .pointer("/snippet/videoOwnerChannelTitle")
            .and_then(Value::as_str)
            .unwrap_or("");
        tracks.push(Track {
            path: format!("https://music.youtube.com/watch?v={vid}"),
            title: title.to_string(),
            artist: artist.to_string(),
            ..Default::default()
        });
    }
    Ok(tracks)
}

pub fn create_playlist(title: &str) -> Result<String, YouTubeAccountError> {
    if title.trim().is_empty() {
        return Err(YouTubeAccountError::new("プレイリスト名が不正です"));
    }
    let body = json!({
        "snippet": { "title": title },
        "status": { "privacyStatus": "private" }
    });
    let data = api_call("playlists", &[("part", "snippet,status")], Some(&body))?;
    data.get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| {
            YouTubeAccountError::new("プレイリストの作成に失敗しました。作成結果を確認してください")
        })
}

pub fn add_tracks(playlist_id: &str, video_ids: &[String]) -> Result<usize, YouTubeAccountError> {
    if playlist_id.is_empty() {
        return Err(YouTubeAccountError::new("プレイリストIDが不正です"));
    }
    for vid in video_ids {
        if !re_video_id().is_match(vid) {
            return Err(YouTubeAccountError::new("不正な動画IDがあります"));
        }
    }
    let mut added = 0;
    for vid in video_ids {
        let body = json!({
            "snippet": {
                "playlistId": playlist_id,
                "resourceId": { "kind": "youtube#video", "videoId": vid }
            }
        });
        if let Err(e) = api_call("playlistItems", &[("part", "snippet")], Some(&body)) {
            return Err(YouTubeAccountError::with_added(e.message, added));
        }
        added += 1;
    }
    Ok(added)
}

pub fn save_playlist_to_library(playlist_id: &str) -> Result<(), YouTubeAccountError> {
    if playlist_id.is_empty()
        || playlist_id.len() > 128
        || !playlist_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(YouTubeAccountError::new("無効なプレイリストIDです"));
    }
    let token = get_access_token()?;
    ytmusic::save_playlist_to_library(playlist_id, &token)
        .map_err(YouTubeAccountError::new)
}
