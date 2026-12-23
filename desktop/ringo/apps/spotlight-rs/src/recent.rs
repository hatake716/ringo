//! 履歴 (よく使うアプリ・最近使ったファイル)。
//! Python 版 apps/spotlight/providers.py の RecentAppProvider /
//! RecentFileProvider の Rust 移植。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use gtk::prelude::*;

use crate::providers::{category_label, Payload, Result};

fn app_usage_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!(
                "{}/.local/state",
                std::env::var("HOME").unwrap_or_default()
            )
        });
    PathBuf::from(base).join("ringo/spotlight-app-usage.json")
}

fn load_app_usage_scores(path: &Path) -> HashMap<String, f64> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return HashMap::new();
    };
    let Some(obj) = val.as_object() else {
        return HashMap::new();
    };
    let now = chrono::Utc::now().timestamp() as f64;
    let mut scores = HashMap::new();
    for (id, entry) in obj {
        let count = entry.get("count").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let last_seen = entry
            .get("last_seen")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let age_days = ((now - last_seen) / 86_400.0).max(0.0);
        let recency = 1.0 / (1.0 + age_days * 0.25);
        scores.insert(id.clone(), count * 10.0 + recency);
    }
    scores
}

fn record_app_launch_at(path: &Path, desktop_id: &str) {
    if desktop_id.trim().is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut root = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let prev_count = root
        .get(desktop_id)
        .and_then(|v| v.get("count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let now = chrono::Utc::now().timestamp();
    root.insert(
        desktop_id.to_string(),
        serde_json::json!({
            "count": prev_count + 1,
            "last_seen": now,
        }),
    );
    if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(root)) {
        let _ = std::fs::write(path, serialized);
    }
}

pub fn record_app_launch(desktop_id: &str) {
    record_app_launch_at(&app_usage_path(), desktop_id);
}

fn load_legacy_gnome_shell_scores(path: &Path) -> HashMap<String, f64> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut scores = HashMap::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("<application ") else {
            continue;
        };
        let Some(id) = attr(rest, "id") else { continue };
        let score = attr(rest, "score")
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        scores.insert(id, score);
    }
    scores
}

fn merge_app_scores(usage_path: &Path, legacy_path: &Path) -> Vec<(String, f64)> {
    let mut merged = load_legacy_gnome_shell_scores(legacy_path);
    for (id, score) in load_app_usage_scores(usage_path) {
        merged
            .entry(id)
            .and_modify(|existing| *existing += score)
            .or_insert(score);
    }
    let mut entries: Vec<(String, f64)> = merged.into_iter().collect();
    entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    entries
}

/// よく使うアプリ。Ringo 独自の起動記録 (`spotlight-app-usage.json`) と、
/// 残っている場合は旧 GNOME Shell の `application_state` を統合して並べる。
pub fn search_recent_apps(limit: usize) -> Vec<Result> {
    let legacy_path = PathBuf::from(format!(
        "{}/.local/share/gnome-shell/application_state",
        std::env::var("HOME").unwrap_or_default()
    ));
    let entries = merge_app_scores(&app_usage_path(), &legacy_path);

    let mut results = Vec::new();
    for (desktop_id, _score) in entries {
        let Some(app) = gio::DesktopAppInfo::new(&desktop_id) else {
            continue; // アンインストール済み。
        };
        if !app.should_show() {
            continue; // 表示対象外 (Shell と同じ基準)。
        }
        let gicon_str = app
            .icon()
            .and_then(|icon| IconExt::to_string(&icon))
            .map(|s| s.to_string());
        results.push(Result {
            category: "recent-app".into(),
            label: category_label("recent-app"),
            title: app.display_name().to_string(),
            subtitle: app.description().map(|s| s.to_string()).unwrap_or_default(),
            gicon_str,
            gicon_variant: None,
            icon_name: "application-x-executable-symbolic".into(),
            payload: Payload::App(desktop_id),
            rank: results.len() as i32,
            unlimited: false,
            closes_window: true,
            artwork: String::new(),
        });
        if results.len() >= limit {
            break;
        }
    }
    results
}

/// 最近使ったファイル (~/.local/share/recently-used.xbel)。
/// GTK の RecentManager は GTK 初期化後のスレッドで呼ぶこと。
pub fn search_recent_files(limit: usize) -> Vec<Result> {
    let manager = gtk::RecentManager::default();
    let mut items = manager.items();
    // 新しい順。items() は追加順なのでこちらで並べ替える。
    items.sort_by_key(|item| std::cmp::Reverse(item.modified().to_unix()));

    let mut results = Vec::new();
    for item in items {
        let uri = item.uri().to_string();
        if uri.is_empty() {
            continue;
        }
        let (title, subtitle) = if let Some(rest) = uri.strip_prefix("file://") {
            // file:// のペイロードは %xx エンコードされることがある。
            let path = percent_decode(rest);
            let file = std::path::Path::new(&path);
            if !file.exists() {
                continue; // 消えたファイルは出さない。
            }
            let name = non_empty(item.display_name().as_str()).or_else(|| {
                file.file_name().map(|n| n.to_string_lossy().into_owned())
            });
            (
                name.unwrap_or_default(),
                file.parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        } else {
            let name = non_empty(item.display_name().as_str()).unwrap_or_else(|| uri.clone());
            (name, uri.clone())
        };
        let gicon_str = item
            .gicon()
            .and_then(|icon| IconExt::to_string(&icon))
            .map(|s| s.to_string());
        results.push(Result {
            category: "recent-file".into(),
            label: category_label("recent-file"),
            title,
            subtitle,
            gicon_str,
            gicon_variant: None,
            icon_name: "text-x-generic-symbolic".into(),
            payload: Payload::Uri(uri),
            rank: results.len() as i32,
            unlimited: false,
            closes_window: true,
            artwork: String::new(),
        });
        if results.len() >= limit {
            break;
        }
    }
    results
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

/// `<application id="..." score="...">` から属性を 1 つ拾う。
fn attr(line: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=\"");
    let start = line.find(&prefix)? + prefix.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// file:// のペイロードは %20 などでエンコードされていることがある。
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attr_reads_quoted_values() {
        let line = "id=\"Firefox.desktop\" score=\"59.5\" last-seen=\"1786941723\"";
        assert_eq!(attr(line, "id").as_deref(), Some("Firefox.desktop"));
        assert_eq!(attr(line, "score").as_deref(), Some("59.5"));
        assert_eq!(attr(line, "missing"), None);
    }

    #[test]
    fn url_decode_decodes_percent() {
        assert_eq!(percent_decode("/home/a/%E6%97%A5%E6%9C%AC%E8%AA%9E"), "/home/a/日本語");
        assert_eq!(percent_decode("/tmp/my%20file"), "/tmp/my file");
    }

    #[test]
    fn record_and_merge_app_usage_scores() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-usage-test-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let usage = dir.join("spotlight-app-usage.json");
        let legacy = dir.join("application_state");

        std::fs::write(
            &legacy,
            "<application id=\"legacy.desktop\" score=\"5.0\"/>\n",
        )
        .unwrap();
        record_app_launch_at(&usage, "a.desktop");
        record_app_launch_at(&usage, "b.desktop");
        record_app_launch_at(&usage, "b.desktop");

        let ranked = merge_app_scores(&usage, &legacy);
        assert_eq!(ranked[0].0, "b.desktop");
        assert_eq!(ranked[1].0, "a.desktop");
        assert_eq!(ranked[2].0, "legacy.desktop");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
