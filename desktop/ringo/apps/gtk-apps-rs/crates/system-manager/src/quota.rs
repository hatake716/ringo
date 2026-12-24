//! AI subscription quota reader matching `quota.py`.

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use serde_json::{json, Value};

use crate::proc_util::{kill_process_group, run_command_timeout, run_command_timeout_env, CmdError};

#[derive(Debug, Clone)]
pub struct QuotaUnavailable(pub String);

impl std::fmt::Display for QuotaUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub label: String,
    pub remaining_percent: f64,
    pub reset: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QuotaResult {
    pub name: &'static str,
    pub url: &'static str,
    pub windows: Vec<QuotaWindow>,
    pub source: Option<String>,
    pub detail: String,
}

fn is_finite_num(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    if val.is_boolean() {
        return None;
    }
    let f = val.as_f64()?;
    if f.is_finite() { Some(f) } else { None }
}

fn parse_reset(reset: Option<&Value>) -> Option<DateTime<Local>> {
    let v = reset?;
    if v.is_boolean() {
        return None;
    }
    if let Some(ts) = v.as_f64() {
        if !ts.is_finite() {
            return None;
        }
        let secs = ts.trunc() as i64;
        let nsecs = ((ts.fract().abs()) * 1e9) as u32;
        return Local.timestamp_opt(secs, nsecs).single();
    }
    if let Some(s) = v.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&Local));
        }
    }
    None
}

fn build_window(label: String, percent: Option<f64>, reset: Option<&Value>, used: bool) -> Option<QuotaWindow> {
    let p = percent?;
    if !(0.0..=100.0).contains(&p) {
        return None;
    }
    let remaining = if used { 100.0 - p } else { p };
    let mut reset_str = None;
    if let Some(when) = parse_reset(reset) {
        if when.timestamp_millis() <= Local::now().timestamp_millis() {
            return None;
        }
        reset_str = Some(when.format("%m/%d %H:%M").to_string());
    }
    Some(QuotaWindow {
        label,
        remaining_percent: remaining,
        reset: reset_str,
    })
}

fn format_duration(minutes: Option<&Value>) -> String {
    let Some(v) = minutes else {
        return "利用枠".to_string();
    };
    if v.is_boolean() {
        return "利用枠".to_string();
    }
    let Some(m) = v.as_i64() else {
        return "利用枠".to_string();
    };
    if m <= 0 {
        return "利用枠".to_string();
    }
    if m % 1440 == 0 {
        format!("{} 日間", m / 1440)
    } else if m % 60 == 0 {
        format!("{} 時間", m / 60)
    } else {
        format!("{m} 分間")
    }
}

pub fn codex_windows(result: &Value) -> Vec<QuotaWindow> {
    let Some(obj) = result.as_object() else {
        return Vec::new();
    };
    let mut owned_fallback = serde_json::Map::new();
    let buckets = if let Some(b) = obj.get("rateLimitsByLimitId").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        b
    } else if let Some(bucket) = obj.get("rateLimits").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        let key = bucket
            .get("limitId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("codex")
            .to_string();
        owned_fallback.insert(key, Value::Object(bucket.clone()));
        &owned_fallback
    } else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for (key, bucket_val) in buckets {
        let Some(bucket) = bucket_val.as_object() else {
            continue;
        };
        let name = bucket
            .get("limitName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(if key == "codex" { "Work / Codex" } else { key.as_str() });
        for period in ["primary", "secondary"] {
            let Some(value) = bucket.get(period).and_then(Value::as_object) else {
                continue;
            };
            let label = format!("{name} · {}", format_duration(value.get("windowDurationMins")));
            if let Some(row) = build_window(
                label,
                is_finite_num(value.get("usedPercent")),
                value.get("resetsAt"),
                true,
            ) {
                windows.push(row);
            }
        }
    }
    windows
}

pub fn claude_windows(result: &Value) -> Vec<QuotaWindow> {
    let Some(obj) = result.as_object() else {
        return Vec::new();
    };
    if !obj.get("rate_limits_available").and_then(Value::as_bool).unwrap_or(false) {
        return Vec::new();
    }
    let Some(limits) = obj.get("rate_limits").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    for (key, label) in [
        ("five_hour", "5 時間"),
        ("seven_day", "7 日間"),
        ("seven_day_opus", "Opus · 7 日間"),
        ("seven_day_sonnet", "Sonnet · 7 日間"),
    ] {
        let Some(val) = limits.get(key).and_then(Value::as_object) else {
            continue;
        };
        if let Some(row) = build_window(
            label.to_string(),
            is_finite_num(val.get("utilization")),
            val.get("resets_at"),
            true,
        ) {
            windows.push(row);
        }
    }
    windows
}

pub fn agy_windows(result: &Value) -> Result<Vec<QuotaWindow>, QuotaUnavailable> {
    let Some(obj) = result.as_object() else {
        return Err(QuotaUnavailable(String::new()));
    };
    let cmd = obj.get("command").and_then(Value::as_object);
    let status_ok = obj.get("status").and_then(Value::as_str) == Some("SUCCESS");
    let cmd_ok = cmd.and_then(|c| c.get("name")).and_then(Value::as_str) == Some("usage");
    let turns_ok = obj.get("num_turns").and_then(Value::as_i64) == Some(0);
    if !status_ok || !cmd_ok || !turns_ok {
        return Err(QuotaUnavailable(String::new()));
    }
    let Some(groups) = cmd
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
    else {
        return Err(QuotaUnavailable(String::new()));
    };

    let mut windows = Vec::new();
    for g_val in groups {
        let Some(group) = g_val.as_object() else {
            continue;
        };
        let Some(raw_name) = group.get("name").and_then(Value::as_str) else {
            return Err(QuotaUnavailable(String::new()));
        };
        let group_name = match raw_name {
            "Gemini Models" => "Gemini",
            "Claude and GPT models" => "Claude / GPT",
            other => other,
        };
        if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
            for b_val in buckets {
                let Some(bucket) = b_val.as_object() else {
                    continue;
                };
                if bucket.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                let period = match bucket.get("window").and_then(Value::as_str) {
                    Some("weekly") => Some("7 日間"),
                    Some("5h") => Some("5 時間"),
                    _ => None,
                };
                let bucket_label = period
                    .or_else(|| bucket.get("name").and_then(Value::as_str))
                    .unwrap_or("利用枠");
                let label = format!("{group_name} · {bucket_label}");
                if let Some(frac) = is_finite_num(bucket.get("remaining_fraction")) {
                    if let Some(row) = build_window(
                        label,
                        Some(100.0 * frac),
                        bucket.get("reset_time"),
                        false,
                    ) {
                        windows.push(row);
                    }
                }
            }
        }
    }
    Ok(windows)
}

enum ClientErr {
    NotFound,
    Timeout,
    Unavailable(String),
}

struct ChildGuard(Option<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            kill_process_group(&mut c);
        }
    }
}

fn spawn_stdio_client(prog: &str, args: &[&str]) -> Result<Child, ClientErr> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .current_dir(Path::new("/"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(c) => Ok(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ClientErr::NotFound),
        Err(_) => Err(ClientErr::Unavailable(String::new())),
    }
}

fn read_codex() -> Result<Vec<QuotaWindow>, ClientErr> {
    let deadline = Instant::now() + Duration::from_secs(22);
    let mut child = spawn_stdio_client("codex", &["app-server", "--listen", "stdio://"])?;
    let mut stdin = child.stdin.take().ok_or_else(|| ClientErr::Unavailable(String::new()))?;
    let stdout = child.stdout.take().ok_or_else(|| ClientErr::Unavailable(String::new()))?;
    let _guard = ChildGuard(Some(child));

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout.take(1 << 20));
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if tx.send(std::mem::take(&mut line)).is_err() {
                break;
            }
        }
    });

    let mut call = |msg: &Value, expected_id: Option<i64>| -> Result<Option<Value>, ClientErr> {
        let encoded = format!("{msg}\n");
        if stdin.write_all(encoded.as_bytes()).is_err() || stdin.flush().is_err() {
            return Err(ClientErr::Unavailable(String::new()));
        }
        let Some(eid) = expected_id else {
            return Ok(None);
        };
        loop {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(ClientErr::Timeout);
            };
            let line = match rx.recv_timeout(rem) {
                Ok(l) => l,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Err(ClientErr::Timeout),
                Err(_) => return Err(ClientErr::Unavailable(String::new())),
            };
            let reply: Value = serde_json::from_str(&line).map_err(|_| ClientErr::Unavailable(String::new()))?;
            if reply.get("id").and_then(Value::as_i64) == Some(eid) {
                if reply.get("error").is_some() {
                    return Err(ClientErr::Unavailable(String::new()));
                }
                return Ok(reply.get("result").cloned());
            }
        }
    };

    call(
        &json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "system_manager", "version": "1"}}}),
        Some(1),
    )?;
    call(&json!({"method": "initialized"}), None)?;
    let res = call(&json!({"id": 2, "method": "account/rateLimits/read"}), Some(2))?
        .ok_or_else(|| ClientErr::Unavailable(String::new()))?;
    drop(stdin);
    Ok(codex_windows(&res))
}

fn read_claude() -> Result<Vec<QuotaWindow>, ClientErr> {
    let req = json!({
        "type": "control_request",
        "request_id": "quota",
        "request": {"subtype": "get_usage", "skip_behaviors": true},
    });
    let input = format!("{req}\n");
    let out = run_command_timeout(
        "claude",
        &[
            "-p",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ],
        Some(input.as_bytes()),
        Some(Path::new("/")),
        Duration::from_secs(22),
        1 << 20,
    )
    .map_err(|e| match e {
        CmdError::NotFound(_) => ClientErr::NotFound,
        CmdError::Timeout => ClientErr::Timeout,
        CmdError::Spawn(_) => ClientErr::Unavailable(String::new()),
    })?;

    for line in out.stdout.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(resp) = val.get("response").and_then(Value::as_object) else {
            continue;
        };
        if resp.get("request_id").and_then(Value::as_str) == Some("quota")
            && resp.get("subtype").and_then(Value::as_str) == Some("success")
        {
            let inner = resp.get("response").ok_or_else(|| ClientErr::Unavailable(String::new()))?;
            return Ok(claude_windows(inner));
        }
    }
    Err(ClientErr::Unavailable(String::new()))
}

pub fn check_agy_session_bus(runtime: Option<&str>, address: Option<&str>) -> Result<(), QuotaUnavailable> {
    if let (Some(rt), Some(addr)) = (runtime, address) {
        if !rt.is_empty() && !addr.is_empty() {
            let expected = format!("unix:path={rt}/bus");
            let buses: Vec<&str> = addr
                .split(';')
                .map(|item| item.split_once(',').map(|(b, _)| b).unwrap_or(item))
                .collect();
            if !buses.contains(&expected.as_str()) {
                return Err(QuotaUnavailable(
                    "デスクトップのユーザーセッションから開くと利用枠を確認できます。".into(),
                ));
            }
        }
    }
    Ok(())
}

fn agy_has_local_state() -> bool {
    let cfg_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")));
    if let Some(cfg) = cfg_home {
        if cfg.join("antigravity").join("credential-user-scope").is_file() {
            return true;
        }
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        if std::path::PathBuf::from(home)
            .join(".gemini")
            .join("antigravity")
            .join("antigravity_state.pbtxt")
            .is_file()
        {
            return true;
        }
    }
    false
}

/// Create a temporary directory containing a no-op failing `xdg-open` stub so a
/// background quota probe can never spawn a desktop browser / OAuth popup.
struct NoBrowserPathGuard {
    dir: Option<std::path::PathBuf>,
    path_env: String,
}

impl NoBrowserPathGuard {
    fn new() -> Self {
        let orig_path = env::var("PATH").unwrap_or_default();
        let dir = env::temp_dir().join(format!("ringo-nobrowser-{}", std::process::id()));
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let stub = dir.join("xdg-open");
            if std::fs::write(&stub, b"#!/bin/sh\nexit 1\n").is_ok() {
                let _ = std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755));
                let joined = if orig_path.is_empty() {
                    dir.to_string_lossy().into_owned()
                } else {
                    format!("{}:{orig_path}", dir.display())
                };
                return Self {
                    dir: Some(dir),
                    path_env: joined,
                };
            }
        }
        Self {
            dir: None,
            path_env: orig_path,
        }
    }
}

impl Drop for NoBrowserPathGuard {
    fn drop(&mut self) {
        if let Some(ref d) = self.dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn read_antigravity() -> Result<Vec<QuotaWindow>, ClientErr> {
    let rt = env::var("XDG_RUNTIME_DIR").ok();
    let addr = env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    check_agy_session_bus(rt.as_deref(), addr.as_deref())
        .map_err(|e| ClientErr::Unavailable(e.0))?;

    if !agy_has_local_state() {
        return Err(ClientErr::Unavailable(
            "未ログインです。Antigravity CLI でログインすると利用枠を確認できます。".into(),
        ));
    }

    let no_browser = NoBrowserPathGuard::new();
    let out = run_command_timeout_env(
        "agy",
        &["--print", "/usage", "--output-format", "json", "--print-timeout", "15s"],
        None,
        Some(Path::new("/")),
        Duration::from_secs(22),
        1 << 20,
        &[
            ("BROWSER", "/bin/false"),
            ("NO_BROWSER", "1"),
            ("PATH", no_browser.path_env.as_str()),
        ],
        &["DISPLAY", "WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP"],
    )
    .map_err(|e| match e {
        CmdError::NotFound(_) => ClientErr::NotFound,
        CmdError::Timeout => ClientErr::Timeout,
        CmdError::Spawn(_) => ClientErr::Unavailable(String::new()),
    })?;

    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| ClientErr::Unavailable(String::new()))?;
    agy_windows(&val).map_err(|e| ClientErr::Unavailable(e.0))
}

pub fn format_percent(p: f64) -> String {
    if p > 0.0 && p < 0.1 {
        "<0.1".to_string()
    } else {
        let s = format!("{p:.1}");
        s.strip_suffix(".0").unwrap_or(&s).to_string()
    }
}

fn build_result(
    name: &'static str,
    url: &'static str,
    source_desc: &'static str,
    hint: &'static str,
    res: Result<Vec<QuotaWindow>, ClientErr>,
) -> QuotaResult {
    match res {
        Ok(windows) if !windows.is_empty() => {
            let mut lines = Vec::new();
            for w in &windows {
                let mut line = format!("{}　残り {}%", w.label, format_percent(w.remaining_percent));
                if let Some(ref r) = w.reset {
                    line.push_str(&format!("　{r} リセット"));
                }
                lines.push(line);
            }
            let stamp = Local::now().format("%H:%M");
            let source = format!("{source_desc}　取得 {stamp}");
            lines.push(source.clone());
            QuotaResult {
                name,
                url,
                windows,
                source: Some(source),
                detail: lines.join("\n"),
            }
        }
        Ok(_) => QuotaResult {
            name,
            url,
            windows: Vec::new(),
            source: None,
            detail: format!("利用枠を取得できません。{hint}"),
        },
        Err(ClientErr::NotFound) => QuotaResult {
            name,
            url,
            windows: Vec::new(),
            source: None,
            detail: format!("公式 CLI が見つかりません。{hint}"),
        },
        Err(ClientErr::Timeout) => QuotaResult {
            name,
            url,
            windows: Vec::new(),
            source: None,
            detail: format!("取得がタイムアウトしました。{hint}"),
        },
        Err(ClientErr::Unavailable(msg)) => QuotaResult {
            name,
            url,
            windows: Vec::new(),
            source: None,
            detail: if msg.is_empty() {
                format!("利用枠を取得できません。{hint}")
            } else {
                msg
            },
        },
    }
}

pub fn read_quotas() -> Vec<QuotaResult> {
    let h1 = std::thread::spawn(read_codex);
    let h2 = std::thread::spawn(read_claude);
    let h3 = std::thread::spawn(read_antigravity);

    let r1 = h1.join().unwrap_or(Err(ClientErr::Unavailable(String::new())));
    let r2 = h2.join().unwrap_or(Err(ClientErr::Unavailable(String::new())));
    let r3 = h3.join().unwrap_or(Err(ClientErr::Unavailable(String::new())));

    vec![
        build_result(
            "ChatGPT",
            "https://chatgpt.com/settings/usage",
            "ChatGPT Work と Codex の共有枠。通常チャットの残りメッセージ数は取得対象外です。",
            "Codex の ChatGPT ログインと利用状況を確認してください。",
            r1,
        ),
        build_result(
            "Claude",
            "https://claude.ai/settings/usage",
            "Claude Code の契約利用枠（個人プランは Claude と共有）",
            "Claude Code のログインと利用状況を確認してください。",
            r2,
        ),
        build_result(
            "Antigravity",
            "https://antigravity.google/docs/cli/commands/usage",
            "Antigravity CLI · /usage",
            "Antigravity CLI のログインと /usage を確認してください。",
            r3,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_uses_server_windows_and_rejects_expired_measurements() {
        let result = json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "primary": {"usedPercent": 82, "windowDurationMins": 10080},
                    "secondary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 2},
                }
            },
            "rateLimits": {"primary": {"usedPercent": 1}},
        });
        assert_eq!(
            codex_windows(&result),
            vec![QuotaWindow {
                label: "Work / Codex · 7 日間".to_string(),
                remaining_percent: 18.0,
                reset: None,
            }]
        );
    }

    #[test]
    fn claude_converts_used_and_accepts_a_real_zero() {
        let limits = json!({
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": 100},
                "seven_day": {"utilization": 0},
                "seven_day_opus": null,
                "seven_day_sonnet": {"utilization": false},
            }
        });
        let rem: Vec<f64> = claude_windows(&limits).into_iter().map(|w| w.remaining_percent).collect();
        assert_eq!(rem, vec![0.0, 100.0]);
        let off = json!({
            "rate_limits_available": false,
            "rate_limits": limits["rate_limits"].clone(),
        });
        assert!(claude_windows(&off).is_empty());
    }

    #[test]
    fn agy_reads_structured_buckets_and_ignores_non_quota_output() {
        let mut result = json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "response": "100% remaining",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "name": "Gemini Models",
                        "buckets": [
                            {"window": "weekly", "remaining_fraction": 0.125},
                            {"window": "5h", "remaining_fraction": 0, "disabled": true},
                        ]
                    }]
                }
            }
        });
        assert_eq!(
            agy_windows(&result).unwrap(),
            vec![QuotaWindow {
                label: "Gemini · 7 日間".to_string(),
                remaining_percent: 12.5,
                reset: None,
            }]
        );
        result["num_turns"] = json!(1);
        assert!(agy_windows(&result).is_err());
    }

    #[test]
    fn private_dbus_is_rejected() {
        let err = check_agy_session_bus(Some("/run/user/1000"), Some("unix:path=/tmp/test-bus")).unwrap_err();
        assert!(err.0.contains("セッション"));
    }

    #[test]
    fn one_offline_provider_leaves_other_readings_intact() {
        let actual = vec![QuotaWindow {
            label: "7 日間".to_string(),
            remaining_percent: 36.0,
            reset: None,
        }];
        let chat = build_result("ChatGPT", "u", "通常チャット", "hint", Ok(actual.clone()));
        let claude = build_result("Claude", "u", "s", "hint", Err(ClientErr::NotFound));
        let agy = build_result("Antigravity", "u", "s", "hint", Ok(Vec::new()));
        assert_eq!(chat.windows, actual);
        assert!(chat.detail.contains("通常チャット"));
        assert!(claude.windows.is_empty());
        assert!(claude.detail.contains("CLI が見つかりません"));
        assert!(agy.windows.is_empty());
        assert!(agy.detail.contains("取得できません"));
    }

    #[test]
    fn no_browser_path_guard_installs_failing_xdg_open_stub_and_cleans_up() {
        let dir_path = {
            let guard = NoBrowserPathGuard::new();
            let dir = guard.dir.clone().expect("stub dir created");
            let stub = dir.join("xdg-open");
            assert!(stub.is_file());
            let status = Command::new(&stub)
                .arg("https://example.invalid")
                .status()
                .expect("run stub");
            assert!(!status.success());
            assert!(guard.path_env.starts_with(&dir.to_string_lossy().into_owned()));
            dir
        };
        assert!(!dir_path.exists(), "stub dir removed on drop");
    }
}
