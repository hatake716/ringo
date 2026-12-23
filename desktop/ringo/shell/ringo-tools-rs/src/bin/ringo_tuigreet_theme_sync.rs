//! CLI entrypoint for `ringo-tuigreet-theme-sync`.

use std::path::PathBuf;
use std::process::ExitCode;

use desktop_tools_rs::tuigreet_theme::{
    DEFAULT_FASTFETCH_LOGO_PATH, DEFAULT_OUTPUT_PATH, DEFAULT_PLYMOUTH_LOGO_PATH,
    DEFAULT_PLYMOUTH_RUNTIME_LOGO_PATH, DEFAULT_STATE_DIR, SyncTargets, default_vt_palette_colors,
    render_fastfetch_logo, render_plymouth_logo_png, sync_tuigreet_assets, write_bytes_atomic,
};

const USAGE: &str = "usage: ringo-tuigreet-theme-sync [--state-dir <path>] [--output <path>] [--fastfetch-output <path>] [--plymouth-output <path>] [--plymouth-runtime-output <path>] [--render-default-fastfetch-logo <path>] [--render-default-plymouth-logo <path>]";

fn require_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<PathBuf, ExitCode> {
    match args.next() {
        Some(val) => Ok(PathBuf::from(val)),
        None => {
            eprintln!("ringo-tuigreet-theme-sync: {flag} requires a path");
            Err(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    let mut state_dir = PathBuf::from(DEFAULT_STATE_DIR);
    let mut output_override: Option<PathBuf> = None;
    let mut fastfetch_override: Option<PathBuf> = None;
    let mut plymouth_override: Option<PathBuf> = None;
    let mut plymouth_runtime_override: Option<PathBuf> = None;
    let mut render_default_fastfetch: Option<PathBuf> = None;
    let mut render_default_plymouth: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--state-dir" => match require_arg(&mut args, "--state-dir") {
                Ok(p) => state_dir = p,
                Err(code) => return code,
            },
            "--output" => match require_arg(&mut args, "--output") {
                Ok(p) => output_override = Some(p),
                Err(code) => return code,
            },
            "--fastfetch-output" => match require_arg(&mut args, "--fastfetch-output") {
                Ok(p) => fastfetch_override = Some(p),
                Err(code) => return code,
            },
            "--plymouth-output" => match require_arg(&mut args, "--plymouth-output") {
                Ok(p) => plymouth_override = Some(p),
                Err(code) => return code,
            },
            "--plymouth-runtime-output" => {
                match require_arg(&mut args, "--plymouth-runtime-output") {
                    Ok(p) => plymouth_runtime_override = Some(p),
                    Err(code) => return code,
                }
            }
            "--render-default-fastfetch-logo" => {
                match require_arg(&mut args, "--render-default-fastfetch-logo") {
                    Ok(p) => render_default_fastfetch = Some(p),
                    Err(code) => return code,
                }
            }
            "--render-default-plymouth-logo" => {
                match require_arg(&mut args, "--render-default-plymouth-logo") {
                    Ok(p) => render_default_plymouth = Some(p),
                    Err(code) => return code,
                }
            }
            other => {
                eprintln!("ringo-tuigreet-theme-sync: unknown argument '{other}'");
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    if render_default_fastfetch.is_some() || render_default_plymouth.is_some() {
        let colors = default_vt_palette_colors();
        if let Some(ref path) = render_default_fastfetch {
            let logo = render_fastfetch_logo(&colors);
            if let Err(e) = write_bytes_atomic(path, logo.as_bytes()) {
                eprintln!("ringo-tuigreet-theme-sync: {e}");
                return ExitCode::from(1);
            }
        }
        if let Some(ref path) = render_default_plymouth {
            match render_plymouth_logo_png(&colors)
                .and_then(|png| write_bytes_atomic(path, &png))
            {
                Ok(_) => {}
                Err(e) => {
                    eprintln!("ringo-tuigreet-theme-sync: {e}");
                    return ExitCode::from(1);
                }
            }
        }
        return ExitCode::SUCCESS;
    }

    let explicit_output = output_override.is_some();
    let palette_path = output_override.unwrap_or_else(|| PathBuf::from(DEFAULT_OUTPUT_PATH));
    let fastfetch_path = fastfetch_override.or_else(|| {
        if explicit_output {
            None
        } else {
            Some(PathBuf::from(DEFAULT_FASTFETCH_LOGO_PATH))
        }
    });
    let plymouth_path = plymouth_override.or_else(|| {
        if explicit_output {
            None
        } else {
            Some(PathBuf::from(DEFAULT_PLYMOUTH_LOGO_PATH))
        }
    });
    let plymouth_runtime_path = plymouth_runtime_override.or_else(|| {
        if explicit_output {
            None
        } else {
            Some(PathBuf::from(DEFAULT_PLYMOUTH_RUNTIME_LOGO_PATH))
        }
    });

    let targets = SyncTargets {
        palette_path: &palette_path,
        fastfetch_logo_path: fastfetch_path.as_deref(),
        plymouth_logo_path: plymouth_path.as_deref(),
        plymouth_runtime_logo_path: plymouth_runtime_path.as_deref(),
    };

    match sync_tuigreet_assets(&state_dir, &targets) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ringo-tuigreet-theme-sync: {e}");
            ExitCode::from(1)
        }
    }
}
