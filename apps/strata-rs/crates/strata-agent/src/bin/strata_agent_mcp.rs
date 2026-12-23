//! `strata-agent-mcp`: host filesystem, ripgrep search, command supervision, and workspace config MCP server.

use serde_json::json;
use std::env;
use std::path::Path;
use std::process;
use strata_agent::launcher::{
    config_path, host_environment, read_config, selected_workspace, write_workspace,
};
use strata_agent::server::run_stdio_server;
use strata_agent::supervise::supervise;
use strata_agent::workspace::Workspace;

#[derive(Default)]
struct CliOpts {
    workspace: Option<String>,
    check: bool,
    configure: Option<Option<String>>,
    supervise_argv: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Option<CliOpts>, i32> {
    let mut opts = CliOpts::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: strata-agent-mcp [--workspace PATH] [--check] [--configure [PATH]]"
                );
                return Ok(None);
            }
            "--supervise" => {
                if args.len() != 2 {
                    eprintln!("strata-agent: invalid --supervise invocation");
                    return Err(2);
                }
                i += 1;
                opts.supervise_argv = Some(args[i].clone());
                return Ok(Some(opts));
            }
            "--workspace" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--workspace requires PATH");
                    return Err(2);
                };
                opts.workspace = Some(val.clone());
            }
            "--check" => opts.check = true,
            "--configure" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                {
                    i += 1;
                    opts.configure = Some(if next.is_empty() { None } else { Some(next.clone()) });
                } else {
                    opts.configure = Some(None);
                }
            }
            other => {
                eprintln!("strata-agent: unknown option: {other}");
                return Err(2);
            }
        }
        i += 1;
    }

    if opts.configure.is_some() && (opts.workspace.is_some() || opts.check) {
        eprintln!("--configure cannot be combined with --workspace or --check");
        return Err(2);
    }
    Ok(Some(opts))
}

fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    let opts = match parse_args(&argv) {
        Ok(Some(o)) => o,
        Ok(None) => process::exit(0),
        Err(c) => process::exit(c),
    };

    if let Some(json_argv) = opts.supervise_argv {
        process::exit(supervise(&json_argv));
    }

    // Direct MCP invocation when STRATA_AGENT_WORKSPACE is already set cleanly in environment
    // and no launcher override flag was passed (e.g., unit/protocol test invocations).
    let direct_env_ws = env::var("STRATA_AGENT_WORKSPACE")
        .ok()
        .filter(|s| !s.is_empty());

    let mut config = match read_config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("strata-agent: {e}");
            process::exit(1);
        }
    };

    if let Some(cfg_arg) = opts.configure {
        let root = match selected_workspace(&config, cfg_arg.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("strata-agent: {e}");
                process::exit(1);
            }
        };
        if cfg_arg.is_some()
            && let Err(e) = write_workspace(&mut config, &root)
        {
            eprintln!("strata-agent: {e}");
            process::exit(1);
        }
        println!("{}", root.display());
        process::exit(0);
    }

    let root = if opts.workspace.is_none() && !opts.check && direct_env_ws.is_some() {
        Path::new(direct_env_ws.as_ref().unwrap()).to_path_buf()
    } else {
        match selected_workspace(&config, opts.workspace.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("strata-agent: {e}");
                process::exit(1);
            }
        }
    };

    let env_map = host_environment(&root, None, None, None);

    if opts.check {
        let cfg_file = config_path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let info = json!({
            "workspace": root.to_string_lossy(),
            "config": cfg_file,
            "execution": "host",
            "network": true,
            "sandbox": serde_json::Value::Null,
            "uid": unsafe { libc::getuid() },
            "home": env_map.get("HOME").cloned().unwrap_or_default(),
            "filesystem": "host user permissions",
        });
        println!("{}", serde_json::to_string(&info).unwrap());
        process::exit(0);
    }

    for (k, v) in &env_map {
        unsafe { env::set_var(k, v) };
    }
    if let Err(e) = env::set_current_dir(&root) {
        eprintln!("strata-agent: cannot chdir to {}: {e}", root.display());
        process::exit(1);
    }

    let workspace = match Workspace::new(&root) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("[strata-agent] {e}");
            process::exit(2);
        }
    };
    process::exit(run_stdio_server(workspace));
}
