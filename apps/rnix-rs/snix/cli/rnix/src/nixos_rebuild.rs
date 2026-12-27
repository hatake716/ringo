//! Pure-Rust drop-in implementations of `nixos-rebuild`, `nixos-version`, and `nixos-option`.
//!
//! Supports both Flakes (`--flake <uri>#<host>`) and classic `<nixpkgs/nixos>` evaluation,
//! profile generation management (`/nix/var/nix/profiles/system` and custom `-p` profiles),
//! `--rollback`, `--specialisation`, `--install-bootloader`, `list-generations [--json]`,
//! `build-vm`, `build-vm-with-bootloader`, `dry-build`, `dry-activate`, `test`, `boot`, `switch`,
//! and remote SSH deployment (`--target-host`, `--use-remote-sudo`).

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use nix_compat::store_path::StorePath;
use rnix_local_store::profiles;
use serde_json::{Value as JsonValue, json};
use snix_build_glue::fetchers::format_nix_timestamp;
use snix_glue::flakes::installable::FlakeInstallable;

use crate::nix2::{resolve_and_eval_flake_expr, run_nix2};
use crate::runtime::{
    CommonOpts, EvalOutputMode, RnixRuntime, format_eval_errors, try_parse_common_flag,
    value_as_string,
};

/// `nixos-rebuild` drop-in CLI.
pub fn run_nixos_rebuild(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut action: Option<String> = None;
    let mut flake_arg: Option<String> = None;
    let mut store_path_arg: Option<PathBuf> = None;
    let mut no_flake = false;
    let mut profile_name: Option<String> = None;
    let mut rollback = false;
    let mut specialisation: Option<String> = None;
    let mut install_bootloader = false;
    let mut target_host: Option<String> = None;
    let mut build_host: Option<String> = None;
    let mut use_remote_sudo = false;
    let mut json_out = false;
    let mut out_link: Option<PathBuf> = Some(PathBuf::from("result"));

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--flake" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                    && !is_nixos_rebuild_action(next)
                {
                    flake_arg = Some(next.clone());
                    i += 1;
                } else {
                    flake_arg = Some(String::new());
                }
            }
            "--no-flake" => no_flake = true,
            "--store-path" => {
                i += 1;
                store_path_arg = Some(PathBuf::from(
                    args.get(i).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "--store-path requires a path",
                        )
                    })?,
                ));
            }
            "-p" | "--profile-name" => {
                i += 1;
                profile_name = Some(
                    args.get(i)
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidInput, "--profile-name requires a name")
                        })?
                        .clone(),
                );
            }
            "--rollback" => rollback = true,
            "-c" | "--specialisation" => {
                i += 1;
                specialisation = args.get(i).cloned();
            }
            "--install-bootloader" => install_bootloader = true,
            "--target-host" => {
                i += 1;
                target_host = args.get(i).cloned();
            }
            "--build-host" => {
                i += 1;
                build_host = args.get(i).cloned();
            }
            "--use-remote-sudo" | "--sudo" => use_remote_sudo = true,
            "--json" => json_out = true,
            "--no-link" => out_link = None,
            "-o" | "--out-link" => {
                i += 1;
                out_link = args.get(i).map(PathBuf::from);
            }
            "--fast" | "--upgrade" | "--upgrade-all" | "--no-build-nix" | "-s"
            | "--use-substitutes" | "--recreate-lock-file" | "--commit-lock-file" => {}
            "-h" | "--help" => {
                print_nixos_rebuild_help();
                return Ok(());
            }
            other => {
                if let Some(rest) = other.strip_prefix("--flake=") {
                    flake_arg = Some(rest.to_string());
                } else if let Some(rest) = other.strip_prefix("--store-path=") {
                    store_path_arg = Some(PathBuf::from(rest));
                } else if is_nixos_rebuild_action(other) && action.is_none() {
                    action = Some(other.to_string());
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("nixos-rebuild: unrecognized argument '{other}'"),
                    ));
                }
            }
        }
        i += 1;
    }

    let action = action.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "nixos-rebuild: missing action (switch, boot, test, build, dry-build, dry-activate, build-vm, build-vm-with-bootloader, build-image, edit, repl, list-generations)",
        )
    })?;

    let rt = RnixRuntime::new(&opts)?;
    let profile_path = resolve_system_profile_path(rt.local_store.state_dir(), profile_name.as_deref());

    if action == "list-generations" {
        return cmd_list_generations(&profile_path, json_out);
    }

    if action == "edit" {
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
        let target = std::env::var("NIXOS_CONFIG")
            .unwrap_or_else(|_| "/etc/nixos/configuration.nix".into());
        let status = Command::new(&editor).arg(&target).status()?;
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
        return Ok(());
    }

    if action == "repl" {
        let mut repl_args = Vec::new();
        if let Some(ref store) = opts.store_override {
            repl_args.push("--store".into());
            repl_args.push(store.clone());
        }
        repl_args.push("repl".into());
        return run_nix2(&repl_args);
    }

    // Handle `--rollback` directly without rebuilding
    if rollback {
        if !matches!(action.as_str(), "switch" | "boot" | "test" | "dry-activate") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--rollback cannot be used with '{action}'"),
            ));
        }
        let prev = match action.as_str() {
            "switch" | "boot" => profiles::rollback(&profile_path)?,
            _ => {
                // test / dry-activate: locate previous generation without switching profile symlink
                let gens = profiles::list_generations(&profile_path)?;
                let cur_num = gens
                    .iter()
                    .find(|g| g.current)
                    .map(|g| g.number)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no current generation"))?;
                gens.into_iter()
                    .rev()
                    .find(|g| g.number < cur_num)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "no previous generation to roll back to")
                    })?
            }
        };
        eprintln!(
            "rolling back to generation {} -> {}",
            prev.number,
            prev.target.display()
        );
        return activate_configuration(
            &prev.target,
            &action,
            specialisation.as_deref(),
            install_bootloader,
            target_host.as_deref(),
            use_remote_sudo,
        );
    }

    if let Some(ref sp_path) = store_path_arg {
        if !matches!(
            action.as_str(),
            "switch" | "boot" | "test" | "dry-activate"
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--store-path cannot be used with '{action}'"),
            ));
        }
        let real_toplevel = std::fs::canonicalize(sp_path).unwrap_or_else(|_| sp_path.clone());
        if !real_toplevel.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("--store-path '{}' does not exist", real_toplevel.display()),
            ));
        }
        if matches!(action.as_str(), "switch" | "boot") {
            let generation = profiles::create_generation(&profile_path, &real_toplevel)?;
            eprintln!(
                "created system generation {} -> {}",
                generation.number,
                real_toplevel.display()
            );
        }
        return activate_configuration(
            &real_toplevel,
            &action,
            specialisation.as_deref(),
            install_bootloader,
            target_host.as_deref(),
            use_remote_sudo,
        );
    }

    let _ = build_host; // Reserved for remote build delegation

    // Determine target NixOS system.build.<attr>
    let build_attr = match action.as_str() {
        "switch" | "boot" | "test" | "build" | "dry-build" | "dry-activate" => "toplevel",
        "build-vm" => "vm",
        "build-vm-with-bootloader" => "vmWithBootLoader",
        "build-image" => "image",
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported nixos-rebuild action '{other}'"),
            ));
        }
    };

    // Auto-detect flake mode if `/etc/nixos/flake.nix` exists and `--no-flake` was not set
    let effective_flake = if no_flake {
        None
    } else if let Some(ref f) = flake_arg {
        Some(f.clone())
    } else if Path::new("/etc/nixos/flake.nix").exists() {
        Some("/etc/nixos".to_string())
    } else {
        None
    };

    // Evaluate NixOS derivation
    let drv_sp: StorePath = if let Some(ref flake_spec) = effective_flake {
        let host_fallback = read_hostname();
        let spec_str = if flake_spec.is_empty() {
            format!("/etc/nixos#{host_fallback}")
        } else if flake_spec.contains('#') {
            flake_spec.clone()
        } else {
            format!("{flake_spec}#{host_fallback}")
        };
        let inst = FlakeInstallable::parse(&spec_str);
        let host = inst
            .attr_path
            .last()
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or(host_fallback);
        let host_q = serde_json::to_string(&host).unwrap();
        let attr_q = serde_json::to_string(build_attr).unwrap();
        let selector = format!(
            "flake.nixosConfigurations.{host_q}.config.system.build.{attr_q}"
        );
        eprintln!(
            "building the system configuration (flake: '{}#nixosConfigurations.{host}.config.system.build.{build_attr}')...",
            inst.flake_ref
        );
        let (_resolved, res) = resolve_and_eval_flake_expr(
            &rt,
            &inst.flake_ref,
            &selector,
            &opts,
            true,
            true,
            EvalOutputMode::ExtractDrvPaths,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let paths: Vec<String> = serde_json::from_str(&value_as_string(
            res.value
                .as_ref()
                .ok_or_else(|| io::Error::other("flake evaluation produced no derivation"))?,
        )?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let first = paths
            .first()
            .ok_or_else(|| io::Error::other("nixosConfigurations produced no derivation"))?;
        StorePath::from_absolute_path(first.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    } else {
        // Classic `<nixpkgs/nixos>` mode
        let attr_q = serde_json::to_string(build_attr).unwrap();
        let expr = if let Ok(cfg_path) = std::env::var("NIXOS_CONFIG")
            && !cfg_path.is_empty()
        {
            format!(
                "(import <nixpkgs/nixos> {{ configuration = {}; }}).config.system.build.{attr_q}",
                cfg_path
            )
        } else {
            format!("(import <nixpkgs/nixos> {{}}).config.system.build.{attr_q}")
        };
        eprintln!("building the system configuration (<nixpkgs/nixos> config.system.build.{build_attr})...");
        let res = rt.evaluate_expression(
            &expr,
            None,
            None,
            &opts,
            true,
            EvalOutputMode::ExtractDrvPaths,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let paths: Vec<String> = serde_json::from_str(&value_as_string(
            res.value
                .as_ref()
                .ok_or_else(|| io::Error::other("classic evaluation produced no derivation"))?,
        )?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let first = paths
            .first()
            .ok_or_else(|| io::Error::other("classic NixOS config produced no derivation"))?;
        StorePath::from_absolute_path(first.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    };

    rt.release_eval_memory();

    if action == "dry-build" {
        let summary = rt.query_missing_derivations(std::slice::from_ref(&drv_sp))?;
        if !summary.will_build.is_empty() {
            eprintln!("these {} derivations will be built:", summary.will_build.len());
            for d in &summary.will_build {
                eprintln!("  {}", d.to_absolute_path());
            }
        } else {
            eprintln!("system configuration is already up-to-date in the store");
        }
        return Ok(());
    }

    // Realize the NixOS toplevel / VM / image derivation!
    let outputs = rt.realize_drv(&drv_sp, None, false)?;
    let (_, toplevel_sp) = outputs
        .first()
        .ok_or_else(|| io::Error::other("system derivation produced no outputs"))?;
    let real_toplevel = rt.local_store.real_path(toplevel_sp);
    if real_toplevel.symlink_metadata().is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "realized NixOS system path '{}' is missing at '{}'",
                toplevel_sp.to_absolute_path(),
                real_toplevel.display(),
            ),
        ));
    }

    match action.as_str() {
        "build" | "build-vm" | "build-vm-with-bootloader" | "build-image" => {
            if let Some(ref link) = out_link {
                rt.add_perm_root(toplevel_sp, link)?;
            }
            println!("{}", toplevel_sp.to_absolute_path());
            Ok(())
        }
        "switch" | "boot" => {
            let generation = profiles::create_generation(&profile_path, &real_toplevel)?;
            eprintln!(
                "created system generation {} -> {}",
                generation.number,
                toplevel_sp.to_absolute_path()
            );
            activate_configuration(
                &real_toplevel,
                &action,
                specialisation.as_deref(),
                install_bootloader,
                target_host.as_deref(),
                use_remote_sudo,
            )
        }
        "test" | "dry-activate" => activate_configuration(
            &real_toplevel,
            &action,
            specialisation.as_deref(),
            install_bootloader,
            target_host.as_deref(),
            use_remote_sudo,
        ),
        _ => Ok(()),
    }
}

fn is_nixos_rebuild_action(s: &str) -> bool {
    matches!(
        s,
        "switch"
            | "boot"
            | "test"
            | "build"
            | "dry-build"
            | "dry-activate"
            | "build-vm"
            | "build-vm-with-bootloader"
            | "build-image"
            | "edit"
            | "repl"
            | "list-generations"
    )
}

fn resolve_system_profile_path(state_dir: &Path, profile_name: Option<&str>) -> PathBuf {
    match profile_name {
        None | Some("system") => state_dir.join("profiles/system"),
        Some(name) => state_dir.join("profiles/system-profiles").join(name),
    }
}

fn read_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h.trim().to_string();
    }
    if let Ok(h) = std::fs::read_to_string("/etc/hostname")
        && !h.trim().is_empty()
    {
        return h.trim().to_string();
    }
    if let Ok(out) = Command::new("uname").arg("-n").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "nixos".to_string()
}

fn activate_configuration(
    toplevel: &Path,
    action: &str,
    specialisation: Option<&str>,
    install_bootloader: bool,
    target_host: Option<&str>,
    use_remote_sudo: bool,
) -> io::Result<()> {
    let switch_bin = if let Some(spec) = specialisation {
        toplevel
            .join("specialisation")
            .join(spec)
            .join("bin/switch-to-configuration")
    } else {
        toplevel.join("bin/switch-to-configuration")
    };

    if let Some(host) = target_host {
        let mut remote_cmd = String::new();
        if use_remote_sudo {
            remote_cmd.push_str("sudo ");
        }
        if install_bootloader {
            remote_cmd.push_str("NIXOS_INSTALL_BOOTLOADER=1 ");
        }
        remote_cmd.push_str(&format!("{} {}", switch_bin.display(), action));
        let status = Command::new("ssh").args([host, &remote_cmd]).status()?;
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
        return Ok(());
    }

    if !switch_bin.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "activation script '{}' not found in system configuration",
                switch_bin.display()
            ),
        ));
    }

    let mut cmd = Command::new(&switch_bin);
    cmd.arg(action);
    if install_bootloader {
        cmd.env("NIXOS_INSTALL_BOOTLOADER", "1");
    }
    let status = cmd.status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn cmd_list_generations(profile_path: &Path, json_out: bool) -> io::Result<()> {
    let gens = profiles::list_generations(profile_path)?;
    let mut entries: Vec<JsonValue> = Vec::with_capacity(gens.len());

    // NixOS `list-generations` lists newest generation first
    for g in gens.iter().rev() {
        let nixos_version = std::fs::read_to_string(g.target.join("nixos-version"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "Unknown".to_string());
        let config_rev = std::fs::read_to_string(g.target.join("configuration-revision"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let kernel_version = detect_kernel_version(&g.target);
        let specialisations = detect_specialisations(&g.target);
        let date = format_iso_date(g.created_unix);

        entries.push(json!({
            "generation": g.number,
            "date": date,
            "nixosVersion": nixos_version,
            "kernelVersion": kernel_version,
            "configurationRevision": config_rev,
            "specialisations": specialisations,
            "current": g.current,
        }));
    }

    if json_out {
        println!("{}", serde_json::to_string_pretty(&entries).unwrap());
    } else {
        println!(
            "{:<12} {:<21} {:<24} {:<16} {:<10}",
            "Generation", "Build-date", "NixOS version", "Kernel", "Current"
        );
        for e in &entries {
            let num = e["generation"].as_u64().unwrap_or(0);
            let cur = if e["current"].as_bool().unwrap_or(false) {
                "True"
            } else {
                "False"
            };
            println!(
                "{:<12} {:<21} {:<24} {:<16} {:<10}",
                format!("{num}{}", if cur == "True" { " current" } else { "" }),
                e["date"].as_str().unwrap_or(""),
                e["nixosVersion"].as_str().unwrap_or(""),
                e["kernelVersion"].as_str().unwrap_or(""),
                cur
            );
        }
    }
    Ok(())
}

fn detect_kernel_version(toplevel: &Path) -> String {
    let mod_dir = toplevel.join("kernel-modules/lib/modules");
    if let Ok(rd) = std::fs::read_dir(&mod_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.is_empty() {
                return name;
            }
        }
    }
    "Unknown".to_string()
}

fn detect_specialisations(toplevel: &Path) -> Vec<String> {
    let mut specs = Vec::new();
    let spec_dir = toplevel.join("specialisation");
    if let Ok(rd) = std::fs::read_dir(&spec_dir) {
        for entry in rd.flatten() {
            specs.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    specs.sort();
    specs
}

fn format_iso_date(unix_secs: u64) -> String {
    let ts = format_nix_timestamp(unix_secs as i64); // YYYYMMDDHHMMSS
    if ts.len() == 14 {
        format!(
            "{}-{}-{} {}:{}:{}",
            &ts[0..4],
            &ts[4..6],
            &ts[6..8],
            &ts[8..10],
            &ts[10..12],
            &ts[12..14]
        )
    } else {
        ts
    }
}

fn print_nixos_rebuild_help() {
    println!(
        "Usage: nixos-rebuild <switch|boot|test|build|dry-build|dry-activate|build-vm|build-vm-with-bootloader|build-image|edit|repl|list-generations> [FLAGS...]

Flags:
  --flake <uri[#host]>    Build NixOS configuration from flake
  --no-flake              Force classic <nixpkgs/nixos> evaluation
  -p, --profile-name NAME Target system profile name (default: system)
  --rollback              Roll back to previous system generation
  -c, --specialisation N  Activate a named specialisation
  --install-bootloader    Reinstall bootloader (sets NIXOS_INSTALL_BOOTLOADER=1)
  --target-host HOST      Activate on remote SSH host
  --use-remote-sudo       Use sudo on target host
  --json                  JSON output (for list-generations)
  --store URI             Override Nix store location"
    );
}

/// `nixos-version` drop-in CLI.
pub fn run_nixos_version(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut json_out = false;
    let mut hash_only = false;
    let mut config_rev_only = false;

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--json" => json_out = true,
            "--hash" | "--revision" => hash_only = true,
            "--configuration-revision" => config_rev_only = true,
            "-h" | "--help" => {
                println!("Usage: nixos-version [--json | --hash | --configuration-revision]");
                return Ok(());
            }
            _ => {}
        }
        i += 1;
    }

    let cfg = opts.build_config()?;
    let default_state = cfg.state_dir == Path::new("/nix/var/nix");
    let sys_link = if opts.store_override.is_none()
        && default_state
        && Path::new("/run/current-system/nixos-version").exists()
    {
        PathBuf::from("/run/current-system")
    } else {
        cfg.state_dir.join("profiles/system")
    };

    let version = std::fs::read_to_string(sys_link.join("nixos-version"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "26.05-rnix".to_string());
    let config_rev = std::fs::read_to_string(sys_link.join("configuration-revision"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "nixosVersion": version,
                "configurationRevision": config_rev,
                "rnixVersion": "2.28.0-rnix",
            }))
            .unwrap()
        );
    } else if config_rev_only {
        println!("{config_rev}");
    } else if hash_only {
        let rev = version.rsplit('.').next().unwrap_or(&version);
        println!("{rev}");
    } else {
        println!("{version}");
    }
    Ok(())
}

/// `nixos-option` drop-in CLI.
pub fn run_nixos_option(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut flake_arg: Option<String> = None;
    let mut option_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--flake" => {
                i += 1;
                flake_arg = args.get(i).cloned();
            }
            "-h" | "--help" => {
                println!("Usage: nixos-option [--flake <uri>#<host>] <option.path>");
                return Ok(());
            }
            other => {
                if option_path.is_none() {
                    option_path = Some(other.to_string());
                }
            }
        }
        i += 1;
    }

    let opt_path = option_path.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "nixos-option: missing option path")
    })?;
    let rt = RnixRuntime::new(&opts)?;

    let segs: Vec<String> = snix_glue::flakes::installable::parse_attr_path(&opt_path);
    let mut opt_access = String::new();
    for s in &segs {
        opt_access.push('.');
        opt_access.push_str(&serde_json::to_string(s).unwrap());
    }

    let inspect_body = format!(
        r#"let
  opt = __sys.options{opt_access};
  val = builtins.tryEval (__sys.config{opt_access});
in {{
  value = if val.success then val.value else "<evaluation error>";
  default = if opt ? default then opt.default else null;
  type = if opt ? type && opt.type ? description then opt.type.description else null;
  description = opt.description or null;
  declarations = opt.declarations or [];
  files = opt.files or [];
}}"#
    );

    let res = if let Some(ref flake_spec) = flake_arg {
        let host_fallback = read_hostname();
        let spec_str = if flake_spec.contains('#') {
            flake_spec.clone()
        } else {
            format!("{flake_spec}#{host_fallback}")
        };
        let inst = FlakeInstallable::parse(&spec_str);
        let host = inst
            .attr_path
            .last()
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or(host_fallback);
        let host_q = serde_json::to_string(&host).unwrap();
        let selector = format!("let __sys = flake.nixosConfigurations.{host_q}; in {inspect_body}");
        let (_resolved, res) = resolve_and_eval_flake_expr(
            &rt,
            &inst.flake_ref,
            &selector,
            &opts,
            true,
            true,
            EvalOutputMode::Json,
        )?;
        res
    } else {
        let expr = format!("let __sys = import <nixpkgs/nixos> {{}}; in {inspect_body}");
        rt.evaluate_expression(&expr, None, None, &opts, true, EvalOutputMode::Json)?
    };

    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let parsed: JsonValue = serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    println!("Value:\n{}\n", parsed["value"]);
    if !parsed["default"].is_null() {
        println!("Default:\n{}\n", parsed["default"]);
    }
    if let Some(t) = parsed["type"].as_str() {
        println!("Type:\n{t}\n");
    }
    if let Some(d) = parsed["description"].as_str() {
        println!("Description:\n{d}\n");
    }
    if let Some(decls) = parsed["declarations"].as_array()
        && !decls.is_empty()
    {
        println!("Declared by:");
        for d in decls {
            if let Some(s) = d.as_str() {
                println!("  {s}");
            }
        }
        println!();
    }
    if let Some(files) = parsed["files"].as_array()
        && !files.is_empty()
    {
        println!("Defined by:");
        for f in files {
            if let Some(s) = f.as_str() {
                println!("  {s}");
            }
        }
    }
    Ok(())
}
