//! 検索クエリの正規化と語の抽出 (`agent_memory/query.py` 互換)。

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::{Captures, Regex};

pub const MAX_TERMS: usize = 12;
pub const LOW_WEIGHT: f64 = 0.2;

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "from", "have", "what", "how", "why", "please",
    "can", "could", "would", "should", "you", "your", "about", "into",
];

const LOW_WEIGHT_WORDS: &[&str] = &[
    "確認", "修正", "作成", "設定", "追加", "削除", "変更", "更新", "実行", "対応", "調査",
    "反映", "使用", "利用", "問題", "機能", "必要", "場合", "方法", "現在", "最新", "環境",
    "実装", "作業", "内容", "状態",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub text: String,
    pub weight: f64,
}

fn quoted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""([^"]*)"|「([^」]*)」"#).unwrap())
}

fn runs_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9][A-Za-z0-9._+#-]*|[ァ-ヶー]+|[々一-龥]+").unwrap())
}

fn weight_of(text: &str) -> f64 {
    if LOW_WEIGHT_WORDS.contains(&text) {
        return LOW_WEIGHT;
    }
    let n = text.chars().count();
    if n <= 2 {
        0.5
    } else if n == 3 {
        0.8
    } else {
        1.0
    }
}

fn add_term(order: &mut Vec<String>, seen: &mut HashMap<String, Term>, text: &str, weight: f64) {
    if text.is_empty() {
        return;
    }
    let key = text.to_lowercase();
    if !seen.contains_key(&key) && order.len() < MAX_TERMS {
        order.push(key.clone());
        seen.insert(
            key,
            Term {
                text: text.to_string(),
                weight,
            },
        );
    }
}

/// クエリを検索語の並びに分解する。
pub fn tokenize(query: &str) -> Vec<Term> {
    let mut order = Vec::new();
    let mut seen = HashMap::new();

    let rest = quoted_re().replace_all(query, |caps: &Captures| {
        let inner = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str())
            .unwrap_or("")
            .trim();
        if inner.chars().count() >= 3 {
            add_term(&mut order, &mut seen, inner, 1.5);
            " ".to_string()
        } else {
            format!(" {inner} ")
        }
    });

    for m in runs_re().find_iter(&rest) {
        let run = m.as_str();
        if run.is_ascii() {
            let word = run.trim_end_matches(['.', '_', '-']).to_lowercase();
            if word.chars().count() <= 1 || STOP_WORDS.contains(&word.as_str()) {
                continue;
            }
            let w = weight_of(&word);
            add_term(&mut order, &mut seen, &word, w);
        } else if run.chars().next().is_some_and(|c| ('\u{30a0}'..='\u{30ff}').contains(&c)) {
            if run.chars().count() >= 2 {
                add_term(&mut order, &mut seen, run, weight_of(run));
            }
        } else {
            let chars: Vec<char> = run.chars().collect();
            if chars.len() < 2 {
                continue;
            }
            add_term(&mut order, &mut seen, run, weight_of(run));
            if chars.len() >= 4 {
                for pair in chars.chunks_exact(2) {
                    let s: String = pair.iter().collect();
                    let w = if LOW_WEIGHT_WORDS.contains(&s.as_str()) {
                        LOW_WEIGHT
                    } else {
                        0.3
                    };
                    add_term(&mut order, &mut seen, &s, w);
                }
            }
        }
    }

    if order.is_empty() {
        let whole = query.trim();
        if whole.chars().count() >= 3 {
            add_term(&mut order, &mut seen, whole, 1.0);
        }
    }

    order.into_iter().filter_map(|k| seen.remove(&k)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_extracts_quoted_ascii_katakana_and_kanji() {
        let terms = tokenize("「liquid glass」について VFIO と 共有記憶装置 の 確認");
        let texts: Vec<&str> = terms.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts[0], "liquid glass");
        assert!(texts.contains(&"vfio"));
        assert!(texts.contains(&"共有記憶装置"));
        assert!(texts.contains(&"共有"));
        assert!(texts.contains(&"記憶"));
        assert!(texts.contains(&"確認"));
    }
}
