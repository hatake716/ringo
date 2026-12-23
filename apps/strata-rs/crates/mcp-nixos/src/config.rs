//! Configuration constants for the Rust `mcp-nixos` server (parity with v3.0.2).

use std::env;

pub const VERSION: &str = "3.0.2";

pub const NIXOS_API_DEFAULT: &str = "https://search.nixos.org/backend";
pub const NIXOS_AUTH_USER: &str = "aWVSALXpZv";
pub const NIXOS_AUTH_PASS: &str = "X8gPHnzL52wFEekuxsfQ9cSh";

pub const FALLBACK_CHANNELS: &[(&str, &str)] = &[
    ("unstable", "latest-50-nixos-unstable"),
    ("stable", "latest-50-nixos-26.05"),
    ("26.05", "latest-50-nixos-26.05"),
    ("25.11", "latest-48-nixos-25.11"),
    ("beta", "latest-50-nixos-26.05"),
];

pub const HOME_MANAGER_URL: &str = "https://nix-community.github.io/home-manager/print.html";
pub const DARWIN_URL: &str = "https://nix-darwin.github.io/nix-darwin/manual/index.html";
pub const FLAKE_INDEX: &str = "latest-44-group-manual";

pub const FLAKEHUB_API_DEFAULT: &str = "https://api.flakehub.com";
pub const FLAKEHUB_USER_AGENT: &str = "mcp-nixos/3.0.2";

pub const NIXVIM_OPTIONS_CHUNKS_BASE_DEFAULT: &str =
    "https://nix-community.github.io/nixvim/search/data/options/chunks";
pub const NVF_OPTIONS_URL_DEFAULT: &str = "https://nvf.notashelf.dev/options.html";

pub const WIKI_API_DEFAULT: &str = "https://wiki.nixos.org/w/api.php";
pub const NIXDEV_SEARCH_INDEX_DEFAULT: &str = "https://nix.dev/searchindex.js";
pub const NIXDEV_BASE_URL_DEFAULT: &str = "https://nix.dev";
pub const NOOGLE_API_DEFAULT: &str = "https://noogle.dev/api/v1/data";

pub const NIXHUB_API_DEFAULT: &str = "https://search.devbox.sh";
pub const CACHE_NIXOS_ORG_DEFAULT: &str = "https://cache.nixos.org";

pub const MAX_FILE_SIZE: usize = 1024 * 1024;
pub const DEFAULT_LINE_LIMIT: usize = 500;
pub const MAX_LINE_LIMIT: usize = 2000;

pub const KNOWN_SOURCES: &[&str] = &[
    "nixos",
    "home-manager",
    "darwin",
    "flakes",
    "flakehub",
    "nixvim",
    "nvf",
    "wiki",
    "nix-dev",
    "noogle",
    "nixhub",
];

pub fn nixos_api() -> String {
    env::var("MCP_NIXOS_API").unwrap_or_else(|_| NIXOS_API_DEFAULT.to_string())
}

pub fn home_manager_url() -> String {
    env::var("MCP_HOME_MANAGER_URL").unwrap_or_else(|_| HOME_MANAGER_URL.to_string())
}

pub fn darwin_url() -> String {
    env::var("MCP_DARWIN_URL").unwrap_or_else(|_| DARWIN_URL.to_string())
}

pub fn nixhub_api() -> String {
    env::var("MCP_NIXHUB_API").unwrap_or_else(|_| NIXHUB_API_DEFAULT.to_string())
}

pub fn cache_nixos_org() -> String {
    env::var("MCP_CACHE_NIXOS_ORG").unwrap_or_else(|_| CACHE_NIXOS_ORG_DEFAULT.to_string())
}

pub fn flakehub_api() -> String {
    env::var("MCP_FLAKEHUB_API").unwrap_or_else(|_| FLAKEHUB_API_DEFAULT.to_string())
}

pub fn wiki_api() -> String {
    env::var("MCP_WIKI_API").unwrap_or_else(|_| WIKI_API_DEFAULT.to_string())
}

pub fn nixdev_base_url() -> String {
    env::var("MCP_NIXDEV_BASE_URL").unwrap_or_else(|_| NIXDEV_BASE_URL_DEFAULT.to_string())
}

pub fn nixdev_search_index() -> String {
    env::var("MCP_NIXDEV_SEARCH_INDEX").unwrap_or_else(|_| NIXDEV_SEARCH_INDEX_DEFAULT.to_string())
}

pub fn noogle_api() -> String {
    env::var("MCP_NOOGLE_API").unwrap_or_else(|_| NOOGLE_API_DEFAULT.to_string())
}

pub fn nixvim_chunks_base() -> String {
    env::var("MCP_NIXVIM_CHUNKS_BASE")
        .unwrap_or_else(|_| NIXVIM_OPTIONS_CHUNKS_BASE_DEFAULT.to_string())
}

pub fn nvf_options_url() -> String {
    env::var("MCP_NVF_OPTIONS_URL").unwrap_or_else(|_| NVF_OPTIONS_URL_DEFAULT.to_string())
}
