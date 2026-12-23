//! Shared utilities: error formatting, option scoring, narinfo parsing, store path validation, HTTP helpers.

use crate::config::{MAX_FILE_SIZE, NIXOS_AUTH_PASS, NIXOS_AUTH_USER, VERSION};
use base64::Engine;
use chrono::DateTime;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

pub fn error(msg: &str) -> String {
    error_code(msg, "ERROR")
}

pub fn error_code(msg: &str, code: &str) -> String {
    format!("Error ({code}): {msg}")
}

/// Score option match prioritizing exact/prefix/segment matches (exact match to `mcp_nixos.utils.score_option_match`).
pub fn score_option_match(name: &str, description: &str, query: &str) -> i32 {
    let query_cf = query.to_lowercase();
    if query_cf.is_empty() {
        return 0;
    }
    let name_cf = name.to_lowercase();
    if name_cf == query_cf {
        return 100;
    }
    if name_cf.starts_with(&format!("{query_cf}.")) {
        return 80;
    }
    let name_parts: Vec<&str> = name_cf.split('.').collect();
    let query_parts: Vec<&str> = query_cf.split('.').collect();
    if name_parts.len() >= query_parts.len() {
        for start in 0..=(name_parts.len() - query_parts.len()) {
            if name_parts[start..start + query_parts.len()] == query_parts[..] {
                return 70 - (start.min(8) as i32);
            }
        }
    }
    if name_cf.contains(&query_cf) {
        return 60;
    }
    if description.to_lowercase().contains(&query_cf) {
        return 20;
    }
    0
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NarInfo {
    pub store_path: Option<String>,
    pub url: Option<String>,
    pub compression: Option<String>,
    pub file_hash: Option<String>,
    pub file_size: Option<u64>,
    pub nar_hash: Option<String>,
    pub nar_size: Option<u64>,
    pub references: Vec<String>,
}

pub fn parse_narinfo(text: &str) -> NarInfo {
    let mut info = NarInfo::default();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let val = val.trim();
        match key.trim() {
            "StorePath" => info.store_path = Some(val.to_string()),
            "URL" => info.url = Some(val.to_string()),
            "Compression" => info.compression = Some(val.to_string()),
            "FileHash" => info.file_hash = Some(val.to_string()),
            "FileSize" => info.file_size = val.parse::<u64>().ok(),
            "NarHash" => info.nar_hash = Some(val.to_string()),
            "NarSize" => info.nar_size = val.parse::<u64>().ok(),
            "References" => {
                info.references = val
                    .split_whitespace()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    info
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.2} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn version_key(version_str: &str) -> (i64, i64, i64) {
    let mut nums = [0i64; 3];
    for (i, part) in version_str.split('.').take(3).enumerate() {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        nums[i] = digits.parse::<i64>().unwrap_or(0);
    }
    (nums[0], nums[1], nums[2])
}

pub fn format_release(release: &Value, _package: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let ver = release
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let updated = release
        .get("last_updated")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut header = format!("* {ver}");
    if !updated.is_empty()
        && let Ok(dt) = DateTime::parse_from_rfc3339(updated)
    {
        header.push_str(&format!(" ({})", dt.format("%Y-%m-%d")));
    }
    lines.push(header);

    if let Some(summary) = release
        .get("platforms_summary")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("  Platforms: {summary}"));
    }

    let commit = release
        .get("commit_hash")
        .and_then(Value::as_str)
        .unwrap_or("");
    if commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()) {
        lines.push(format!("  Nixpkgs commit: {commit}"));
    }

    if let Some(systems) = release.get("systems").and_then(Value::as_object) {
        let mut sys_names: Vec<&String> = systems.keys().collect();
        sys_names.sort();
        if !sys_names.is_empty() && lines.iter().all(|l| !l.starts_with("  Platforms:")) {
            let joined = sys_names
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("  Systems: {joined}"));
        }
        for sys_info in systems.values() {
            if let Some(attrs) = sys_info.get("attr_paths").and_then(Value::as_array)
                && let Some(first) = attrs.first().and_then(Value::as_str)
            {
                lines.push(format!("  Attribute: {first}"));
                break;
            }
        }
    }
    lines
}

/// Validate an explicit `/nix/store/<32-nix-base32>-<name>[/...]` path safely.
pub fn validate_store_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("Store path must not be empty".to_string());
    }
    let path = Path::new(raw);
    if !path.starts_with("/nix/store/") {
        return Err("Path must start with /nix/store/".to_string());
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("Path traversal ('..') is not allowed".to_string());
        }
    }
    let rel = path
        .strip_prefix("/nix/store")
        .map_err(|_| "Path must start with /nix/store/".to_string())?;
    let mut comps = rel.components();
    let Some(Component::Normal(store_entry_os)) = comps.next() else {
        return Err("Invalid /nix/store/<hash>-<name> entry".to_string());
    };
    let entry_str = store_entry_os.to_string_lossy();
    let Some((hash, pkg_name)) = entry_str.split_once('-') else {
        return Err("Store entry must have <32-char-hash>-<name> format".to_string());
    };
    if hash.len() != 32 || pkg_name.is_empty() || !hash.chars().all(is_nix_base32) {
        return Err("Invalid 32-character Nix base32 hash in store path".to_string());
    }

    let store_root = Path::new("/nix/store").join(store_entry_os);
    if !store_root.exists() {
        return Err(format!("Store path does not exist: {}", path.display()));
    }
    let resolved = fs::canonicalize(path)
        .map_err(|_| format!("Path does not exist: {}", path.display()))?;
    if !resolved.starts_with("/nix/store/") {
        return Err("Symlink escapes /nix/store".to_string());
    }
    Ok(resolved)
}

fn is_nix_base32(c: char) -> bool {
    matches!(
        c,
        '0'..='9'
            | 'a'..='d'
            | 'f'..='n'
            | 'p'..='s'
            | 'v'..='z'
    )
}

pub fn is_binary_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 8192];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    buf[..n].contains(&0)
}

pub fn read_file_with_limit(path: &Path, line_limit: usize) -> Result<(String, usize, bool), String> {
    let meta = fs::metadata(path).map_err(|e| format!("Cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Not a regular file: {}", path.display()));
    }
    if meta.len() as usize > MAX_FILE_SIZE {
        return Err(format!(
            "File exceeds maximum size of {} ({})",
            format_size(MAX_FILE_SIZE as u64),
            format_size(meta.len())
        ));
    }
    if is_binary_file(path) {
        return Err(format!("Binary file cannot be read as text: {}", path.display()));
    }

    let file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut total_lines = 0usize;
    for line_res in reader.lines() {
        let line = line_res.map_err(|e| format!("Read error: {e}"))?;
        total_lines += 1;
        if lines.len() < line_limit {
            lines.push(line);
        }
    }
    let truncated = total_lines > line_limit;
    Ok((lines.join("\n"), total_lines, truncated))
}

// =============================================================================
// HTTP Helpers (pure-Rust `ureq` with rustls)
// =============================================================================

pub fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(timeout.min(Duration::from_secs(10)))
        .timeout_read(timeout)
        .timeout_write(timeout)
        .user_agent(&format!("mcp-nixos/{VERSION}"))
        .build()
}

pub fn nixos_basic_auth_header() -> String {
    let raw = format!("{NIXOS_AUTH_USER}:{NIXOS_AUTH_PASS}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Basic {encoded}")
}

#[derive(Debug)]
pub enum HttpErr {
    Status(u16, String),
    Timeout,
    Transport(String),
}

impl std::fmt::Display for HttpErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpErr::Status(code, msg) => write!(f, "HTTP {code}: {msg}"),
            HttpErr::Timeout => write!(f, "Request timed out"),
            HttpErr::Transport(msg) => write!(f, "{msg}"),
        }
    }
}

pub fn map_ureq_err(err: ureq::Error) -> HttpErr {
    match err {
        ureq::Error::Status(code, resp) => {
            let text = resp.into_string().unwrap_or_default();
            HttpErr::Status(code, text)
        }
        ureq::Error::Transport(t) => {
            let s = t.to_string();
            if s.to_ascii_lowercase().contains("timed out")
                || s.to_ascii_lowercase().contains("timeout")
            {
                HttpErr::Timeout
            } else {
                HttpErr::Transport(s)
            }
        }
    }
}

pub fn get_json(
    url: &str,
    query_params: &[(&str, &str)],
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<Value, HttpErr> {
    let agent = http_agent(timeout);
    let mut req = agent.get(url).set("Accept", "application/json");
    for (k, v) in query_params {
        req = req.query(k, v);
    }
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = req.call().map_err(map_ureq_err)?;
    let body = resp
        .into_string()
        .map_err(|e| HttpErr::Transport(e.to_string()))?;
    serde_json::from_str(&body).map_err(|e| HttpErr::Transport(format!("JSON parse error: {e}")))
}

pub fn get_text(
    url: &str,
    query_params: &[(&str, &str)],
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<String, HttpErr> {
    let agent = http_agent(timeout);
    let mut req = agent.get(url);
    for (k, v) in query_params {
        req = req.query(k, v);
    }
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = req.call().map_err(map_ureq_err)?;
    resp.into_string()
        .map_err(|e| HttpErr::Transport(e.to_string()))
}

pub fn head_status(url: &str, timeout: Duration) -> Result<u16, HttpErr> {
    let agent = http_agent(timeout);
    match agent.head(url).call() {
        Ok(resp) => Ok(resp.status()),
        Err(ureq::Error::Status(code, _)) => Ok(code),
        Err(other) => Err(map_ureq_err(other)),
    }
}

pub fn get_stream_bounded(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
) -> Result<(String, bool), HttpErr> {
    let agent = http_agent(timeout);
    let resp = agent.get(url).call().map_err(map_ureq_err)?;
    let mut reader = resp.into_reader();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| HttpErr::Transport(e.to_string()))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > max_bytes {
            break;
        }
    }
    let truncated = buf.len() > max_bytes;
    let slice = if truncated { &buf[..max_bytes] } else { &buf[..] };
    let text = String::from_utf8_lossy(slice).into_owned();
    Ok((text, truncated))
}

pub fn post_json(
    url: &str,
    payload: &Value,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<Value, HttpErr> {
    let agent = http_agent(timeout);
    let mut req = agent
        .post(url)
        .set("Accept", "application/json")
        .set("Content-Type", "application/json");
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let body_str = serde_json::to_string(payload)
        .map_err(|e| HttpErr::Transport(format!("JSON encode error: {e}")))?;
    let resp = req.send_string(&body_str).map_err(map_ureq_err)?;
    let resp_str = resp
        .into_string()
        .map_err(|e| HttpErr::Transport(e.to_string()))?;
    serde_json::from_str(&resp_str)
        .map_err(|e| HttpErr::Transport(format!("JSON parse error: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_option_match_follows_tier_hierarchy() {
        assert_eq!(score_option_match("programs.git.enable", "", "programs.git.enable"), 100);
        assert_eq!(score_option_match("programs.git.enable", "", "programs.git"), 80);
        let seg1 = score_option_match("programs.git.enable", "", "git");
        let seg2 = score_option_match("programs.difftastic.git.enable", "", "git");
        let sub = score_option_match("programs.bun.enableGitIntegration", "", "git");
        assert!(seg1 > seg2 && seg2 > sub);
    }

    #[test]
    fn narinfo_and_size_formatting() {
        let raw = "StorePath: /nix/store/abc-hello\nCompression: xz\nFileSize: 1024\nNarSize: 1048576\nReferences: a b\n";
        let n = parse_narinfo(raw);
        assert_eq!(n.compression.as_deref(), Some("xz"));
        assert_eq!(n.file_size, Some(1024));
        assert_eq!(format_size(1024), "1.00 KB");
        assert_eq!(format_size(1_048_576), "1.00 MB");
    }

    #[test]
    fn store_path_validation_rejects_traversal_and_non_store() {
        assert!(validate_store_path("/etc/passwd").is_err());
        assert!(validate_store_path("/nix/store/../../../etc/passwd").is_err());
        assert!(validate_store_path("/nix/store/short-pkg").is_err());
    }
}
