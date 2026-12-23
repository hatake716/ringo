//! 既知の秘密文字列パターン検出と伏せ字化 (`agent_memory/scrub.py` 互換)。

use std::sync::OnceLock;

use regex::Regex;

struct SecretPattern {
    name: &'static str,
    regex: Regex,
}

fn patterns() -> &'static [SecretPattern] {
    static PATS: OnceLock<Vec<SecretPattern>> = OnceLock::new();
    PATS.get_or_init(|| {
        let specs: [(&str, &str); 16] = [
            ("openai_or_anthropic_key", r"sk-[A-Za-z0-9_-]{20,}"),
            (
                "github_token",
                r"(?:(?:ghp|gho|ghs|ghu|ghr)_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
            ),
            ("aws_key", r"AKIA[0-9A-Z]{16}"),
            (
                "google_key",
                r"(?:AIza[0-9A-Za-z_-]{30,}|ya29\.[0-9A-Za-z_-]{20,})",
            ),
            ("slack_token", r"xox[abprs]-[0-9A-Za-z-]{10,}"),
            (
                "jwt",
                r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            ),
            (
                "private_key",
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
            ),
            ("bearer", r"(?i)bearer\s+[A-Za-z0-9._~+/-]{20,}=*"),
            (
                "assignment",
                r#"(?i)(?:password|passwd|pwd|api[_-]?key|secret|access[_-]?token|auth[_-]?token)["']?\s*[:=]\s*["']?[A-Za-z0-9+/_.~-]{16,}"#,
            ),
            ("tailscale_key", r"tskey-[A-Za-z0-9-]{20,}"),
            ("huggingface_token", r"hf_[A-Za-z0-9]{30,}"),
            ("gitlab_token", r"glpat-[A-Za-z0-9_-]{20,}"),
            ("stripe_key", r"(?:sk|rk)_live_[A-Za-z0-9]{20,}"),
            ("npm_token", r"npm_[A-Za-z0-9]{36,}"),
            ("age_secret_key", r"AGE-SECRET-KEY-1[0-9A-Z]{50,}"),
            (
                "url_credentials",
                r"[A-Za-z][A-Za-z0-9+.-]*://[^\s/:@]+:[^\s/@]+@",
            ),
        ];
        specs
            .into_iter()
            .map(|(name, pat)| SecretPattern {
                name,
                regex: Regex::new(pat).expect("valid scrub regex"),
            })
            .collect()
    })
}

fn valid_lead(bytes: &[u8], start: usize) -> bool {
    if start == 0 {
        return true;
    }
    if !bytes[start - 1].is_ascii_alphanumeric() {
        return true;
    }
    start >= 2 && matches!(&bytes[start - 2..start], b"\\n" | b"\\r" | b"\\t")
}

fn iter_matches(text: &str) -> Vec<(&'static str, usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    for pat in patterns() {
        for m in pat.regex.find_iter(text) {
            if valid_lead(bytes, m.start()) {
                out.push((pat.name, m.start(), m.end()));
            }
        }
    }
    out
}

/// 見つかった秘密の種類の名前を出現順・重複なしで返す。値は返さない。
pub fn find_secrets(text: &str) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    for (name, _, _) in iter_matches(text) {
        if !kinds.contains(&name) {
            kinds.push(name);
        }
    }
    kinds
}

/// 秘密のパターンに一致した部分を `[伏せ字:種類]` に置き換える。
pub fn redact(text: &str) -> String {
    let mut raw = iter_matches(text);
    if raw.is_empty() {
        return text.to_string();
    }
    raw.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)));

    let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut current_end = 0usize;
    let mut has_any = false;
    for (name, start, end) in raw {
        if has_any && start < current_end {
            continue;
        }
        has_any = true;
        spans.push((start, end, name));
        current_end = end;
    }

    let mut out = text.to_string();
    for (start, end, name) in spans.into_iter().rev() {
        let rep = format!("[伏せ字:{name}]");
        out.replace_range(start..end, &rep);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_and_redacts_secrets() {
        let key = format!("sk-{}", "A".repeat(28));
        let text = format!("token is {key} and \\nakia=AKIAIOSFODNN7EXAMPLE");
        let kinds = find_secrets(&text);
        assert!(kinds.contains(&"openai_or_anthropic_key"));
        assert!(kinds.contains(&"aws_key"));
        let red = redact(&text);
        assert!(red.contains("[伏せ字:openai_or_anthropic_key]"));
        assert!(!red.contains(&key));
    }

    #[test]
    fn json_escaped_newline_prefix_is_caught() {
        let text = format!("\"x\\nsk-{}\"", "b".repeat(24));
        assert_eq!(find_secrets(&text), vec!["openai_or_anthropic_key"]);
    }
}
