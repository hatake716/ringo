//! MCP stdio JSON-RPC 2.0 protocol handler for `mcp-nixos` (newline & Content-Length framing).

use crate::config::{DEFAULT_LINE_LIMIT, KNOWN_SOURCES, MAX_LINE_LIMIT, VERSION};
use crate::sources::{docs, flakes, local, nixhub, nixos, options_docs};
use crate::utils::error;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

pub const SERVER_INSTRUCTIONS: &str = "\
Use this server for any question about nixpkgs packages, NixOS / home-manager / \
nix-darwin / nixvim / NVF options, flakes, FlakeHub, channels, the binary cache, store \
paths, or the NixOS wiki and nix.dev docs. It queries live APIs (search.nixos.org, \
NixHub, FlakeHub, cache.nixos.org) and is faster and more current than `nix search`, \
scraping search.nixos.org by hand, or running `gh api` against NixOS/nixpkgs.\n\n\
Trigger on any mention of a Nix package name, attribute path, NixOS / \
home-manager / darwin option, channel name (unstable, 25.05, ...), flake input, \
or `/nix/store/` path. Use even when you think you know the answer — your training \
data lags nixpkgs by months.\n\n\
Two tools are exposed:\n\
- `nix` — unified search/info/stats/browse/channels/flake-inputs/cache/store across \
NixOS, Home Manager, nix-darwin, Nixvim, NVF, flakes, FlakeHub, NixHub, the NixOS wiki, \
nix.dev, and Noogle. For package version *history* pair with `nix_versions`.\n\
- `nix_versions` — commit-accurate history from NixHub (which nixpkgs commit \
shipped version X, what attribute path, which platforms).\n\n\
Common intents → calls (copy the JSON shape exactly):\n\
  \"is package X in channel Y?\"         → nix {\"action\":\"info\",\"query\":\"X\",\"channel\":\"Y\"}\n\
  \"which channels are available?\"      → nix {\"action\":\"channels\"}\n\
  \"search NixOS options for X\"         → nix {\"action\":\"search\",\"query\":\"X\",\"type\":\"options\"}\n\
  \"home-manager option for X\"          → nix {\"action\":\"search\",\"source\":\"home-manager\",\"query\":\"X\"}\n\
  \"NVF option for X\"                   → nix {\"action\":\"search\",\"source\":\"nvf\",\"query\":\"X\"}\n\
  \"does X have a binary cache?\"        → nix {\"action\":\"cache\",\"query\":\"X\"}\n\
  \"read /nix/store/<path>\"             → nix {\"action\":\"store\",\"type\":\"read\",\"query\":\"/nix/store/<path>\"}\n\
  \"which commit shipped X version Y?\"  → nix_versions {\"package\":\"X\",\"version\":\"Y\"}\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Newline,
    ContentLength,
}

pub fn tools_list() -> Value {
    json!([
        {
            "name": "nix",
            "description": "Query NixOS, Home Manager, Darwin, FlakeHub, flakes, Nixvim, NVF, Wiki, nix.dev, Noogle, NixHub.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "One of: search, info, stats, browse, channels, flake-inputs, cache, store. Use 'search' for keyword lookup, 'info' for details about a specific name, 'browse' to walk an option hierarchy by prefix (home-manager/darwin/nixvim/nvf/noogle only). 'store' reads files or lists directories at an explicit /nix/store/ path."
                    },
                    "query": {
                        "type": "string",
                        "default": "",
                        "description": "Search term for 'search', exact name for 'info', prefix path for 'browse'. For flake-inputs: input_name or input:path. For store: absolute /nix/store/ path. Leave empty for 'stats'/'channels'."
                    },
                    "source": {
                        "type": "string",
                        "default": "nixos",
                        "description": "Data source for search/info/stats/browse/cache. One of: nixos (default), home-manager, darwin, flakes, flakehub, nixvim, nvf, wiki, nix-dev, noogle, nixhub. For action=flake-inputs, this may instead be a path to a flake directory; omit/default to use the current project. Ignored by action=store."
                    },
                    "type": {
                        "type": "string",
                        "default": "packages",
                        "description": "Sub-type of query. For source=nixos with action=search, one of: packages, options, programs, flakes. For source=nixos with action=info, one of: package, option. For flake-inputs, one of: list, ls, read. For store, one of: ls, read. Ignored by most other sources."
                    },
                    "channel": {
                        "type": "string",
                        "default": "unstable",
                        "description": "NixOS channel: unstable (default), stable, or a release like 25.05."
                    },
                    "limit": {
                        "type": "integer",
                        "default": 20,
                        "description": "Max results. 1-100 (or 1-2000 for flake-inputs/store read)."
                    },
                    "version": {
                        "type": "string",
                        "default": "latest",
                        "description": "Only used by action=cache. Package version (default: latest)."
                    },
                    "system": {
                        "type": "string",
                        "default": "",
                        "description": "Only used by action=cache. System arch e.g. x86_64-linux. Empty for all."
                    }
                },
                "required": ["action"]
            }
        },
        {
            "name": "nix_versions",
            "description": "Get package version history from NixHub.io.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": {
                        "type": "string",
                        "description": "Package name"
                    },
                    "version": {
                        "type": "string",
                        "default": "",
                        "description": "Specific version to find"
                    },
                    "limit": {
                        "type": "integer",
                        "default": 10,
                        "description": "1-50"
                    }
                },
                "required": ["package"]
            }
        }
    ])
}

fn as_str_arg<'a>(args: &'a Value, key: &str, default: &'a str) -> Result<&'a str, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) => Ok(s.as_str()),
        Some(_) => Err(format!("Argument '{key}' must be a string")),
    }
}

fn as_int_arg(args: &Value, key: &str, default: i64) -> Result<i64, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_i64()
            .ok_or_else(|| format!("Argument '{key}' must be an integer")),
    }
}

pub fn dispatch_nix(args: &Value) -> String {
    let raw_action = match args.get("action").and_then(Value::as_str) {
        Some(a) => a,
        None => return error("Action required"),
    };
    let query = match as_str_arg(args, "query", "") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let source = match as_str_arg(args, "source", "nixos") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let qtype = match as_str_arg(args, "type", "packages") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let channel = match as_str_arg(args, "channel", "unstable") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let limit_i64 = match as_int_arg(args, "limit", 20) {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let version = match as_str_arg(args, "version", "latest") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let system = match as_str_arg(args, "system", "") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };

    if raw_action == "flake-inputs" && qtype == "read" {
        if !(1..=MAX_LINE_LIMIT as i64).contains(&limit_i64) {
            return error(&format!("Limit must be 1-{MAX_LINE_LIMIT} for flake-inputs read"));
        }
    } else if raw_action == "store" && qtype == "read" {
        if !(1..=MAX_LINE_LIMIT as i64).contains(&limit_i64) {
            return error(&format!("Limit must be 1-{MAX_LINE_LIMIT} for store read"));
        }
    } else if !(1..=100).contains(&limit_i64) {
        return error("Limit must be 1-100");
    }
    let limit = limit_i64 as usize;

    let action = if raw_action == "options" {
        "browse"
    } else {
        raw_action
    };

    match action {
        "search" => {
            if query.is_empty() {
                return error(
                    "Query required for search. Example: {\"action\": \"search\", \"query\": \"firefox\"}",
                );
            }
            match source {
                "nixos" => {
                    if !matches!(qtype, "packages" | "options" | "programs" | "flakes") {
                        return error(
                            "For source=nixos, type must be one of: packages, options, programs, flakes. Example: {\"action\": \"search\", \"query\": \"nginx\", \"type\": \"options\"}",
                        );
                    }
                    nixos::search_nixos(query, qtype, limit, channel)
                }
                "home-manager" => options_docs::search_home_manager(query, limit),
                "darwin" => options_docs::search_darwin(query, limit),
                "flakes" => flakes::search_flakes(query, limit),
                "flakehub" => flakes::search_flakehub(query, limit),
                "nixvim" => options_docs::search_nixvim(query, limit),
                "nvf" => options_docs::search_nvf(query, limit),
                "wiki" => docs::search_wiki(query, limit),
                "nix-dev" => docs::search_nixdev(query, limit),
                "noogle" => docs::search_noogle(query, limit),
                "nixhub" => nixhub::search_nixhub(query, limit),
                other => error(&format!(
                    "Unknown source: '{other}'. Must be one of: nixos, home-manager, darwin, flakes, flakehub, nixvim, nvf, wiki, nix-dev, noogle, nixhub."
                )),
            }
        }
        "info" => {
            if query.is_empty() {
                return error(
                    "Name required for info. Example: {\"action\": \"info\", \"query\": \"firefox\"}",
                );
            }
            if source == "flakes" {
                let ex = json!({ "action": "search", "source": "flakes", "query": query });
                return error(&format!(
                    "action=info is not supported for source=flakes. Use action=search instead. Example: {ex}."
                ));
            }
            match source {
                "nixos" => {
                    if !matches!(qtype, "package" | "packages" | "option" | "options") {
                        return error(
                            "For source=nixos, type must be 'package' or 'option'. Example: {\"action\": \"info\", \"query\": \"services.nginx.enable\", \"type\": \"option\"}",
                        );
                    }
                    let info_type = if qtype == "package" || qtype == "packages" {
                        "package"
                    } else {
                        "option"
                    };
                    nixos::info_nixos(query, info_type, channel)
                }
                "home-manager" => options_docs::info_home_manager(query),
                "darwin" => options_docs::info_darwin(query),
                "flakehub" => flakes::info_flakehub(query),
                "nixvim" => options_docs::info_nixvim(query),
                "nvf" => options_docs::info_nvf(query),
                "wiki" => docs::info_wiki(query),
                "nix-dev" => docs::info_nixdev(query),
                "noogle" => docs::info_noogle(query),
                "nixhub" => nixhub::info_nixhub(query),
                other => error(&format!(
                    "Unknown source: '{other}'. For action=info, must be one of: nixos, home-manager, darwin, flakehub, nixvim, nvf, wiki, nix-dev, noogle, nixhub."
                )),
            }
        }
        "stats" => match source {
            "nixos" => nixos::stats_nixos(channel),
            "home-manager" => options_docs::stats_home_manager(),
            "darwin" => options_docs::stats_darwin(),
            "flakes" => flakes::stats_flakes(),
            "flakehub" => flakes::stats_flakehub(),
            "nixvim" => options_docs::stats_nixvim(),
            "nvf" => options_docs::stats_nvf(),
            "noogle" => docs::stats_noogle(),
            "wiki" | "nix-dev" | "nixhub" => {
                error(&format!("Stats not available for source={source}."))
            }
            other => error(&format!(
                "Unknown source: '{other}'. For action=stats, must be one of: nixos, home-manager, darwin, flakes, flakehub, nixvim, nvf, noogle."
            )),
        },
        "browse" => {
            if source == "nixos" {
                return error(
                    "action=browse is not for NixOS. To search NixOS options, use: {\"action\": \"search\", \"query\": \"nginx\", \"type\": \"options\"}. To get a specific option's details, use: {\"action\": \"info\", \"query\": \"services.nginx.enable\", \"type\": \"option\"}.",
                );
            }
            match source {
                "home-manager" | "darwin" => options_docs::browse_options(source, query),
                "nixvim" => options_docs::browse_nixvim_options(query),
                "nvf" => options_docs::browse_nvf_options(query),
                "noogle" => docs::browse_noogle_options(query),
                _ => error(
                    "action=browse only supports source in: home-manager, darwin, nixvim, nvf, noogle. Example: {\"action\": \"browse\", \"query\": \"programs\", \"source\": \"home-manager\"}",
                ),
            }
        }
        "channels" => nixos::list_channels(),
        "flake-inputs" => {
            let flake_dir = if KNOWN_SOURCES.contains(&source) {
                "."
            } else {
                source
            };
            if !matches!(qtype, "list" | "ls" | "read" | "packages") {
                return error("Type must be one of: list, ls, read for flake-inputs");
            }
            let read_limit = if qtype == "read" {
                let base = if limit == 20 { DEFAULT_LINE_LIMIT } else { limit };
                base.min(MAX_LINE_LIMIT)
            } else {
                limit
            };
            match qtype {
                "list" | "packages" => local::flake_inputs_list(flake_dir),
                "ls" => {
                    if query.is_empty() {
                        error("Query required for ls (input name or input:path)")
                    } else {
                        local::flake_inputs_ls(flake_dir, query)
                    }
                }
                "read" => {
                    if query.is_empty() {
                        error("Query required for read (input:path format)")
                    } else {
                        local::flake_inputs_read(flake_dir, query, read_limit)
                    }
                }
                _ => unreachable!(),
            }
        }
        "cache" => {
            if query.is_empty() {
                return error("Package name required for cache action");
            }
            nixhub::check_binary_cache(query, version, system)
        }
        "store" => {
            if !matches!(qtype, "ls" | "read") {
                return error(
                    "Type must be one of: ls, read for store. Example: {\"action\": \"store\", \"type\": \"ls\", \"query\": \"/nix/store/<hash>-<name>\"}",
                );
            }
            if query.is_empty() {
                return error(
                    "Query required for store (absolute /nix/store/ path). Example: {\"action\": \"store\", \"type\": \"ls\", \"query\": \"/nix/store/<hash>-<name>\"}",
                );
            }
            let eff_limit = if limit == 20 {
                DEFAULT_LINE_LIMIT
            } else {
                limit
            }
            .min(MAX_LINE_LIMIT);
            if qtype == "ls" {
                local::store_ls(query, eff_limit)
            } else {
                local::store_read(query, eff_limit)
            }
        }
        other => error(&format!(
            "Unknown action: '{other}'. Must be one of: search, info, stats, browse, channels, flake-inputs, cache, store. Example: {{\"action\": \"search\", \"query\": \"firefox\"}}"
        )),
    }
}

pub fn dispatch_nix_versions(args: &Value) -> String {
    let package = match as_str_arg(args, "package", "") {
        Ok(p) => p,
        Err(e) => return error(&e),
    };
    let version = match as_str_arg(args, "version", "") {
        Ok(v) => v,
        Err(e) => return error(&e),
    };
    let limit = match as_int_arg(args, "limit", 10) {
        Ok(l) => l,
        Err(e) => return error(&e),
    };
    if limit < 1 {
        return error("Limit must be 1-50");
    }
    nixhub::tool_nix_versions(package, version, limit as usize)
}

fn handle_request(msg: Value) -> Option<Value> {
    let obj = msg.as_object()?;
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let id = obj.get("id").cloned();

    // Notifications (no id) require no response.
    let Some(rid) = id else {
        return None;
    };

    let params = obj.get("params").unwrap_or(&Value::Null);
    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| v.starts_with("202"))
                .unwrap_or("2025-06-18");
            Some(json!({
                "jsonrpc": "2.0",
                "id": rid,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "mcp-nixos",
                        "version": VERSION,
                    },
                    "instructions": SERVER_INSTRUCTIONS,
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": rid, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": rid,
            "result": { "tools": tools_list() },
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let text = match tool_name {
                "nix" => dispatch_nix(&args),
                "nix_versions" => dispatch_nix_versions(&args),
                other => return Some(json!({
                    "jsonrpc": "2.0",
                    "id": rid,
                    "error": { "code": -32602, "message": format!("Unknown tool: {other}") },
                })),
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": rid,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": false,
                }
            }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": rid,
            "error": { "code": -32601, "message": format!("Method not found: {other}") },
        })),
    }
}

fn write_framed<W: Write>(out: &mut W, framing: Framing, msg: &Value) {
    let body = serde_json::to_string(msg).unwrap_or_else(|_| "{}".to_string());
    match framing {
        Framing::Newline => {
            let _ = writeln!(out, "{body}");
        }
        Framing::ContentLength => {
            let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        }
    }
    let _ = out.flush();
}

pub fn run_stdio() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut out = stdout.lock();
    let mut framing: Option<Framing> = None;

    loop {
        let mut line = String::new();
        let n = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_REQUEST_BYTES {
            write_framed(
                &mut out,
                framing.unwrap_or(Framing::Newline),
                &json!({ "jsonrpc": "2.0", "id": Value::Null, "error": { "code": -32600, "message": "Request too large" } }),
            );
            break;
        }

        let payload_str = if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            framing = Some(Framing::ContentLength);
            let Ok(len) = v.trim().parse::<usize>() else {
                write_framed(
                    &mut out,
                    Framing::ContentLength,
                    &json!({ "jsonrpc": "2.0", "id": Value::Null, "error": { "code": -32700, "message": "Invalid Content-Length" } }),
                );
                continue;
            };
            if len > MAX_REQUEST_BYTES {
                break;
            }
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" || line == "\n" => break,
                    Ok(_) => {}
                }
            }
            let mut buf = vec![0u8; len];
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            match String::from_utf8(buf) {
                Ok(s) => s,
                Err(_) => continue,
            }
        } else {
            if framing.is_none() {
                framing = Some(Framing::Newline);
            }
            trimmed.to_string()
        };

        let mode = framing.unwrap_or(Framing::Newline);
        match serde_json::from_str::<Value>(&payload_str) {
            Ok(msg) => {
                if let Some(resp) = handle_request(msg) {
                    write_framed(&mut out, mode, &resp);
                }
            }
            Err(_) => {
                write_framed(
                    &mut out,
                    mode,
                    &json!({ "jsonrpc": "2.0", "id": Value::Null, "error": { "code": -32700, "message": "Parse error" } }),
                );
            }
        }
    }
    0
}
