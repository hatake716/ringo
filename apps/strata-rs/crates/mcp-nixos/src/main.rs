//! Entrypoint for the native Rust `mcp-nixos` MCP stdio server.

use std::env;
use std::process;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!("mcp-nixos {}", mcp_nixos::config::VERSION);
        return;
    }
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!("mcp-nixos {} - Model Context Protocol server for NixOS resources (stdio)", mcp_nixos::config::VERSION);
        return;
    }
    process::exit(mcp_nixos::mcp::run_stdio());
}
