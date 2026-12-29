//! YouTube アカウント連携 (Google OAuth2 PKCE + YouTube Data API v3 + InnerTube)。

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use rand::RngCore;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::common::{monotonic_secs, xdg_config_home};
use crate::protocol::{PlaylistInfo, Track};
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountStatus {
    pub connected: bool,
    pub has_client_config: bool,
    pub client_id_preview: String,
    pub channel_title: String,
    pub channel_handle: String,
}

fn mask_client_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 18 {
        trimmed.to_string()
    } else {
        let head: String = chars[..8].iter().collect();
        let tail: String = chars[chars.len() - 8..].iter().collect();
        format!("{head}…{tail}")
    }
}

pub fn is_connected() -> bool {
    let Some(creds) = load_credentials() else {
        return false;
    };
    let has_str = |k: &str| {
        creds
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    has_str("refresh_token") && has_str("client_id") && has_str("client_secret")
}

pub fn status() -> AccountStatus {
    let Some(creds) = load_credentials() else {
        return AccountStatus::default();
    };
    let get_s = |k: &str| {
        creds
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let client_id = get_s("client_id");
    let client_secret = get_s("client_secret");
    let refresh_token = get_s("refresh_token");
    AccountStatus {
        connected: !refresh_token.is_empty() && !client_id.is_empty() && !client_secret.is_empty(),
        has_client_config: !client_id.is_empty() && !client_secret.is_empty(),
        client_id_preview: mask_client_id(&client_id),
        channel_title: get_s("channel_title"),
        channel_handle: get_s("channel_handle"),
    }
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
    if code == 400 {
        if error_code == "invalid_grant" {
            return YouTubeAccountError::new("Google アカウントの認証期限が切れました。再ログインしてください");
        }
        if error_code == "invalid_client" {
            return YouTubeAccountError::new(
                "OAuth クライアント ID またはシークレットが正しくありません",
            );
        }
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
            return YouTubeAccountError::new(
                "Google Cloud Console で YouTube Data API v3 が有効になっていません",
            );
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

pub fn parse_client_json(client_json_path: &Path) -> Result<(String, String), YouTubeAccountError> {
    if !client_json_path.is_file() {
        return Err(YouTubeAccountError::new("クライアント JSON ファイルが見つかりません"));
    }
    let text = fs::read_to_string(client_json_path)
        .map_err(|_| YouTubeAccountError::new("クライアント JSON ファイルを読めませんでした"))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|_| YouTubeAccountError::new("クライアント JSON の形式が正しくありません"))?;
    let Some(installed) = raw.get("installed").and_then(Value::as_object) else {
        if raw.get("web").is_some() {
            return Err(YouTubeAccountError::new(
                "この JSON は「ウェブ アプリケーション」用です。Google Cloud Console で種類「デスクトップ アプリ」の OAuth クライアントを作成してダウンロードしてください",
            ));
        }
        return Err(YouTubeAccountError::new("クライアント JSON の形式が正しくありません"));
    };
    let client_id = installed
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("クライアント JSON に client_id がありません"))?
        .to_string();
    let client_secret = installed
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| YouTubeAccountError::new("クライアント JSON に client_secret がありません"))?
        .to_string();
    Ok((client_id, client_secret))
}

fn fetch_channel_info(access_token: &str) -> Option<(String, String)> {
    let url = format!("{YOUTUBE_API_BASE}/channels?part=snippet&mine=true");
    let data = send_req("GET", &url, Some(access_token), None, None).ok()?;
    let first = data.get("items")?.as_array()?.first()?;
    let snippet = first.get("snippet")?;
    let title = snippet
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let handle = snippet
        .get("customUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some((title, handle))
}

pub fn authorize_with_client(
    client_id: &str,
    client_secret: &str,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<AccountStatus, YouTubeAccountError> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    if cid.is_empty() || csec.is_empty() {
        return Err(YouTubeAccountError::new(
            "クライアント ID とクライアント シークレットを入力してください",
        ));
    }

    let (redirect_uri, code, verifier) = run_oauth_flow(cid, cancel.as_ref())?;
    let form = [
        ("code", code.as_str()),
        ("client_id", cid),
        ("client_secret", csec),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier.as_str()),
    ];
    let data = send_req("POST", GOOGLE_TOKEN_URL, None, None, Some(&form))?;
    let existing_refresh = load_credentials()
        .filter(|c| c.get("client_id").and_then(Value::as_str) == Some(cid))
        .and_then(|c| c.get("refresh_token").and_then(Value::as_str).map(String::from))
        .filter(|s| !s.trim().is_empty());
    let refresh = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(existing_refresh)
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

    let (channel_title, channel_handle) = fetch_channel_info(access).unwrap_or_default();
    save_credentials(&json!({
        "client_id": cid,
        "client_secret": csec,
        "refresh_token": refresh,
        "channel_title": channel_title,
        "channel_handle": channel_handle,
    }))?;
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .unwrap_or(3600.0);
    {
        let mut cache = token_cache().lock().unwrap();
        cache.path = Some(credentials_path());
        cache.access_token = Some(access.to_string());
        cache.expires_at = monotonic_secs() + (expires_in - ACCESS_TOKEN_SAFETY_MARGIN).max(0.0);
    }
    Ok(status())
}

pub fn authorize_from_file(
    client_json_path: &Path,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<AccountStatus, YouTubeAccountError> {
    let (client_id, client_secret) = parse_client_json(client_json_path)?;
    authorize_with_client(&client_id, &client_secret, cancel)
}

pub fn authorize_saved(cancel: Option<Arc<AtomicBool>>) -> Result<AccountStatus, YouTubeAccountError> {
    let creds = load_credentials()
        .ok_or_else(|| YouTubeAccountError::new("保存された OAuth クライアント設定がありません"))?;
    let client_id = creds
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let client_secret = creds
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if client_id.is_empty() || client_secret.is_empty() {
        return Err(YouTubeAccountError::new(
            "保存された OAuth クライアント設定がありません",
        ));
    }
    authorize_with_client(&client_id, &client_secret, cancel)
}

pub fn authorize(client_json_path: &Path) -> Result<(), YouTubeAccountError> {
    authorize_from_file(client_json_path, None).map(|_| ())
}

pub fn disconnect() -> Result<(), YouTubeAccountError> {
    {
        let mut cache = token_cache().lock().unwrap();
        cache.access_token = None;
        cache.expires_at = 0.0;
        cache.path = None;
    }
    match fs::remove_file(credentials_path()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(YouTubeAccountError::new("認証情報を削除できませんでした")),
    }
}

pub fn test_connection() -> Result<(AccountStatus, usize), YouTubeAccountError> {
    let token = get_access_token()?;
    if let Some((title, handle)) = fetch_channel_info(&token) {
        if let Some(mut creds) = load_credentials() {
            let old_title = creds
                .get("channel_title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let old_handle = creds
                .get("channel_handle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if old_title != title || old_handle != handle {
                creds.insert("channel_title".into(), Value::String(title));
                creds.insert("channel_handle".into(), Value::String(handle));
                let _ = save_credentials(&Value::Object(creds));
            }
        }
    }
    let pls = list_playlists_info()?;
    Ok((status(), pls.len()))
}

fn run_oauth_flow(
    client_id: &str,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<(String, String, String), YouTubeAccountError> {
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
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YouTubeAccountError::new("認証をキャンセルしました"));
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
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

fn best_yt_thumb(thumbnails: Option<&Value>) -> String {
    let Some(obj) = thumbnails.and_then(Value::as_object) else {
        return String::new();
    };
    for key in ["maxres", "standard", "high", "medium", "default"] {
        if let Some(url) = obj
            .get(key)
            .and_then(|v| v.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        {
            return url.to_string();
        }
    }
    String::new()
}

pub fn list_playlists_info() -> Result<Vec<PlaylistInfo>, YouTubeAccountError> {
    let items = api_pages(
        "playlists",
        &[
            ("part", "snippet,contentDetails"),
            ("mine", "true"),
            ("maxResults", "50"),
        ],
    )?;
    let mut out = Vec::new();
    for it in items {
        let Some(pid) = it.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let title = it
            .pointer("/snippet/title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let owner = it
            .pointer("/snippet/channelTitle")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let track_count = it
            .pointer("/contentDetails/itemCount")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let image = best_yt_thumb(it.pointer("/snippet/thumbnails"));
        out.push(PlaylistInfo {
            provider: "youtube-account".to_string(),
            id: pid.to_string(),
            name: if title.is_empty() { pid.to_string() } else { title },
            track_count,
            duration: 0,
            section: String::new(),
            owner,
            image,
        });
    }
    Ok(out)
}

pub fn list_playlists() -> Result<Vec<(String, String)>, YouTubeAccountError> {
    let list = list_playlists_info()?;
    Ok(list.into_iter().map(|p| (p.id, p.name)).collect())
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
        let thumb = best_yt_thumb(it.pointer("/snippet/thumbnails"));
        let mut meta = std::collections::BTreeMap::new();
        if !thumb.is_empty() {
            meta.insert("art".to_string(), thumb);
        }
        tracks.push(Track {
            path: format!("https://music.youtube.com/watch?v={vid}"),
            title: title.to_string(),
            artist: artist.to_string(),
            meta,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_client_json_handles_installed_web_and_invalid() {
        let dir = std::env::temp_dir().join(format!(
            "cliamp-music-yt-json-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let valid = dir.join("installed.json");
        fs::write(
            &valid,
            r#"{"installed":{"client_id":" 12345.apps.googleusercontent.com ","client_secret":" sec_abc "}}"#,
        )
        .unwrap();
        let (cid, csec) = parse_client_json(&valid).unwrap();
        assert_eq!(cid, "12345.apps.googleusercontent.com");
        assert_eq!(csec, "sec_abc");

        let web = dir.join("web.json");
        fs::write(
            &web,
            r#"{"web":{"client_id":"web_id","client_secret":"web_sec"}}"#,
        )
        .unwrap();
        let err_web = parse_client_json(&web).unwrap_err();
        assert!(err_web.message.contains("デスクトップ アプリ"));

        let bad = dir.join("bad.json");
        fs::write(&bad, "not json").unwrap();
        assert!(parse_client_json(&bad).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mask_client_id_truncates_long_ids_cleanly() {
        assert_eq!(mask_client_id(""), "");
        assert_eq!(mask_client_id("short_id"), "short_id");
        assert_eq!(
            mask_client_id("1234567890-abcdef.apps.googleusercontent.com"),
            "12345678…tent.com"
        );
    }
}
