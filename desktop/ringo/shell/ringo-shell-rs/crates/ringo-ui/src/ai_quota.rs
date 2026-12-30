//! Shared real-time AI agent remaining quota poller, cache, and configuration
//! for the `ai-quota` desktop widget (`AI 残り利用枠`).

use chrono::{DateTime, Local, Utc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub const MAX_SELECTED_AGENTS: usize = 5;
pub const DEFAULT_AI_AGENTS: &[&str] = &[
    "antigravity-gemini",
    "codex",
    "claude-code",
    "antigravity-3p",
];

const POLL_INTERVAL_SECS: u64 = 30;
const BACKOFF_STEPS_SECS: &[u64] = &[30, 60, 120];
const CLAUDE_CACHE_MAX_AGE_SECS: u64 = 6 * 3600;
const AGY_TIMEOUT: Duration = Duration::from_secs(15);
const CODEX_TIMEOUT: Duration = Duration::from_secs(10);
const CLAUDE_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const CLAUDE_MONITOR_TIMEOUT: Duration = Duration::from_secs(8);
const OPENCODE_TIMEOUT: Duration = Duration::from_secs(5);
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy)]
pub struct AiAgentSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub short_name: &'static str,
    pub sub_label: &'static str,
    pub chip_label: &'static str,
    pub category_tag: &'static str,
}

pub const AI_AGENTS: &[AiAgentSpec] = &[
    AiAgentSpec {
        id: "antigravity-gemini",
        name: "Antigravity",
        short_name: "AGY Gem",
        sub_label: "Gemini",
        chip_label: "Antigravity (Gemini)",
        category_tag: "AGY",
    },
    AiAgentSpec {
        id: "codex",
        name: "Codex",
        short_name: "Codex",
        sub_label: "OpenAI",
        chip_label: "Codex (OpenAI)",
        category_tag: "OpenAI",
    },
    AiAgentSpec {
        id: "claude-code",
        name: "Claude Code",
        short_name: "Claude",
        sub_label: "Anthropic",
        chip_label: "Claude Code (Anthropic)",
        category_tag: "Claude",
    },
    AiAgentSpec {
        id: "antigravity-3p",
        name: "AGY 3P",
        short_name: "AGY 3P",
        sub_label: "Claude/GPT",
        chip_label: "Antigravity (Claude/GPT)",
        category_tag: "AGY",
    },
    AiAgentSpec {
        id: "opencode",
        name: "OpenCode",
        short_name: "OpenCode",
        sub_label: "Strata ローカル",
        chip_label: "OpenCode (Strata ローカル)",
        category_tag: "Local",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaTier {
    Healthy,
    Warning,
    Critical,
    Unlimited,
}

impl QuotaTier {
    pub fn from_remaining_pct(pct: f64) -> Self {
        if !pct.is_finite() || pct >= 50.0 {
            Self::Healthy
        } else if pct >= 20.0 {
            Self::Warning
        } else {
            Self::Critical
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Healthy => "ok",
            Self::Warning => "warn",
            Self::Critical => "crit",
            Self::Unlimited => "unlimited",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaBucket {
    pub label: String,
    pub short_tag: String,
    pub remaining_pct: f64,
    pub reset_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentQuotaStatus {
    Active {
        primary: QuotaBucket,
        secondary: Option<QuotaBucket>,
        plan: Option<String>,
        credits_note: Option<String>,
        detail_note: Option<String>,
        is_estimate: bool,
        stale: bool,
    },
    Unlimited {
        label: String,
        detail: String,
        active: bool,
    },
    Informational {
        summary: String,
    },
    Idle {
        plan: Option<String>,
        detail: String,
    },
    NotLoggedIn {
        hint: String,
    },
    NotInstalled,
    Error {
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct AgentQuotaInfo {
    pub id: String,
    pub status: AgentQuotaStatus,
    pub fetched_at: DateTime<Local>,
}

#[derive(Debug, Clone)]
pub struct AiQuotaSnapshot {
    pub revision: u64,
    pub selected_agents: Vec<String>,
    pub entries: HashMap<String, AgentQuotaInfo>,
    pub last_updated: Option<DateTime<Local>>,
    pub fetching: bool,
    pub any_error: bool,
}

pub fn default_agents() -> Vec<String> {
    DEFAULT_AI_AGENTS.iter().map(|s| (*s).to_string()).collect()
}

pub fn find_agent(id: &str) -> Option<&'static AiAgentSpec> {
    let trimmed = id.trim();
    AI_AGENTS
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(trimmed))
}

pub fn display_labels_for(id: &str) -> (String, String, &'static str) {
    if let Some(spec) = find_agent(id) {
        (
            spec.name.to_string(),
            spec.sub_label.to_string(),
            spec.category_tag,
        )
    } else {
        (id.trim().to_string(), "AI".to_string(), "AI")
    }
}

pub fn sanitize_agent_list(ids: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(MAX_SELECTED_AGENTS);
    let mut seen = HashSet::with_capacity(MAX_SELECTED_AGENTS);
    for raw in ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(spec) = find_agent(trimmed) else {
            continue;
        };
        if seen.insert(spec.id) {
            out.push(spec.id.to_string());
            if out.len() >= MAX_SELECTED_AGENTS {
                break;
            }
        }
    }
    if out.is_empty() {
        default_agents()
    } else {
        out
    }
}

pub fn toggle_agent_selection(current: &[String], id: &str) -> Vec<String> {
    let mut next = sanitize_agent_list(current);
    let Some(spec) = find_agent(id) else {
        return next;
    };
    if let Some(pos) = next.iter().position(|s| s == spec.id) {
        if next.len() > 1 {
            next.remove(pos);
        }
    } else {
        if next.len() >= MAX_SELECTED_AGENTS {
            next.remove(0);
        }
        next.push(spec.id.to_string());
    }
    next
}

pub fn remove_agent(current: &[String], id: &str) -> Vec<String> {
    let mut next = sanitize_agent_list(current);
    if next.len() <= 1 {
        return next;
    }
    if let Some(spec) = find_agent(id) {
        if let Some(pos) = next.iter().position(|s| s == spec.id) {
            next.remove(pos);
        }
    }
    next
}

pub fn move_agent(current: &[String], idx: usize, delta: isize) -> Vec<String> {
    let mut next = sanitize_agent_list(current);
    let target = idx as isize + delta;
    if idx < next.len() && target >= 0 && (target as usize) < next.len() {
        next.swap(idx, target as usize);
    }
    next
}

fn dconf_read_str(path: &str) -> Option<String> {
    let out = Command::new("dconf").args(["read", path]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn unquote_gvariant(raw: &str) -> String {
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("\\'", "'").replace("\\\\", "\\");
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    t.to_string()
}

pub fn load_selected_agents() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/ai-agents") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let ids: Vec<String> = inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
            if !ids.is_empty() {
                return sanitize_agent_list(&ids);
            }
        }
    }
    default_agents()
}

pub fn save_selected_agents(ids: &[String]) -> Result<(), String> {
    let clean = sanitize_agent_list(ids);
    let inner = clean
        .iter()
        .map(|s| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect::<Vec<_>>()
        .join(", ");
    let gvariant = format!("[{inner}]");
    let status = Command::new("dconf")
        .args([
            "write",
            "/org/ringo/shell/extensions/desktop/widgets/ai-agents",
            &gvariant,
        ])
        .status()
        .map_err(|e| format!("dconf write の起動に失敗しました: {e}"))?;
    if !status.success() {
        return Err("AI エージェント一覧の保存に失敗しました".to_string());
    }
    set_selected_agents(&clean);
    Ok(())
}

pub fn sync_selected_agents_from_dconf() {
    let ids = load_selected_agents();
    set_selected_agents(&ids);
}

pub fn sync_selected_agents_from_list(raw_ids: Option<&[String]>) {
    let ids = raw_ids
        .filter(|v| !v.is_empty())
        .map(sanitize_agent_list)
        .unwrap_or_else(default_agents);
    set_selected_agents(&ids);
}

pub fn effective_remaining_pct(primary: &QuotaBucket, secondary: Option<&QuotaBucket>) -> f64 {
    match secondary {
        Some(sec) => primary.remaining_pct.min(sec.remaining_pct),
        None => primary.remaining_pct,
    }
}

pub fn tightest_bucket<'a>(
    primary: &'a QuotaBucket,
    secondary: Option<&'a QuotaBucket>,
) -> &'a QuotaBucket {
    match secondary {
        Some(sec) if sec.remaining_pct < primary.remaining_pct => sec,
        _ => primary,
    }
}

pub fn format_reset_countdown(reset_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if reset_at <= now {
        return "まもなく".to_string();
    }
    let secs = (reset_at - now).num_seconds().max(0);
    if secs < 60 {
        "まもなく".to_string()
    } else if secs < 3600 {
        format!("{}分", secs / 60)
    } else if secs < 86400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h{m:02}m")
    } else {
        let d = secs / 86400;
        let h = (secs % 86400) / 3600;
        format!("{d}d{h:02}h")
    }
}

pub fn format_window_mins_ja(mins: i64) -> String {
    if mins <= 0 {
        "利用枠".to_string()
    } else if mins <= 60 {
        format!("{mins}分")
    } else if mins == 10080 {
        "週間".to_string()
    } else if mins < 1440 && mins % 60 == 0 {
        format!("{}時間", mins / 60)
    } else if mins % 1440 == 0 {
        format!("{}日間", mins / 1440)
    } else if mins >= 1440 {
        let d = mins / 1440;
        let h = (mins % 1440) / 60;
        if h > 0 {
            format!("{d}日{h}h")
        } else {
            format!("{d}日")
        }
    } else {
        let h = mins / 60;
        let m = mins % 60;
        format!("{h}h{m:02}m")
    }
}

pub fn format_window_short_tag(mins: i64) -> String {
    if mins <= 0 {
        "枠".to_string()
    } else if mins == 10080 {
        "週".to_string()
    } else if mins <= 60 {
        format!("{mins}m")
    } else if mins < 1440 && mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else if mins % 1440 == 0 {
        format!("{}d", mins / 1440)
    } else {
        format_window_mins_ja(mins)
    }
}

pub fn format_tokens_compact(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.1}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        format!("{tokens}")
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
}

pub fn resolve_binary(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable_file(&p).then_some(p);
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join(name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    let mut fallbacks = vec![PathBuf::from("/run/current-system/sw/bin")];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        fallbacks.push(home.join(".nix-profile/bin"));
        fallbacks.push(home.join(".local/state/nix/profile/bin"));
    }
    if let Ok(user) = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")) {
        if !user.is_empty() {
            fallbacks.push(PathBuf::from(format!("/etc/profiles/per-user/{user}/bin")));
        }
    }
    for dir in fallbacks {
        let cand = dir.join(name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn run_command_capture_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<(i32, Vec<u8>, Vec<u8>)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let stdout_pipe = child.stdout.take()?;
    let stderr_pipe = child.stderr.take()?;

    const MAX_SUBPROC_OUTPUT_BYTES: u64 = 1024 * 1024;
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.take(MAX_SUBPROC_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.take(MAX_SUBPROC_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    let code = status?.code().unwrap_or(-1);
    Some((code, stdout, stderr))
}

#[allow(dead_code)]
pub fn run_command_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<(i32, Vec<u8>)> {
    let (code, stdout, _stderr) = run_command_capture_with_timeout(program, args, timeout)?;
    Some((code, stdout))
}

fn run_codex_rate_limits_rpc(program: &Path, timeout: Duration) -> Option<Value> {
    use std::io::Write;

    let mut child = Command::new(program)
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;

    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": { "name": "ringo-shell-ui", "version": "0.1.0" }
        }
    });
    let rl_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "account/rateLimits/read",
        "params": {}
    });

    if writeln!(stdin, "{init_req}").is_err()
        || writeln!(stdin, "{rl_req}").is_err()
        || stdin.flush().is_err()
    {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }

    let (tx, rx) = mpsc::channel::<Value>();
    let reader_handle = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if val.get("id").and_then(|v| v.as_i64()) == Some(2) {
                    let _ = tx.send(val);
                    break;
                }
            }
        }
    });

    let rpc_res = rx.recv_timeout(timeout).ok();
    // Close stdin so `codex app-server` exits cleanly with EOF.
    drop(stdin);

    let reap_deadline = Instant::now() + Duration::from_millis(1200);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < reap_deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = reader_handle.join();
    rpc_res
}

fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_timestamp_value(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(secs) = v.as_i64() {
        if secs > 0 {
            return DateTime::from_timestamp(secs, 0);
        }
    } else if let Some(secs_f) = v.as_f64() {
        if secs_f.is_finite() && secs_f > 0.0 {
            return DateTime::from_timestamp(secs_f.round() as i64, 0);
        }
    } else if let Some(s) = v.as_str() {
        return parse_rfc3339_utc(s);
    }
    None
}

fn capitalize_plan(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    let lower = t.to_ascii_lowercase();
    match lower.as_str() {
        "free" => "Free".to_string(),
        "plus" => "Plus".to_string(),
        "pro" => "Pro".to_string(),
        "max" | "max5" | "max20" => t.to_ascii_uppercase(),
        "team" => "Team".to_string(),
        "enterprise" => "Enterprise".to_string(),
        "custom" => "Custom".to_string(),
        _ => {
            let mut chars = t.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

fn looks_like_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "please login",
        "sign in",
        "agy login",
        "codex login",
        "auth login",
        "login required",
        "401",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn truncate_summary(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn parse_agy_bucket(v: &Value) -> Option<(String, QuotaBucket)> {
    let window = v
        .get("window")
        .and_then(|w| w.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let frac = v.get("remaining_fraction").and_then(|f| f.as_f64())?;
    if !frac.is_finite() {
        return None;
    }
    let remaining_pct = (frac * 100.0).clamp(0.0, 100.0);
    let reset_at = v
        .get("reset_time")
        .and_then(|rt| rt.as_str())
        .and_then(parse_rfc3339_utc);

    let (label, short_tag) = match window.as_str() {
        "5h" => ("5時間枠".to_string(), "5h".to_string()),
        "weekly" => ("週間枠".to_string(), "週".to_string()),
        other if !other.is_empty() => (other.to_string(), other.to_string()),
        _ => {
            let name = v
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("利用枠")
                .to_string();
            (name, "枠".to_string())
        }
    };
    Some((
        window,
        QuotaBucket {
            label,
            short_tag,
            remaining_pct,
            reset_at,
        },
    ))
}

pub fn parse_agy_usage_json(
    raw: &[u8],
    stderr: &[u8],
) -> HashMap<String, AgentQuotaStatus> {
    let mut out = HashMap::new();
    let stderr_txt = String::from_utf8_lossy(stderr);
    let Ok(val) = serde_json::from_slice::<Value>(raw) else {
        let msg = if looks_like_auth_error(&stderr_txt) {
            AgentQuotaStatus::NotLoggedIn {
                hint: "agy login".to_string(),
            }
        } else {
            AgentQuotaStatus::Error {
                message: "取得形式エラー".to_string(),
            }
        };
        out.insert("antigravity-gemini".to_string(), msg.clone());
        out.insert("antigravity-3p".to_string(), msg);
        return out;
    };

    let status_str = val
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    let resp_str = val
        .get("response")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim();
    let err_str = val
        .get("error")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim();

    if status_str == "ERROR"
        || (!status_str.is_empty() && status_str != "SUCCESS")
        || looks_like_auth_error(resp_str)
        || looks_like_auth_error(err_str)
        || looks_like_auth_error(&stderr_txt)
    {
        let st = if looks_like_auth_error(resp_str)
            || looks_like_auth_error(err_str)
            || looks_like_auth_error(&stderr_txt)
        {
            AgentQuotaStatus::NotLoggedIn {
                hint: "agy login".to_string(),
            }
        } else {
            let msg = if !err_str.is_empty() {
                truncate_summary(err_str, 32)
            } else if !resp_str.is_empty() {
                truncate_summary(resp_str, 32)
            } else {
                "取得エラー".to_string()
            };
            AgentQuotaStatus::Error { message: msg }
        };
        out.insert("antigravity-gemini".to_string(), st.clone());
        out.insert("antigravity-3p".to_string(), st);
        return out;
    }

    let data = val.get("command").and_then(|c| c.get("data"));
    let groups = data
        .and_then(|d| d.get("groups"))
        .and_then(|g| g.as_array())
        .cloned()
        .unwrap_or_default();

    if groups.is_empty() {
        let info_src = data
            .and_then(|d| d.get("description"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(resp_str);
        let st = if !info_src.trim().is_empty() {
            AgentQuotaStatus::Informational {
                summary: truncate_summary(info_src, 64),
            }
        } else {
            AgentQuotaStatus::Idle {
                plan: None,
                detail: "利用枠情報なし".to_string(),
            }
        };
        out.insert("antigravity-gemini".to_string(), st.clone());
        out.insert("antigravity-3p".to_string(), st);
        return out;
    }

    for group in &groups {
        let name = group
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let buckets_arr = group
            .get("buckets")
            .and_then(|b| b.as_array())
            .cloned()
            .unwrap_or_default();

        let is_gemini = name.contains("gemini")
            || buckets_arr.iter().any(|b| {
                b.get("id")
                    .and_then(|i| i.as_str())
                    .is_some_and(|i| i.to_ascii_lowercase().starts_with("gemini-"))
            });
        let is_3p = name.contains("claude")
            || name.contains("gpt")
            || name.contains("3p")
            || name.contains("third")
            || buckets_arr.iter().any(|b| {
                b.get("id")
                    .and_then(|i| i.as_str())
                    .is_some_and(|i| i.to_ascii_lowercase().starts_with("3p-"))
            });

        let target_id = if is_gemini {
            "antigravity-gemini"
        } else if is_3p {
            "antigravity-3p"
        } else {
            continue;
        };

        let mut bucket_5h: Option<QuotaBucket> = None;
        let mut bucket_weekly: Option<QuotaBucket> = None;
        let mut others: Vec<QuotaBucket> = Vec::new();
        for b in &buckets_arr {
            if let Some((win, parsed)) = parse_agy_bucket(b) {
                if win == "5h" && bucket_5h.is_none() {
                    bucket_5h = Some(parsed);
                } else if win == "weekly" && bucket_weekly.is_none() {
                    bucket_weekly = Some(parsed);
                } else {
                    others.push(parsed);
                }
            }
        }

        let (primary, secondary) = match (bucket_5h, bucket_weekly) {
            (Some(b5), Some(bw)) => (b5, Some(bw)),
            (Some(b5), None) => (b5, others.into_iter().next()),
            (None, Some(bw)) => (bw, others.into_iter().next()),
            (None, None) => {
                let mut it = others.into_iter();
                let Some(first) = it.next() else {
                    continue;
                };
                (first, it.next())
            }
        };

        let detail_note = group
            .get("description")
            .and_then(|d| d.as_str())
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(ToString::to_string);

        out.insert(
            target_id.to_string(),
            AgentQuotaStatus::Active {
                primary,
                secondary,
                plan: None,
                credits_note: None,
                detail_note,
                is_estimate: false,
                stale: false,
            },
        );
    }

    for id in ["antigravity-gemini", "antigravity-3p"] {
        out.entry(id.to_string())
            .or_insert_with(|| AgentQuotaStatus::Informational {
                summary: "対象外プラン".to_string(),
            });
    }
    out
}

fn parse_codex_bucket(v: &Value) -> Option<QuotaBucket> {
    if v.is_null() {
        return None;
    }
    let used_pct = v
        .get("usedPercent")
        .or_else(|| v.get("used_percent"))
        .and_then(|u| u.as_f64())?;
    if !used_pct.is_finite() {
        return None;
    }
    let remaining_pct = (100.0 - used_pct).clamp(0.0, 100.0);
    let mins = v
        .get("windowDurationMins")
        .or_else(|| v.get("window_duration_mins"))
        .or_else(|| v.get("windowMinutes"))
        .or_else(|| v.get("window_minutes"))
        .and_then(|m| m.as_i64())
        .unwrap_or(0);
    let reset_at = v
        .get("resetsAt")
        .or_else(|| v.get("resets_at"))
        .and_then(parse_timestamp_value);

    Some(QuotaBucket {
        label: format_window_mins_ja(mins),
        short_tag: format_window_short_tag(mins),
        remaining_pct,
        reset_at,
    })
}

fn parse_codex_rate_limits_obj(rl: &Value, stale: bool) -> Option<AgentQuotaStatus> {
    let primary = rl.get("primary").and_then(parse_codex_bucket);
    let secondary = rl.get("secondary").and_then(parse_codex_bucket);

    let (primary, secondary) = match (primary, secondary) {
        (Some(p), s) => (p, s),
        (None, Some(s)) => (s, None),
        (None, None) => return None,
    };

    let plan = rl
        .get("planType")
        .or_else(|| rl.get("plan_type"))
        .and_then(|p| p.as_str())
        .map(capitalize_plan)
        .filter(|s| !s.is_empty());

    let credits_note = rl.get("credits").and_then(|c| {
        let has = c
            .get("hasCredits")
            .or_else(|| c.get("has_credits"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        if !has {
            return None;
        }
        let unlimited = c.get("unlimited").and_then(|b| b.as_bool()).unwrap_or(false);
        if unlimited {
            return Some("Credits ∞".to_string());
        }
        if let Some(bal) = c.get("balance").and_then(|b| b.as_f64()) {
            return Some(format!("Credits ${bal:.2}"));
        }
        if let Some(bal_s) = c.get("balance").and_then(|b| b.as_str()) {
            return Some(format!("Credits {bal_s}"));
        }
        Some("Credits あり".to_string())
    });

    let reached = rl
        .get("rateLimitReachedType")
        .or_else(|| rl.get("rate_limit_reached_type"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("上限到達: {s}"));

    Some(AgentQuotaStatus::Active {
        primary,
        secondary,
        plan,
        credits_note,
        detail_note: reached,
        is_estimate: false,
        stale,
    })
}

pub fn parse_codex_rpc_response(val: &Value) -> AgentQuotaStatus {
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("RPCエラー");
        if looks_like_auth_error(msg) {
            return AgentQuotaStatus::NotLoggedIn {
                hint: "codex login".to_string(),
            };
        }
        return AgentQuotaStatus::Error {
            message: truncate_summary(msg, 32),
        };
    }

    let Some(res) = val.get("result") else {
        return AgentQuotaStatus::Error {
            message: "応答なし".to_string(),
        };
    };

    let rl = res.get("rateLimits").filter(|v| !v.is_null()).or_else(|| {
        res.get("rateLimitsByLimitId")
            .and_then(|m| m.as_object())
            .and_then(|obj| {
                obj.get("codex")
                    .or_else(|| obj.values().next())
            })
    });

    if let Some(rl_obj) = rl {
        if let Some(status) = parse_codex_rate_limits_obj(rl_obj, false) {
            return status;
        }
    }

    AgentQuotaStatus::Idle {
        plan: None,
        detail: "利用枠情報なし".to_string(),
    }
}

pub fn parse_codex_session_jsonl_line(line: &str) -> Option<AgentQuotaStatus> {
    let ev: Value = serde_json::from_str(line).ok()?;
    let rl = ev
        .get("payload")
        .and_then(|p| p.get("rate_limits").or_else(|| p.get("rateLimits")))
        .or_else(|| ev.get("rate_limits").or_else(|| ev.get("rateLimits")))?;
    parse_codex_rate_limits_obj(rl, true)
}

fn find_latest_codex_session_rate_limits(codex_dir: &Path) -> Option<AgentQuotaStatus> {
    let sessions_dir = codex_dir.join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }

    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![sessions_dir];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((mtime, p));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, path) in files.into_iter().take(5) {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let mut latest: Option<AgentQuotaStatus> = None;
        for line in reader.lines().map_while(Result::ok) {
            if line.contains("rate_limits") || line.contains("rateLimits") {
                if let Some(parsed) = parse_codex_session_jsonl_line(&line) {
                    latest = Some(parsed);
                }
            }
        }
        if latest.is_some() {
            return latest;
        }
    }
    None
}

fn codex_has_auth_file() -> bool {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return false;
    };
    let auth_path = home.join(".codex/auth.json");
    let Ok(raw) = fs::read_to_string(auth_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("tokens")
        .and_then(|t| t.get("access_token"))
        .and_then(|s| s.as_str())
        .is_some_and(|s| !s.is_empty())
        || val
            .get("OPENAI_API_KEY")
            .and_then(|s| s.as_str())
            .is_some_and(|s| !s.is_empty())
}

fn parse_claude_bucket_from_obj(
    v: &Value,
    label: &str,
    short_tag: &str,
) -> Option<QuotaBucket> {
    if v.is_null() {
        return None;
    }
    let remaining_pct = if let Some(rem) = v
        .get("remaining_percentage")
        .or_else(|| v.get("remainingPercentage"))
        .and_then(|r| r.as_f64())
        .filter(|r| r.is_finite())
    {
        rem.clamp(0.0, 100.0)
    } else if let Some(used) = v
        .get("used_percentage")
        .or_else(|| v.get("usedPercentage"))
        .and_then(|u| u.as_f64())
        .filter(|u| u.is_finite())
    {
        (100.0 - used).clamp(0.0, 100.0)
    } else {
        return None;
    };

    let reset_at = v
        .get("resets_at_epoch")
        .or_else(|| v.get("resets_at"))
        .or_else(|| v.get("resetsAt"))
        .and_then(parse_timestamp_value);

    Some(QuotaBucket {
        label: label.to_string(),
        short_tag: short_tag.to_string(),
        remaining_pct,
        reset_at,
    })
}

pub fn parse_claude_auth_status_json(raw: &[u8]) -> Option<bool> {
    let val: Value = serde_json::from_slice(raw).ok()?;
    val.get("loggedIn").and_then(|v| v.as_bool())
}

pub fn parse_claude_statusline_or_cache_json(raw: &[u8]) -> Option<AgentQuotaStatus> {
    let val: Value = serde_json::from_slice(raw).ok()?;
    let container = val
        .get("rate_limits")
        .or_else(|| val.get("limits"))
        .unwrap_or(&val);

    let b5 = container
        .get("five_hour")
        .and_then(|v| parse_claude_bucket_from_obj(v, "5時間枠", "5h"));
    let b7 = container
        .get("seven_day")
        .and_then(|v| parse_claude_bucket_from_obj(v, "週間枠", "週"));

    let (primary, secondary) = match (b5, b7) {
        (Some(p), s) => (p, s),
        (None, Some(s)) => (s, None),
        (None, None) => return None,
    };

    let plan = val
        .get("plan_info")
        .and_then(|pi| pi.get("display_name").or_else(|| pi.get("name")))
        .or_else(|| val.get("plan"))
        .and_then(|p| p.as_str())
        .map(capitalize_plan)
        .filter(|s| !s.is_empty() && s != "Custom");

    let is_estimate = val
        .get("confidence")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c.eq_ignore_ascii_case("local_estimate"));

    let detail_note = val
        .get("model")
        .and_then(|m| m.get("display_name"))
        .and_then(|s| s.as_str())
        .map(ToString::to_string);

    Some(AgentQuotaStatus::Active {
        primary,
        secondary,
        plan,
        credits_note: None,
        detail_note,
        is_estimate,
        stale: false,
    })
}

pub fn parse_claude_monitor_json(raw: &[u8]) -> Option<AgentQuotaStatus> {
    let val: Value = serde_json::from_slice(raw).ok()?;

    let plan = val
        .get("plan_info")
        .and_then(|pi| pi.get("display_name").or_else(|| pi.get("name")))
        .or_else(|| val.get("plan"))
        .and_then(|p| p.as_str())
        .map(capitalize_plan)
        .filter(|s| !s.is_empty() && s != "Custom");

    let confidence = val
        .get("confidence")
        .and_then(|c| c.as_str())
        .unwrap_or("");
    let is_estimate = confidence.eq_ignore_ascii_case("local_estimate");

    let limits = val.get("limits").unwrap_or(&val);
    let b5 = limits
        .get("five_hour")
        .and_then(|v| parse_claude_bucket_from_obj(v, "5時間枠", "5h"));
    let b7 = limits
        .get("seven_day")
        .and_then(|v| parse_claude_bucket_from_obj(v, "週間枠", "週"));

    let tok_total = val
        .get("local")
        .and_then(|l| l.get("tokens"))
        .and_then(|t| t.get("total_tokens"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0);
    let cost_usd = val
        .get("local")
        .and_then(|l| l.get("cost_usd"))
        .and_then(|n| n.as_f64())
        .filter(|c| c.is_finite() && *c > 0.0);
    let is_active = val
        .get("local")
        .and_then(|l| l.get("is_active"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);

    let detail_note = if tok_total > 0 {
        let mut s = format!("{} tok", format_tokens_compact(tok_total));
        if let Some(c) = cost_usd {
            s.push_str(&format!(" · ${c:.2}"));
        }
        Some(s)
    } else {
        None
    };

    if let Some(primary) = b5.or_else(|| b7.clone()) {
        let secondary = if limits.get("five_hour").and_then(|v| parse_claude_bucket_from_obj(v, "5時間枠", "5h")).is_some() {
            b7
        } else {
            None
        };
        return Some(AgentQuotaStatus::Active {
            primary,
            secondary,
            plan,
            credits_note: None,
            detail_note,
            is_estimate,
            stale: false,
        });
    }

    let detail = if is_active && tok_total > 0 {
        format!("稼働中 · {} tok", format_tokens_compact(tok_total))
    } else {
        "待機中 (アクティブ枠なし)".to_string()
    };
    Some(AgentQuotaStatus::Idle { plan, detail })
}

fn load_fresh_claude_cache() -> Option<AgentQuotaStatus> {
    let mut candidates = Vec::new();
    if let Some(state_dir) = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from) {
        candidates.push(state_dir.join("ringo/claude-rate-limits.json"));
    } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".local/state/ringo/claude-rate-limits.json"));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".claude-monitor/state/latest.json"));
    }

    let now = SystemTime::now();
    for path in candidates {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age.as_secs() > CLAUDE_CACHE_MAX_AGE_SECS {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if let Some(parsed) = parse_claude_statusline_or_cache_json(&bytes) {
            return Some(parsed);
        }
    }
    None
}

pub fn parse_opencode_stats_json(raw: &[u8], strata_active: bool) -> AgentQuotaStatus {
    let strata_txt = if strata_active {
        "Strata 稼働中"
    } else {
        "Strata 待機中"
    };

    let Ok(val) = serde_json::from_slice::<Value>(raw) else {
        return AgentQuotaStatus::Unlimited {
            label: "ローカル ∞".to_string(),
            detail: format!("{strata_txt} · ローカル推論"),
            active: strata_active,
        };
    };

    let sessions = val.get("sessions").and_then(|v| v.as_u64()).unwrap_or(0);
    let tokens_obj = val.get("tokens");
    let input = tokens_obj
        .and_then(|t| t.get("input"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = tokens_obj
        .and_then(|t| t.get("output"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning = tokens_obj
        .and_then(|t| t.get("reasoning"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_tok = input.saturating_add(output).saturating_add(reasoning);

    let detail = if total_tok > 0 {
        format!("{strata_txt} · 今日 {} tok", format_tokens_compact(total_tok))
    } else if sessions > 0 {
        format!("{strata_txt} · 今日 {sessions}回")
    } else {
        format!("{strata_txt} · ローカル推論")
    };

    AgentQuotaStatus::Unlimited {
        label: "ローカル ∞".to_string(),
        detail,
        active: strata_active,
    }
}

fn probe_antigravity(want_gemini: bool, want_3p: bool) -> HashMap<String, AgentQuotaStatus> {
    let mut out = HashMap::new();
    let Some(agy_bin) = resolve_binary("agy") else {
        if want_gemini {
            out.insert("antigravity-gemini".to_string(), AgentQuotaStatus::NotInstalled);
        }
        if want_3p {
            out.insert("antigravity-3p".to_string(), AgentQuotaStatus::NotInstalled);
        }
        return out;
    };

    let Some((_code, stdout, stderr)) =
        run_command_capture_with_timeout(&agy_bin, &["usage", "--json"], AGY_TIMEOUT)
    else {
        let err = AgentQuotaStatus::Error {
            message: "タイムアウト".to_string(),
        };
        if want_gemini {
            out.insert("antigravity-gemini".to_string(), err.clone());
        }
        if want_3p {
            out.insert("antigravity-3p".to_string(), err);
        }
        return out;
    };

    let parsed = parse_agy_usage_json(&stdout, &stderr);
    if want_gemini {
        if let Some(st) = parsed.get("antigravity-gemini") {
            out.insert("antigravity-gemini".to_string(), st.clone());
        }
    }
    if want_3p {
        if let Some(st) = parsed.get("antigravity-3p") {
            out.insert("antigravity-3p".to_string(), st.clone());
        }
    }
    out
}

fn probe_codex() -> AgentQuotaStatus {
    let Some(codex_bin) = resolve_binary("codex") else {
        return AgentQuotaStatus::NotInstalled;
    };

    if let Some(val) = run_codex_rate_limits_rpc(&codex_bin, CODEX_TIMEOUT) {
        let st = parse_codex_rpc_response(&val);
        if !matches!(st, AgentQuotaStatus::Error { .. }) {
            return st;
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            if let Some(fallback) = find_latest_codex_session_rate_limits(&home.join(".codex")) {
                return fallback;
            }
        }
        return st;
    }

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if let Some(fallback) = find_latest_codex_session_rate_limits(&home.join(".codex")) {
            return fallback;
        }
    }

    if !codex_has_auth_file() {
        AgentQuotaStatus::NotLoggedIn {
            hint: "codex login".to_string(),
        }
    } else {
        AgentQuotaStatus::Error {
            message: "取得タイムアウト".to_string(),
        }
    }
}

fn probe_claude_code() -> AgentQuotaStatus {
    if let Some(cached) = load_fresh_claude_cache() {
        return cached;
    }

    let Some(claude_bin) = resolve_binary("claude") else {
        return AgentQuotaStatus::NotInstalled;
    };

    // NOTE: `claude auth status` exits with code 1 when loggedIn == false while still printing JSON.
    let logged_in = run_command_capture_with_timeout(
        &claude_bin,
        &["auth", "status"],
        CLAUDE_AUTH_TIMEOUT,
    )
    .and_then(|(_code, stdout, _stderr)| parse_claude_auth_status_json(&stdout));

    if logged_in == Some(false) {
        return AgentQuotaStatus::NotLoggedIn {
            hint: "claude auth login".to_string(),
        };
    }

    if let Some(mon_bin) = resolve_binary("claude-monitor") {
        // NOTE: `claude-monitor` exits with code 20 for `no_active_session` while printing JSON.
        if let Some((_code, stdout, _stderr)) = run_command_capture_with_timeout(
            &mon_bin,
            &[
                "--once",
                "--output",
                "json",
                "--api",
                "--api-ttl-seconds",
                "180",
            ],
            CLAUDE_MONITOR_TIMEOUT,
        ) {
            if let Some(parsed) = parse_claude_monitor_json(&stdout) {
                return parsed;
            }
        }
    }

    if logged_in == Some(true) {
        AgentQuotaStatus::Idle {
            plan: None,
            detail: "statusLine連携で残枠表示".to_string(),
        }
    } else {
        AgentQuotaStatus::Error {
            message: "認証状態を確認できません".to_string(),
        }
    }
}

fn probe_opencode() -> AgentQuotaStatus {
    let Some(oc_bin) = resolve_binary("opencode") else {
        return AgentQuotaStatus::NotInstalled;
    };

    let strata_active = resolve_binary("systemctl")
        .and_then(|sys_bin| {
            run_command_capture_with_timeout(&sys_bin, &["is-active", "strata.service"], SYSTEMCTL_TIMEOUT)
        })
        .is_some_and(|(code, stdout, _)| {
            code == 0 && String::from_utf8_lossy(&stdout).trim() == "active"
        });

    let stats_raw = run_command_capture_with_timeout(
        &oc_bin,
        &["stats", "--days", "0", "--json"],
        OPENCODE_TIMEOUT,
    )
    .map(|(_, stdout, _)| stdout)
    .unwrap_or_default();

    parse_opencode_stats_json(&stats_raw, strata_active)
}

fn poll_selected_agents(selected: &[String]) -> HashMap<String, AgentQuotaStatus> {
    let want_agy_gemini = selected.iter().any(|id| id == "antigravity-gemini");
    let want_agy_3p = selected.iter().any(|id| id == "antigravity-3p");
    let want_codex = selected.iter().any(|id| id == "codex");
    let want_claude = selected.iter().any(|id| id == "claude-code");
    let want_opencode = selected.iter().any(|id| id == "opencode");

    let mut results = HashMap::new();
    std::thread::scope(|scope| {
        let h_agy = (want_agy_gemini || want_agy_3p)
            .then(|| scope.spawn(move || probe_antigravity(want_agy_gemini, want_agy_3p)));
        let h_codex = want_codex.then(|| scope.spawn(probe_codex));
        let h_claude = want_claude.then(|| scope.spawn(probe_claude_code));
        let h_oc = want_opencode.then(|| scope.spawn(probe_opencode));

        if let Some(h) = h_agy {
            if let Ok(map) = h.join() {
                results.extend(map);
            }
        }
        if let Some(h) = h_codex {
            if let Ok(st) = h.join() {
                results.insert("codex".to_string(), st);
            }
        }
        if let Some(h) = h_claude {
            if let Ok(st) = h.join() {
                results.insert("claude-code".to_string(), st);
            }
        }
        if let Some(h) = h_oc {
            if let Ok(st) = h.join() {
                results.insert("opencode".to_string(), st);
            }
        }
    });
    results
}

struct HubState {
    active_widgets: usize,
    selected_agents: Vec<String>,
    entries: HashMap<String, AgentQuotaInfo>,
    last_updated: Option<DateTime<Local>>,
    fetching: bool,
    any_error: bool,
    force_refresh: bool,
    backoff_idx: usize,
    poller_started: bool,
    test_seeded: bool,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            active_widgets: 0,
            selected_agents: load_selected_agents(),
            entries: HashMap::new(),
            last_updated: None,
            fetching: false,
            any_error: false,
            force_refresh: false,
            backoff_idx: 0,
            poller_started: false,
            test_seeded: false,
        }
    }
}

struct AiQuotaHub {
    revision: AtomicU64,
    state: Mutex<HubState>,
    cvar: Condvar,
}

static AI_QUOTA_HUB: OnceLock<AiQuotaHub> = OnceLock::new();

fn hub() -> &'static AiQuotaHub {
    AI_QUOTA_HUB.get_or_init(|| AiQuotaHub {
        revision: AtomicU64::new(0),
        state: Mutex::new(HubState::default()),
        cvar: Condvar::new(),
    })
}

pub struct AiQuotaWidgetLease {
    _private: (),
}

impl Drop for AiQuotaWidgetLease {
    fn drop(&mut self) {
        let h = hub();
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_widgets = st.active_widgets.saturating_sub(1);
    }
}

pub fn register_widget_lease() -> AiQuotaWidgetLease {
    let h = hub();
    let mut bump_rev = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        let was_inactive = st.active_widgets == 0;
        st.active_widgets += 1;

        if !st.test_seeded {
            let current = load_selected_agents();
            if st.selected_agents != current {
                st.selected_agents = current;
                bump_rev = true;
            }
            let missing_any = st
                .selected_agents
                .iter()
                .any(|id| !st.entries.contains_key(id));

            if !st.poller_started {
                st.poller_started = true;
                std::thread::Builder::new()
                    .name("ringo-ai-quota-poller".to_string())
                    .spawn(poller_loop)
                    .ok();
            }
            if was_inactive || missing_any {
                st.force_refresh = true;
                if missing_any {
                    st.fetching = true;
                    bump_rev = true;
                }
                h.cvar.notify_all();
            }
        }
    }
    if bump_rev {
        h.revision.fetch_add(1, Ordering::Release);
    }
    AiQuotaWidgetLease { _private: () }
}

pub fn set_selected_agents(ids: &[String]) {
    let clean = sanitize_agent_list(ids);
    let h = hub();
    let mut bump_rev = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.selected_agents != clean {
            st.selected_agents = clean;
            bump_rev = true;
            if !st.test_seeded && st.active_widgets > 0 {
                let missing_any = st
                    .selected_agents
                    .iter()
                    .any(|id| !st.entries.contains_key(id));
                if missing_any {
                    st.force_refresh = true;
                    st.fetching = true;
                    h.cvar.notify_all();
                }
            }
        }
    }
    if bump_rev {
        h.revision.fetch_add(1, Ordering::Release);
    }
}

pub fn request_refresh_now() {
    let h = hub();
    let mut bump_rev = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.test_seeded {
            return;
        }
        if st.active_widgets > 0 && !st.selected_agents.is_empty() {
            st.force_refresh = true;
            st.backoff_idx = 0;
            if !st.fetching {
                st.fetching = true;
                bump_rev = true;
            }
            h.cvar.notify_all();
        }
    }
    if bump_rev {
        h.revision.fetch_add(1, Ordering::Release);
    }
}

pub fn revision() -> u64 {
    hub().revision.load(Ordering::Acquire)
}

pub fn snapshot() -> AiQuotaSnapshot {
    let h = hub();
    let rev = h.revision.load(Ordering::Acquire);
    let st = h.state.lock().unwrap_or_else(|e| e.into_inner());
    AiQuotaSnapshot {
        revision: rev,
        selected_agents: st.selected_agents.clone(),
        entries: st.entries.clone(),
        last_updated: st.last_updated,
        fetching: st.fetching,
        any_error: st.any_error,
    }
}

pub fn seed_snapshot_for_test(seed: AiQuotaSnapshot) {
    let h = hub();
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        st.test_seeded = true;
        st.selected_agents = sanitize_agent_list(&seed.selected_agents);
        st.entries = seed.entries;
        st.last_updated = seed.last_updated;
        st.fetching = seed.fetching;
        st.any_error = seed.any_error;
        st.force_refresh = false;
    }
    h.revision.fetch_add(1, Ordering::Release);
}

fn poller_loop() {
    let h = hub();
    loop {
        let agents_to_fetch = {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.active_widgets == 0 || st.selected_agents.is_empty() || st.test_seeded {
                st = h.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.force_refresh {
                st.force_refresh = false;
                st.selected_agents.clone()
            } else {
                let base_wait = BACKOFF_STEPS_SECS
                    .get(st.backoff_idx)
                    .copied()
                    .unwrap_or(POLL_INTERVAL_SECS);
                let mult = ringo_ipc::PressureLevel::from_u8(
                    crate::sysinfo::current_pressure_level_u8(),
                )
                .poll_multiplier() as u64;
                let mut wait_secs = base_wait.saturating_mul(mult);
                if crate::sysinfo::is_screen_locked() || crate::widgets::is_desktop_occluded() {
                    wait_secs = wait_secs.saturating_mul(2);
                }
                wait_secs = wait_secs.min(300);
                let (guard, timeout_res) = h
                    .cvar
                    .wait_timeout(st, Duration::from_secs(wait_secs))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
                if st.active_widgets == 0 || st.selected_agents.is_empty() || st.test_seeded {
                    continue;
                }
                if st.force_refresh || timeout_res.timed_out() {
                    st.force_refresh = false;
                    st.selected_agents.clone()
                } else {
                    continue;
                }
            }
        };

        let polled = poll_selected_agents(&agents_to_fetch);
        let fetched_at = Local::now();

        {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.test_seeded {
                continue;
            }
            let mut had_error = false;
            let mut had_non_error = false;

            for (id, new_status) in polled {
                let is_err = matches!(new_status, AgentQuotaStatus::Error { .. });
                if is_err {
                    had_error = true;
                    // Preserve previous active reading marked stale instead of blanking out on transient errors.
                    if let Some(prev) = st.entries.get_mut(&id) {
                        if let AgentQuotaStatus::Active { stale, .. } = &mut prev.status {
                            *stale = true;
                            continue;
                        }
                    }
                } else {
                    had_non_error = true;
                }

                st.entries.insert(
                    id.clone(),
                    AgentQuotaInfo {
                        id,
                        status: new_status,
                        fetched_at,
                    },
                );
            }

            if had_error && !had_non_error {
                st.any_error = true;
                st.backoff_idx = (st.backoff_idx + 1).min(BACKOFF_STEPS_SECS.len() - 1);
            } else {
                st.any_error = had_error;
                st.last_updated = Some(fetched_at);
                st.backoff_idx = 0;
            }
            st.fetching = false;
        }
        h.revision.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn agent_selection_sanitize_toggle_remove_move() {
        let def = default_agents();
        assert_eq!(
            def,
            vec!["antigravity-gemini", "codex", "claude-code", "antigravity-3p"]
        );

        let sanitized = sanitize_agent_list(&[
            "CODEX".into(),
            "unknown-agent".into(),
            "codex".into(),
            "opencode".into(),
        ]);
        assert_eq!(sanitized, vec!["codex", "opencode"]);
        assert_eq!(sanitize_agent_list(&["bad".into()]), def);

        // Toggle off down to minimum 1
        let t1 = toggle_agent_selection(&["codex".into(), "opencode".into()], "opencode");
        assert_eq!(t1, vec!["codex"]);
        let t2 = toggle_agent_selection(&t1, "codex");
        assert_eq!(t2, vec!["codex"]);

        // Add up to 5 (MAX_SELECTED_AGENTS)
        let t3 = toggle_agent_selection(&def, "opencode");
        assert_eq!(t3.len(), 5);
        assert_eq!(t3[4], "opencode");

        // Move and remove
        let moved = move_agent(&t3, 2, -1);
        assert_eq!(moved[1], "claude-code");
        assert_eq!(moved[2], "codex");
        assert_eq!(move_agent(&moved, 0, -1), moved);
        assert_eq!(remove_agent(&["codex".into()], "codex"), vec!["codex"]);
        assert_eq!(
            remove_agent(&["codex".into(), "opencode".into()], "codex"),
            vec!["opencode"]
        );
    }

    #[test]
    fn parses_real_agy_usage_json() {
        let json = br#"{
          "conversation_id":"",
          "status":"SUCCESS",
          "response":"Quota:\nGemini Models...",
          "command":{
            "name":"usage",
            "data":{
              "description":"Within each group...",
              "groups":[
                {
                  "name":"Gemini Models",
                  "description":"Models within this group: Gemini Neon, Gemini Carbon",
                  "buckets":[
                    {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.969973,"reset_time":"2026-12-29T10:40:17Z"},
                    {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.942335,"reset_time":"2026-12-29T10:35:04Z"}
                  ]
                },
                {
                  "name":"Claude and GPT models",
                  "description":"Models within this group: Claude Opus 5.5",
                  "buckets":[
                    {"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1},
                    {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.42}
                  ]
                }
              ]
            }
          }
        }"#;
        let parsed = parse_agy_usage_json(json, b"");
        match parsed.get("antigravity-gemini").unwrap() {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                detail_note,
                ..
            } => {
                assert_eq!(primary.short_tag, "5h");
                assert!((primary.remaining_pct - 94.2335).abs() < 0.01);
                assert!(primary.reset_at.is_some());
                let sec = secondary.as_ref().expect("weekly secondary present");
                assert_eq!(sec.short_tag, "週");
                assert!((sec.remaining_pct - 96.9973).abs() < 0.01);
                assert!(detail_note.as_deref().unwrap().contains("Gemini Neon"));
            }
            other => panic!("unexpected gemini status: {other:?}"),
        }
        match parsed.get("antigravity-3p").unwrap() {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                ..
            } => {
                assert_eq!(primary.short_tag, "5h");
                assert!((primary.remaining_pct - 42.0).abs() < 0.01);
                assert!(primary.reset_at.is_none());
                let sec = secondary.as_ref().unwrap();
                assert!((sec.remaining_pct - 100.0).abs() < 0.01);
            }
            other => panic!("unexpected 3p status: {other:?}"),
        }

        // Workspace informational fallback when groups is empty
        let ws_json = br#"{"status":"SUCCESS","response":"","command":{"name":"usage","data":{"description":"Workspace AI Credits active","groups":[]}}}"#;
        let ws_parsed = parse_agy_usage_json(ws_json, b"");
        assert!(matches!(
            ws_parsed.get("antigravity-gemini"),
            Some(AgentQuotaStatus::Informational { .. })
        ));
    }

    #[test]
    fn parses_real_codex_rpc_and_jsonl_fallback() {
        let rpc: Value = serde_json::from_str(
            r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"limitId":"codex","primary":{"usedPercent":18,"windowDurationMins":300,"resetsAt":1801124908},"secondary":{"usedPercent":65,"windowDurationMins":10080,"resetsAt":1801524908},"credits":{"hasCredits":true,"unlimited":false,"balance":12.5},"planType":"pro","rateLimitReachedType":null}}}"#,
        )
        .unwrap();
        match parse_codex_rpc_response(&rpc) {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                plan,
                credits_note,
                stale,
                ..
            } => {
                assert!(!stale);
                assert_eq!(plan.as_deref(), Some("Pro"));
                assert_eq!(credits_note.as_deref(), Some("Credits $12.50"));
                assert_eq!(primary.label, "5時間");
                assert_eq!(primary.short_tag, "5h");
                assert!((primary.remaining_pct - 82.0).abs() < 0.01);
                let sec = secondary.unwrap();
                assert_eq!(sec.label, "週間");
                assert_eq!(sec.short_tag, "週");
                assert!((sec.remaining_pct - 35.0).abs() < 0.01);
                assert!((effective_remaining_pct(&primary, Some(&sec)) - 35.0).abs() < 0.01);
            }
            other => panic!("unexpected codex status: {other:?}"),
        }

        // 30-day (43200 mins) free tier response observed from live codex app-server
        let free_rpc: Value = serde_json::from_str(
            r#"{"id":2,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":0,"windowDurationMins":43200,"resetsAt":1801124908},"secondary":null,"credits":{"hasCredits":false,"unlimited":false,"balance":null},"planType":"free"}}}"#,
        )
        .unwrap();
        match parse_codex_rpc_response(&free_rpc) {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                plan,
                ..
            } => {
                assert_eq!(plan.as_deref(), Some("Free"));
                assert_eq!(primary.label, "30日間");
                assert_eq!(primary.short_tag, "30d");
                assert!((primary.remaining_pct - 100.0).abs() < 0.01);
                assert!(secondary.is_none());
            }
            other => panic!("unexpected codex free status: {other:?}"),
        }

        // JSONL fallback marks stale = true
        let line = r#"{"timestamp":"2026-12-29T08:00:00Z","payload":{"rate_limits":{"primary":{"used_percent":25.0,"window_minutes":300,"resets_at":1801124908},"plan_type":"plus"}}}"#;
        match parse_codex_session_jsonl_line(line).unwrap() {
            AgentQuotaStatus::Active {
                primary,
                plan,
                stale,
                ..
            } => {
                assert!(stale);
                assert_eq!(plan.as_deref(), Some("Plus"));
                assert!((primary.remaining_pct - 75.0).abs() < 0.01);
            }
            other => panic!("unexpected codex jsonl status: {other:?}"),
        }
    }

    #[test]
    fn parses_claude_auth_statusline_and_monitor() {
        assert_eq!(
            parse_claude_auth_status_json(br#"{"loggedIn":false,"authMethod":"none"}"#),
            Some(false)
        );
        assert_eq!(
            parse_claude_auth_status_json(br#"{"loggedIn":true,"authMethod":"claude.ai"}"#),
            Some(true)
        );

        let statusline = br#"{
          "model": {"display_name": "Opus 4.7"},
          "rate_limits": {
            "five_hour": {"used_percentage": 32.5, "resets_at": 1776812400},
            "seven_day": {"used_percentage": 85.0, "resets_at": 1776981600}
          }
        }"#;
        match parse_claude_statusline_or_cache_json(statusline).unwrap() {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                detail_note,
                is_estimate,
                ..
            } => {
                assert!(!is_estimate);
                assert_eq!(detail_note.as_deref(), Some("Opus 4.7"));
                assert!((primary.remaining_pct - 67.5).abs() < 0.01);
                let sec = secondary.unwrap();
                assert!((sec.remaining_pct - 15.0).abs() < 0.01);
            }
            other => panic!("unexpected statusline status: {other:?}"),
        }

        // claude-monitor real no_active_session JSON (null percentages -> Idle, never fake 100%)
        let mon_idle = br#"{"plan":"custom","plan_info":{"display_name":"Custom"},"confidence":"local_estimate","limits":{"five_hour":{"used_percentage":null,"resets_at_epoch":null},"seven_day":{"used_percentage":null}},"local":{"is_active":false,"tokens":{"total_tokens":0},"cost_usd":0.0},"status":{"code":20,"label":"no_active_session"}}"#;
        assert!(matches!(
            parse_claude_monitor_json(mon_idle),
            Some(AgentQuotaStatus::Idle { .. })
        ));

        let mon_active = br#"{"plan":"pro","plan_info":{"display_name":"Pro"},"confidence":"local_estimate","limits":{"five_hour":{"used_percentage":40.0,"resets_at_epoch":1801124908},"seven_day":{"used_percentage":10.0,"resets_at_epoch":1801524908}},"local":{"is_active":true,"tokens":{"total_tokens":18500},"cost_usd":0.42}}"#;
        match parse_claude_monitor_json(mon_active).unwrap() {
            AgentQuotaStatus::Active {
                primary,
                secondary,
                plan,
                detail_note,
                is_estimate,
                ..
            } => {
                assert!(is_estimate);
                assert_eq!(plan.as_deref(), Some("Pro"));
                assert!((primary.remaining_pct - 60.0).abs() < 0.01);
                assert!((secondary.unwrap().remaining_pct - 90.0).abs() < 0.01);
                assert!(detail_note.unwrap().contains("18.5K tok"));
            }
            other => panic!("unexpected monitor active status: {other:?}"),
        }
    }

    #[test]
    fn parses_opencode_stats_and_formatting_helpers() {
        let oc_json = br#"{"sessions":3,"tokens":{"input":12000,"output":4500,"reasoning":500,"cache":{"read":0,"write":0}},"cost":0}"#;
        match parse_opencode_stats_json(oc_json, true) {
            AgentQuotaStatus::Unlimited {
                label,
                detail,
                active,
            } => {
                assert!(active);
                assert_eq!(label, "ローカル ∞");
                assert!(detail.contains("Strata 稼働中"));
                assert!(detail.contains("17.0K tok"));
            }
            other => panic!("unexpected opencode status: {other:?}"),
        }

        let now = Utc.with_ymd_and_hms(2026, 12, 29, 8, 30, 0).unwrap();
        assert_eq!(
            format_reset_countdown(now - chrono::Duration::seconds(5), now),
            "まもなく"
        );
        assert_eq!(
            format_reset_countdown(now + chrono::Duration::seconds(45 * 60), now),
            "45分"
        );
        assert_eq!(
            format_reset_countdown(now + chrono::Duration::seconds(2 * 3600 + 7 * 60), now),
            "2h07m"
        );
        assert_eq!(
            format_reset_countdown(now + chrono::Duration::seconds(3 * 86400 + 4 * 3600), now),
            "3d04h"
        );

        assert_eq!(format_window_mins_ja(30), "30分");
        assert_eq!(format_window_mins_ja(300), "5時間");
        assert_eq!(format_window_mins_ja(10080), "週間");
        assert_eq!(format_window_mins_ja(43200), "30日間");

        assert_eq!(QuotaTier::from_remaining_pct(95.0), QuotaTier::Healthy);
        assert_eq!(QuotaTier::from_remaining_pct(50.0), QuotaTier::Healthy);
        assert_eq!(QuotaTier::from_remaining_pct(49.9), QuotaTier::Warning);
        assert_eq!(QuotaTier::from_remaining_pct(20.0), QuotaTier::Warning);
        assert_eq!(QuotaTier::from_remaining_pct(19.9), QuotaTier::Critical);
    }
}
