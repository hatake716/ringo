//! Option catalogue sources: Home Manager, nix-darwin, Nixvim, and NVF.

use crate::caches::{DARWIN_CACHE, HOME_MANAGER_CACHE, NIXVIM_CACHE, NVF_CACHE};
use crate::utils::{error, error_code, format_thousands, score_option_match};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

// =============================================================================
// Shared HTML options helpers (Home Manager & nix-darwin)
// =============================================================================

fn search_html_source(
    options: Vec<crate::html::HtmlOption>,
    display_name: &str,
    query: &str,
    limit: usize,
) -> String {
    let mut scored: Vec<(i32, usize)> = options
        .iter()
        .enumerate()
        .filter_map(|(idx, o)| {
            let s = score_option_match(&o.name, &o.description, query);
            if s > 0 { Some((s, idx)) } else { None }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| options[a.1].name.cmp(&options[b.1].name)));

    if scored.is_empty() {
        return format!("No {display_name} options found matching '{query}'");
    }
    let shown: Vec<_> = scored.into_iter().take(limit).map(|(_, i)| &options[i]).collect();
    let mut lines = vec![format!(
        "Found {} {display_name} options matching '{query}':\n",
        shown.len()
    )];
    for opt in shown {
        lines.push(format!("* {}", opt.name));
        if !opt.opt_type.is_empty() {
            lines.push(format!("  Type: {}", opt.opt_type));
        }
        if !opt.description.is_empty() {
            lines.push(format!("  {}", opt.description));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

fn info_html_source(
    options: &[crate::html::HtmlOption],
    display_name: &str,
    name: &str,
) -> String {
    let found = options.iter().find(|o| o.name == name);
    let Some(opt) = found else {
        return error_code(&format!("{display_name} option '{name}' not found"), "NOT_FOUND");
    };
    let mut lines = vec![format!("Option: {}", opt.name)];
    if !opt.opt_type.is_empty() {
        lines.push(format!("Type: {}", opt.opt_type));
    }
    if !opt.description.is_empty() {
        lines.push(format!("Description: {}", opt.description));
    }
    lines.join("\n")
}

fn summarize_prefix_tree(names: &[&str], label: &str, prefix: &str) -> String {
    let clean_prefix = prefix.trim().trim_end_matches('.');
    let mut children: BTreeMap<String, usize> = BTreeMap::new();
    let mut direct_matches = Vec::new();

    for &name in names {
        let rest = if clean_prefix.is_empty() {
            name
        } else if name == clean_prefix {
            ""
        } else if let Some(r) = name.strip_prefix(&format!("{clean_prefix}.")) {
            r
        } else {
            continue;
        };

        if rest.is_empty() {
            direct_matches.push(name);
            continue;
        }
        if let Some((head, _)) = rest.split_once('.') {
            *children.entry(format!("{head}.*")).or_insert(0) += 1;
        } else {
            *children.entry(rest.to_string()).or_insert(0) += 1;
        }
    }

    if children.is_empty() && direct_matches.is_empty() {
        return error_code(
            &format!("No {label} options found under prefix '{clean_prefix}'"),
            "NOT_FOUND",
        );
    }

    let heading = if clean_prefix.is_empty() {
        format!("{label} top-level option categories ({} items):", children.len())
    } else {
        format!(
            "{label} options under '{clean_prefix}' ({} children):",
            children.len()
        )
    };
    let mut lines = vec![heading, String::new()];
    for (child, count) in children.into_iter().take(100) {
        let full = if clean_prefix.is_empty() {
            child
        } else {
            format!("{clean_prefix}.{child}")
        };
        if full.ends_with(".*") {
            lines.push(format!("* {full} ({count} options)"));
        } else {
            lines.push(format!("* {full}"));
        }
    }
    lines.join("\n")
}

pub fn search_home_manager(query: &str, limit: usize) -> String {
    match HOME_MANAGER_CACHE.get_options() {
        Ok(opts) => search_html_source(opts, "Home Manager", query, limit),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn info_home_manager(name: &str) -> String {
    match HOME_MANAGER_CACHE.get_options() {
        Ok(opts) => info_html_source(&opts, "Home Manager", name),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn stats_home_manager() -> String {
    match HOME_MANAGER_CACHE.get_options() {
        Ok(opts) => {
            let cats: HashMap<String, usize> = opts.iter().fold(HashMap::new(), |mut acc, o| {
                let top = o.name.split('.').next().unwrap_or(&o.name).to_string();
                *acc.entry(top).or_insert(0) += 1;
                acc
            });
            format!(
                "Home Manager Statistics:\n* Total options: {}\n* Top-level categories: {}",
                format_thousands(opts.len() as u64),
                format_thousands(cats.len() as u64)
            )
        }
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn search_darwin(query: &str, limit: usize) -> String {
    match DARWIN_CACHE.get_options() {
        Ok(opts) => search_html_source(opts, "nix-darwin", query, limit),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn info_darwin(name: &str) -> String {
    match DARWIN_CACHE.get_options() {
        Ok(opts) => info_html_source(&opts, "nix-darwin", name),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn stats_darwin() -> String {
    match DARWIN_CACHE.get_options() {
        Ok(opts) => {
            let cats: HashMap<String, usize> = opts.iter().fold(HashMap::new(), |mut acc, o| {
                let top = o.name.split('.').next().unwrap_or(&o.name).to_string();
                *acc.entry(top).or_insert(0) += 1;
                acc
            });
            format!(
                "nix-darwin Statistics:\n* Total options: {}\n* Top-level categories: {}",
                format_thousands(opts.len() as u64),
                format_thousands(cats.len() as u64)
            )
        }
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn browse_options(source: &str, prefix: &str) -> String {
    match source {
        "home-manager" => match HOME_MANAGER_CACHE.get_options() {
            Ok(opts) => {
                let names: Vec<&str> = opts.iter().map(|o| o.name.as_str()).collect();
                summarize_prefix_tree(&names, "Home Manager", prefix)
            }
            Err(e) => error_code(&e, "API_ERROR"),
        },
        "darwin" => match DARWIN_CACHE.get_options() {
            Ok(opts) => {
                let names: Vec<&str> = opts.iter().map(|o| o.name.as_str()).collect();
                summarize_prefix_tree(&names, "nix-darwin", prefix)
            }
            Err(e) => error_code(&e, "API_ERROR"),
        },
        _ => error("Unsupported browse source"),
    }
}

// =============================================================================
// Nixvim (NuschtOS chunked JSON)
// =============================================================================

fn nixvim_name(v: &Value) -> &str {
    v.get("name")
        .and_then(Value::as_str)
        .or_else(|| v.get("option").and_then(Value::as_str))
        .unwrap_or("")
}

fn nixvim_desc(v: &Value) -> &str {
    v.get("description").and_then(Value::as_str).unwrap_or("")
}

fn format_nixvim_option(opt: &Value, verbose: bool) -> Vec<String> {
    let name = nixvim_name(opt);
    let typ = opt.get("type").and_then(Value::as_str).unwrap_or("");
    let desc = nixvim_desc(opt);
    let mut lines = vec![if verbose {
        format!("Option: {name}")
    } else {
        format!("* {name}")
    }];
    let indent = if verbose { "" } else { "  " };
    if !typ.is_empty() {
        lines.push(format!("{indent}Type: {typ}"));
    }
    if !desc.is_empty() {
        let short = if verbose {
            desc.to_string()
        } else {
            desc.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect()
        };
        lines.push(format!("{indent}{}", if verbose { format!("Description: {short}") } else { short }));
    }
    if verbose {
        if let Some(def) = opt.get("default")
            && !def.is_null()
        {
            lines.push(format!("Default: {def}"));
        }
        if let Some(ex) = opt.get("example")
            && !ex.is_null()
        {
            lines.push(format!("Example: {ex}"));
        }
    }
    lines
}

pub fn search_nixvim(query: &str, limit: usize) -> String {
    let options = match NIXVIM_CACHE.get_options() {
        Ok(o) => o,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let mut scored: Vec<(i32, usize)> = options
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let s = score_option_match(nixvim_name(o), nixvim_desc(o), query);
            if s > 0 { Some((s, i)) } else { None }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| nixvim_name(&options[a.1]).cmp(nixvim_name(&options[b.1]))));
    if scored.is_empty() {
        return format!("No Nixvim options found matching '{query}'");
    }
    let shown: Vec<_> = scored.into_iter().take(limit).collect();
    let mut lines = vec![format!(
        "Found {} Nixvim options matching '{query}':\n",
        shown.len()
    )];
    for (_, i) in shown {
        lines.extend(format_nixvim_option(&options[i], false));
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn info_nixvim(name: &str) -> String {
    let options = match NIXVIM_CACHE.get_options() {
        Ok(o) => o,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let Some(found) = options.iter().find(|o| nixvim_name(o) == name) else {
        return error_code(&format!("Nixvim option '{name}' not found"), "NOT_FOUND");
    };
    format_nixvim_option(found, true).join("\n")
}

pub fn stats_nixvim() -> String {
    match NIXVIM_CACHE.get_options() {
        Ok(opts) => format!(
            "Nixvim Statistics:\n* Total options: {}",
            format_thousands(opts.len() as u64)
        ),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn browse_nixvim_options(prefix: &str) -> String {
    match NIXVIM_CACHE.get_options() {
        Ok(opts) => {
            let names: Vec<&str> = opts.iter().map(nixvim_name).collect();
            summarize_prefix_tree(&names, "Nixvim", prefix)
        }
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

// =============================================================================
// NVF (vim.* normalized)
// =============================================================================

fn normalize_nvf_query(raw: &str) -> String {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("programs.nvf.settings.vim.") {
        format!("vim.{rest}")
    } else if t == "programs.nvf.settings.vim" || t == "programs.nvf.vim" {
        "vim".to_string()
    } else if let Some(rest) = t.strip_prefix("programs.nvf.vim.") {
        format!("vim.{rest}")
    } else {
        t.to_string()
    }
}

pub fn search_nvf(query: &str, limit: usize) -> String {
    let options = match NVF_CACHE.get_options() {
        Ok(o) => o,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let clean = normalize_nvf_query(query);
    let mut scored: Vec<(i32, usize)> = options
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            let s = score_option_match(&o.name, &o.description, &clean);
            if s > 0 { Some((s, i)) } else { None }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| options[a.1].name.cmp(&options[b.1].name)));
    if scored.is_empty() {
        return format!("No NVF options found matching '{query}'");
    }
    let shown: Vec<_> = scored.into_iter().take(limit).collect();
    let mut lines = vec![format!(
        "Found {} NVF options matching '{query}':\n",
        shown.len()
    )];
    for (_, i) in shown {
        let opt = &options[i];
        lines.push(format!("* {}", opt.name));
        if !opt.opt_type.is_empty() {
            lines.push(format!("  Type: {}", opt.opt_type));
        }
        if !opt.description.is_empty() {
            let short: String = opt.description.chars().take(200).collect();
            lines.push(format!("  {short}"));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

pub fn info_nvf(name: &str) -> String {
    let options = match NVF_CACHE.get_options() {
        Ok(o) => o,
        Err(e) => return error_code(&e, "API_ERROR"),
    };
    let clean = normalize_nvf_query(name);
    let Some(opt) = options.iter().find(|o| o.name == clean) else {
        return error_code(&format!("NVF option '{name}' not found"), "NOT_FOUND");
    };
    let mut lines = vec![format!("Option: {}", opt.name)];
    if !opt.opt_type.is_empty() {
        lines.push(format!("Type: {}", opt.opt_type));
    }
    if !opt.description.is_empty() {
        lines.push(format!("Description: {}", opt.description));
    }
    if !opt.default.is_empty() {
        lines.push(format!("Default: {}", opt.default));
    }
    if !opt.example.is_empty() {
        lines.push(format!("Example: {}", opt.example));
    }
    if !opt.declarations.is_empty() {
        lines.push(format!("Declared by: {}", opt.declarations.join(", ")));
    }
    lines.push(format!("URL: {}", opt.url));
    lines.join("\n")
}

pub fn stats_nvf() -> String {
    match NVF_CACHE.get_options() {
        Ok(opts) => format!(
            "NVF Statistics:\n* Total vim.* options: {}",
            format_thousands(opts.len() as u64)
        ),
        Err(e) => error_code(&e, "API_ERROR"),
    }
}

pub fn browse_nvf_options(prefix: &str) -> String {
    match NVF_CACHE.get_options() {
        Ok(opts) => {
            let clean = normalize_nvf_query(prefix);
            let names: Vec<&str> = opts.iter().map(|o| o.name.as_str()).collect();
            summarize_prefix_tree(&names, "NVF", &clean)
        }
        Err(e) => error_code(&e, "API_ERROR"),
    }
}
