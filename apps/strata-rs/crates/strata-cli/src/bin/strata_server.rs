//! Native `strata-server` launcher.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command};
use strata_cli::paths::{strata_source_dir, xdg_config_home};
use strata_cli::model_config::{choose_config, read_selected_model};

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn resolve_in_path(name: &str) -> Option<String> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn main() {
    let source = strata_source_dir();
    let venv_python = source.join(".venv/bin/python");
    if !is_executable_file(&venv_python) {
        eprintln!("Strataのセットアップが未完了です。strata-setup を実行してください。");
        process::exit(1);
    }

    let config = match choose_config(&source, read_selected_model().as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            process::exit(1);
        }
    };

    if let Err(e) = env::set_current_dir(&source) {
        eprintln!("strata-server: cannot chdir to {}: {e}", source.display());
        process::exit(1);
    }

    let host = env::var("STRATA_HOST")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let runtime_bin = env::var("STRATA_RUNTIME_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "strata-runtime".to_string());

    let web_launcher = env::var("STRATA_WEB_LAUNCHER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            eprintln!("strata-server: STRATA_WEB_LAUNCHER is not set");
            process::exit(1);
        });

    if env::var_os("STRATA_BROWSER_MCP_COMMAND")
        .filter(|s| !s.is_empty())
        .is_none()
    {
        if let Ok(bin) = env::var("STRATA_BROWSER_MCP_BIN")
            && !bin.is_empty()
        {
            unsafe { env::set_var("STRATA_BROWSER_MCP_COMMAND", bin) };
        } else if let Some(found) = resolve_in_path("strata-browser-mcp") {
            unsafe { env::set_var("STRATA_BROWSER_MCP_COMMAND", found) };
        }
    }

    let mut args = vec![
        venv_python.to_string_lossy().into_owned(),
        "-u".to_string(),
        web_launcher,
        source.to_string_lossy().into_owned(),
        "--engine".to_string(),
        "strata".to_string(),
        "--config".to_string(),
        config.to_string_lossy().into_owned(),
        "--lazy".to_string(),
        "--host".to_string(),
        host,
        "--port".to_string(),
        "8080".to_string(),
    ];

    let mcp_config = xdg_config_home().join("strata/mcp.json");
    if mcp_config.is_file() {
        args.push("--mcp-config".to_string());
        args.push(mcp_config.to_string_lossy().into_owned());
    }

    let err = Command::new(&runtime_bin).args(&args).exec();
    eprintln!("strata-server: failed to exec {runtime_bin}: {err}");
    process::exit(127);
}
