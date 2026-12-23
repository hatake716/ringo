//! Documentation and Nix function search sources: NixOS Wiki, nix.dev, and Noogle.

use crate::caches::{NIXDEV_CACHE, NOOGLE_CACHE};
use crate::config::{nixdev_base_url, wiki_api};
use crate::html::strip_html;
use crate::utils::{HttpErr, error, error_code, format_thousands, get_json, get_stream_bounded};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

const NIXDEV_MAX_MD_BYTES: usize = 200 * 1024;

// =============================================================================
// NixOS Wiki (MediaWiki API)
// =============================================================================

pub fn search_wiki(query: &str, limit: usize) -> String {
    let norm_query = query.replace('-', " ");
    let limit_str = limit.to_string();
    let url = wiki_api();
    let data = match get_json(
        &url,
        &[
            ("action", "query"),
            ("list", "search"),
            ("srsearch", &norm_query),
            ("format", "json"),
            ("utf8", "1"),
            ("srlimit", &limit_str),
        ],
        &[],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Timeout) => return error_code("Wiki API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("Wiki API error: {e}"), "API_ERROR"),
    };

    let list = data
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if list.is_empty() {
        return format!("No wiki articles found matching '{query}'");
    }

    let mut lines = vec![format!(
        "Found {} wiki articles matching '{query}':\n",
        list.len()
    )];
    for item in list {
        let title = item.get("title").and_then(Value::as_str).unwrap_or("");
        let snippet_raw = item.get("snippet").and_then(Value::as_str).unwrap_or("");
        let snippet = strip_html(snippet_raw);
        let wordcount = item.get("wordcount").and_then(Value::as_u64).unwrap_or(0);
        let slug = title.replace(' ', "_");
        let encoded_slug = utf8_percent_encode(&slug, NON_ALPHANUMERIC).to_string();

        lines.push(format!("* {title}"));
        lines.push(format!("  https://wiki.nixos.org/wiki/{encoded_slug}"));
        if !snippet.is_empty() {
            let short = if snippet.chars().count() > 200 {
                format!("{}...", snippet.chars().take(200).collect::<String>())
            } else {
                snippet
            };
            lines.push(format!("  {short}"));
        }
        if wordcount > 0 {
            lines.push(format!("  ({} words)", format_thousands(wordcount)));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn info_wiki(title: &str) -> String {
    let url = wiki_api();
    let data = match get_json(
        &url,
        &[
            ("action", "query"),
            ("titles", title),
            ("prop", "extracts|info"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("format", "json"),
        ],
        &[],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Timeout) => return error_code("Wiki API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("Wiki API error: {e}"), "API_ERROR"),
    };

    let Some(pages) = data.get("query").and_then(|q| q.get("pages")).and_then(Value::as_object) else {
        return error_code(&format!("Wiki page '{title}' not found"), "NOT_FOUND");
    };
    let Some(page) = pages.values().next() else {
        return error_code(&format!("Wiki page '{title}' not found"), "NOT_FOUND");
    };
    if page.get("missing").is_some() {
        return error_code(&format!("Wiki page '{title}' not found"), "NOT_FOUND");
    }

    let page_title = page.get("title").and_then(Value::as_str).unwrap_or(title);
    let slug = page_title.replace(' ', "_");
    let encoded_slug = utf8_percent_encode(&slug, NON_ALPHANUMERIC).to_string();
    let mut lines = vec![
        format!("Wiki: {page_title}"),
        format!("URL: https://wiki.nixos.org/wiki/{encoded_slug}"),
        String::new(),
    ];
    if let Some(extract) = page.get("extract").and_then(Value::as_str)
        && !extract.is_empty()
    {
        let short = if extract.chars().count() > 1500 {
            format!("{}...", extract.chars().take(1500).collect::<String>())
        } else {
            extract.to_string()
        };
        lines.push(short);
    }
    lines.join("\n")
}

// =============================================================================
// nix.dev Documentation
// =============================================================================

pub fn search_nixdev(query: &str, limit: usize) -> String {
    let index = match NIXDEV_CACHE.get_index() {
        Ok(i) => i,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let docnames = index
        .get("docnames")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let titles = index
        .get("titles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let terms = index.get("terms").and_then(Value::as_object);

    let q_lower = query.to_lowercase();
    let q_terms: Vec<&str> = q_lower.split_whitespace().collect();
    let mut scores: HashMap<usize, i64> = HashMap::new();

    if let Some(tmap) = terms {
        for term in &q_terms {
            if let Some(ids) = tmap.get(*term).and_then(Value::as_array) {
                for id in ids.iter().filter_map(Value::as_u64) {
                    *scores.entry(id as usize).or_insert(0) += 2;
                }
            }
            for (idx_term, ids_val) in tmap {
                if idx_term.contains(term)
                    && idx_term != term
                    && let Some(ids) = ids_val.as_array()
                {
                    for id in ids.iter().filter_map(Value::as_u64) {
                        *scores.entry(id as usize).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    for (i, title_val) in titles.iter().enumerate() {
        if let Some(t) = title_val.as_str()
            && t.to_lowercase().contains(&q_lower)
        {
            *scores.entry(i).or_insert(0) += 5;
        }
    }

    if scores.is_empty() {
        return format!("No nix.dev documentation found matching '{query}'");
    }

    let mut ranked: Vec<(usize, i64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let base_url = nixdev_base_url();
    let shown: Vec<_> = ranked.into_iter().take(limit).collect();
    let mut lines = vec![format!(
        "Found {} nix.dev docs matching '{query}':\n",
        shown.len()
    )];
    for (doc_id, _) in shown {
        if let (Some(title), Some(docname)) = (
            titles.get(doc_id).and_then(Value::as_str),
            docnames.get(doc_id).and_then(Value::as_str),
        ) {
            lines.push(format!("* {title}"));
            lines.push(format!("  {base_url}/{docname}"));
            lines.push(String::new());
        }
    }
    lines.join("\n").trim().to_string()
}

pub fn normalize_nixdev_docname(query: &str) -> String {
    let base = nixdev_base_url();
    let decoded = percent_decode_str(query.trim())
        .decode_utf8_lossy()
        .into_owned();
    let mut name = decoded.strip_prefix(&base).unwrap_or(&decoded).to_string();
    for sep in ['#', '?'] {
        if let Some((before, _)) = name.split_once(sep) {
            name = before.to_string();
        }
    }
    name = name.trim_start_matches('/').to_string();
    if let Some(stripped) = name.strip_suffix(".html") {
        name = stripped.to_string();
    }
    name
}

pub fn info_nixdev(query: &str) -> String {
    if query.trim().is_empty() {
        return error("Query required for nix-dev info (docname or URL)");
    }
    let docname = normalize_nixdev_docname(query);
    if docname.is_empty() {
        return error("Empty docname after normalization");
    }
    if docname.split('/').any(|seg| seg == "..") {
        return error("Invalid docname: path traversal not allowed");
    }

    let base = nixdev_base_url();
    let url = format!("{base}/_sources/{docname}.md");
    let canonical = format!("{base}/{docname}.html");

    let (body, truncated) = match get_stream_bounded(&url, NIXDEV_MAX_MD_BYTES, Duration::from_secs(15)) {
        Ok(res) => res,
        Err(HttpErr::Status(404, _)) => {
            return error_code(&format!("nix.dev page not found: {docname}"), "NOT_FOUND");
        }
        Err(HttpErr::Timeout) => return error_code("nix.dev request timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("nix.dev request failed: {e}"), "API_ERROR"),
    };

    let title = body
        .lines()
        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
        .filter(|s| !s.is_empty())
        .unwrap_or(&docname);

    let mut lines = vec![
        format!("Title: {title}"),
        format!("Source: {canonical}"),
        format!("Docname: {docname}"),
        String::new(),
        body.trim_end().to_string(),
    ];
    if truncated {
        lines.push(String::new());
        lines.push("[truncated]".to_string());
    }
    lines.join("\n")
}

// =============================================================================
// Noogle (Nix function API search)
// =============================================================================

fn noogle_path(doc: &Value) -> String {
    let meta = doc.get("meta").unwrap_or(&Value::Null);
    if let Some(arr) = meta.get("path").and_then(Value::as_array)
        && !arr.is_empty()
    {
        return arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string())))
            .collect::<Vec<_>>()
            .join(".");
    }
    meta.get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn noogle_sig(doc: &Value) -> String {
    let Some(c) = doc.get("content").and_then(Value::as_object) else {
        return String::new();
    };
    c.get("signature")
        .or_else(|| c.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn noogle_aliases(doc: &Value) -> Vec<String> {
    let Some(arr) = doc
        .get("meta")
        .and_then(|m| m.get("aliases"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    arr.iter()
        .map(|a| {
            if let Some(parts) = a.as_array() {
                parts
                    .iter()
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
                    .join(".")
            } else {
                a.as_str().unwrap_or("").to_string()
            }
        })
        .collect()
}

fn noogle_desc(doc: &Value) -> String {
    let Some(c) = doc.get("content").and_then(Value::as_object) else {
        return String::new();
    };
    if let Some(d) = c.get("content").and_then(Value::as_str)
        && !d.is_empty()
    {
        return strip_html(d);
    }
    if let Some(ld) = c
        .get("lambda")
        .and_then(|l| l.get("content"))
        .and_then(Value::as_str)
        && !ld.is_empty()
    {
        return strip_html(ld);
    }
    String::new()
}

pub fn search_noogle(query: &str, limit: usize) -> String {
    let (data, _) = match NOOGLE_CACHE.get_data() {
        Ok(d) => d,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let ql = query.to_lowercase();
    let mut matches: Vec<(i32, String, String, String)> = Vec::new();

    for doc in &data {
        let path = noogle_path(doc);
        if path.is_empty() {
            continue;
        }
        let pl = path.to_lowercase();
        let desc = noogle_desc(doc);
        let dl = desc.to_lowercase();
        let aliases = noogle_aliases(doc);

        let score = if pl == ql {
            100
        } else if pl.ends_with(&format!(".{ql}")) || pl == ql {
            50
        } else if pl.contains(&ql) {
            30
        } else if aliases.iter().any(|a| a.to_lowercase().contains(&ql)) {
            40
        } else if dl.contains(&ql) {
            10
        } else {
            0
        };
        if score > 0 {
            matches.push((score, path, noogle_sig(doc), desc));
        }
    }

    if matches.is_empty() {
        return format!("No Noogle functions found matching '{query}'");
    }
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let shown: Vec<_> = matches.into_iter().take(limit).collect();

    let mut lines = vec![format!(
        "Found {} Noogle functions matching '{query}':\n",
        shown.len()
    )];
    for (_, path, sig, desc) in shown {
        lines.push(format!("* {path}"));
        if !sig.is_empty() {
            lines.push(format!("  Type: {sig}"));
        }
        if !desc.is_empty() {
            let short: String = desc.chars().take(200).collect();
            lines.push(format!("  {short}"));
        }
        lines.push(format!("  https://noogle.dev/f/{path}"));
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn info_noogle(name: &str) -> String {
    let (data, _) = match NOOGLE_CACHE.get_data() {
        Ok(d) => d,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let nl = name.to_lowercase();
    let found = data.iter().find(|doc| {
        let p = noogle_path(doc).to_lowercase();
        p == nl || noogle_aliases(doc).iter().any(|a| a.to_lowercase() == nl)
    });
    let Some(doc) = found else {
        return error_code(&format!("Noogle function '{name}' not found"), "NOT_FOUND");
    };
    let path = noogle_path(doc);
    let sig = noogle_sig(doc);
    let desc = noogle_desc(doc);
    let aliases = noogle_aliases(doc);
    let mut lines = vec![format!("Function: {path}")];
    if !sig.is_empty() {
        lines.push(format!("Type: {sig}"));
    }
    if !desc.is_empty() {
        lines.push(format!("Description: {desc}"));
    }
    if !aliases.is_empty() {
        lines.push(format!("Aliases: {}", aliases.join(", ")));
    }
    lines.push(format!("URL: https://noogle.dev/f/{path}"));
    lines.join("\n")
}

pub fn stats_noogle() -> String {
    match NOOGLE_CACHE.get_data() {
        Ok((data, _)) => format!(
            "Noogle Statistics:\n* Total indexed functions: {}",
            format_thousands(data.len() as u64)
        ),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn browse_noogle_options(prefix: &str) -> String {
    let (data, _) = match NOOGLE_CACHE.get_data() {
        Ok(d) => d,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let clean = prefix.trim().trim_end_matches('.');
    let mut children: BTreeMap<String, usize> = BTreeMap::new();
    for doc in &data {
        let path = noogle_path(doc);
        if path.is_empty() {
            continue;
        }
        let rest = if clean.is_empty() {
            path.as_str()
        } else if let Some(r) = path.strip_prefix(&format!("{clean}.")) {
            r
        } else {
            continue;
        };
        if let Some((head, _)) = rest.split_once('.') {
            *children.entry(format!("{head}.*")).or_insert(0) += 1;
        } else if !rest.is_empty() {
            *children.entry(rest.to_string()).or_insert(0) += 1;
        }
    }
    if children.is_empty() {
        return error_code(&format!("No Noogle functions under '{clean}'"), "NOT_FOUND");
    }
    let mut lines = vec![format!(
        "Noogle functions under '{}' ({} items):\n",
        clean,
        children.len()
    )];
    for (child, count) in children.into_iter().take(100) {
        let full = if clean.is_empty() {
            child
        } else {
            format!("{clean}.{child}")
        };
        if full.ends_with(".*") {
            lines.push(format!("* {full} ({count} functions)"));
        } else {
            lines.push(format!("* {full}"));
        }
    }
    lines.join("\n")
}
