//! NixOS packages, options, programs, and channels via `search.nixos.org` Elasticsearch API.

use crate::caches::CHANNEL_CACHE;
use crate::config::{FALLBACK_CHANNELS, nixos_api};
use crate::sources::flakes::search_flakes;
use crate::utils::{
    HttpErr, error, error_code, format_thousands, nixos_basic_auth_header, post_json,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

const MAX_QUERY_LEN: usize = 200;

fn normalize_query(q: &str) -> String {
    q.trim().chars().take(MAX_QUERY_LEN).collect()
}

pub fn validate_channel(channel: &str) -> Result<String, String> {
    let resolved = CHANNEL_CACHE.get_resolved();
    resolved.get(channel).cloned().ok_or_else(|| {
        let mut avail: Vec<String> = resolved.keys().cloned().collect();
        avail.sort();
        format!(
            "Invalid channel '{channel}'. Available: {}",
            avail.join(", ")
        )
    })
}

pub fn es_query(index: &str, query: Value, size: usize, rescore: Option<Value>) -> Result<Vec<Value>, String> {
    let url = format!("{}/{index}/_search", nixos_api());
    let auth = nixos_basic_auth_header();
    let mut payload = json!({
        "query": query,
        "size": size,
    });
    if let Some(rc) = rescore {
        payload.as_object_mut().unwrap().insert("rescore".to_string(), rc);
    }
    let data = post_json(&url, &payload, &[("Authorization", &auth)], Duration::from_secs(10))
        .map_err(|e| match e {
            HttpErr::Status(404, _) => format!("Channel index '{index}' not found"),
            HttpErr::Timeout => "NixOS API request timed out".to_string(),
            other => format!("API error: {other}"),
        })?;
    Ok(data
        .get("hits")
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

pub fn list_channels() -> String {
    let available = CHANNEL_CACHE.get_available();
    let resolved = CHANNEL_CACHE.get_resolved();
    let empty = CHANNEL_CACHE.empty_aliases();
    let using_fb = CHANNEL_CACHE.using_fallback();

    let mut lines = vec!["NixOS Channels:".to_string()];
    let mut keys: Vec<String> = resolved.keys().cloned().collect();
    keys.sort();
    for ch in keys {
        let index = &resolved[&ch];
        let status = if let Some(cnt) = available.get(index) {
            format!("✓ ({cnt})")
        } else if empty.contains(index) {
            "(empty rollover index)".to_string()
        } else if using_fb {
            "(fallback)".to_string()
        } else {
            "(available)".to_string()
        };
        lines.push(format!("* {ch} -> {index} {status}"));
    }
    if using_fb {
        lines.push(String::new());
        lines.push("Note: Live channel discovery failed; showing fallback aliases.".to_string());
        let _ = FALLBACK_CHANNELS;
    }
    lines.join("\n")
}

fn query_words(query: &str) -> Vec<String> {
    let cleaned: String = query
        .to_lowercase()
        .chars()
        .filter(|&c| !matches!(c, '*' | '?' | '\\'))
        .collect();
    cleaned.split_whitespace().map(str::to_string).collect()
}

fn hyphen_variants(tok: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    set.insert(tok.to_string());
    set.insert(tok.replace('_', "-"));
    set.insert(tok.replace('-', "_"));
    set.into_iter().filter(|s| !s.is_empty()).collect()
}

fn build_search_query(
    words: &[String],
    type_term: &str,
    fields: &[(&str, f64)],
    main_field: &str,
    phrase_fields: &[&str],
    popularity: &[(&str, f64)],
) -> Value {
    let mut expanded_fields = Vec::new();
    for (name, w) in fields {
        expanded_fields.push(format!("{name}^{w}"));
        let sub_w = ((w * 0.6) * 10000.0).round() / 10000.0;
        expanded_fields.push(format!("{name}.*^{sub_w}"));
    }

    let mut dis_queries = vec![json!({
        "multi_match": {
            "type": "cross_fields",
            "query": words.join(" "),
            "analyzer": "whitespace",
            "auto_generate_synonyms_phrase_query": false,
            "operator": "and",
            "fields": expanded_fields,
        }
    })];

    let mut wc_tokens = BTreeSet::new();
    for w in words {
        for v in hyphen_variants(w) {
            wc_tokens.insert(v);
        }
    }
    for tok in wc_tokens {
        dis_queries.push(json!({
            "wildcard": {
                main_field: { "value": format!("*{tok}*"), "case_insensitive": true }
            }
        }));
    }

    let mut should = Vec::new();
    if !words.is_empty() {
        let joined = words.join("");
        should.push(json!({ "term": { main_field: { "value": joined, "boost": 100.0 } } }));
        should.push(json!({ "prefix": { main_field: { "value": joined, "boost": 20.0, "case_insensitive": true } } }));
        if words.len() > 1 {
            should.push(json!({
                "constant_score": {
                    "filter": {
                        "multi_match": {
                            "type": "phrase",
                            "query": words.join(" "),
                            "fields": phrase_fields,
                        }
                    },
                    "boost": 80.0,
                }
            }));
        }
    }
    for (field, pivot) in popularity {
        should.push(json!({
            "rank_feature": {
                "field": field,
                "boost": 5.0,
                "saturation": { "pivot": pivot },
            }
        }));
    }

    json!({
        "bool": {
            "filter": [{ "term": { "type": type_term } }],
            "must": [{
                "dis_max": {
                    "tie_breaker": 0.7,
                    "queries": dis_queries,
                }
            }],
            "should": should,
        }
    })
}

pub fn search_nixos(query: &str, search_type: &str, limit: usize, channel: &str) -> String {
    if search_type == "flakes" {
        return search_flakes(query, limit);
    }

    let index = match validate_channel(channel) {
        Ok(idx) => idx,
        Err(e) => return error(&e),
    };
    let clean_query = normalize_query(query);
    if clean_query.is_empty() {
        return error("Query required for search");
    }

    let words = query_words(&clean_query);
    let (es_q, rescore) = match search_type {
        "packages" => {
            let q = build_search_query(
                &words,
                "package",
                &[
                    ("package_attr_name", 9.0),
                    ("package_programs", 9.0),
                    ("package_pname", 6.0),
                    ("package_description", 1.3),
                    ("package_longDescription", 1.0),
                ],
                "package_attr_name",
                &["package_description^3", "package_longDescription^1"],
                &[("package_repology_repos", 20.0), ("package_dep_count", 1000.0)],
            );
            let rc = json!({
                "window_size": 100,
                "query": {
                    "rescore_query": {
                        "function_score": {
                            "script_score": {
                                "script": { "source": "1.0 / doc['package_attr_name'].value.length()" }
                            }
                        }
                    },
                    "rescore_query_weight": 20.0,
                }
            });
            (q, Some(rc))
        }
        "options" => {
            let q = build_search_query(
                &words,
                "option",
                &[("option_name", 6.0), ("option_description", 1.0)],
                "option_name",
                &["option_description^3"],
                &[],
            );
            (q, None)
        }
        "programs" => {
            let q = json!({
                "bool": {
                    "filter": [{ "term": { "type": "package" } }],
                    "must": [{
                        "bool": {
                            "should": [
                                { "term": { "package_programs": clean_query.to_lowercase() } },
                                { "wildcard": { "package_programs": { "value": format!("*{}*", clean_query.to_lowercase()), "case_insensitive": true } } },
                            ],
                            "minimum_should_match": 1,
                        }
                    }]
                }
            });
            (q, None)
        }
        other => return error(&format!("Invalid type '{other}' for NixOS search")),
    };

    let hits = match es_query(&index, es_q, limit, rescore) {
        Ok(h) => h,
        Err(e) => return error_code(&e, "API_ERROR"),
    };

    if hits.is_empty() {
        return format!("No {search_type} found matching '{clean_query}' in {channel}");
    }

    let mut results = vec![format!(
        "Found {} {search_type} matching '{clean_query}':\n",
        hits.len()
    )];
    for hit in hits {
        let src = hit.get("_source").unwrap_or(&Value::Null);
        match search_type {
            "packages" => {
                let name = src
                    .get("package_attr_name")
                    .and_then(Value::as_str)
                    .or_else(|| src.get("package_pname").and_then(Value::as_str))
                    .unwrap_or("unknown");
                let version = src
                    .get("package_pversion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let desc = src
                    .get("package_description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if version.is_empty() {
                    results.push(format!("* {name}"));
                } else {
                    results.push(format!("* {name} ({version})"));
                }
                if !desc.is_empty() {
                    results.push(format!("  {desc}"));
                }
            }
            "options" => {
                let name = src
                    .get("option_name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let typ = src.get("option_type").and_then(Value::as_str).unwrap_or("");
                let desc = src
                    .get("option_description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                results.push(format!("* {name}"));
                if !typ.is_empty() {
                    results.push(format!("  Type: {typ}"));
                }
                if !desc.is_empty() {
                    let clean_desc: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
                    let short: String = clean_desc.chars().take(200).collect();
                    results.push(format!("  {short}"));
                }
            }
            "programs" => {
                let name = src
                    .get("package_attr_name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let version = src
                    .get("package_pversion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let programs: Vec<&str> = src
                    .get("package_programs")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).take(10).collect())
                    .unwrap_or_default();
                results.push(format!("* {name} ({version})"));
                if !programs.is_empty() {
                    results.push(format!("  Provides: {}", programs.join(", ")));
                }
            }
            _ => {}
        }
        results.push(String::new());
    }

    results.join("\n").trim().to_string()
}

pub fn info_nixos(name: &str, info_type: &str, channel: &str) -> String {
    let index = match validate_channel(channel) {
        Ok(idx) => idx,
        Err(e) => return error(&e),
    };

    match info_type {
        "package" => info_nixos_package(&index, name, channel),
        "option" => info_nixos_option(&index, name, channel),
        other => error(&format!("Invalid info type '{other}'")),
    }
}

fn info_nixos_package(index: &str, name: &str, channel: &str) -> String {
    // 1. Exact attribute path first
    let attr_q = json!({
        "bool": {
            "filter": [{ "term": { "type": "package" } }],
            "must": [{ "term": { "package_attr_name": name } }]
        }
    });
    let mut hits = match es_query(index, attr_q, 5, None) {
        Ok(h) => h,
        Err(e) => return error_code(&e, "API_ERROR"),
    };

    let mut matched_by_pname = false;
    if hits.is_empty() {
        let pname_q = json!({
            "bool": {
                "filter": [{ "term": { "type": "package" } }],
                "must": [{ "term": { "package_pname": name } }]
            }
        });
        hits = match es_query(index, pname_q, 10, None) {
            Ok(h) => h,
            Err(e) => return error_code(&e, "API_ERROR"),
        };
        matched_by_pname = !hits.is_empty();
    }

    if hits.is_empty() {
        return error_code(&format!("Package '{name}' not found in channel {channel}"), "NOT_FOUND");
    }

    // Prefer exact package_attr_name match if multiple share pname
    let chosen_idx = hits
        .iter()
        .position(|h| {
            h.get("_source")
                .and_then(|s| s.get("package_attr_name"))
                .and_then(Value::as_str)
                == Some(name)
        })
        .unwrap_or(0);

    let alt_attrs: Vec<String> = hits
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != chosen_idx)
        .filter_map(|(_, h)| {
            h.get("_source")
                .and_then(|s| s.get("package_attr_name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let src = hits[chosen_idx].get("_source").unwrap_or(&Value::Null);
    let attr = src
        .get("package_attr_name")
        .and_then(Value::as_str)
        .unwrap_or(name);
    let pname = src.get("package_pname").and_then(Value::as_str).unwrap_or("");
    let ver = src
        .get("package_pversion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let desc = src
        .get("package_description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let long_desc = src
        .get("package_longDescription")
        .and_then(Value::as_str)
        .unwrap_or("");

    let mut lines = vec![format!("Package: {attr}")];
    if !pname.is_empty() && pname != attr {
        lines.push(format!("Pname: {pname}"));
    }
    if !ver.is_empty() {
        lines.push(format!("Version: {ver}"));
    }
    lines.push(format!("Channel: {channel}"));
    if !desc.is_empty() {
        lines.push(format!("Description: {desc}"));
    }
    if !long_desc.is_empty() {
        lines.push(format!("Long description: {long_desc}"));
    }
    if let Some(hp) = src.get("package_homepage").and_then(Value::as_array) {
        let urls: Vec<&str> = hp.iter().filter_map(Value::as_str).collect();
        if !urls.is_empty() {
            lines.push(format!("Homepage: {}", urls.join(", ")));
        }
    } else if let Some(hp) = src.get("package_homepage").and_then(Value::as_str)
        && !hp.is_empty()
    {
        lines.push(format!("Homepage: {hp}"));
    }

    if let Some(lics) = src.get("package_license_set").and_then(Value::as_array) {
        let names: Vec<&str> = lics.iter().filter_map(Value::as_str).collect();
        if !names.is_empty() {
            lines.push(format!("Licenses: {}", names.join(", ")));
        }
    }
    if let Some(progs) = src.get("package_programs").and_then(Value::as_array) {
        let list: Vec<&str> = progs.iter().filter_map(Value::as_str).take(20).collect();
        if !list.is_empty() {
            lines.push(format!("Programs: {}", list.join(", ")));
        }
    }
    if let Some(pos) = src.get("package_position").and_then(Value::as_str)
        && !pos.is_empty()
    {
        lines.push(format!("Position: {pos}"));
    }
    if matched_by_pname && !alt_attrs.is_empty() {
        let mut sorted = alt_attrs;
        sorted.sort();
        lines.push(format!(
            "Other matching attributes for pname '{name}': {}",
            sorted.join(", ")
        ));
    }

    lines.join("\n")
}

fn info_nixos_option(index: &str, name: &str, channel: &str) -> String {
    let q = json!({
        "bool": {
            "filter": [{ "term": { "type": "option" } }],
            "must": [{ "term": { "option_name": name } }]
        }
    });
    let hits = match es_query(index, q, 1, None) {
        Ok(h) => h,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let Some(src) = hits.first().and_then(|h| h.get("_source")) else {
        return error_code(&format!("Option '{name}' not found in channel {channel}"), "NOT_FOUND");
    };
    let mut lines = vec![format!("Option: {name}")];
    if let Some(t) = src.get("option_type").and_then(Value::as_str)
        && !t.is_empty()
    {
        lines.push(format!("Type: {t}"));
    }
    if let Some(d) = src.get("option_description").and_then(Value::as_str)
        && !d.is_empty()
    {
        lines.push(format!("Description: {d}"));
    }
    if let Some(def) = src.get("option_default").and_then(Value::as_str)
        && !def.is_empty()
    {
        lines.push(format!("Default: {def}"));
    }
    if let Some(ex) = src.get("option_example").and_then(Value::as_str)
        && !ex.is_empty()
    {
        lines.push(format!("Example: {ex}"));
    }
    if let Some(s) = src.get("option_source").and_then(Value::as_str)
        && !s.is_empty()
    {
        lines.push(format!("Source: {s}"));
    }
    lines.join("\n")
}

pub fn stats_nixos(channel: &str) -> String {
    let index = match validate_channel(channel) {
        Ok(idx) => idx,
        Err(e) => return error(&e),
    };
    let auth = nixos_basic_auth_header();
    let base = nixos_api();
    let pkg_res = post_json(
        &format!("{base}/{index}/_count"),
        &json!({ "query": { "term": { "type": "package" } } }),
        &[("Authorization", &auth)],
        Duration::from_secs(10),
    );
    let opt_res = post_json(
        &format!("{base}/{index}/_count"),
        &json!({ "query": { "term": { "type": "option" } } }),
        &[("Authorization", &auth)],
        Duration::from_secs(10),
    );
    match (pkg_res, opt_res) {
        (Ok(p), Ok(o)) => {
            let p_cnt = p.get("count").and_then(Value::as_u64).unwrap_or(0);
            let o_cnt = o.get("count").and_then(Value::as_u64).unwrap_or(0);
            format!(
                "NixOS Statistics ({channel} -> {index}):\n* Packages: {}\n* Options: {}",
                format_thousands(p_cnt),
                format_thousands(o_cnt)
            )
        }
        (Err(e), _) | (_, Err(e)) => error_code(&format!("Failed to get statistics: {e}"), "API_ERROR"),
    }
}
