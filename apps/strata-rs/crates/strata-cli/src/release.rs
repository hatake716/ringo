//! Idle Strata GPU memory release helper for Win11 VM launch (`strata-release-for-win11`).

use crate::http_local::request_http;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseError(pub String);

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Resolve the configured release host (`STRATA_RELEASE_HOST` or `127.0.0.1`).
pub fn configured_host() -> String {
    std::env::var("STRATA_RELEASE_HOST")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Resolve the configured release port (`STRATA_RELEASE_PORT` or `8080`).
pub fn configured_port() -> u16 {
    std::env::var("STRATA_RELEASE_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8080)
}

/// Read the active user service's `STRATA_API_KEY` from `/proc/<MainPID>/environ`.
/// Returns `Ok(None)` if the systemd user bus or `strata.service` is inactive.
pub fn service_key() -> Result<Option<String>, ReleaseError> {
    let uid = unsafe { libc::geteuid() };
    let bus = PathBuf::from(format!("/run/user/{uid}/bus"));
    if !bus.exists() {
        return Ok(None);
    }

    let out = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "strata.service",
            "-p",
            "ActiveState",
            "-p",
            "MainPID",
        ])
        .output()
        .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))?;

    if !out.status.success() {
        return Err(ReleaseError(
            "Strata の状態・認証・メモリ解放を確認できません。".to_string(),
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut active_state = String::new();
    let mut main_pid: i64 = 0;
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "ActiveState" => active_state = v.to_string(),
                "MainPID" => {
                    main_pid = v
                        .parse::<i64>()
                        .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))?;
                }
                _ => {}
            }
        }
    }

    if (active_state == "inactive" || active_state == "failed") && main_pid == 0 {
        return Ok(None);
    }
    if active_state != "active" || main_pid <= 0 {
        return Err(ReleaseError(
            "Strata は起動または停止中です。完了後に再試行してください。".to_string(),
        ));
    }

    let env_bytes = fs::read(format!("/proc/{main_pid}/environ"))
        .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))?;
    for entry in env_bytes.split(|&b| b == 0) {
        if let Some(val) = entry.strip_prefix(b"STRATA_API_KEY=") {
            let decoded = std::str::from_utf8(val)
                .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))?;
            return Ok(Some(decoded.to_string()));
        }
    }
    Ok(Some(String::new()))
}

fn api_request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    key: &str,
    timeout: Duration,
) -> Result<Value, ReleaseError> {
    let expected_status = if method == "POST" { 202 } else { 200 };
    let body = if method == "POST" { Some(&b"{}"[..]) } else { None };
    let resp = request_http(host, port, method, path, Some(key), body, timeout, 131_072)
        .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))?;

    if resp.status == 409 {
        return Err(ReleaseError(
            "Strata が回答・ツール処理・モデル切替中です。完了後に再試行してください。".to_string(),
        ));
    }
    if resp.status != expected_status {
        return Err(ReleaseError(format!(
            "Strata のメモリ解放 API が HTTP {} を返しました。",
            resp.status
        )));
    }
    resp.json()
        .map_err(|_| ReleaseError("Strata の状態・認証・メモリ解放を確認できません。".to_string()))
}

/// Request GPU memory release from Strata and poll until `ready`, `loaded=false`, `busy=false`.
pub fn release_with_key(
    host: &str,
    port: u16,
    key: Option<&str>,
    timeout: Duration,
) -> Result<(), ReleaseError> {
    let Some(key) = key else {
        return Ok(());
    };
    let deadline = Instant::now() + timeout;
    let first_timeout = timeout.min(Duration::from_secs(5));
    let mut status = api_request(host, port, "POST", "/strata/memory/release", key, first_timeout)?;

    while status.get("state").and_then(Value::as_str) == Some("releasing") {
        let now = Instant::now();
        if now >= deadline {
            return Err(ReleaseError(
                "Strata のメモリ解放がタイムアウトしました。".to_string(),
            ));
        }
        let left = deadline - now;
        std::thread::sleep(left.min(Duration::from_millis(200)));
        let now2 = Instant::now();
        if now2 >= deadline {
            return Err(ReleaseError(
                "Strata のメモリ解放がタイムアウトしました。".to_string(),
            ));
        }
        let req_timeout = (deadline - now2)
            .min(Duration::from_secs(5))
            .max(Duration::from_millis(10));
        status = api_request(host, port, "GET", "/strata/models", key, req_timeout)?;
    }

    let ok_state = status.get("state").and_then(Value::as_str) == Some("ready");
    let ok_loaded = status.get("loaded").and_then(Value::as_bool) == Some(false);
    let ok_busy = status.get("busy").and_then(Value::as_bool) == Some(false);
    if !ok_state || !ok_loaded || !ok_busy {
        return Err(ReleaseError(
            "Strata の処理終了と GPU メモリの解放を確認できません。".to_string(),
        ));
    }
    Ok(())
}

/// Execute full pre-VM release check as running non-root user.
pub fn run_default_release() -> Result<(), ReleaseError> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(ReleaseError(
            "Strata サービスの所有ユーザーで実行してください。".to_string(),
        ));
    }
    // Bound entire hook duration like signal.alarm(40) in Python.
    unsafe {
        libc::alarm(40);
    }
    let key = service_key()?;
    let host = configured_host();
    let port = configured_port();
    let timeout_secs = std::env::var("STRATA_RELEASE_TIMEOUT")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(35.0);
    release_with_key(&host, port, key.as_deref(), Duration::from_secs_f64(timeout_secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_mock_sequence(responses: Vec<(u16, String)>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("").to_string();
                paths.push(first);
                let reason = match status {
                    200 => "OK",
                    202 => "Accepted",
                    409 => "Conflict",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
            paths
        });
        (port, handle)
    }

    #[test]
    fn release_polls_until_ready_and_unloaded() {
        let (port, handle) = spawn_mock_sequence(vec![
            (202, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
            (200, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
            (200, r#"{"state":"ready","loaded":false,"busy":false}"#.to_string()),
        ]);
        release_with_key("127.0.0.1", port, Some("secret-k"), Duration::from_secs(5)).unwrap();
        let reqs = handle.join().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].starts_with("POST /strata/memory/release "));
        assert!(reqs[1].starts_with("GET /strata/models "));
        assert!(reqs[2].starts_with("GET /strata/models "));
    }

    #[test]
    fn release_reports_busy_409_and_never_echoes_secret() {
        let (port, handle) = spawn_mock_sequence(vec![
            (409, r#"{"error":"busy"}"#.to_string()),
        ]);
        let err = release_with_key("127.0.0.1", port, Some("super-secret-xyz"), Duration::from_secs(5))
            .unwrap_err();
        handle.join().unwrap();
        assert!(err.0.contains("409") || err.0.contains("回答"));
        assert!(!err.0.contains("super-secret-xyz"));
    }

    #[test]
    fn release_times_out_cleanly() {
        let (port, _handle) = spawn_mock_sequence(vec![
            (202, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
            (200, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
            (200, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
            (200, r#"{"state":"releasing","loaded":true,"busy":false}"#.to_string()),
        ]);
        let err = release_with_key("127.0.0.1", port, Some("k"), Duration::from_millis(80))
            .unwrap_err();
        assert!(err.0.contains("タイムアウト"), "{}", err.0);
    }
}
