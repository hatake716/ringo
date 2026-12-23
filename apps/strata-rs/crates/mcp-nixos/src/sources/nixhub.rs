//! NixHub API source (`nixhub` search/info/cache and `nix_versions`).

use crate::config::{VERSION, cache_nixos_org, nixhub_api};
use crate::utils::{
    HttpErr, error, error_code, format_release, format_size, get_json, get_text, head_status,
    parse_narinfo,
};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

fn check_system_cache(sys_name: &str, store_path: &str) -> Vec<String> {
    let mut lines = vec![format!("System: {sys_name}")];
    if store_path.is_empty() {
        lines.push("  Store path: Not available".to_string());
        lines.push("  Status: UNKNOWN".to_string());
        lines.push(String::new());
        return lines;
    }
    lines.push(format!("  Store path: {store_path}"));

    let store_hash = store_path
        .split('/')
        .nth(3)
        .and_then(|s| s.split('-').next())
        .unwrap_or("");
    if store_hash.len() != 32 {
        lines.push("  Status: UNKNOWN (invalid store path)".to_string());
        lines.push(String::new());
        return lines;
    }

    let url = format!("{}/{store_hash}.narinfo", cache_nixos_org());
    match head_status(&url, Duration::from_secs(5)) {
        Ok(200) => match get_text(&url, &[], &[], Duration::from_secs(5)) {
            Ok(body) => {
                let narinfo = parse_narinfo(&body);
                lines.push("  Status: CACHED".to_string());
                if let Some(fs) = narinfo.file_size {
                    lines.push(format!("  Download size: {}", format_size(fs)));
                }
                if let Some(ns) = narinfo.nar_size {
                    lines.push(format!("  Unpacked size: {}", format_size(ns)));
                }
                if let Some(comp) = narinfo.compression {
                    lines.push(format!("  Compression: {comp}"));
                }
            }
            Err(_) => lines.push("  Status: CACHED".to_string()),
        },
        Ok(404) => lines.push("  Status: NOT CACHED".to_string()),
        Ok(code) => lines.push(format!("  Status: UNKNOWN (HTTP {code})")),
        Err(_) => lines.push("  Status: UNKNOWN (cache check failed)".to_string()),
    }
    lines.push(String::new());
    lines
}

pub fn check_binary_cache(name: &str, version: &str, system: &str) -> String {
    let ver = if version.is_empty() { "latest" } else { version };
    let ua = format!("mcp-nixos/{VERSION}");
    let url = format!("{}/v2/resolve", nixhub_api());
    let data = match get_json(
        &url,
        &[("name", name), ("version", ver)],
        &[("User-Agent", &ua)],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Status(400 | 404, _)) => {
            return error_code(&format!("Package '{name}' not found"), "NOT_FOUND");
        }
        Err(HttpErr::Status(code, _)) if code >= 500 => {
            return error_code("NixHub API temporarily unavailable", "SERVICE_ERROR");
        }
        Err(HttpErr::Timeout) => return error_code("NixHub API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("NixHub API error: {e}"), "API_ERROR"),
    };

    let pkg_name = data.get("name").and_then(Value::as_str).unwrap_or(name);
    let pkg_version = data.get("version").and_then(Value::as_str).unwrap_or(ver);
    let Some(systems_obj) = data.get("systems").and_then(Value::as_object) else {
        return error_code("Invalid systems data from NixHub", "API_ERROR");
    };

    let mut systems: Vec<(String, String)> = Vec::new();
    for (sys_name, sys_info) in systems_obj {
        let mut store_path = String::new();
        if let Some(outputs) = sys_info.get("outputs").and_then(Value::as_array)
            && !outputs.is_empty()
        {
            let chosen = outputs
                .iter()
                .find(|o| o.get("default").and_then(Value::as_bool) == Some(true))
                .or_else(|| outputs.first());
            if let Some(p) = chosen.and_then(|o| o.get("path")).and_then(Value::as_str) {
                store_path = p.to_string();
            }
        }
        systems.push((sys_name.clone(), store_path));
    }

    if systems.is_empty() {
        return error_code(
            &format!("No systems found for {name}@{pkg_version}"),
            "NOT_FOUND",
        );
    }

    if !system.is_empty() {
        systems.retain(|(s, _)| s == system);
        if systems.is_empty() {
            let mut avail: Vec<&str> = systems_obj.keys().map(String::as_str).collect();
            avail.sort();
            return error_code(
                &format!("System '{system}' not available. Available: {}", avail.join(", ")),
                "NOT_FOUND",
            );
        }
    }

    let handles: Vec<_> = systems
        .into_iter()
        .map(|(sname, spath)| {
            std::thread::spawn(move || check_system_cache(&sname, &spath))
        })
        .collect();

    let mut out = vec![format!("Binary Cache Status: {pkg_name}@{pkg_version}"), String::new()];
    for h in handles {
        if let Ok(lines) = h.join() {
            out.extend(lines);
        }
    }
    out.join("\n").trim().to_string()
}

pub fn search_nixhub(query: &str, limit: usize) -> String {
    let ua = format!("mcp-nixos/{VERSION}");
    let url = format!("{}/v2/search", nixhub_api());
    let data = match get_json(
        &url,
        &[("q", query)],
        &[("User-Agent", &ua)],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Status(code, _)) if code >= 500 => {
            return error_code("NixHub API temporarily unavailable", "SERVICE_ERROR");
        }
        Err(HttpErr::Timeout) => return error_code("NixHub API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("NixHub API error: {e}"), "API_ERROR"),
    };

    let items = if let Some(arr) = data.get("results").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(arr) = data.as_array() {
        arr.clone()
    } else {
        Vec::new()
    };

    if items.is_empty() {
        return format!("No NixHub packages found matching '{query}'");
    }

    let shown: Vec<_> = items.into_iter().take(limit).collect();
    let mut lines = vec![format!(
        "Found {} NixHub packages matching '{query}':\n",
        shown.len()
    )];
    for item in shown {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        let summary = item.get("summary").and_then(Value::as_str).unwrap_or("");
        let score = item.get("score").and_then(Value::as_f64);
        if let Some(sc) = score {
            lines.push(format!("* {name} (score: {sc:.2})"));
        } else {
            lines.push(format!("* {name}"));
        }
        if !summary.is_empty() {
            lines.push(format!("  {summary}"));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

fn fetch_nixhub_pkg(package: &str) -> Result<Value, String> {
    let ua = format!("mcp-nixos/{VERSION}");
    let url = format!("{}/v2/pkg", nixhub_api());
    match get_json(
        &url,
        &[("name", package)],
        &[("User-Agent", &ua)],
        Duration::from_secs(15),
    ) {
        Ok(d) => Ok(d),
        Err(HttpErr::Status(400 | 404, _)) => {
            Err(error_code(&format!("Package '{package}' not found"), "NOT_FOUND"))
        }
        Err(HttpErr::Status(code, _)) if code >= 500 => Err(error_code(
            "NixHub API temporarily unavailable",
            "SERVICE_ERROR",
        )),
        Err(HttpErr::Timeout) => Err(error_code("NixHub API timed out", "TIMEOUT")),
        Err(e) => Err(error_code(&format!("NixHub API error: {e}"), "API_ERROR")),
    }
}

pub fn info_nixhub(name: &str) -> String {
    let data = match fetch_nixhub_pkg(name) {
        Ok(d) => d,
        Err(err_str) => return err_str,
    };
    let pkg_name = data.get("name").and_then(Value::as_str).unwrap_or(name);
    let summary = data.get("summary").and_then(Value::as_str).unwrap_or("");
    let homepage = data.get("homepage_url").and_then(Value::as_str).unwrap_or("");
    let license = data.get("license").and_then(Value::as_str).unwrap_or("");

    let mut lines = vec![format!("Package: {pkg_name}")];
    if !summary.is_empty() {
        lines.push(format!("Summary: {summary}"));
    }
    if !license.is_empty() {
        lines.push(format!("License: {license}"));
    }
    if !homepage.is_empty() {
        lines.push(format!("Homepage: {homepage}"));
    }
    if let Some(releases) = data.get("releases").and_then(Value::as_array) {
        lines.push(format!("Total releases: {}", releases.len()));
        lines.push(String::new());
        for rel in releases.iter().take(5) {
            lines.extend(format_release(rel, pkg_name));
            lines.push(String::new());
        }
    }
    lines.join("\n").trim().to_string()
}

/// Implementation of the `nix_versions` MCP tool (`GET /v1/pkg?name=<package>` or releases list).
pub fn tool_nix_versions(package: &str, version: &str, limit: usize) -> String {
    static PKG_RE: OnceLock<Regex> = OnceLock::new();
    let pkg_re = PKG_RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9\-_.]+$").unwrap());

    if package.trim().is_empty() {
        return error("Package name required");
    }
    if !pkg_re.is_match(package) {
        return error("Invalid package name");
    }
    if !(1..=50).contains(&limit) {
        return error("Limit must be 1-50");
    }

    let ua = format!("mcp-nixos/{VERSION}");
    let url = format!("{}/v1/pkg", nixhub_api());
    let data = match get_json(
        &url,
        &[("name", package)],
        &[("User-Agent", &ua)],
        Duration::from_secs(15),
    ) {
        Ok(d) => d,
        Err(HttpErr::Status(400 | 404, _)) => {
            return error_code(&format!("Package '{package}' not found"), "NOT_FOUND");
        }
        Err(HttpErr::Status(code, _)) if code >= 500 => {
            return error_code("NixHub API temporarily unavailable", "SERVICE_ERROR");
        }
        Err(HttpErr::Timeout) => return error_code("NixHub API timed out", "TIMEOUT"),
        Err(e) => return error_code(&format!("NixHub API error: {e}"), "API_ERROR"),
    };

    let Some(releases) = data.as_array() else {
        return error_code(&format!("Package '{package}' not found"), "NOT_FOUND");
    };
    if releases.is_empty() {
        return error_code(&format!("Package '{package}' not found"), "NOT_FOUND");
    }

    if !version.is_empty() {
        for rel in releases {
            if rel.get("version").and_then(Value::as_str) == Some(version) {
                let mut lines = vec![format!("Found {package} version {version}\n")];
                let commit = rel.get("commit_hash").and_then(Value::as_str).unwrap_or("");
                if commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()) {
                    lines.push(format!("Nixpkgs commit: {commit}"));
                    if let Some(sys_dict) = rel.get("systems").and_then(Value::as_object) {
                        for sys_info in sys_dict.values() {
                            if let Some(attrs) = sys_info.get("attr_paths").and_then(Value::as_array)
                                && let Some(first) = attrs.first().and_then(Value::as_str)
                            {
                                lines.push(format!("  Attribute: {first}"));
                                break;
                            }
                        }
                    }
                }
                return lines.join("\n");
            }
        }
        let avail: Vec<&str> = releases
            .iter()
            .take(limit)
            .filter_map(|r| r.get("version").and_then(Value::as_str))
            .collect();
        return format!(
            "Version {version} not found for {package}\nAvailable: {}",
            avail.join(", ")
        );
    }

    let mut results = vec![format!("Package: {package}")];
    let latest = &releases[0];
    if let Some(lic) = latest.get("license").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        results.push(format!("License: {lic}"));
    }
    if let Some(hp) = latest.get("homepage").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        results.push(format!("Homepage: {hp}"));
    }

    let mut programs: Vec<String> = Vec::new();
    if let Some(sys_dict) = latest.get("systems").and_then(Value::as_object) {
        for sys_info in sys_dict.values() {
            if let Some(arr) = sys_info.get("programs").and_then(Value::as_array)
                && !arr.is_empty()
            {
                programs = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                break;
            }
        }
    }
    if !programs.is_empty() {
        let shown: Vec<&str> = programs.iter().take(10).map(String::as_str).collect();
        let mut pstr = shown.join(", ");
        if programs.len() > 10 {
            pstr.push_str(&format!(" ... ({} total)", programs.len()));
        }
        results.push(format!("Programs: {pstr}"));
    }

    results.push(format!("Total versions: {}", releases.len()));
    results.push(String::new());
    let shown: Vec<&Value> = releases.iter().take(limit).collect();
    results.push(format!("Recent versions ({} of {}):\n", shown.len(), releases.len()));
    for rel in shown {
        results.extend(format_release(rel, package));
        results.push(String::new());
    }
    results.join("\n").trim().to_string()
}
