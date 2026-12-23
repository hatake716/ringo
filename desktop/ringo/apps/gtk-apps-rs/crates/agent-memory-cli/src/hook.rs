//! 各ツールのフック入出力と重複除け・記録 (`agent_memory/hook.py` 互換)。

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use serde_json::{json, Map, Value};

use agent_memory_core::index::{Hit, Index};
use agent_memory_core::paths::{ensure_private_dir, Paths};
use agent_memory_core::recall;

pub const HOOK_TIMEOUT_MS: u64 = 2000;
const MAX_SEEN_CONVERSATIONS: usize = 50;
const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub fn canonical_hook_agent(agent: &str) -> &str {
    match agent {
        "claude" | "claude-prompt" | "claude-compact" => "claude",
        "codex" => "codex",
        "antigravity" | "gemini" | "gemini-before" => "antigravity",
        other => other,
    }
}

fn read_seen(path: &Path) -> BTreeMap<String, Vec<String>> {
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let Some(arr) = v.as_array() {
            let ids: Vec<String> = arr
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            out.insert(k, ids);
        }
    }
    out
}

fn write_seen(state_dir: &Path, path: &Path, data: &BTreeMap<String, Vec<String>>) {
    if ensure_private_dir(state_dir).is_err() {
        return;
    }
    let tmp = state_dir.join(format!("recall-seen.{}.tmp", unsafe { libc::getpid() }));
    let mut obj = Map::new();
    for (k, v) in data {
        obj.insert(k.clone(), json!(v));
    }
    let Ok(text) = serde_json::to_string(&Value::Object(obj)) else {
        return;
    };
    let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    let ok = f.write_all(text.as_bytes()).is_ok()
        && f.flush().is_ok()
        && f.sync_all().is_ok();
    drop(f);
    if ok {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

fn append_log(state_dir: &Path, agent: &str, hits: &[Hit]) {
    if ensure_private_dir(state_dir).is_err() {
        return;
    }
    let log_path = state_dir.join("recall.log");
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = fs::rename(&log_path, state_dir.join("recall.log.1"));
        }
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let stamp = chrono::DateTime::from_timestamp(now_secs, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let hit_col = hits
        .iter()
        .map(|h| format!("{}:{:.2}", h.id, h.coverage))
        .collect::<Vec<_>>()
        .join(" ");
    let line = format!("{stamp}\t{agent}\t{hit_col}\n");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
    {
        let _ = f.write_all(line.as_bytes());
        let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    }
}

fn percent_decode_file_url(raw: &str) -> String {
    let body = raw.strip_prefix("file://").unwrap_or(raw);
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn run_hook(agent_raw: &str, stdin_text: &str, paths: &Paths, disabled: bool) -> String {
    let agent = canonical_hook_agent(agent_raw);
    let empty = match agent {
        "antigravity" => "{}".to_string(),
        "claude" | "codex" => String::new(),
        _ => return String::new(),
    };

    if stdin_text.trim().is_empty() {
        return empty;
    }
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(stdin_text) else {
        return empty;
    };

    let (prompt, cwd, conv_id): (String, String, String) = if agent == "claude" || agent == "codex" {
        let Some(p) = payload.get("prompt").and_then(|v| v.as_str()) else {
            return empty;
        };
        let c = match payload.get("cwd") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return empty,
        };
        let sid = payload
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        (p.to_string(), c, sid)
    } else {
        match payload.get("invocationNum") {
            None | Some(Value::Null) => {}
            Some(Value::Number(n)) if n.as_i64() == Some(0) => {}
            Some(_) => return empty,
        }
        let Some(p) = payload.get("lastUserInput").and_then(|v| v.as_str()) else {
            return empty;
        };
        let c = payload
            .get("workspacePaths")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .map(percent_decode_file_url)
            .unwrap_or_default();
        let cid = payload
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        (p.to_string(), c, cid)
    };

    if recall::should_skip(&prompt, &cwd, disabled) {
        return empty;
    }

    let Ok(idx) = Index::open(paths) else {
        return empty;
    };
    let home = paths.home.to_string_lossy();
    let mut hits = recall::recall(&idx, &prompt, agent, &cwd, &home, recall::MAX_INJECT, false);

    let seen_path = paths.state().join("recall-seen.json");
    let seen_key = if conv_id.is_empty() {
        String::new()
    } else {
        format!("{agent}:{conv_id}")
    };
    let mut seen_data = if seen_key.is_empty() {
        BTreeMap::new()
    } else {
        read_seen(&seen_path)
    };
    if !seen_key.is_empty() {
        if let Some(prev) = seen_data.get(&seen_key) {
            let already: HashSet<&str> = prev.iter().map(String::as_str).collect();
            hits.retain(|h| !already.contains(h.id.as_str()));
        }
    }

    let text = recall::format_recall(&hits);
    let injected = if text.is_empty() { &[] } else { hits.as_slice() };
    append_log(&paths.state(), agent, injected);

    if text.is_empty() {
        return empty;
    }

    if !seen_key.is_empty() {
        let mut merged = seen_data.remove(&seen_key).unwrap_or_default();
        for h in injected {
            if !merged.iter().any(|x| x == &h.id) {
                merged.push(h.id.clone());
            }
        }
        seen_data.insert(seen_key, merged);
        while seen_data.len() > MAX_SEEN_CONVERSATIONS {
            if let Some(oldest) = seen_data.keys().next().cloned() {
                seen_data.remove(&oldest);
            } else {
                break;
            }
        }
        write_seen(&paths.state(), &seen_path, &seen_data);
    }

    if agent == "antigravity" {
        json!({
            "injectSteps": [{"systemMessage": {"systemMessage": text}}]
        })
        .to_string()
    } else {
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": text
            }
        })
        .to_string()
    }
}

pub fn cmd_hook(agent: &str, paths: &Paths) -> i32 {
    let canonical = canonical_hook_agent(agent).to_string();
    let empty = if canonical == "antigravity" {
        "{}".to_string()
    } else {
        String::new()
    };
    let disabled = std::env::var_os("AGENT_MEMORY_DISABLE").is_some_and(|v| !v.is_empty());
    let paths_owned = paths.clone();
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let mut stdin_text = String::new();
        let _ = io::stdin().read_to_string(&mut stdin_text);
        let out = run_hook(&canonical, &stdin_text, &paths_owned, disabled);
        let _ = tx.send(out);
    });

    let out = rx
        .recv_timeout(Duration::from_millis(HOOK_TIMEOUT_MS))
        .unwrap_or(empty);
    if !out.is_empty() {
        println!("{out}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_memory_core::notes;

    #[test]
    fn hook_injects_context_once_per_session_and_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: tmp.path().to_path_buf(),
            data: tmp.path().join("data"),
            cache: tmp.path().join("cache"),
        };
        for i in 0..12 {
            notes::save_note(
                &paths,
                &format!("filler-note-{i:02}"),
                &format!("Unrelated topic {i}"),
                &format!("Background entry {i} about gardening and cooking recipes."),
                "project",
                "/tmp/other-repo",
                "codex",
                &[],
            )
            .unwrap();
        }
        notes::save_note(
            &paths,
            "pipewire-aec-decision",
            "WebRTC echo cancellation stays enabled for microphone clarity",
            "Use echo_cancel_source in PipeWire configuration for call quality.",
            "project",
            "/etc/nixos",
            "codex",
            &[],
        )
        .unwrap();
        let idx = Index::open(&paths).unwrap();
        idx.refresh(true, true).unwrap();

        let input = serde_json::json!({
            "prompt": "How is WebRTC echo cancellation configured in pipewire?",
            "cwd": "/etc/nixos",
            "session_id": "sess-1"
        })
        .to_string();

        let out1 = run_hook("claude", &input, &paths, false);
        let v1: Value = serde_json::from_str(&out1).unwrap();
        assert_eq!(v1["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        assert!(v1["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("shared:pipewire-aec-decision"));

        // 同じセッションの 2 回目は重複抑止される
        let out2 = run_hook("claude", &input, &paths, false);
        assert_eq!(out2, "");
    }
}
