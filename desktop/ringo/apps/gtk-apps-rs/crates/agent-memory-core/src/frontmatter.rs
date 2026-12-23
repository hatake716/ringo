//! YAML の小さな部分集合を扱う frontmatter パーサ・ダンプ (`frontmatter.py` 互換)。

use std::sync::OnceLock;

use regex::Regex;

const BLOCK_INDICATORS: &[&str] = &[">", ">-", "|", "|-"];
const SPECIAL_CHARS: &str = ":#'\"[]{}&*!|>%@`,?";

/// 挿入順を保持する単純なマップ。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrderMap(pub Vec<(String, FmValue)>);

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub enum FmValue {
    Str(String),
    List(Vec<String>),
    Map(OrderMap),
    Bool(bool),
    Null,
}

impl OrderMap {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn get(&self, key: &str) -> Option<&FmValue> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut FmValue> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn insert(&mut self, key: impl Into<String>, val: FmValue) {
        let k = key.into();
        if let Some((_, slot)) = self.0.iter_mut().find(|(ek, _)| ek == &k) {
            *slot = val;
        } else {
            self.0.push((k, val));
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(FmValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn get_map(&self, key: &str) -> Option<&OrderMap> {
        match self.get(key) {
            Some(FmValue::Map(m)) => Some(m),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn get_list(&self, key: &str) -> Option<&[String]> {
        match self.get(key) {
            Some(FmValue::List(v)) => Some(v.as_slice()),
            _ => None,
        }
    }
}

impl FmValue {
    pub fn as_str_lossy(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Self::List(v) => v.join(", "),
            Self::Null | Self::Map(_) => String::new(),
        }
    }

    pub fn as_string_list(&self) -> Vec<String> {
        match self {
            Self::List(v) => v.clone(),
            Self::Str(s) if !s.trim().is_empty() => vec![s.clone()],
            _ => Vec::new(),
        }
    }
}

fn key_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([A-Za-z_][A-Za-z0-9_.\-]*):(?:[ \t](.*))?$").unwrap())
}

fn strip_quotes(raw: &str) -> FmValue {
    if raw.starts_with('"') {
        if let Ok(serde_json::Value::String(s)) = serde_json::from_str::<serde_json::Value>(raw) {
            return FmValue::Str(s);
        }
        let mut core = &raw[1..];
        if let Some(stripped) = core.strip_suffix('"') {
            core = stripped;
        }
        return FmValue::Str(core.to_string());
    }
    if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        return FmValue::Str(raw[1..raw.len() - 1].replace("''", "'"));
    }
    if raw.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Vec<serde_json::Value>>(raw) {
            let list = v
                .into_iter()
                .map(|el| match el {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                })
                .collect();
            return FmValue::List(list);
        }
        return FmValue::Str(raw.to_string());
    }
    FmValue::Str(raw.to_string())
}

fn indent_width(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn read_block(lines: &[&str], start: usize, end: usize, min_indent: usize) -> (String, usize) {
    let mut parts = Vec::new();
    let mut i = start;
    while i < end {
        let line = lines[i];
        if line.trim().is_empty() || indent_width(line) <= min_indent {
            break;
        }
        parts.push(line.trim().to_string());
        i += 1;
    }
    (parts.join(" "), i)
}

/// 先頭の frontmatter を `OrderMap` に、残りを本文として返す。例外は出さない。
pub fn parse(text: &str) -> (OrderMap, String) {
    if !text.starts_with("---\n") {
        return (OrderMap::new(), text.to_string());
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let Some(end) = (1..lines.len()).find(|&idx| lines[idx] == "---") else {
        return (OrderMap::new(), text.to_string());
    };

    let mut meta = OrderMap::new();
    let mut pending: Option<String> = None;
    let mut i = 1usize;
    let re = key_line_re();

    while i < end {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(ref pk) = pending {
                if let Some(cap) = re.captures(line.trim()) {
                    let inner_key = cap[1].to_string();
                    let raw = cap.get(2).map(|m| m.as_str()).unwrap_or("").trim();
                    let val = if BLOCK_INDICATORS.contains(&raw) {
                        let (blk, next_i) = read_block(&lines, i + 1, end, indent_width(line));
                        i = next_i;
                        FmValue::Str(blk)
                    } else {
                        i += 1;
                        strip_quotes(raw)
                    };
                    if !matches!(meta.get(pk), Some(FmValue::Map(_))) {
                        meta.insert(pk.clone(), FmValue::Map(OrderMap::new()));
                    }
                    if let Some(FmValue::Map(ref mut inner_map)) = meta.get_mut(pk) {
                        inner_map.insert(inner_key, val);
                    }
                    continue;
                }
            }
            i += 1;
            continue;
        }

        let Some(cap) = re.captures(line) else {
            pending = None;
            i += 1;
            continue;
        };
        let key = cap[1].to_string();
        let raw = cap.get(2).map(|m| m.as_str()).unwrap_or("").trim();
        pending = None;
        if BLOCK_INDICATORS.contains(&raw) {
            let (blk, next_i) = read_block(&lines, i + 1, end, 0);
            meta.insert(key, FmValue::Str(blk));
            i = next_i;
            continue;
        }
        if raw.is_empty() {
            pending = Some(key.clone());
            meta.insert(key, FmValue::Str(String::new()));
            i += 1;
            continue;
        }
        meta.insert(key, strip_quotes(raw));
        i += 1;
    }

    let mut body = lines[end + 1..].join("\n");
    if let Some(rest) = body.strip_prefix('\n') {
        body = rest.to_string();
    }
    (meta, body)
}

fn needs_quote(value: &str) -> bool {
    if value.is_empty() || value != value.trim() || value.contains('\n') {
        return true;
    }
    value.chars().any(|ch| SPECIAL_CHARS.contains(ch))
}

fn scalar(value: &FmValue) -> String {
    match value {
        FmValue::Str(s) => {
            if needs_quote(s) {
                serde_json::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
            } else {
                s.clone()
            }
        }
        FmValue::List(v) => serde_json::to_string(v).unwrap_or_else(|_| "[]".to_string()),
        FmValue::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        FmValue::Null => "None".to_string(),
        FmValue::Map(m) => {
            let obj: serde_json::Map<String, serde_json::Value> = m
                .0
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.as_str_lossy())))
                .collect();
            serde_json::to_string(&obj).unwrap_or_else(|_| "{}".to_string())
        }
    }
}

/// frontmatter と本文を 1 つの Markdown テキストにする。
pub fn dump(meta: &OrderMap, body: &str) -> String {
    let mut lines = vec!["---".to_string()];
    for (key, value) in &meta.0 {
        if let FmValue::Map(inner) = value {
            lines.push(format!("{key}:"));
            for (ik, iv) in &inner.0 {
                lines.push(format!("  {ik}: {}", scalar(iv)));
            }
        } else {
            lines.push(format!("{key}: {}", scalar(value)));
        }
    }
    lines.push("---".to_string());
    let mut owned_body = body.to_string();
    if !owned_body.ends_with('\n') {
        owned_body.push('\n');
    }
    format!("{}\n\n{owned_body}", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_matches_python_format() {
        let mut inner = OrderMap::new();
        inner.insert("type", FmValue::Str("project".into()));
        inner.insert("project", FmValue::Str("/etc/nixos".into()));
        let mut meta = OrderMap::new();
        meta.insert("name", FmValue::Str("fan-pump".into()));
        meta.insert("description", FmValue::Str("test: desc".into()));
        meta.insert("metadata", FmValue::Map(inner));
        meta.insert(
            "corrects",
            FmValue::List(vec!["claude:-etc-nixos/old".into()]),
        );

        let dumped = dump(&meta, "hello body");
        let (parsed, body) = parse(&dumped);
        assert_eq!(body.trim(), "hello body");
        assert_eq!(parsed.get_str("name"), Some("fan-pump"));
        assert_eq!(parsed.get_str("description"), Some("test: desc"));
        assert_eq!(
            parsed.get_list("corrects"),
            Some(&["claude:-etc-nixos/old".to_string()][..])
        );
        assert_eq!(
            parsed.get_map("metadata").and_then(|m| m.get_str("type")),
            Some("project")
        );
    }
}
