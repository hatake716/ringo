//! RNIX: Unified Rust multi-call binary providing 100%-compatible drop-in replacements for
//! all Nix and NixOS CLI tools (`nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-hash`,
//! `nix-env`, `nix-shell`, `nix-prefetch-url`, `nix-copy-closure`, `nix-collect-garbage`,
//! `nix-channel`, `nix-daemon`, `nixos-rebuild`, `nixos-option`, `nixos-version`).

mod classic;
mod daemon_client;
mod nix2;
mod nixos_rebuild;
mod runtime;

use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// All drop-in symlink names supported by the RNIX multi-call binary.
const APPLETS: &[&str] = &[
    "nix",
    "nix-build",
    "nix-instantiate",
    "nix-store",
    "nix-hash",
    "nix-env",
    "nix-shell",
    "nix-prefetch-url",
    "nix-copy-closure",
    "nix-collect-garbage",
    "nix-channel",
    "nix-daemon",
    "nixos-rebuild",
    "nixos-option",
    "nixos-version",
];

fn main() -> ExitCode {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info.to_string();
        if msg.contains("failed printing to stdout") && msg.contains("Broken pipe") {
            std::process::exit(0);
        }
        default_hook(info);
    }));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,redb=error")),
        )
        .with_writer(io::stderr)
        .try_init();

    let raw_args: Vec<String> = std::env::args().collect();
    let argv0 = raw_args
        .first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("rnix");

    let (applet, args): (&str, &[String]) = if APPLETS.contains(&argv0) {
        (argv0, raw_args.get(1..).unwrap_or(&[]))
    } else if let Some(first) = raw_args.get(1) {
        match first.as_str() {
            "-V" | "--version" => {
                println!("{}", nix2::RNIX_VERSION);
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                print_rnix_help();
                return ExitCode::SUCCESS;
            }
            "install-symlinks" => {
                let target_dir = raw_args
                    .get(2)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/usr/local/bin"));
                return match install_symlinks(&target_dir) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("error: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            other if APPLETS.contains(&other) => (other, raw_args.get(2..).unwrap_or(&[])),
            _ => ("nix", raw_args.get(1..).unwrap_or(&[])),
        }
    } else {
        print_rnix_help();
        return ExitCode::SUCCESS;
    };

    let result = dispatch(applet, args);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(applet: &str, args: &[String]) -> io::Result<()> {
    match applet {
        "nix" => nix2::run_nix2(args),
        "nix-instantiate" => classic::run_nix_instantiate(args),
        "nix-build" => classic::run_nix_build(args),
        "nix-store" => classic::run_nix_store(args),
        "nix-hash" => classic::run_nix_hash(args),
        "nix-env" => classic::run_nix_env(args),
        "nix-shell" => classic::run_nix_shell(args),
        "nix-prefetch-url" => classic::run_nix_prefetch_url(args),
        "nix-collect-garbage" => classic::run_nix_collect_garbage(args),
        "nix-copy-closure" => classic::run_nix_copy_closure(args),
        "nix-channel" => classic::run_nix_channel(args),
        "nix-daemon" => nix2::run_nix_daemon(runtime::CommonOpts::default(), args),
        "nixos-rebuild" => nixos_rebuild::run_nixos_rebuild(args),
        "nixos-option" => nixos_rebuild::run_nixos_option(args),
        "nixos-version" => nixos_rebuild::run_nixos_version(args),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown rnix applet '{other}'"),
        )),
    }
}

fn install_symlinks(target_dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(target_dir)?;
    let exe = std::env::current_exe()?;
    for name in APPLETS {
        let link = target_dir.join(name);
        if link.exists() || link.symlink_metadata().is_ok() {
            std::fs::remove_file(&link)?;
        }
        symlink(&exe, &link)?;
    }
    println!(
        "Installed {} RNIX drop-in symlinks into {} -> {}",
        APPLETS.len(),
        target_dir.display(),
        exe.display()
    );
    Ok(())
}

fn print_rnix_help() {
    println!(
        "{} — Rust Nix & NixOS Build System (Snix-based)

Usage:
  rnix <applet> [ARGS...]          Invoke any Nix / NixOS CLI applet directly
  rnix <nix-subcommand> [ARGS...]  Shorthand for 'nix <subcommand> ...'
  rnix install-symlinks <bindir>   Install all 15 drop-in symlinks into <bindir>

Supported drop-in applets (also dispatched automatically via argv[0]):
  {}
",
        nix2::RNIX_VERSION,
        APPLETS.join(", ")
    );
}
