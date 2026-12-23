//! Local Nix sources: `flake-inputs` (`nix flake metadata --json`) and explicit `/nix/store/` inspection.

use crate::utils::{error, error_code, format_size, read_file_with_limit, validate_store_path};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

// =============================================================================
// Flake Inputs
// =============================================================================

struct InputEntry {
    name: String,
    kind: String,
    url_or_ref: String,
    rev: String,
    store_path: Option<String>,
}

fn collect_flake_inputs(flake_dir: &str) -> Result<BTreeMap<String, InputEntry>, String> {
    let out = Command::new("nix")
        .args(["flake", "metadata", "--json", "--no-write-lock-file", flake_dir])
        .output()
        .map_err(|e| format!("Failed to invoke `nix`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("`nix flake metadata` failed: {}", stderr.trim()));
    }
    let meta: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Failed parsing `nix flake metadata` JSON: {e}"))?;
    let Some(nodes) = meta
        .get("locks")
        .and_then(|l| l.get("nodes"))
        .and_then(Value::as_object)
    else {
        return Err("Flake metadata missing locks.nodes".to_string());
    };
    let root_inputs = nodes
        .get("root")
        .and_then(|r| r.get("inputs"))
        .and_then(Value::as_object);

    let mut result = BTreeMap::new();
    let Some(rinputs) = root_inputs else {
        return Ok(result);
    };

    // Resolve archive store paths if available via `nix flake archive --json` only when needed.
    let _ = meta.get("path");
    for (input_name, node_ref) in rinputs {
        let node_key = match node_ref {
            Value::String(s) => s.clone(),
            Value::Array(arr) => arr
                .last()
                .and_then(Value::as_str)
                .unwrap_or(input_name)
                .to_string(),
            _ => input_name.clone(),
        };
        let Some(node) = nodes.get(&node_key) else {
            continue;
        };
        let locked = node.get("locked").and_then(Value::as_object);
        let orig = node.get("original").and_then(Value::as_object);
        let kind = locked
            .and_then(|l| l.get("type"))
            .and_then(Value::as_str)
            .or_else(|| orig.and_then(|o| o.get("type")).and_then(Value::as_str))
            .unwrap_or("unknown")
            .to_string();
        let rev = locked
            .and_then(|l| l.get("rev"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let url_or_ref = if let Some(l) = locked {
            if let (Some(o), Some(r)) = (
                l.get("owner").and_then(Value::as_str),
                l.get("repo").and_then(Value::as_str),
            ) {
                format!("{kind}:{o}/{r}")
            } else if let Some(u) = l.get("url").and_then(Value::as_str) {
                u.to_string()
            } else if let Some(p) = l.get("path").and_then(Value::as_str) {
                p.to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        let store_path = resolve_locked_store_path(node);
        result.insert(
            input_name.clone(),
            InputEntry {
                name: input_name.clone(),
                kind,
                url_or_ref,
                rev,
                store_path,
            },
        );
    }
    Ok(result)
}

fn resolve_locked_store_path(node: &Value) -> Option<String> {
    let locked = node.get("locked")?.as_object()?;
    if let Some(p) = locked.get("path").and_then(Value::as_str)
        && p.starts_with("/nix/store/")
    {
        return Some(p.to_string());
    }
    // Check if nix evaluation / local eval knows the store path via `narHash` fallback
    // or use `nix eval --raw` against the locked flake ref when browsing an input.
    let _ = locked.get("narHash");
    None
}

fn resolve_input_root(flake_dir: &str, input_name: &str) -> Result<PathBuf, String> {
    let inputs = collect_flake_inputs(flake_dir)?;
    let Some(entry) = inputs.get(input_name) else {
        let keys: Vec<&str> = inputs.keys().map(String::as_str).collect();
        return Err(error_code(
            &format!("Input '{input_name}' not found. Available: {}", keys.join(", ")),
            "NOT_FOUND",
        ));
    };
    if let Some(ref sp) = entry.store_path {
        return validate_store_path(sp).map_err(|e| error(&e));
    }

    // Fallback: ask `nix flake archive --json --no-write-lock-file` for this flake's input store paths.
    let out = Command::new("nix")
        .args(["flake", "archive", "--json", "--no-write-lock-file", flake_dir])
        .output()
        .map_err(|e| error(&format!("Failed to archive flake: {e}")))?;
    if !out.status.success() {
        return Err(error("Could not resolve input store path"));
    }
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| error(&format!("Invalid archive JSON: {e}")))?;
    if let Some(sp) = val
        .get("inputs")
        .and_then(|i| i.get(input_name))
        .and_then(|n| n.get("path"))
        .and_then(Value::as_str)
    {
        return validate_store_path(sp).map_err(|e| error(&e));
    }
    Err(error_code(
        &format!("Store path not available locally for input '{input_name}'"),
        "NOT_FOUND",
    ))
}

pub fn flake_inputs_list(flake_dir: &str) -> String {
    let inputs = match collect_flake_inputs(flake_dir) {
        Ok(i) => i,
        Err(e) => return error(&e),
    };
    if inputs.is_empty() {
        return format!("No flake inputs found in '{flake_dir}'");
    }
    let mut lines = vec![format!("Flake Inputs ({} total):\n", inputs.len())];
    for (_, entry) in inputs {
        lines.push(format!("* {} ({})", entry.name, entry.kind));
        if !entry.url_or_ref.is_empty() {
            lines.push(format!("  Ref: {}", entry.url_or_ref));
        }
        if !entry.rev.is_empty() {
            lines.push(format!("  Rev: {}", entry.rev));
        }
        if let Some(sp) = entry.store_path {
            lines.push(format!("  Store: {sp}"));
        }
        lines.push(String::new());
    }
    lines.join("\n").trim().to_string()
}

fn split_input_subpath(query: &str) -> (&str, &str) {
    match query.split_once(':') {
        Some((inp, sub)) => (inp, sub.trim_start_matches('/')),
        None => (query, ""),
    }
}

fn join_input_path(root: &Path, sub: &str) -> Result<PathBuf, String> {
    if sub.is_empty() {
        return Ok(root.to_path_buf());
    }
    let rel = Path::new(sub);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(error("Invalid subpath inside flake input"));
    }
    let target = root.join(rel);
    let resolved = fs::canonicalize(&target)
        .map_err(|_| error_code(&format!("Path not found in input: {sub}"), "NOT_FOUND"))?;
    if !resolved.starts_with(root) {
        return Err(error("Path escapes flake input store directory"));
    }
    Ok(resolved)
}

pub fn flake_inputs_ls(flake_dir: &str, query: &str) -> String {
    let (input_name, sub) = split_input_subpath(query);
    let root = match resolve_input_root(flake_dir, input_name) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let target = match join_input_path(&root, sub) {
        Ok(p) => p,
        Err(e) => return e,
    };
    list_directory_formatted(&target, query, 500)
}

pub fn flake_inputs_read(flake_dir: &str, query: &str, limit: usize) -> String {
    let (input_name, sub) = split_input_subpath(query);
    if sub.is_empty() {
        return error("File path required (input:path)");
    }
    let root = match resolve_input_root(flake_dir, input_name) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let target = match join_input_path(&root, sub) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match read_file_with_limit(&target, limit) {
        Ok((content, total, truncated)) => {
            let mut out = format!("File: {query} ({total} lines)\n\n{content}");
            if truncated {
                out.push_str(&format!("\n\n[truncated after {limit} of {total} lines]"));
            }
            out
        }
        Err(e) => error(&e),
    }
}

// =============================================================================
// Direct `/nix/store/` Inspection
// =============================================================================

pub fn store_ls(raw_path: &str, limit: usize) -> String {
    let resolved = match validate_store_path(raw_path) {
        Ok(p) => p,
        Err(e) => return error(&e),
    };
    list_directory_formatted(&resolved, raw_path, limit)
}

pub fn store_read(raw_path: &str, limit: usize) -> String {
    let resolved = match validate_store_path(raw_path) {
        Ok(p) => p,
        Err(e) => return error(&e),
    };
    match read_file_with_limit(&resolved, limit) {
        Ok((content, total, truncated)) => {
            let mut out = format!("File: {raw_path} ({total} lines)\n\n{content}");
            if truncated {
                out.push_str(&format!("\n\n[truncated after {limit} of {total} lines]"));
            }
            out
        }
        Err(e) => error(&e),
    }
}

fn list_directory_formatted(dir: &Path, display: &str, limit: usize) -> String {
    if !dir.is_dir() {
        return error(&format!("Not a directory: {display}"));
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return error(&format!("Cannot read directory: {display}"));
    };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(item.path()).ok();
        let label = match meta {
            Some(m) if m.file_type().is_dir() => format!("{name}/"),
            Some(m) if m.file_type().is_symlink() => format!("{name}@"),
            Some(m) => format!("{name} ({})", format_size(m.len())),
            None => name,
        };
        entries.push(label);
    }
    entries.sort();
    let total = entries.len();
    let shown: Vec<String> = entries.into_iter().take(limit).collect();
    let mut lines = vec![format!("Directory: {display} ({total} entries)\n")];
    for e in shown {
        lines.push(format!("  {e}"));
    }
    if total > limit {
        lines.push(format!("\n[truncated after {limit} of {total} entries]"));
    }
    lines.join("\n")
}
