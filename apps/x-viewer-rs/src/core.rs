//! Pure URL validation, settings persistence, geometry helpers, and cookie
//! metadata helpers for X Viewer (`org.nixos.XViewer`).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

pub const X_HOSTS: &[&str] = &["x.com", "www.x.com", "twitter.com", "www.twitter.com"];
pub const DEFAULT_COLUMNS: usize = 3;
pub const DEFAULT_CUSTOM_URL: &str = "https://x.com/explore";
pub const DEFAULT_WIDTH: i32 = 1500;
pub const DEFAULT_HEIGHT: i32 = 960;

pub const TOOLBAR_HEIGHT: i32 = 88;
pub const COLUMN_HEADING_HEIGHT: i32 = 48;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default = "default_columns")]
    pub columns: usize,
    #[serde(default = "default_custom_url")]
    pub custom_url: String,
    #[serde(default = "default_width")]
    pub width: i32,
    #[serde(default = "default_height")]
    pub height: i32,
}

fn default_columns() -> usize {
    DEFAULT_COLUMNS
}

fn default_custom_url() -> String {
    DEFAULT_CUSTOM_URL.to_string()
}

fn default_width() -> i32 {
    DEFAULT_WIDTH
}

fn default_height() -> i32 {
    DEFAULT_HEIGHT
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            columns: DEFAULT_COLUMNS,
            custom_url: DEFAULT_CUSTOM_URL.to_string(),
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnBound {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn parse_web_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let scheme = url.scheme();
    if (scheme == "https" || scheme == "http") && url.username().is_empty() && url.password().is_none()
    {
        Some(url)
    } else {
        None
    }
}

pub fn is_x_url(value: &str) -> bool {
    let Some(url) = parse_web_url(value) else {
        return false;
    };
    if url.scheme() != "https" || url.port().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    X_HOSTS.contains(&host.to_ascii_lowercase().as_str())
}

fn is_valid_handle_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn starts_with_url_scheme_or_protocol_rel(value: &str) -> bool {
    if value.starts_with("//") {
        return true;
    }
    let Some(colon) = value.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let mut chars = value[..colon].chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn is_bare_x_domain_path(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    for prefix in ["x.com/", "www.x.com/", "twitter.com/", "www.twitter.com/"] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

pub fn custom_url(input: &str) -> Result<String, String> {
    let value = input.trim();
    if value.is_empty() || value.chars().count() > 2048 {
        return Err("XのURL、@ユーザー名、または検索語を入力してください。".to_string());
    }

    let bare_handle = value.strip_prefix('@').unwrap_or(value);
    if !bare_handle.is_empty()
        && bare_handle.len() <= 15
        && bare_handle.bytes().all(is_valid_handle_char)
    {
        return Ok(format!("https://x.com/{bare_handle}"));
    }

    if is_bare_x_domain_path(value) {
        return custom_url(&format!("https://{value}"));
    }

    if starts_with_url_scheme_or_protocol_rel(value) {
        if !is_x_url(value) {
            return Err("https://x.com/ または https://twitter.com/ のURLを指定してください。".to_string());
        }
        let mut url = Url::parse(value)
            .map_err(|_| "https://x.com/ または https://twitter.com/ のURLを指定してください。".to_string())?;
        url.set_host(Some("x.com"))
            .map_err(|_| "https://x.com/ または https://twitter.com/ のURLを指定してください。".to_string())?;
        url.set_fragment(None);
        return Ok(url.to_string());
    }

    if value.starts_with('@') {
        return Err("ユーザー名は英数字と _ で15文字以内です。".to_string());
    }

    let encoded = percent_encode_component(value);
    Ok(format!("https://x.com/search?q={encoded}&f=live"))
}

/// JS `encodeURIComponent`-equivalent encoder for search queries.
pub fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSettings {
    columns: Option<serde_json::Value>,
    custom_url: Option<serde_json::Value>,
    width: Option<serde_json::Value>,
    height: Option<serde_json::Value>,
}

pub fn settings_from_value(val: &serde_json::Value) -> Settings {
    let raw: RawSettings = serde_json::from_value(val.clone()).unwrap_or_default();
    let columns = raw
        .columns
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&c| matches!(c, 1 | 2 | 3))
        .unwrap_or(DEFAULT_COLUMNS);
    let custom_url = raw
        .custom_url
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .filter(|s| is_x_url(s))
        .unwrap_or_else(|| DEFAULT_CUSTOM_URL.to_string());
    let width = raw
        .width
        .and_then(|v| v.as_i64())
        .map(|w| w.clamp(800, 7680) as i32)
        .unwrap_or(DEFAULT_WIDTH);
    let height = raw
        .height
        .and_then(|v| v.as_i64())
        .map(|h| h.clamp(600, 4320) as i32)
        .unwrap_or(DEFAULT_HEIGHT);
    Settings {
        columns,
        custom_url,
        width,
        height,
    }
}

pub fn column_bounds(width: i32, height: i32, count: usize) -> Result<Vec<ColumnBound>, String> {
    if !matches!(count, 1 | 2 | 3) {
        return Err("Invalid column count".to_string());
    }
    let w = width.max(0);
    let top = TOOLBAR_HEIGHT + COLUMN_HEADING_HEIGHT;
    let h = (height - top).max(0);
    let count_i32 = count as i32;
    Ok((0..count_i32)
        .map(|index| {
            let left = (w * index) / count_i32;
            let right = (w * (index + 1)) / count_i32;
            ColumnBound {
                x: left,
                y: top,
                width: (right - left - 1).max(0),
                height: h,
            }
        })
        .collect())
}

pub fn is_auth_domain(domain: &str) -> bool {
    let normalized = domain.trim_start_matches('.').to_ascii_lowercase();
    matches!(normalized.as_str(), "x.com" | "twitter.com")
}

pub fn user_data_dir(test_mode: bool) -> Result<PathBuf, String> {
    let dir = if test_mode {
        let raw = std::env::var("X_VIEWER_TEST_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "X_VIEWER_TEST_DIR is required".to_string())?;
        PathBuf::from(raw)
    } else if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
        if !cfg.is_empty() && Path::new(&cfg).is_absolute() {
            PathBuf::from(cfg).join("x-viewer")
        } else {
            home_dir().join(".config").join("x-viewer")
        }
    } else {
        home_dir().join(".config").join("x-viewer")
    };
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn load_settings(settings_file: &Path) -> Settings {
    let Ok(raw) = fs::read_to_string(settings_file) else {
        return Settings::default();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Settings::default();
    };
    settings_from_value(&val)
}

pub fn save_settings(settings_file: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = settings_file.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = settings_file.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())? + "\n";
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(json.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    fs::rename(&tmp, settings_file).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn sanitized_user_agent(base_ua: &str) -> Option<String> {
    let parts: Vec<&str> = base_ua
        .split_whitespace()
        .filter(|tok| !tok.starts_with("XViewer/") && !tok.starts_with("Electron/"))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub fn is_internal_frame_uri(value: &str) -> bool {
    value == "about:blank"
        || value == "about:srcdoc"
        || value.starts_with("blob:")
        || value.starts_with("data:")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavPolicy {
    Use,
    IgnoreOnly,
    OpenExternal,
}

pub fn classify_navigation_uri(
    uri: &str,
    sec_fetch_dest: Option<&str>,
    is_link_click_no_frame: bool,
) -> NavPolicy {
    if is_x_url(uri) || is_internal_frame_uri(uri) {
        return NavPolicy::Use;
    }
    if parse_web_url(uri).is_none() {
        return NavPolicy::IgnoreOnly;
    }
    if matches!(sec_fetch_dest, Some("iframe" | "frame" | "embed" | "object")) {
        return NavPolicy::Use;
    }
    if sec_fetch_dest == Some("document") || is_link_click_no_frame {
        return NavPolicy::OpenExternal;
    }
    NavPolicy::Use
}

pub fn classify_main_frame_response(uri: &str, mime_supported: bool) -> NavPolicy {
    if !is_x_url(uri) && !is_internal_frame_uri(uri) {
        if parse_web_url(uri).is_some() {
            NavPolicy::OpenExternal
        } else {
            NavPolicy::IgnoreOnly
        }
    } else if !mime_supported {
        NavPolicy::IgnoreOnly
    } else {
        NavPolicy::Use
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn custom_column_accepts_x_list_urls_and_canonicalizes_twitter() {
        assert_eq!(
            custom_url("https://x.com/i/lists/12345").unwrap(),
            "https://x.com/i/lists/12345"
        );
        assert_eq!(
            custom_url("https://twitter.com/hatake716#top").unwrap(),
            "https://x.com/hatake716"
        );
        assert_eq!(
            custom_url("x.com/i/lists/123").unwrap(),
            "https://x.com/i/lists/123"
        );
        assert_eq!(custom_url("@hatake716").unwrap(), "https://x.com/hatake716");
        assert_eq!(
            custom_url("日本語 検索").unwrap(),
            format!("https://x.com/search?q={}&f=live", percent_encode_component("日本語 検索"))
        );
    }

    #[test]
    fn rejects_unsafe_urls() {
        for url in [
            "https://x.com.evil.test/home",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://user:pass@x.com/home",
            "http://x.com/home",
            "//evil.test",
            "https://x.com:8443/home",
            "https://evil.test/",
            "@invalid handle!",
            "",
        ] {
            assert!(!is_x_url(url), "expected is_x_url({url}) == false");
            assert!(custom_url(url).is_err(), "expected custom_url({url}) err");
        }
    }

    #[test]
    fn settings_clamp_size_and_ignore_malformed_saved_values() {
        let val = serde_json::json!({
            "columns": 9,
            "customUrl": "file:///tmp",
            "width": 4,
            "height": 999999,
        });
        let settings = settings_from_value(&val);
        assert_eq!(settings.columns, 3);
        assert_eq!(settings.width, 800);
        assert_eq!(settings.height, 4320);
        assert_eq!(settings.custom_url, "https://x.com/explore");
    }

    #[test]
    fn column_bounds_cover_content_without_overlaps_at_odd_widths() {
        for count in [1usize, 2, 3] {
            for width in [800, 801, 1499, 1500] {
                let bounds = column_bounds(width, 960, count).unwrap();
                assert_eq!(bounds.len(), count);
                let last = bounds.last().unwrap();
                assert_eq!(last.x + last.width, width - 1);
                for index in 1..count {
                    assert_eq!(
                        bounds[index - 1].x + bounds[index - 1].width + 1,
                        bounds[index].x
                    );
                }
                assert_eq!(bounds[0].y, 136);
                assert_eq!(bounds[0].height, 824);
            }
        }
        assert!(column_bounds(800, 600, 4).is_err());
        assert_eq!(column_bounds(0, 100, 1).unwrap()[0].height, 0);
    }

    #[test]
    fn auth_domain_matches_only_x_and_twitter() {
        assert!(is_auth_domain("x.com"));
        assert!(is_auth_domain(".x.com"));
        assert!(is_auth_domain("twitter.com"));
        assert!(is_auth_domain(".twitter.com"));
        assert!(!is_auth_domain("evilx.com"));
        assert!(!is_auth_domain("x.com.evil.test"));
    }

    #[test]
    fn settings_roundtrip_writes_0600_mode() {
        let td = tempfile::tempdir().unwrap();
        let file = td.path().join("settings.json");
        let s = Settings {
            columns: 2,
            custom_url: "https://x.com/rustlang".to_string(),
            width: 1400,
            height: 900,
        };
        save_settings(&file, &s).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load_settings(&file), s);
    }

    #[test]
    fn internal_frames_and_subframes_do_not_trigger_external_browser() {
        assert!(is_internal_frame_uri("about:blank"));
        assert!(is_internal_frame_uri("about:srcdoc"));
        assert!(is_internal_frame_uri("blob:https://x.com/uuid"));
        assert!(is_internal_frame_uri("data:text/html,ok"));
        assert!(!is_internal_frame_uri("javascript:alert(1)"));

        assert_eq!(classify_navigation_uri("https://x.com/i/flow/login", None, false), NavPolicy::Use);
        assert_eq!(classify_navigation_uri("about:blank", None, false), NavPolicy::Use);
        assert_eq!(classify_navigation_uri("javascript:alert(1)", None, true), NavPolicy::IgnoreOnly);
        assert_eq!(
            classify_navigation_uri("https://accounts.google.com/gsi/button", Some("iframe"), false),
            NavPolicy::Use
        );
        assert_eq!(
            classify_navigation_uri("https://accounts.google.com/gsi/button", None, false),
            NavPolicy::Use
        );
        assert_eq!(
            classify_navigation_uri("https://example.com/post", Some("document"), false),
            NavPolicy::OpenExternal
        );
        assert_eq!(
            classify_navigation_uri("https://example.com/post", None, true),
            NavPolicy::OpenExternal
        );
    }

    #[test]
    fn main_frame_response_and_ua_policies_behave_safely() {
        assert_eq!(classify_main_frame_response("https://x.com/home", true), NavPolicy::Use);
        assert_eq!(
            classify_main_frame_response("https://x.com/home", false),
            NavPolicy::IgnoreOnly
        );
        assert_eq!(
            classify_main_frame_response("https://example.com/", true),
            NavPolicy::OpenExternal
        );
        assert_eq!(
            classify_main_frame_response("file:///etc/passwd", true),
            NavPolicy::IgnoreOnly
        );
        assert_eq!(sanitized_user_agent(""), None);
        assert_eq!(
            sanitized_user_agent("Mozilla/5.0 XViewer/1.0 Safari/605.1.15").as_deref(),
            Some("Mozilla/5.0 Safari/605.1.15")
        );
    }
}
