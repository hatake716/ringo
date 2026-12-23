//! Flakes (search.nixos.org) and FlakeHub (api.flakehub.com) sources.

use crate::config::{FLAKE_INDEX, FLAKEHUB_USER_AGENT, NIXOS_AUTH_PASS, NIXOS_AUTH_USER, flakehub_api, nixos_api};
use crate::utils::{HttpErr, error, error_code, format_thousands, get_json, nixos_basic_auth_header, post_json};
use chrono::DateTime;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

pub fn search_flakes(query: &str, limit: usize) -> String {
    let trimmed = query.trim();
    let q = if trimmed.is_empty() || trimmed == "*" {
        json!({ "match_all": {} })
    } else {
        json!({
            "bool": {
                "should": [
                    { "match": { "flake_name": { "query": query, "boost": 3 } } },
                    { "match": { "flake_description": { "query": query, "boost": 2 } } },
                    { "match": { "package_pname": { "query": query, "boost": 1.5 } } },
                    { "match": { "package_description": query } },
                    { "wildcard": { "flake_name": { "value": format!("*{query}*"), "boost": 2.5 } } },
                    { "wildcard": { "package_pname": { "value": format!("*{query}*"), "boost": 1 } } },
                    { "prefix": { "flake_name": { "value": query, "boost": 2 } } }
                ],
                "minimum_should_match": 1
            }
        })
    };

    let search_query = json!({
        "bool": {
            "filter": [{ "term": { "type": "package" } }],
            "must": [q]
        }
    });
    let payload = json!({
        "query": search_query,
        "size": limit.saturating_mul(5),
        "track_total_hits": true
    });

    let _ = (NIXOS_AUTH_USER, NIXOS_AUTH_PASS);
    let auth = nixos_basic_auth_header();
    let url = format!("{}/{FLAKE_INDEX}/_search", nixos_api());
    let data = match post_json(&url, &payload, &[("Authorization", &auth)], Duration::from_secs(10)) {
        Ok(d) => d,
        Err(HttpErr::Status(404, _)) => {
            return error("Flake indices not found. Flake search may be temporarily unavailable.");
        }
        Err(HttpErr::Timeout) => return error_code("Flakes search timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("Flakes search error: {e}"), "API_ERROR"),
    };

    let hits = data
        .get("hits")
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if hits.is_empty() {
        return format!("No flakes found matching '{query}'");
    }

    struct FlakeEntry {
        name: String,
        desc: String,
        url: String,
        packages: BTreeSet<String>,
    }

    let mut flakes: IndexMap<String, FlakeEntry> = IndexMap::new();
    for hit in hits {
        let src = hit.get("_source").unwrap_or(&Value::Null);
        let flake_name = src
            .get("flake_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let pkg_pname = src
            .get("package_pname")
            .and_then(Value::as_str)
            .unwrap_or("");
        if flake_name.is_empty() && pkg_pname.is_empty() {
            continue;
        }
        let resolved = src.get("flake_resolved").and_then(Value::as_object);
        let (key, display, url_str) = if let Some(res) = resolved
            && (res.get("owner").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                || res.get("repo").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                || res.get("url").and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
        {
            let owner = res.get("owner").and_then(Value::as_str).unwrap_or("");
            let repo = res.get("repo").and_then(Value::as_str).unwrap_or("");
            let url = res.get("url").and_then(Value::as_str).unwrap_or("");
            if !owner.is_empty() && !repo.is_empty() {
                let d = if !flake_name.is_empty() {
                    flake_name
                } else {
                    repo
                };
                (
                    format!("{owner}/{repo}"),
                    d.to_string(),
                    format!("github:{owner}/{repo}"),
                )
            } else if !url.is_empty() {
                let tail = url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .trim_end_matches(".git");
                let d = if !flake_name.is_empty() {
                    flake_name
                } else if !tail.is_empty() {
                    tail
                } else {
                    pkg_pname
                };
                (url.to_string(), d.to_string(), url.to_string())
            } else {
                let k = if !flake_name.is_empty() { flake_name } else { pkg_pname };
                (k.to_string(), k.to_string(), String::new())
            }
        } else if !flake_name.is_empty() {
            (flake_name.to_string(), flake_name.to_string(), String::new())
        } else {
            continue;
        };

        let desc = src
            .get("flake_description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| src.get("package_description").and_then(Value::as_str))
            .unwrap_or("");

        let entry = flakes.entry(key).or_insert_with(|| FlakeEntry {
            name: display,
            desc: desc.to_string(),
            url: url_str,
            packages: BTreeSet::new(),
        });
        if let Some(attr) = src.get("package_attr_name").and_then(Value::as_str)
            && !attr.is_empty()
        {
            entry.packages.insert(attr.to_string());
        }
    }

    if flakes.is_empty() {
        return format!("No flakes found matching '{query}'");
    }

    let total_found = flakes.len().min(limit);
    let mut lines = vec![format!("Found {total_found} flakes matching '{query}':\n")];
    for (key, f) in flakes.into_iter().take(limit) {
        lines.push(format!("* {} ({key})", f.name));
        if !f.url.is_empty() {
            lines.push(format!("  URL: {}", f.url));
        }
        if !f.desc.is_empty() {
            let clean: String = f.desc.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = clean.chars().take(200).collect();
            lines.push(format!("  {short}"));
        }
        if !f.packages.is_empty() {
            let pkgs: Vec<&str> = f.packages.iter().map(String::as_str).take(8).collect();
            lines.push(format!("  Packages: {}", pkgs.join(", ")));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn stats_flakes() -> String {
    let auth = nixos_basic_auth_header();
    let url = format!("{}/{FLAKE_INDEX}/_count", nixos_api());
    match post_json(
        &url,
        &json!({ "query": { "term": { "type": "package" } } }),
        &[("Authorization", &auth)],
        Duration::from_secs(10),
    ) {
        Ok(data) => {
            let cnt = data.get("count").and_then(Value::as_u64).unwrap_or(0);
            format!(
                "NixOS Flakes Index ({FLAKE_INDEX}):\n* Indexed entries: {}",
                format_thousands(cnt)
            )
        }
        Err(e) => error_code(&format!("Failed to get flake statistics: {e}"), "API_ERROR"),
    }
}

pub fn search_flakehub(query: &str, limit: usize) -> String {
    let url = format!("{}/search", flakehub_api());
    let data = match get_json(
        &url,
        &[("q", query)],
        &[("User-Agent", FLAKEHUB_USER_AGENT)],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Timeout) => return error_code("FlakeHub API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("FlakeHub API error: {e}"), "API_ERROR"),
    };

    let Some(flakes) = data.as_array() else {
        return format!("No flakes found on FlakeHub matching '{query}'");
    };
    if flakes.is_empty() {
        return format!("No flakes found on FlakeHub matching '{query}'");
    }

    let shown: Vec<&Value> = flakes.iter().take(limit).collect();
    let mut lines = vec![format!(
        "Found {} flakes on FlakeHub matching '{query}':\n",
        shown.len()
    )];
    for flake in shown {
        let org = flake.get("org").and_then(Value::as_str).unwrap_or("");
        let project = flake.get("project").and_then(Value::as_str).unwrap_or("");
        let desc = flake.get("description").and_then(Value::as_str).unwrap_or("");
        lines.push(format!("* {org}/{project}"));
        if !desc.is_empty() {
            let clean: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = if clean.chars().count() > 200 {
                format!("{}...", clean.chars().take(200).collect::<String>())
            } else {
                clean
            };
            lines.push(format!("  {short}"));
        }
        if let Some(labels) = flake.get("labels").and_then(Value::as_array) {
            let list: Vec<&str> = labels.iter().filter_map(Value::as_str).take(5).collect();
            if !list.is_empty() {
                lines.push(format!("  Labels: {}", list.join(", ")));
            }
        }
        lines.push(format!("  https://flakehub.com/flake/{org}/{project}"));
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn info_flakehub(name: &str) -> String {
    let Some((org, project)) = name.split_once('/') else {
        return error("FlakeHub flake name must be in 'org/project' format (e.g., 'NixOS/nixpkgs')");
    };
    let url = format!("{}/version/{org}/{project}/*", flakehub_api());
    let info = match get_json(
        &url,
        &[],
        &[("User-Agent", FLAKEHUB_USER_AGENT)],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Status(404, _)) => {
            return error_code(&format!("Flake '{name}' not found on FlakeHub"), "NOT_FOUND");
        }
        Err(HttpErr::Timeout) => return error_code("FlakeHub API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("FlakeHub API error: {e}"), "API_ERROR"),
    };

    let mut lines = vec![format!("FlakeHub Flake: {org}/{project}")];
    if let Some(desc) = info.get("description").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        lines.push(format!("Description: {desc}"));
    }
    let version = info
        .get("simplified_version")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| info.get("version").and_then(Value::as_str))
        .unwrap_or("");
    if !version.is_empty() {
        lines.push(format!("Latest Version: {version}"));
    }
    if let Some(rev) = info.get("revision").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        lines.push(format!("Revision: {rev}"));
    }
    if let Some(cnt) = info.get("commit_count").and_then(Value::as_u64)
        && cnt > 0
    {
        lines.push(format!("Commits: {}", format_thousands(cnt)));
    }
    if let Some(vis) = info.get("visibility").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        lines.push(format!("Visibility: {vis}"));
    }
    if let Some(pub_at) = info.get("published_at").and_then(Value::as_str)
        && let Ok(dt) = DateTime::parse_from_rfc3339(pub_at)
    {
        lines.push(format!("Published: {}", dt.format("%Y-%m-%d %H:%M UTC")));
    }
    if let Some(mirrored) = info.get("mirrored").and_then(Value::as_bool) {
        lines.push(format!("Mirrored: {mirrored}"));
    }
    lines.push(format!("URL: https://flakehub.com/flake/{org}/{project}"));
    lines.join("\n")
}

pub fn stats_flakehub() -> String {
    let orgs_url = format!("{}/orgs", flakehub_api());
    let flakes_url = format!("{}/flakes", flakehub_api());
    let flakes = get_json(&flakes_url, &[], &[("User-Agent", FLAKEHUB_USER_AGENT)], Duration::from_secs(15));
    let orgs = get_json(&orgs_url, &[], &[("User-Agent", FLAKEHUB_USER_AGENT)], Duration::from_secs(15));
    match (flakes, orgs) {
        (Ok(f), Ok(o)) => {
            let fc = f.as_array().map(|a| a.len()).unwrap_or(0);
            let oc = o.as_array().map(|a| a.len()).unwrap_or(0);
            format!(
                "FlakeHub Statistics:\n* Indexed flakes: {}\n* Organizations: {}",
                format_thousands(fc as u64),
                format_thousands(oc as u64)
            )
        }
        (Err(e), _) | (_, Err(e)) => error_code(&format!("FlakeHub API error: {e}"), "API_ERROR"),
    }
}
