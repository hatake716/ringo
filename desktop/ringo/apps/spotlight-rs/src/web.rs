//! インターネット検索の候補。Python 版 apps/spotlight/providers.py の
//! WebProvider の Rust 移植。
//!
//! macOS の Spotlight と同じく、ここで出すのは「その語で検索する」ための
//! 入口であって、検索結果そのものではない。候補が取れなくても必ず
//! 「◯◯ を検索」の 1 行は出す (ネットワークが不通でもブラウザは開ける)。
//! DuckDuckGo のオートコンプリート (API キー不要) を curl で取りに行く。

use serde_json::Value;

use crate::providers::{category_label, Payload, Result};

const SUGGEST_URL: &str = "https://duckduckgo.com/ac/?q={query}&type=list";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) nixos-spotlight/1.0";
const MAX_SUGGESTIONS: usize = 5;

/// 実際に開く検索エンジン (候補の取得先とは別で構わない)。
const SEARCH_ENGINES: &[(&str, &str)] = &[
    ("google", "https://www.google.com/search?q={query}"),
    ("duckduckgo", "https://duckduckgo.com/?q={query}"),
    ("bing", "https://www.bing.com/search?q={query}"),
];

fn search_url(query: &str) -> String {
    SEARCH_ENGINES[0]
        .1
        .replace("{query}", &url_encode(query))
}

/// application/x-www-form-urlencoded 風 (スペースは +)。
fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// URL とみなせる入力なら、開くべきアドレスを返す。
fn direct_url(query: &str) -> Option<String> {
    if query.contains(' ') {
        return None;
    }
    if query.starts_with("http://") || query.starts_with("https://") {
        return Some(query.to_string());
    }
    // ドメインらしき形 (ドットを含み、末尾が英字の TLD)。
    let head = query.split('/').next().unwrap_or_default();
    if !head.contains('.') || head.ends_with('.') {
        return None;
    }
    let tld = head.rsplit('.').next().unwrap_or_default();
    if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(format!("https://{query}"))
}

/// DuckDuckGo の検索候補。失敗しても黙って空 (検索そのものは成立する)。
fn suggestions(query: &str) -> Vec<String> {
    let url = SUGGEST_URL.replace("{query}", &url_encode(query));
    let output = std::process::Command::new("curl")
        .args(["-s", "--max-time", "2", "-A", USER_AGENT, &url])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Vec::new();
    };
    // type=list は ["入力語", ["候補", ...]] を返す。
    payload
        .get(1)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .take(MAX_SUGGESTIONS)
                .collect()
        })
        .unwrap_or_default()
}

pub fn search_web(query: &str) -> Vec<Result> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let row = |rank: i32, title: String, subtitle: &str, icon: &str, url: String| Result {
        category: "web".into(),
        label: category_label("web"),
        title,
        subtitle: subtitle.to_string(),
        gicon_str: None,
        gicon_variant: None,
        icon_name: icon.to_string(),
        payload: Payload::Web(url),
        rank,
        unlimited: false,
        closes_window: true,
        artwork: String::new(),
    };
    let mut results = vec![row(
        0,
        format!("「{query}」を Google で検索"),
        "ブラウザで開きます",
        "system-search-symbolic",
        search_url(query),
    )];
    // URL やドメインをそのまま打ったときは、検索ではなく直接開く道を出す。
    if let Some(direct) = direct_url(query) {
        results.insert(
            0,
            row(
                -1,
                direct.clone(),
                "このアドレスを開きます",
                "web-browser-symbolic",
                direct,
            ),
        );
    }
    for (offset, suggestion) in suggestions(query).into_iter().enumerate() {
        if suggestion.to_lowercase() == query.to_lowercase() {
            continue;
        }
        results.push(row(
            offset as i32 + 1,
            suggestion.clone(),
            "検索候補",
            "edit-find-symbolic",
            search_url(&suggestion),
        ));
    }
    results.sort_by_key(|r| r.rank);
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_url_recognizes_domains_only() {
        assert_eq!(direct_url("https://example.com/a").as_deref(), Some("https://example.com/a"));
        assert_eq!(direct_url("example.com").as_deref(), Some("https://example.com"));
        assert_eq!(
            direct_url("example.com/path"),
            Some("https://example.com/path".to_string())
        );
        assert_eq!(direct_url("nix os"), None); // スペースありは検索語
        assert_eq!(direct_url("example."), None);
        assert_eq!(direct_url("a.b9"), None); // TLD が数字
        assert_eq!(direct_url("firefox"), None);
    }

    #[test]
    fn search_url_encodes_query() {
        let url = search_url("nix os 日本語");
        assert!(url.starts_with("https://www.google.com/search?q=nix+os"));
        assert!(url.contains("%E6%97%A5")); // 日本語が UTF-8 % エンコード
    }
}
