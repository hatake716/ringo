//! Modern Nix 2.x CLI (`nix <subcommand> ...`) drop-in implementation.
//!
//! Supports `eval`, `build`, `derivation`, `path-info`, `hash`, `key`, `store`, `flake`,
//! `copy`, `develop`, `shell`, `run`, `profile`, `repl`, `daemon`, and `config show` / `show-config`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;

use nix_compat::derivation::{OutputHashMode, OutputName, UnverifiedDerivation};
use nix_compat::nixbase32;
use nix_compat::nixhash::{HashAlgo, NixHash};
use nix_compat::store_path::{StorePath, StorePathNameBuf};
use rnix_local_store::gc::GcAction;
use rnix_local_store::profiles;
use serde_json::{Value as JsonValue, json};
use snix_build_glue::fetchers::format_nix_timestamp;
use snix_build_glue::scheduler::SchedulerConfig;
use snix_glue::builtins::FlakeCheckHooks;
use snix_glue::flakes::installable::{FlakeInstallable, InstallableKind};
use snix_glue::flakes::lockfile::LockFile;
use snix_glue::flakes::{
    FlakeEvalOptions, ResolvedFlake, flake_ref_attrs_to_string as flake_ref_to_string,
    resolve_flake_graph,
};
use snix_store::nar::FsHashMode;
use tokio::io::{AsyncRead, AsyncWrite};
use url::Url;

use crate::classic::{
    add_path_to_local_store_with_mode, compute_path_hash_with_mode,
    export_closure_to_binary_cache_with_options, format_nix_hash, numbered_link,
};
use crate::diagnostics::{RnixError, combine_build_exit_codes, exit_code_for_error, report_error};
use crate::runtime::{
    CommonOpts, EvalOutputMode, EvalWorkerFactory, RnixRuntime, format_attr_selector,
    format_eval_errors, parallel_eval_worker_limit, print_missing_paths_summary,
    sign_nix_fingerprint, try_parse_common_flag, value_as_string, wrap_extract_drv_paths_list,
};

unsafe extern "C" {
    fn mi_collect(force: bool);
}

pub const RNIX_VERSION: &str = "nix (RNIX) 2.28.0-rnix";

/// Entry point for the modern `nix` command.
pub fn run_nix2(args: &[String]) -> io::Result<()> {
    // Strip leading global flags that may appear before the subcommand
    let mut pre_opts = CommonOpts::default();
    let mut idx = 0;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "--version" {
            println!("{RNIX_VERSION}");
            return Ok(());
        }
        if a == "-h" || a == "--help" {
            print_nix2_help();
            return Ok(());
        }
        if a.starts_with('-') && try_parse_common_flag(args, &mut idx, &mut pre_opts)? {
            continue;
        }
        break;
    }

    if idx >= args.len() {
        print_nix2_help();
        return Ok(());
    }

    let subcmd = args[idx].as_str();
    let rest = &args[idx + 1..];

    match subcmd {
        "eval" => cmd_eval(pre_opts, rest),
        "build" => cmd_build(pre_opts, rest),
        "derivation" => cmd_derivation(pre_opts, rest),
        "path-info" => cmd_path_info(pre_opts, rest),
        "hash" => cmd_hash(pre_opts, rest),
        "key" => cmd_key(pre_opts, rest),
        "store" => cmd_store(pre_opts, rest),
        "flake" => cmd_flake(pre_opts, rest),
        "copy" => cmd_copy(pre_opts, rest),
        "develop" => cmd_develop(pre_opts, rest),
        "shell" => cmd_shell(pre_opts, rest),
        "run" => cmd_run(pre_opts, rest),
        "profile" => cmd_profile(pre_opts, rest),
        "repl" => cmd_repl(pre_opts, rest),
        "daemon" => run_nix_daemon(pre_opts, rest),
        "__flake-check-worker" => cmd_flake_check_worker(rest),
        "show-config" => cmd_show_config(pre_opts, rest),
        "config" => {
            if rest.first().map(|s| s.as_str()) == Some("show") {
                cmd_show_config(pre_opts, &rest[1..])
            } else {
                cmd_show_config(pre_opts, rest)
            }
        }
        "help" => {
            print_nix2_help();
            Ok(())
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("nix: unknown subcommand '{other}'. Run 'nix --help' for usage."),
        )),
    }
}

fn print_nix2_help() {
    println!(
        "{RNIX_VERSION}
Usage: nix <COMMAND> [FLAGS...] [ARGS...]

Commands:
  eval         Evaluate a Nix expression or flake installable
  build        Build a derivation or fetch a store path
  derivation   Inspect or add derivations (show, add)
  path-info    Query information about store paths
  hash         Compute and convert cryptographic hashes
  key          Generate and convert Nix signing keys
  store        Manipulate a Nix store (add-file, add-path, gc, optimise, verify, sign, ping, ...)
  flake        Manage Nix flakes (metadata, show, lock, update, check, init, new)
  copy         Copy paths between Nix stores / binary caches
  develop      Run a bash shell with a derivation's build environment
  shell        Run a shell with specified packages on PATH
  run          Run a Nix application
  profile      Manage Nix profiles (list, install, remove, history, rollback, wipe-history)
  repl         Start an interactive Nix expression evaluator
  daemon       Start the Nix daemon (Unix socket or --stdio)
  show-config  Show merged nix.conf configuration"
    );
}

/// Helper: build a Nix expression probing candidate attr paths on `flake` in exact C++ Nix precedence order.
pub fn build_flake_candidate_selector(
    inst: &FlakeInstallable,
    kind: InstallableKind,
    system: &str,
) -> String {
    let candidates = inst.candidate_attr_paths(kind, system);
    if candidates.len() == 1 {
        let path = &candidates[0];
        if path.is_empty() {
            return "flake".to_string();
        }
        let mut expr = "flake".to_string();
        for seg in path {
            expr.push('.');
            expr.push_str(&serde_json::to_string(seg).unwrap());
        }
        return expr;
    }

    let mut expr = String::new();
    for (i, cand) in candidates.iter().enumerate() {
        let mut has_checks = Vec::new();
        let mut cur = "flake".to_string();
        for seg in cand {
            let q = serde_json::to_string(seg).unwrap();
            has_checks.push(format!("(builtins.isAttrs ({cur}) && ({cur}) ? {q})"));
            cur = format!("({cur}).{q}");
        }
        let cond = if has_checks.is_empty() {
            "true".to_string()
        } else {
            has_checks.join(" && ")
        };
        if i + 1 == candidates.len() {
            // Last fallback: try direct access or produce clear error
            let tried: Vec<String> = candidates.iter().map(|c| c.join(".")).collect();
            expr.push_str(&format!(
                "if {cond} then {cur} else throw {}",
                serde_json::to_string(&format!(
                    "flake '{}' does not provide any of: {}",
                    inst.flake_ref,
                    tried.join(", ")
                ))
                .unwrap()
            ));
        } else {
            expr.push_str(&format!("if {cond} then {cur} else "));
        }
    }
    expr
}

/// Helper: build [`FlakeEvalOptions`] from [`CommonOpts`].
pub fn flake_opts_from_common(
    opts: &CommonOpts,
    write_lock_file: bool,
    recreate_lock_file: bool,
) -> FlakeEvalOptions {
    FlakeEvalOptions {
        write_lock_file: write_lock_file && !opts.no_write_lock_file,
        recreate_lock_file: recreate_lock_file || opts.recreate_lock_file,
        update_inputs: opts.update_inputs.clone(),
        override_inputs: opts.override_inputs.clone(),
        impure: opts.impure,
        registry: None,
    }
}

/// Evaluate a flake installable expression inside `rt` (also persisting all instantiated derivations).
pub fn resolve_and_eval_flake_expr(
    rt: &RnixRuntime,
    flake_ref: &str,
    selector_expr: &str,
    opts: &CommonOpts,
    write_lock_file: bool,
    strict: bool,
    output_mode: EvalOutputMode,
) -> io::Result<(ResolvedFlake, snix_eval::EvaluationResult)> {
    let fopts = flake_opts_from_common(opts, write_lock_file, false);
    let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;
    let combined = format!(
        "let flake = (\n{}\n); in (\n{}\n)",
        resolved.eval_expr, selector_expr
    );
    let res = rt.evaluate_expression(
        &combined,
        resolved.flake_nix_path.parent().map(Path::to_path_buf),
        None,
        opts,
        strict,
        output_mode,
    )?;
    Ok((resolved, res))
}

fn default_eval_cache_dir() -> Option<PathBuf> {
    let is_root = unsafe { libc::geteuid() } == 0;
    if is_root {
        // Under `sudo`, `$HOME` / `$XDG_CACHE_HOME` often belong to the invoking user; never
        // drop root-owned files into their cache directory.
        let home_is_nonroot = std::env::var_os("SUDO_UID").is_some()
            || std::env::var_os("HOME")
                .and_then(|h| {
                    use std::os::unix::fs::MetadataExt;
                    std::fs::metadata(h).ok().map(|m| m.uid() != 0)
                })
                .unwrap_or(false);
        if !home_is_nonroot {
            if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(xdg).join("rnix/eval-cache"));
            }
            if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(home).join(".cache/rnix/eval-cache"));
            }
        }
        return Some(PathBuf::from("/var/cache/rnix/eval-cache"));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("rnix/eval-cache"));
    }
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".cache/rnix/eval-cache"))
}

fn compute_flake_eval_cache_key(
    eval_expr: &str,
    selector_expr: &str,
    system: &str,
    store_dir: &Path,
) -> String {
    use sha2::Digest;
    use std::os::unix::ffi::OsStrExt;
    let mut h = sha2::Sha256::new();
    h.update(b"rnix-eval-cache-v1\0");
    h.update(eval_expr.as_bytes());
    h.update(b"\0");
    h.update(selector_expr.as_bytes());
    h.update(b"\0");
    h.update(system.as_bytes());
    h.update(b"\0");
    h.update(store_dir.as_os_str().as_bytes());
    data_encoding::HEXLOWER.encode(&h.finalize())
}

fn all_drv_paths_valid_with(
    tokio_rt: &tokio::runtime::Handle,
    daemon_client: Option<&Arc<crate::daemon_client::DaemonClient>>,
    local_store: &Arc<rnix_local_store::LocalNixStore>,
    drv_paths: &[StorePath],
) -> bool {
    if drv_paths.is_empty() {
        return false;
    }
    let valid_ok = if let Some(daemon) = daemon_client {
        tokio_rt
            .block_on(daemon.query_valid_paths(drv_paths, false))
            .map(|v| v.len() == drv_paths.len())
            .unwrap_or(false)
    } else {
        local_store
            .query_valid_paths_batch(drv_paths)
            .map(|v| v.len() == drv_paths.len())
            .unwrap_or(false)
    };
    if !valid_ok {
        return false;
    }
    if local_store.store_dir().exists() {
        return drv_paths
            .iter()
            .all(|sp| local_store.real_path(sp).symlink_metadata().is_ok());
    }
    true
}

fn all_drv_paths_valid(rt: &RnixRuntime, drv_paths: &[StorePath]) -> bool {
    all_drv_paths_valid_with(
        rt.tokio_rt.handle(),
        rt.daemon_client.as_ref(),
        &rt.local_store,
        drv_paths,
    )
}

fn write_eval_cache_atomic(cache_file: &Path, drv_paths: &[StorePath]) {
    let Some(parent) = cache_file.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp_path = parent.join(format!(
        ".eval-cache-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let strings: Vec<String> = drv_paths.iter().map(StorePath::to_absolute_path).collect();
    if let Ok(json_bytes) = serde_json::to_vec(&strings)
        && std::fs::write(&tmp_path, json_bytes).is_ok()
    {
        if std::fs::rename(&tmp_path, cache_file).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
}

/// Evaluate a pure flake selector to `.drv` paths using the persistent content-addressed eval cache
/// when enabled (`!impure && !no_eval_cache && !refresh && args empty`) and all cached `.drv`s remain valid.
pub fn resolve_and_eval_flake_drv_paths_with_cache_dir(
    rt: &RnixRuntime,
    flake_ref: &str,
    selector_expr: &str,
    opts: &CommonOpts,
    write_lock_file: bool,
    cache_dir_override: Option<&Path>,
) -> io::Result<(ResolvedFlake, Vec<StorePath>)> {
    let fopts = flake_opts_from_common(opts, write_lock_file, false);
    let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;

    let cache_enabled = !opts.impure
        && !opts.no_eval_cache
        && !opts.refresh
        && !opts.recreate_lock_file
        && opts.args_expr.is_empty()
        && opts.args_str.is_empty();

    let cache_file = if cache_enabled {
        let dir = cache_dir_override
            .map(Path::to_path_buf)
            .or_else(default_eval_cache_dir);
        dir.map(|d| {
            let key = compute_flake_eval_cache_key(
                &resolved.eval_expr,
                selector_expr,
                &rt.config.system,
                rt.local_store.store_dir(),
            );
            d.join(format!("{key}.json"))
        })
    } else {
        None
    };

    if let Some(ref cf) = cache_file
        && let Ok(bytes) = std::fs::read(cf)
        && let Ok(raw_paths) = serde_json::from_slice::<Vec<String>>(&bytes)
        && let Ok(parsed) = raw_paths
            .iter()
            .map(|p| StorePath::from_absolute_path(p.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
        && all_drv_paths_valid(rt, &parsed)
    {
        return Ok((resolved, parsed));
    }

    let combined = format!(
        "let flake = (\n{}\n); in (\n{}\n)",
        resolved.eval_expr, selector_expr
    );
    let res = rt.evaluate_expression(
        &combined,
        resolved.flake_nix_path.parent().map(Path::to_path_buf),
        None,
        opts,
        true,
        EvalOutputMode::ExtractDrvPaths,
    )?;
    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let json_str = value_as_string(
        res.value
            .as_ref()
            .ok_or_else(|| io::Error::other("flake evaluation produced no derivation"))?,
    )?;
    let paths_str: Vec<String> = serde_json::from_str(&json_str)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let drv_paths: Vec<StorePath> = paths_str
        .iter()
        .map(|p| {
            StorePath::from_absolute_path(p.as_bytes())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        })
        .collect::<io::Result<Vec<_>>>()?;

    if let Some(ref cf) = cache_file
        && !drv_paths.is_empty()
    {
        write_eval_cache_atomic(cf, &drv_paths);
    }

    Ok((resolved, drv_paths))
}

fn eval_flake_group_drv_paths(
    factory: &EvalWorkerFactory,
    store_io: &Rc<snix_glue::snix_store_io::SnixStoreIO>,
    flake_ref: &str,
    selectors: &[String],
    opts: &CommonOpts,
    write_lock_file: bool,
    cache_dir_override: Option<&Path>,
) -> io::Result<Vec<Vec<StorePath>>> {
    let fopts = flake_opts_from_common(opts, write_lock_file, false);
    let resolved = resolve_flake_graph(Rc::clone(store_io), flake_ref, &fopts)?;

    let cache_enabled = !opts.impure
        && !opts.no_eval_cache
        && !opts.refresh
        && !opts.recreate_lock_file
        && opts.args_expr.is_empty()
        && opts.args_str.is_empty();
    let cache_dir = if cache_enabled {
        cache_dir_override
            .map(Path::to_path_buf)
            .or_else(default_eval_cache_dir)
    } else {
        None
    };

    let mut results: Vec<Option<Vec<StorePath>>> = vec![None; selectors.len()];
    let mut misses: Vec<(usize, String, Option<PathBuf>)> = Vec::new();
    let system = &factory.config.system;
    let store_dir = factory.local_store.store_dir();

    for (idx, sel) in selectors.iter().enumerate() {
        let cf = cache_dir.as_ref().map(|d| {
            let key = compute_flake_eval_cache_key(&resolved.eval_expr, sel, system, store_dir);
            d.join(format!("{key}.json"))
        });
        if let Some(ref cache_file) = cf
            && let Ok(bytes) = std::fs::read(cache_file)
            && let Ok(raw_paths) = serde_json::from_slice::<Vec<String>>(&bytes)
            && let Ok(parsed) = raw_paths
                .iter()
                .map(|p| StorePath::from_absolute_path(p.as_bytes()))
                .collect::<Result<Vec<_>, _>>()
            && all_drv_paths_valid_with(
                &factory.tokio_handle,
                factory.daemon_client.as_ref(),
                &factory.local_store,
                &parsed,
            )
        {
            results[idx] = Some(parsed);
            continue;
        }
        misses.push((idx, sel.clone(), cf));
    }

    if misses.is_empty() {
        return Ok(results.into_iter().map(|r| r.unwrap()).collect());
    }

    let source_dir = resolved.flake_nix_path.parent().map(Path::to_path_buf);
    if misses.len() == 1 {
        let (idx, ref sel, ref cf) = misses[0];
        let combined = format!("let flake = (\n{}\n); in (\n{}\n)", resolved.eval_expr, sel);
        let res = factory.evaluate_expression_with_options(
            store_io,
            &combined,
            source_dir,
            None,
            true,
            EvalOutputMode::ExtractDrvPaths,
            true,
            None,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let json_str = value_as_string(
            res.value
                .as_ref()
                .ok_or_else(|| io::Error::other("flake evaluation produced no derivation"))?,
        )?;
        let paths_str: Vec<String> = serde_json::from_str(&json_str)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let drv_paths: Vec<StorePath> = paths_str
            .iter()
            .map(|p| {
                StorePath::from_absolute_path(p.as_bytes())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            })
            .collect::<io::Result<Vec<_>>>()?;
        if let Some(cache_file) = cf
            && !drv_paths.is_empty()
        {
            write_eval_cache_atomic(cache_file, &drv_paths);
        }
        results[idx] = Some(drv_paths);
    } else {
        let miss_sels: Vec<String> = misses.iter().map(|(_, s, _)| s.clone()).collect();
        let body = wrap_extract_drv_paths_list(&miss_sels);
        let combined = format!("let flake = (\n{}\n); in (\n{}\n)", resolved.eval_expr, body);
        let res = factory.evaluate_wrapped_with_store_io(
            store_io, &combined, source_dir, true, true, None,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let json_str = value_as_string(
            res.value
                .as_ref()
                .ok_or_else(|| io::Error::other("flake evaluation produced no derivation"))?,
        )?;
        let raw_groups: Vec<Vec<String>> = serde_json::from_str(&json_str)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        for ((idx, _, cf), group) in misses.into_iter().zip(raw_groups.into_iter()) {
            let drv_paths: Vec<StorePath> = group
                .iter()
                .map(|p| {
                    StorePath::from_absolute_path(p.as_bytes())
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
                })
                .collect::<io::Result<Vec<_>>>()?;
            if let Some(ref cache_file) = cf
                && !drv_paths.is_empty()
            {
                write_eval_cache_atomic(cache_file, &drv_paths);
            }
            results[idx] = Some(drv_paths);
        }
    }

    Ok(results.into_iter().map(|r| r.unwrap()).collect())
}

/// Evaluate a pure flake selector to `.drv` paths using the default eval cache directory.
pub fn resolve_and_eval_flake_drv_paths(
    rt: &RnixRuntime,
    flake_ref: &str,
    selector_expr: &str,
    opts: &CommonOpts,
    write_lock_file: bool,
) -> io::Result<(ResolvedFlake, Vec<StorePath>)> {
    resolve_and_eval_flake_drv_paths_with_cache_dir(
        rt,
        flake_ref,
        selector_expr,
        opts,
        write_lock_file,
        None,
    )
}

// === `nix eval` ===

fn cmd_eval(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut json_out = false;
    let mut raw_out = false;
    let mut expr: Option<String> = None;
    let mut file: Option<PathBuf> = None;
    let mut apply_fn: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--json" => json_out = true,
            "--raw" => raw_out = true,
            "--expr" | "-E" => {
                i += 1;
                expr = Some(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--expr requires an expression"))?
                        .clone(),
                );
            }
            "-f" | "--file" => {
                i += 1;
                file = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--file requires a path"))?,
                ));
            }
            "--apply" => {
                i += 1;
                apply_fn = Some(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--apply requires a function"))?
                        .clone(),
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: nix eval [--expr EXPR | --file FILE | INSTALLABLE] [--json | --raw] [--apply FN] [--impure]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let mode = if json_out {
        EvalOutputMode::Json
    } else if raw_out {
        EvalOutputMode::Raw
    } else {
        EvalOutputMode::NixValue
    };
    let strict = json_out || raw_out;

    let res = if let Some(raw_expr) = expr {
        let attr = positionals.first().map(|s| s.as_str());
        let final_expr = if let Some(ref f) = apply_fn {
            format!("({f}) ({raw_expr})")
        } else {
            raw_expr
        };
        rt.evaluate_expression(&final_expr, None, attr, &opts, strict, mode)?
    } else if let Some(ref fp) = file {
        let code = std::fs::read_to_string(fp)?;
        let attr = positionals.first().map(|s| s.as_str());
        let target = if let Some(ap) = attr {
            format_attr_selector(&code, ap)
        } else {
            code
        };
        let final_expr = if let Some(ref f) = apply_fn {
            format!("({f}) ({target})")
        } else {
            target
        };
        rt.evaluate_expression(&final_expr, Some(fp.clone()), None, &opts, strict, mode)?
    } else {
        let inst_str = positionals.first().map(|s| s.as_str()).unwrap_or(".");
        let inst = FlakeInstallable::parse(inst_str);
        let mut selector =
            build_flake_candidate_selector(&inst, InstallableKind::Eval, &rt.config.system);
        if let Some(ref f) = apply_fn {
            selector = format!("({f}) ({selector})");
        }
        let (_resolved, res) = resolve_and_eval_flake_expr(
            &rt,
            &inst.flake_ref,
            &selector,
            &opts,
            true,
            strict,
            mode,
        )?;
        res
    };

    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let val = res.value.ok_or_else(|| io::Error::other("no value produced"))?;
    if json_out {
        println!("{}", value_as_string(&val)?);
    } else if raw_out {
        print!("{}", value_as_string(&val)?);
    } else {
        println!("{val}");
    }
    Ok(())
}

// === `nix build` ===

fn cmd_build(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut out_link: Option<PathBuf> = Some(PathBuf::from("result"));
    let mut print_out_paths = false;
    let mut json_out = false;
    let mut dry_run = false;
    let mut rebuild = false;
    let mut expr: Option<String> = None;
    let mut file: Option<PathBuf> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--no-link" => out_link = None,
            "-o" | "--out-link" => {
                i += 1;
                out_link = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "-o requires a path"))?,
                ));
            }
            "--print-out-paths" => print_out_paths = true,
            "--json" => json_out = true,
            "--dry-run" => dry_run = true,
            "--rebuild" | "--check" => rebuild = true,
            "--expr" | "-E" => {
                i += 1;
                expr = Some(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--expr requires an expression"))?
                        .clone(),
                );
            }
            "-f" | "--file" => {
                i += 1;
                file = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--file requires a path"))?,
                ));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: nix build [INSTALLABLES...] [-o LINK | --no-link] [--print-out-paths] [--json] [--dry-run] [--rebuild] [--impure]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let mut targets: Vec<(StorePath, Option<Vec<OutputName>>)> = Vec::new();

    if let Some(ref raw_expr) = expr {
        let attr = positionals.first().map(|s| s.as_str());
        let res = rt.evaluate_expression(
            raw_expr,
            None,
            attr,
            &opts,
            true,
            EvalOutputMode::ExtractDrvPaths,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let paths: Vec<String> = serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        for p in paths {
            let sp = StorePath::from_absolute_path(p.as_bytes())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            targets.push((sp, None));
        }
    } else if let Some(ref fp) = file {
        let code = std::fs::read_to_string(fp)?;
        let attrs: Vec<Option<&str>> = if positionals.is_empty() {
            vec![None]
        } else {
            positionals.iter().map(|s| Some(s.as_str())).collect()
        };
        if attrs.len() >= 2 {
            let groups =
                rt.evaluate_multi_attr_drv_paths(&code, Some(fp.clone()), &attrs, &opts)?;
            for group in groups {
                for sp in group {
                    targets.push((sp, None));
                }
            }
        } else {
            for ap in attrs {
                let res = rt.evaluate_expression(
                    &code,
                    Some(fp.clone()),
                    ap,
                    &opts,
                    true,
                    EvalOutputMode::ExtractDrvPaths,
                )?;
                if !res.errors.is_empty() {
                    return Err(format_eval_errors(&res));
                }
                let paths: Vec<String> =
                    serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                for p in paths {
                    let sp = StorePath::from_absolute_path(p.as_bytes())
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    targets.push((sp, None));
                }
            }
        }
    } else {
        let inst_list: Vec<String> = if positionals.is_empty() {
            vec![".".to_string()]
        } else {
            positionals
        };
        if inst_list.len() == 1 {
            let inst_str = &inst_list[0];
            let (base_p, caret) = inst_str.rsplit_once('^').unwrap_or((inst_str.as_str(), ""));
            if base_p.ends_with(".drv") && !base_p.contains('#') {
                let sp = rt.parse_store_path_arg(base_p)?;
                let req_outs = parse_caret_outputs(caret)?;
                targets.push((sp, req_outs));
            } else {
                let inst = FlakeInstallable::parse(inst_str);
                let req_outs = parse_installable_outputs(&inst)?;
                let selector = build_flake_candidate_selector(
                    &inst,
                    InstallableKind::Build,
                    &rt.config.system,
                );
                let (_resolved, paths) = resolve_and_eval_flake_drv_paths(
                    &rt,
                    &inst.flake_ref,
                    &selector,
                    &opts,
                    true,
                )?;
                for sp in paths {
                    targets.push((sp, req_outs.clone()));
                }
            }
        } else {
            enum SlotKind {
                Direct(StorePath, Option<Vec<OutputName>>),
                Flake(usize, usize, Option<Vec<OutputName>>),
            }
            struct FlakeGroup {
                flake_ref: String,
                selectors: Vec<String>,
            }
            let mut slot_kinds: Vec<SlotKind> = Vec::with_capacity(inst_list.len());
            let mut groups: Vec<FlakeGroup> = Vec::new();
            let mut group_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();

            for inst_str in &inst_list {
                let (base_p, caret) =
                    inst_str.rsplit_once('^').unwrap_or((inst_str.as_str(), ""));
                if base_p.ends_with(".drv") && !base_p.contains('#') {
                    let sp = rt.parse_store_path_arg(base_p)?;
                    let req_outs = parse_caret_outputs(caret)?;
                    slot_kinds.push(SlotKind::Direct(sp, req_outs));
                    continue;
                }
                let inst = FlakeInstallable::parse(inst_str);
                let req_outs = parse_installable_outputs(&inst)?;
                let selector = build_flake_candidate_selector(
                    &inst,
                    InstallableKind::Build,
                    &rt.config.system,
                );
                let g_idx = if let Some(&existing) = group_map.get(&inst.flake_ref) {
                    existing
                } else {
                    let idx = groups.len();
                    group_map.insert(inst.flake_ref.clone(), idx);
                    groups.push(FlakeGroup {
                        flake_ref: inst.flake_ref,
                        selectors: Vec::new(),
                    });
                    idx
                };
                let item_idx = groups[g_idx].selectors.len();
                groups[g_idx].selectors.push(selector);
                slot_kinds.push(SlotKind::Flake(g_idx, item_idx, req_outs));
            }

            let factory = rt.eval_worker_factory(&opts);
            let n_workers = parallel_eval_worker_limit(groups.len());
            let group_results: Vec<Vec<Vec<StorePath>>> = if n_workers >= 2 {
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let slots: Vec<std::sync::Mutex<Option<io::Result<Vec<Vec<StorePath>>>>>> =
                    (0..groups.len()).map(|_| std::sync::Mutex::new(None)).collect();
                std::thread::scope(|s| {
                    for _ in 0..n_workers {
                        let factory = &factory;
                        let groups = &groups;
                        let opts = &opts;
                        let next_idx = &next_idx;
                        let slots = &slots;
                        s.spawn(move || {
                            let store_io = factory.build_store_io();
                            loop {
                                let idx =
                                    next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(g) = groups.get(idx) else {
                                    break;
                                };
                                let r = eval_flake_group_drv_paths(
                                    factory,
                                    &store_io,
                                    &g.flake_ref,
                                    &g.selectors,
                                    opts,
                                    true,
                                    None,
                                );
                                *slots[idx].lock().unwrap() = Some(r);
                            }
                            snix_eval::release_eval_arenas();
                        });
                    }
                });
                slots
                    .into_iter()
                    .map(|m| m.into_inner().unwrap().unwrap())
                    .collect::<io::Result<Vec<_>>>()?
            } else {
                let mut out = Vec::with_capacity(groups.len());
                for g in &groups {
                    out.push(eval_flake_group_drv_paths(
                        &factory,
                        &rt.store_io,
                        &g.flake_ref,
                        &g.selectors,
                        &opts,
                        true,
                        None,
                    )?);
                }
                out
            };

            for slot in slot_kinds {
                match slot {
                    SlotKind::Direct(sp, req_outs) => targets.push((sp, req_outs)),
                    SlotKind::Flake(g_idx, item_idx, req_outs) => {
                        for sp in &group_results[g_idx][item_idx] {
                            targets.push((sp.clone(), req_outs.clone()));
                        }
                    }
                }
            }
        }
    }

    rt.release_eval_memory();

    if dry_run {
        let summary = rt.query_missing_derivations_with_outputs(&targets)?;
        print_missing_paths_summary(&summary);
        return Ok(());
    }

    let mut json_entries = Vec::new();
    let mut link_idx = 0usize;
    let mut combined_exit: u8 = 0;
    let mut failed_count: usize = 0;
    let realized_list = rt.realize_drvs_batch(&targets, rebuild);
    for ((drv_sp, _req_outs), res) in targets.iter().zip(realized_list.into_iter()) {
        let outputs = match res {
            Ok(v) => v,
            Err(e) if opts.keep_going => {
                let _ = report_error(&e);
                combined_exit = combine_build_exit_codes(combined_exit, exit_code_for_error(&e));
                failed_count += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut out_map = serde_json::Map::new();
        for (out_name, out_sp) in &outputs {
            out_map.insert(
                out_name.as_str().to_string(),
                JsonValue::String(out_sp.to_absolute_path()),
            );
            if let Some(ref base) = out_link {
                let link = if out_name.as_str() == "out" {
                    numbered_link(base, link_idx)
                } else {
                    let suffixed = PathBuf::from(format!("{}-{}", base.display(), out_name));
                    numbered_link(&suffixed, link_idx)
                };
                rt.add_perm_root(out_sp, &link)?;
            }
            if print_out_paths && !json_out {
                println!("{}", out_sp.to_absolute_path());
            }
            if out_name.as_str() == "out" {
                link_idx += 1;
            }
        }
        json_entries.push(json!({
            "drvPath": drv_sp.to_absolute_path(),
            "outputs": out_map,
        }));
    }

    if failed_count > 0 {
        return Err(RnixError::combined_build_failure(combined_exit, failed_count));
    }

    if json_out {
        println!("{}", serde_json::to_string_pretty(&json_entries).unwrap());
    }
    Ok(())
}

fn parse_caret_outputs(caret: &str) -> io::Result<Option<Vec<OutputName>>> {
    if caret.is_empty() || caret == "*" {
        return Ok(None);
    }
    let mut out = Vec::new();
    for s in caret.split(',') {
        out.push(
            s.parse::<OutputName>()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?,
        );
    }
    Ok(Some(out))
}

fn parse_installable_outputs(inst: &FlakeInstallable) -> io::Result<Option<Vec<OutputName>>> {
    match &inst.outputs {
        None => Ok(None),
        Some(v) if v.iter().any(|s| s == "*") => Ok(None),
        Some(v) => {
            let mut out = Vec::new();
            for s in v {
                out.push(
                    s.parse::<OutputName>()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?,
                );
            }
            Ok(Some(out))
        }
    }
}

// === `nix derivation show|add` ===

fn cmd_derivation(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("show");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    let mut positionals = Vec::new();
    let mut recursive = false;
    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        match rest[i].as_str() {
            "-r" | "--recursive" => recursive = true,
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;

    match sub {
        "show" => {
            let mut drv_paths = Vec::new();
            let list = if positionals.is_empty() {
                vec![".".to_string()]
            } else {
                positionals
            };
            for item in &list {
                if item.ends_with(".drv") && !item.contains('#') {
                    drv_paths.push(rt.parse_store_path_arg(item)?);
                } else {
                    let inst = FlakeInstallable::parse(item);
                    let sel = build_flake_candidate_selector(
                        &inst,
                        InstallableKind::Build,
                        &rt.config.system,
                    );
                    let (_resolved, res) = resolve_and_eval_flake_expr(
                        &rt,
                        &inst.flake_ref,
                        &sel,
                        &opts,
                        true,
                        true,
                        EvalOutputMode::ExtractDrvPaths,
                    )?;
                    if !res.errors.is_empty() {
                        return Err(format_eval_errors(&res));
                    }
                    let paths: Vec<String> =
                        serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    for p in paths {
                        let sp = StorePath::from_absolute_path(p.as_bytes())
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                        drv_paths.push(sp);
                    }
                }
            }

            let mut to_visit: std::collections::VecDeque<StorePath> = drv_paths.into();
            let mut visited = BTreeSet::new();
            let mut result_obj = serde_json::Map::new();

            while let Some(sp) = to_visit.pop_front() {
                if !visited.insert(sp.clone()) {
                    continue;
                }
                let drv = rt
                    .tokio_rt
                    .block_on(rt.store_io.scheduler.load_derivation(&sp))?;

                let mut outputs_obj = serde_json::Map::new();
                if let Some((mode, algo, is_impure)) = drv.outputs().ca_spec() {
                    let mode_s = match mode {
                        OutputHashMode::Flat => "flat",
                        OutputHashMode::Recursive => "recursive",
                        OutputHashMode::Text => "text",
                        OutputHashMode::Git => "git",
                    };
                    for name in drv.outputs().names() {
                        let mut entry = serde_json::Map::new();
                        entry.insert("method".into(), JsonValue::String(mode_s.into()));
                        entry.insert("hashAlgo".into(), JsonValue::String(algo.to_string()));
                        if is_impure {
                            entry.insert("impure".into(), JsonValue::Bool(true));
                        }
                        outputs_obj.insert(name.as_str().to_string(), JsonValue::Object(entry));
                    }
                } else if drv.outputs().is_deferred() {
                    for name in drv.outputs().names() {
                        outputs_obj
                            .insert(name.as_str().to_string(), JsonValue::Object(Default::default()));
                    }
                } else {
                    let fixed_hash = drv.outputs().as_fixed_output_hash();
                    for (name, out_sp) in drv.outputs().iter() {
                        let mut entry = serde_json::Map::new();
                        entry.insert("path".into(), JsonValue::String(out_sp.to_absolute_path()));
                        if let Some(foh) = fixed_hash {
                            let mode = match foh.mode {
                                OutputHashMode::Flat => "flat",
                                OutputHashMode::Recursive => "recursive",
                                OutputHashMode::Text => "text",
                                OutputHashMode::Git => "git",
                            };
                            entry.insert("method".into(), JsonValue::String(mode.into()));
                            entry.insert(
                                "hashAlgo".into(),
                                JsonValue::String(foh.hash.algo().to_string()),
                            );
                            entry.insert(
                                "hash".into(),
                                JsonValue::String(
                                    data_encoding::HEXLOWER.encode(foh.hash.digest_as_bytes()),
                                ),
                            );
                        }
                        outputs_obj.insert(name.as_str().to_string(), JsonValue::Object(entry));
                    }
                }

                let mut input_drvs_obj = serde_json::Map::new();
                for (in_drv, in_outs) in drv.input_derivations() {
                    let outs_arr: Vec<JsonValue> = in_outs
                        .iter()
                        .map(|o| JsonValue::String(o.as_str().to_string()))
                        .collect();
                    input_drvs_obj.insert(
                        in_drv.to_absolute_path(),
                        json!({ "dynamicOutputs": {}, "outputs": outs_arr }),
                    );
                    if recursive {
                        to_visit.push_back(in_drv.clone());
                    }
                }

                let input_srcs: Vec<JsonValue> = drv
                    .input_sources()
                    .iter()
                    .map(|s| JsonValue::String(s.to_absolute_path()))
                    .collect();

                let mut env_obj = serde_json::Map::new();
                for (k, v) in drv.environment() {
                    env_obj.insert(
                        k.clone(),
                        JsonValue::String(String::from_utf8_lossy(v).into_owned()),
                    );
                }

                let name = sp
                    .name()
                    .as_str()
                    .strip_suffix(".drv")
                    .unwrap_or(sp.name().as_str())
                    .to_string();

                result_obj.insert(
                    sp.to_absolute_path(),
                    json!({
                        "args": drv.arguments(),
                        "builder": drv.command(),
                        "env": env_obj,
                        "inputDrvs": input_drvs_obj,
                        "inputSrcs": input_srcs,
                        "name": name,
                        "outputs": outputs_obj,
                        "system": drv.system(),
                    }),
                );
            }

            println!("{}", serde_json::to_string_pretty(&result_obj).unwrap());
            Ok(())
        }
        "add" => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            let mut parsed: JsonValue = serde_json::from_str(&buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            if let Some(obj) = parsed.as_object_mut()
                && let Some(sa) = obj.remove("structuredAttrs")
            {
                let env_obj = obj
                    .entry("env")
                    .or_insert_with(|| JsonValue::Object(Default::default()));
                if let Some(env_map) = env_obj.as_object_mut()
                    && !env_map.contains_key("__json")
                {
                    env_map.insert("__json".into(), JsonValue::String(sa.to_string()));
                }
            }
            let top_name = parsed
                .get("name")
                .and_then(|v| v.as_str())
                .map(String::from);
            let normalized_json = serde_json::to_string(&parsed).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidInput, format!("invalid drv json: {e}"))
            })?;
            let drv: UnverifiedDerivation = serde_json::from_str(&normalized_json)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid drv json: {e}")))?;
            let drv_name = top_name
                .or_else(|| {
                    drv.environment()
                        .get("name")
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                })
                .unwrap_or_else(|| "derivation".to_string());
            let sp_name = nix_compat::store_path::StorePathName::from_str(&drv_name)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
            let sp = drv
                .calculate_derivation_path(sp_name)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
            let aterm = drv.to_aterm_bytes();
            let mut refs: Vec<StorePath> = drv.input_sources().iter().cloned().collect();
            refs.extend(drv.input_derivations().keys().cloned());
            let outs: BTreeMap<String, StorePath> = drv
                .outputs()
                .iter()
                .map(|(n, p)| (n.as_str().to_string(), p.clone()))
                .collect();
            rt.tokio_rt
                .block_on(rt.local_store.write_derivation(&sp, &aterm, refs, &outs))?;
            println!("{}", sp.to_absolute_path());
            Ok(())
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("nix derivation: unknown subcommand '{other}'"),
        )),
    }
}

// === `nix path-info` ===

struct PathInfoView {
    store_path: StorePath,
    nar_hash_sri: String,
    nar_size: u64,
    registration_time: u64,
    ultimate: bool,
    deriver: Option<String>,
    references: Vec<StorePath>,
    signatures: Vec<String>,
    ca: Option<String>,
}

fn parse_file_cache_dir(store_uri: Option<&str>) -> Option<PathBuf> {
    let raw = store_uri?;
    let path_part = raw.strip_prefix("file://")?;
    let (dir_part, _) = path_part.split_once('?').unwrap_or((path_part, ""));
    Some(PathBuf::from(dir_part))
}

fn read_narinfo_view(cache_dir: &Path, sp: &StorePath) -> io::Result<Option<PathInfoView>> {
    let hash_part = nixbase32::encode(sp.digest());
    let narinfo_path = cache_dir.join(format!("{hash_part}.narinfo"));
    if !narinfo_path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&narinfo_path)?;
    let ni = nix_compat::narinfo::NarInfo::parse(&text).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid narinfo '{}': {e}", narinfo_path.display()),
        )
    })?;
    let store_path = StorePath::from_bytes(ni.store_path.to_string().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let references = ni
        .references
        .iter()
        .map(|r| {
            StorePath::from_bytes(r.to_string().as_bytes())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let deriver = ni.deriver.map(|d| format!("{d}.drv"));
    Ok(Some(PathInfoView {
        store_path,
        nar_hash_sri: NixHash::Sha256(ni.nar_hash).to_sri_string(),
        nar_size: ni.nar_size,
        registration_time: 0,
        ultimate: false,
        deriver,
        references,
        signatures: ni.signatures.iter().map(|s| s.to_string()).collect(),
        ca: ni.ca.as_ref().map(|c| c.to_string()),
    }))
}

fn cmd_path_info(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut json_out = false;
    let mut json_format: u32 = 1;
    let mut show_size = false;
    let mut show_closure_size = false;
    let mut show_sigs = false;
    let mut recursive = false;
    let mut all = false;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        if let Some(val) = args[i].strip_prefix("--json-format=") {
            json_format = val.parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, format!("invalid --json-format '{val}'"))
            })?;
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--json" => json_out = true,
            "--json-format" => {
                i += 1;
                let val = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--json-format requires an argument")
                })?;
                json_format = val.parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid --json-format '{val}'"))
                })?;
            }
            "-s" | "--size" => show_size = true,
            "-S" | "--closure-size" => show_closure_size = true,
            "--sigs" => show_sigs = true,
            "-r" | "--recursive" => recursive = true,
            "--all" => all = true,
            "-h" | "--help" => {
                println!(
                    "Usage: nix path-info [--json] [--json-format 1|2] [-s|--size] [-S|--closure-size] [--sigs] [-r|--recursive] [--all] [PATHS...]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if json_format != 1 && json_format != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported --json-format {json_format} (expected 1 or 2)"),
        ));
    }

    let file_cache_dir = parse_file_cache_dir(opts.store_override.as_deref());
    let (store_dir_str, paths, views, closure_sizes): (
        String,
        Vec<StorePath>,
        BTreeMap<StorePath, PathInfoView>,
        BTreeMap<StorePath, u64>,
    ) = if let Some(ref cache_dir) = file_cache_dir {
        if all {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "nix path-info --all is not supported for file:// binary caches",
            ));
        }
        let store_dir_str = opts
            .build_config()
            .map(|c| c.logical_store_dir)
            .unwrap_or_else(|_| "/nix/store".to_string());
        let mut initial = Vec::with_capacity(positionals.len());
        for p in &positionals {
            let trimmed = p.trim();
            let sp = if trimmed.starts_with('/') {
                StorePath::from_absolute_path(trimmed.as_bytes())
            } else {
                StorePath::from_bytes(trimmed.as_bytes())
            }
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid store path '{trimmed}': {e}")))?;
            initial.push(sp);
        }
        let mut views = BTreeMap::new();
        for sp in &initial {
            if let Some(v) = read_narinfo_view(cache_dir, sp)? {
                views.insert(sp.clone(), v);
            }
        }
        (store_dir_str, initial, views, BTreeMap::new())
    } else {
        let rt = RnixRuntime::new(&opts)?;
        let initial: Vec<StorePath> = if all {
            rt.local_store.db.query_all_valid_paths()?
        } else {
            positionals
                .iter()
                .map(|p| rt.parse_store_path_arg(p))
                .collect::<io::Result<_>>()?
        };

        let paths: Vec<StorePath> = if recursive {
            rt.local_store
                .db
                .query_requisites(&initial)?
                .into_iter()
                .collect()
        } else {
            initial
        };

        let mut views = BTreeMap::new();
        let mut c_sizes = BTreeMap::new();
        for sp in &paths {
            let Some(rec) = rt.local_store.db.query_path_info(sp)? else {
                continue;
            };
            if show_closure_size {
                let reqs = rt.local_store.db.query_requisites(std::slice::from_ref(sp))?;
                let mut csize = 0u64;
                for r in reqs {
                    if let Some(ri) = rt.local_store.db.query_path_info(&r)? {
                        csize += ri.nar_size;
                    }
                }
                c_sizes.insert(sp.clone(), csize);
            }
            views.insert(
                sp.clone(),
                PathInfoView {
                    store_path: rec.store_path.clone(),
                    nar_hash_sri: NixHash::Sha256(rec.nar_sha256).to_sri_string(),
                    nar_size: rec.nar_size,
                    registration_time: rec.registration_time,
                    ultimate: rec.ultimate,
                    deriver: rec.deriver.as_ref().map(|d| d.to_string()),
                    references: rec.references.into_iter().collect(),
                    signatures: rec.signatures.into_iter().map(|s| s.to_string()).collect(),
                    ca: rec.ca.as_ref().map(|c| c.to_string()),
                },
            );
        }
        (rt.config.logical_store_dir.clone(), paths, views, c_sizes)
    };

    if json_out {
        let mut map = serde_json::Map::new();
        for sp in &paths {
            let key = if json_format == 2 {
                sp.to_string()
            } else {
                sp.to_absolute_path()
            };
            let Some(v) = views.get(sp) else {
                map.insert(key, JsonValue::Null);
                continue;
            };
            let mut obj = serde_json::Map::new();
            obj.insert("narHash".into(), JsonValue::String(v.nar_hash_sri.clone()));
            obj.insert("narSize".into(), json!(v.nar_size));
            obj.insert("registrationTime".into(), json!(v.registration_time));
            obj.insert("ultimate".into(), json!(v.ultimate));
            obj.insert(
                "deriver".into(),
                v.deriver
                    .as_ref()
                    .map(|d| {
                        let s = if json_format == 2 {
                            d.clone()
                        } else {
                            format!("{store_dir_str}/{d}")
                        };
                        JsonValue::String(s)
                    })
                    .unwrap_or(JsonValue::Null),
            );
            obj.insert(
                "references".into(),
                JsonValue::Array(
                    v.references
                        .iter()
                        .map(|r| {
                            let s = if json_format == 2 {
                                r.to_string()
                            } else {
                                r.to_absolute_path()
                            };
                            JsonValue::String(s)
                        })
                        .collect(),
                ),
            );
            obj.insert(
                "signatures".into(),
                JsonValue::Array(
                    v.signatures
                        .iter()
                        .map(|s| JsonValue::String(s.clone()))
                        .collect(),
                ),
            );
            obj.insert(
                "ca".into(),
                v.ca
                    .as_ref()
                    .map(|c| JsonValue::String(c.clone()))
                    .unwrap_or(JsonValue::Null),
            );
            if json_format == 2 {
                obj.insert("storeDir".into(), json!(store_dir_str));
                obj.insert("version".into(), json!(2));
            }
            if let Some(csize) = closure_sizes.get(sp) {
                obj.insert("closureSize".into(), json!(csize));
            }
            map.insert(key, JsonValue::Object(obj));
        }
        if json_format == 2 {
            let root = json!({
                "info": map,
                "storeDir": store_dir_str,
                "version": 2,
            });
            println!("{}", serde_json::to_string_pretty(&root).unwrap());
        } else {
            println!("{}", serde_json::to_string_pretty(&map).unwrap());
        }
    } else {
        for sp in &paths {
            let Some(v) = views.get(sp) else {
                eprintln!("warning: path '{}' is not valid", sp.to_absolute_path());
                continue;
            };
            let mut cols = vec![v.store_path.to_absolute_path()];
            if show_size {
                cols.push(format!("{:>10}", v.nar_size));
            }
            if let Some(csize) = closure_sizes.get(sp) {
                cols.push(format!("{:>10}", csize));
            }
            if show_sigs {
                cols.push(v.signatures.join(" "));
            }
            println!("{}", cols.join("\t"));
        }
    }
    Ok(())
}

// === `nix hash` ===

fn cmd_hash(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("--help");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    let mut algo: Option<HashAlgo> = None;
    let mut from_fmt: Option<String> = None;
    let mut mode: Option<FsHashMode> = None;
    let mut fmt = "sri".to_string();
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        match rest[i].as_str() {
            "--type" | "--algo" | "--hash-algo" => {
                i += 1;
                if let Some(t) = rest.get(i) {
                    let parsed = t.parse::<HashAlgo>().map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid algo '{t}': {e}"))
                    })?;
                    algo = Some(parsed);
                }
            }
            "--to" | "--format" => {
                i += 1;
                if let Some(f) = rest.get(i) {
                    fmt = f.clone();
                }
            }
            "--from" => {
                i += 1;
                if let Some(f) = rest.get(i) {
                    from_fmt = Some(f.clone());
                }
            }
            "--mode" => {
                i += 1;
                if let Some(m) = rest.get(i) {
                    mode = Some(match m.as_str() {
                        "flat" => FsHashMode::Flat,
                        "nar" | "recursive" => FsHashMode::Recursive,
                        "git" => FsHashMode::Git,
                        other => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("invalid --mode '{other}' (expected flat|nar|recursive|git)"),
                            ));
                        }
                    });
                }
            }
            "--sri" => fmt = "sri".into(),
            "--base32" | "--nix32" => fmt = "base32".into(),
            "--base16" => fmt = "base16".into(),
            "--base64" => fmt = "base64".into(),
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    match sub {
        "file" | "path" => {
            let effective_mode = mode.unwrap_or(if sub == "file" {
                FsHashMode::Flat
            } else {
                FsHashMode::Recursive
            });
            let effective_algo = algo.unwrap_or(HashAlgo::Sha256);
            if positionals.len() >= 2 {
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
                    .min(positionals.len());
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let abort = std::sync::atomic::AtomicBool::new(false);
                let first_err: std::sync::Mutex<Option<io::Error>> = std::sync::Mutex::new(None);
                let slots: Vec<std::sync::Mutex<Option<NixHash>>> =
                    (0..positionals.len()).map(|_| std::sync::Mutex::new(None)).collect();
                std::thread::scope(|s| {
                    for _ in 0..n_workers {
                        let positionals = &positionals;
                        let next_idx = &next_idx;
                        let abort = &abort;
                        let first_err = &first_err;
                        let slots = &slots;
                        s.spawn(move || {
                            loop {
                                if abort.load(std::sync::atomic::Ordering::Relaxed) {
                                    break;
                                }
                                let idx =
                                    next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(p) = positionals.get(idx) else {
                                    break;
                                };
                                match compute_path_hash_with_mode(
                                    Path::new(p),
                                    effective_mode,
                                    effective_algo,
                                ) {
                                    Ok(h) => {
                                        *slots[idx].lock().unwrap() = Some(h);
                                    }
                                    Err(e) => {
                                        let mut guard = first_err.lock().unwrap();
                                        if guard.is_none() {
                                            *guard = Some(e);
                                        }
                                        abort.store(true, std::sync::atomic::Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                        });
                    }
                });
                if let Some(err) = first_err.into_inner().unwrap() {
                    return Err(err);
                }
                for slot in slots {
                    if let Some(h) = slot.into_inner().unwrap() {
                        println!("{}", format_nix_hash(&h, &fmt, false));
                    }
                }
            } else {
                for p in &positionals {
                    let h = compute_path_hash_with_mode(
                        Path::new(p),
                        effective_mode,
                        effective_algo,
                    )?;
                    println!("{}", format_nix_hash(&h, &fmt, false));
                }
            }
            Ok(())
        }
        "convert" => {
            for h_str in &positionals {
                let h = NixHash::from_str_with_format(h_str, algo, from_fmt.as_deref())
                    .map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid hash '{h_str}': {e}"))
                    })?;
                println!("{}", format_nix_hash(&h, &fmt, false));
            }
            Ok(())
        }
        "to-sri" | "to-base32" | "to-base16" | "to-base64" => {
            let target_fmt = sub.strip_prefix("to-").unwrap();
            for h_str in &positionals {
                let h = NixHash::from_str_with_format(h_str, algo, from_fmt.as_deref())
                    .map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("invalid hash '{h_str}': {e}"))
                    })?;
                println!("{}", format_nix_hash(&h, target_fmt, false));
            }
            Ok(())
        }
        _ => {
            println!("Usage: nix hash <file|path|convert|to-sri|to-base32|to-base16|to-base64> [FLAGS] [ARGS...]");
            Ok(())
        }
    }
}

// === `nix key` ===

fn convert_nix_secret_to_public(secret_text: &str) -> io::Result<String> {
    let trimmed = secret_text.trim();
    let (key_name, b64) = trimmed.split_once(':').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Nix secret key format (expected '<name>:<base64>')",
        )
    })?;
    if key_name.is_empty() || key_name.chars().any(char::is_whitespace) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Nix signing key name",
        ));
    }
    let raw = data_encoding::BASE64.decode(b64.trim().as_bytes()).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid base64 secret key: {e}"),
        )
    })?;
    if raw.len() != 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected 64-byte ed25519 keypair, got {} bytes", raw.len()),
        ));
    }
    let seed: [u8; 32] = raw[..32].try_into().unwrap();
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let pk = signing.verifying_key().to_bytes();
    if pk != raw[32..64] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "corrupted Nix secret key: public key suffix does not match private seed",
        ));
    }
    Ok(format!("{key_name}:{}", data_encoding::BASE64.encode(&pk)))
}

fn generate_nix_secret_key(key_name: &str) -> io::Result<String> {
    if key_name.is_empty()
        || key_name.contains(':')
        || key_name.chars().any(char::is_whitespace)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid Nix signing key name '{key_name}'"),
        ));
    }
    let mut seed = [0u8; 32];
    let mut urandom = std::fs::File::open("/dev/urandom")?;
    urandom.read_exact(&mut seed)?;
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let mut keypair = [0u8; 64];
    keypair[..32].copy_from_slice(&seed);
    keypair[32..].copy_from_slice(signing.verifying_key().as_bytes());
    Ok(format!(
        "{key_name}:{}",
        data_encoding::BASE64.encode(&keypair)
    ))
}

fn cmd_key(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = match args.first().map(|s| s.as_str()) {
        Some("-h" | "--help") => {
            println!("Usage: nix key <convert-secret-to-public|generate-secret> [OPTIONS...]");
            return Ok(());
        }
        Some(s) => s,
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "nix key requires a subcommand ('convert-secret-to-public' or 'generate-secret')",
            ));
        }
    };
    let rest = &args[1..];

    let mut key_name: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        if rest[i] == "-h" || rest[i] == "--help" {
            match sub {
                "convert-secret-to-public" => {
                    println!("Usage: nix key convert-secret-to-public");
                }
                "generate-secret" => {
                    println!("Usage: nix key generate-secret --key-name <NAME>");
                }
                _ => {
                    println!("Usage: nix key <convert-secret-to-public|generate-secret> [OPTIONS...]");
                }
            }
            return Ok(());
        }
        if let Some(val) = rest[i].strip_prefix("--key-name=") {
            key_name = Some(val.to_string());
            i += 1;
            continue;
        }
        if rest[i] == "--key-name" {
            let val = rest.get(i + 1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--key-name requires an argument")
            })?;
            key_name = Some(val.clone());
            i += 2;
            continue;
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unrecognized flag '{}' in 'nix key {sub}'", rest[i]),
        ));
    }

    match sub {
        "convert-secret-to-public" => {
            let mut secret_text = String::new();
            io::stdin().read_to_string(&mut secret_text)?;
            let pub_key = convert_nix_secret_to_public(&secret_text)?;
            print!("{pub_key}");
            io::stdout().flush()?;
            Ok(())
        }
        "generate-secret" => {
            let name = key_name.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "nix key generate-secret requires --key-name <NAME>",
                )
            })?;
            let secret_key = generate_nix_secret_key(&name)?;
            print!("{secret_key}");
            io::stdout().flush()?;
            Ok(())
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown nix key subcommand '{other}'"),
        )),
    }
}

// === `nix store` ===

fn cmd_store(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("--help");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    let mut json_out = false;
    let mut name_override: Option<String> = None;
    let mut hash_algo = HashAlgo::Sha256;
    let mut mode_override: Option<FsHashMode> = None;
    let mut unpack = false;
    let mut executable = false;
    let mut key_file: Option<PathBuf> = None;
    let mut verify_all = false;
    let mut check_contents = true;
    let mut max_freed: u64 = 0;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        match rest[i].as_str() {
            "--json" => json_out = true,
            "--name" | "-n" => {
                i += 1;
                name_override = rest.get(i).cloned();
            }
            "--hash-algo" | "--hash-type" | "--type" => {
                i += 1;
                if let Some(a) = rest.get(i) {
                    hash_algo = a.parse().map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("{e}"))
                    })?;
                }
            }
            "--mode" => {
                i += 1;
                if let Some(m) = rest.get(i) {
                    mode_override = Some(match m.as_str() {
                        "flat" => FsHashMode::Flat,
                        "nar" | "recursive" => FsHashMode::Recursive,
                        "git" => FsHashMode::Git,
                        other => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("invalid --mode '{other}' (expected flat|nar|recursive|git)"),
                            ));
                        }
                    });
                }
            }
            "--unpack" => unpack = true,
            "--executable" => executable = true,
            "-k" | "--key-file" => {
                i += 1;
                key_file = rest.get(i).map(PathBuf::from);
            }
            "--all" => verify_all = true,
            "--no-contents" => check_contents = false,
            "--no-trust" => {}
            "--max" => {
                i += 1;
                if let Some(m) = rest.get(i) {
                    max_freed = parse_size_bytes(m)?;
                }
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if (sub == "ping" || sub == "info")
        && let Some(cache_dir) = parse_file_cache_dir(opts.store_override.as_deref())
    {
        let cache_info = cache_dir.join("nix-cache-info");
        if !cache_info.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("binary cache at '{}' lacks nix-cache-info", cache_dir.display()),
            ));
        }
        let store_url = format!("file://{}", cache_dir.display());
        let store_dir_str = opts
            .build_config()
            .map(|c| c.logical_store_dir)
            .unwrap_or_else(|_| "/nix/store".to_string());
        if json_out {
            println!(
                "{}",
                json!({
                    "url": store_url,
                    "storeDir": store_dir_str,
                    "version": "2.28.0-rnix",
                    "trusted": 1,
                })
            );
        } else {
            println!("Store URL: {store_url}");
            println!("Version: 2.28.0-rnix");
            println!("Trusted: 1");
        }
        return Ok(());
    }

    if sub == "dump-path" {
        let p = positionals.first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "nix store dump-path requires a store path")
        })?;
        let cfg = opts.build_config()?;
        nix_compat::store_path::set_global_store_dir(&cfg.logical_store_dir);
        let direct_real = if let Ok((sp, _subpath)) = StorePath::from_absolute_path_full(p) {
            Some(cfg.store_dir.join(sp.to_string()))
        } else {
            None
        };
        if let Some(real) = direct_real
            && real.symlink_metadata().is_ok()
        {
            let mut stdout = io::stdout().lock();
            snix_store::nar::write_fs_to_nar(&real, &mut stdout)?;
            io::Write::flush(&mut stdout)?;
            return Ok(());
        }
    }

    let rt = RnixRuntime::new(&opts)?;

    match sub {
        "ping" | "info" => {
            let (store_url, version, trusted) = if let Some(ref daemon) = rt.daemon_client {
                let url = if rt.config.store_uri == "auto" {
                    "daemon".to_string()
                } else {
                    rt.config.store_uri.clone()
                };
                let ver = daemon
                    .daemon_version()
                    .unwrap_or("2.28.0-rnix")
                    .to_string();
                (url, ver, daemon.trusted())
            } else {
                (rt.config.store_uri.clone(), "2.28.0-rnix".to_string(), 1)
            };
            if json_out {
                println!(
                    "{}",
                    json!({
                        "url": store_url,
                        "storeDir": rt.config.logical_store_dir,
                        "version": version,
                        "trusted": trusted,
                    })
                );
            } else {
                println!("Store URL: {store_url}");
                println!("Version: {version}");
                println!("Trusted: {trusted}");
            }
            Ok(())
        }
        "add-file" | "add-path" | "add" => {
            let mode = match sub {
                "add-file" => FsHashMode::Flat,
                "add-path" => mode_override.unwrap_or(FsHashMode::Recursive),
                _ => mode_override.unwrap_or(FsHashMode::Recursive),
            };
            for p in &positionals {
                let sp = add_path_to_local_store_with_mode(
                    &rt,
                    Path::new(p),
                    name_override.as_deref(),
                    mode,
                    hash_algo,
                )?;
                println!("{}", sp.to_absolute_path());
            }
            Ok(())
        }
        "dump-path" => {
            let p = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix store dump-path requires a store path")
            })?;
            let sp = rt.parse_store_path_arg(p)?;
            let real = rt.local_store.real_path(&sp);
            rt.tokio_rt.block_on(async {
                use tokio::io::AsyncWriteExt;
                let mut reader = snix_store::nar::stream_disk_path_as_nar(real)?;
                let mut stdout = tokio::io::stdout();
                tokio::io::copy(&mut reader, &mut stdout).await?;
                stdout.flush().await?;
                Ok::<_, io::Error>(())
            })
        }
        "cat" => {
            let p = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix store cat requires a path")
            })?;
            let mut real = PathBuf::from(p);
            if !real.exists()
                && let Ok((sp, sub_p)) = StorePath::from_absolute_path_full(p)
            {
                real = rt.local_store.real_path(&sp);
                if !sub_p.as_os_str().is_empty() {
                    real = real.join(sub_p);
                }
            }
            let mut f = std::fs::File::open(&real)?;
            io::copy(&mut f, &mut io::stdout())?;
            Ok(())
        }
        "ls" => {
            let p = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix store ls requires a path")
            })?;
            let mut real = PathBuf::from(p);
            if !real.exists()
                && let Ok((sp, sub_p)) = StorePath::from_absolute_path_full(p)
            {
                real = rt.local_store.real_path(&sp);
                if !sub_p.as_os_str().is_empty() {
                    real = real.join(sub_p);
                }
            }
            let mut entries: Vec<String> = Vec::new();
            for e in std::fs::read_dir(&real)? {
                entries.push(e?.file_name().to_string_lossy().into_owned());
            }
            entries.sort();
            for e in entries {
                println!("{e}");
            }
            Ok(())
        }
        "gc" => {
            let res = rt.collect_garbage(GcAction::DeleteDead, &[], max_freed)?;
            for p in &res.paths {
                println!("{}", p.to_absolute_path());
            }
            eprintln!(
                "{} store paths deleted, {:.2} MiB freed",
                res.paths.len(),
                res.bytes_freed as f64 / (1024.0 * 1024.0)
            );
            Ok(())
        }
        "delete" => {
            let targets: Vec<StorePath> = positionals
                .iter()
                .map(|p| rt.parse_store_path_arg(p))
                .collect::<io::Result<_>>()?;
            let res = rt.collect_garbage(GcAction::DeleteSpecific, &targets, 0)?;
            for p in &res.paths {
                println!("{}", p.to_absolute_path());
            }
            Ok(())
        }
        "optimise" | "optimize" => {
            if let Some(res) = rt.optimise_store()? {
                eprintln!(
                    "{:.2} MiB freed by hard-linking {} files",
                    res.bytes_saved as f64 / (1024.0 * 1024.0),
                    res.files_deduplicated
                );
            }
            Ok(())
        }
        "verify" => {
            let _ = verify_all;
            rt.verify_store(check_contents)
        }
        "sign" => {
            let kf = key_file.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix store sign requires -k <key-file>")
            })?;
            let key_text = std::fs::read_to_string(&kf)?;
            for p in &positionals {
                let sp = rt.parse_store_path_arg(p)?;
                let rec = rt.local_store.db.query_path_info(&sp)?.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("path '{sp}' is not valid"))
                })?;
                let fp = format!(
                    "1;{};sha256:{};{};{}",
                    rec.store_path.to_absolute_path(),
                    nixbase32::encode(&rec.nar_sha256),
                    rec.nar_size,
                    rec.references
                        .iter()
                        .map(|r| r.to_absolute_path())
                        .collect::<Vec<_>>()
                        .join(",")
                );
                let owned_sig = sign_nix_fingerprint(&key_text, fp.as_bytes())?;
                rt.local_store.db.add_signatures(&sp, &[owned_sig])?;
            }
            Ok(())
        }
        "prefetch-file" => {
            let url_str = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix store prefetch-file requires a URL")
            })?;
            let url = Url::parse(url_str)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
            let name_s = name_override
                .or_else(|| {
                    url.path_segments()
                        .and_then(|mut s| s.next_back())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                })
                .unwrap_or_else(|| "source".to_string());
            let sp_name: StorePathNameBuf = name_s
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
            let (sp, _meta, actual_hash) = rt
                .tokio_rt
                .block_on(async {
                    if unpack {
                        rt.store_io
                            .scheduler
                            .fetcher
                            .ingest_tarball_with_algo(sp_name.as_name(), url, hash_algo)
                            .await
                    } else {
                        rt.store_io
                            .scheduler
                            .fetcher
                            .ingest_url_with_algo(sp_name.as_name(), url, hash_algo, executable)
                            .await
                    }
                })
                .map_err(|e| io::Error::other(e.to_string()))?;
            let hash_sri = actual_hash.to_sri_string();
            if json_out {
                println!(
                    "{}",
                    json!({
                        "hash": hash_sri,
                        "storePath": sp.to_absolute_path(),
                    })
                );
            } else {
                eprintln!(
                    "Downloaded '{}' to '{}'\nHash: {}",
                    url_str,
                    sp.to_absolute_path(),
                    hash_sri
                );
            }
            Ok(())
        }
        _ => {
            println!(
                "Usage: nix store <ping|info|add-file|add-path|dump-path|cat|ls|gc|delete|optimise|verify|sign|prefetch-file> [ARGS...]"
            );
            Ok(())
        }
    }
}

// === `nix flake` ===

fn cmd_flake(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("--help");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    let mut json_out = false;
    let mut no_build = false;
    let mut all_systems = false;
    let mut commit_lock_file = false;
    let mut flake_flag: Option<String> = None;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        match rest[i].as_str() {
            "--json" => json_out = true,
            "--no-build" => no_build = true,
            "--commit-lock-file" => commit_lock_file = true,
            "--all-systems" => all_systems = true,
            "-k" => opts.keep_going = true,
            "--flake" => {
                i += 1;
                flake_flag = rest.get(i).cloned();
            }
            other => {
                if let Some(v) = other.strip_prefix("--flake=") {
                    flake_flag = Some(v.to_string());
                } else {
                    positionals.push(other.to_string());
                }
            }
        }
        i += 1;
    }
    if let Some(f) = flake_flag {
        positionals.insert(0, f);
    }

    match sub {
        "init" | "new" => {
            let target_dir = if sub == "new" {
                let d = PathBuf::from(positionals.first().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "nix flake new requires a directory")
                })?);
                std::fs::create_dir_all(&d)?;
                d
            } else {
                PathBuf::from(".")
            };
            let flake_nix = target_dir.join("flake.nix");
            if flake_nix.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists", flake_nix.display()),
                ));
            }
            std::fs::write(
                &flake_nix,
                r#"{
  description = "A very basic flake";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs?ref=nixos-unstable";
  };

  outputs = { self, nixpkgs }: {
    packages.x86_64-linux.default = derivation {
      name = "hello-rnix";
      system = "x86_64-linux";
      builder = "/bin/sh";
      args = [ "-c" "echo 'Hello from RNIX!' > $out" ];
    };
  };
}
"#,
            )?;
            println!("wrote: {}", flake_nix.display());
            return Ok(());
        }
        _ => {}
    }

    let rt = RnixRuntime::new(&opts)?;

    match sub {
        "metadata" | "info" => {
            let flake_ref = positionals.first().map(|s| s.as_str()).unwrap_or(".");
            let fopts = flake_opts_from_common(&opts, true, false);
            let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;
            let resolved_url = flake_ref_to_string(&resolved.source_info.locked_attrs)
                .unwrap_or_else(|_| flake_ref.to_string());
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "description": resolved.description,
                        "lastModified": resolved.source_info.last_modified,
                        "locked": resolved.source_info.locked_attrs,
                        "locks": resolved.lock_file,
                        "path": resolved.source_info.out_path.to_absolute_path(),
                        "resolvedUrl": resolved_url,
                        "url": flake_ref,
                    }))
                    .unwrap()
                );
            } else {
                println!("Resolved URL:  {resolved_url}");
                if let Some(ref desc) = resolved.description {
                    println!("Description:   {desc}");
                }
                println!("Path:          {}", resolved.source_info.out_path.to_absolute_path());
                if let Some(ref rev) = resolved.source_info.rev {
                    println!("Revision:      {rev}");
                }
                println!("Last modified: {}", resolved.source_info.last_modified_date);
                if let Some(root_node) = resolved.lock_file.nodes.get(&resolved.lock_file.root)
                    && !root_node.inputs.is_empty()
                {
                    println!("Inputs:");
                    for (in_name, _) in &root_node.inputs {
                        if let Ok(target) = resolved
                            .lock_file
                            .resolve_input(&resolved.lock_file.root, in_name)
                            && let Some(node) = resolved.lock_file.nodes.get(&target)
                            && let Some(ref locked) = node.locked
                        {
                            let locked_s = flake_ref_to_string(locked)
                                .unwrap_or_else(|_| target.clone());
                            println!("├───{in_name}: {locked_s}");
                        }
                    }
                }
            }
            Ok(())
        }
        "lock" => {
            let flake_ref = positionals.first().map(|s| s.as_str()).unwrap_or(".");
            let fopts = flake_opts_from_common(&opts, false, false);
            let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;
            persist_and_report_lock_update(&resolved, &opts, commit_lock_file, "updated")?;
            Ok(())
        }
        "update" => {
            // `nix flake update [input1 input2 ...]`
            let (flake_ref, inputs_to_update) = if let Some(first) = positionals.first()
                && (first == "." || first.starts_with("./") || first.starts_with('/') || first.contains(':'))
            {
                (first.as_str(), positionals[1..].to_vec())
            } else {
                (".", positionals.clone())
            };
            let recreate = inputs_to_update.is_empty() && opts.update_inputs.is_empty();
            opts.update_inputs.extend(inputs_to_update);
            let fopts = flake_opts_from_common(&opts, false, recreate);
            let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;
            persist_and_report_lock_update(&resolved, &opts, commit_lock_file, "updated")?;
            Ok(())
        }
        "show" => {
            let flake_ref = positionals.first().map(|s| s.as_str()).unwrap_or(".");
            let show_expr = r#"
let
  outs = flake.outputs;
  inspectDrv = v:
    let t = builtins.tryEval (builtins.isAttrs v && (v.type or null) == "derivation");
    in if t.success && t.value then {
      type = "derivation";
      name = (builtins.tryEval (v.name or "unknown")).value;
    } else {
      type = builtins.typeOf v;
    };
  inspectPerSystem = attrSet:
    builtins.mapAttrs (_sys: pkgs:
      if builtins.isAttrs pkgs then
        builtins.mapAttrs (_name: v: inspectDrv v) pkgs
      else { type = builtins.typeOf pkgs; }
    ) attrSet;
  inspectKey = k: v:
    if builtins.elem k [ "packages" "devShells" "checks" "apps" ] && builtins.isAttrs v then
      inspectPerSystem v
    else if k == "nixosConfigurations" && builtins.isAttrs v then
      builtins.mapAttrs (_host: _: { type = "nixos-configuration"; }) v
    else if builtins.elem k [ "nixosModules" "overlays" "templates" ] && builtins.isAttrs v then
      builtins.mapAttrs (_n: _: { type = k; }) v
    else { type = builtins.typeOf v; };
in builtins.mapAttrs inspectKey outs
"#;
            let (resolved, res) = resolve_and_eval_flake_expr(
                &rt,
                flake_ref,
                show_expr,
                &opts,
                true,
                true,
                EvalOutputMode::Json,
            )?;
            if !res.errors.is_empty() {
                return Err(format_eval_errors(&res));
            }
            let json_str = value_as_string(res.value.as_ref().unwrap())?;
            if json_out {
                println!("{json_str}");
            } else {
                let parsed: JsonValue = serde_json::from_str(&json_str)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let resolved_url = flake_ref_to_string(&resolved.source_info.locked_attrs)
                    .unwrap_or_else(|_| flake_ref.to_string());
                println!("{resolved_url}");
                print_flake_show_tree(&parsed, "");
            }
            Ok(())
        }
        "check" => {
            let flake_ref = positionals.first().map(|s| s.as_str()).unwrap_or(".");
            cmd_flake_check(&rt, &opts, flake_ref, no_build, all_systems)
        }
        _ => {
            println!("Usage: nix flake <metadata|show|lock|update|check|init|new> [FLAGS] [ARGS...]");
            Ok(())
        }
    }
}

fn format_locked_node_summary(lock: &LockFile, node_key: &str) -> Option<String> {
    let locked = lock.nodes.get(node_key)?.locked.as_ref()?;
    let url = flake_ref_to_string(locked).unwrap_or_else(|_| node_key.to_string());
    if let Some(lm) = locked.get("lastModified").and_then(|v| v.as_i64())
        && lm > 0
    {
        let ts = format_nix_timestamp(lm);
        if ts.len() >= 8 {
            return Some(format!(
                "'{url}' ({}-{}-{})",
                &ts[0..4],
                &ts[4..6],
                &ts[6..8]
            ));
        }
    }
    Some(format!("'{url}'"))
}

fn format_lockfile_diff(old: Option<&LockFile>, new: &LockFile) -> Vec<String> {
    let mut lines = Vec::new();
    let mut root_inputs = BTreeSet::new();
    if let Some(old_lock) = old
        && let Some(old_root) = old_lock.nodes.get(&old_lock.root)
    {
        root_inputs.extend(old_root.inputs.keys().cloned());
    }
    if let Some(new_root) = new.nodes.get(&new.root) {
        root_inputs.extend(new_root.inputs.keys().cloned());
    }

    for name in root_inputs {
        let old_target = old.and_then(|l| l.resolve_input(&l.root, &name).ok());
        let new_target = new.resolve_input(&new.root, &name).ok();
        match (old_target.as_deref(), new_target.as_deref()) {
            (None, Some(new_t)) => {
                let new_s = format_locked_node_summary(new, new_t)
                    .unwrap_or_else(|| format!("'{new_t}'"));
                lines.push(format!("• Added input '{name}':\n    {new_s}"));
            }
            (Some(_), None) => {
                lines.push(format!("• Removed input '{name}'"));
            }
            (Some(old_t), Some(new_t)) => {
                let old_lock = old.expect("old_target implies old lockfile exists");
                let old_locked = old_lock.nodes.get(old_t).and_then(|n| n.locked.as_ref());
                let new_locked = new.nodes.get(new_t).and_then(|n| n.locked.as_ref());
                if old_locked != new_locked {
                    let old_s = format_locked_node_summary(old_lock, old_t)
                        .unwrap_or_else(|| format!("'{old_t}'"));
                    let new_s = format_locked_node_summary(new, new_t)
                        .unwrap_or_else(|| format!("'{new_t}'"));
                    lines.push(format!(
                        "• Updated input '{name}':\n    {old_s}\n  → {new_s}"
                    ));
                }

                let mut child_inputs = BTreeSet::new();
                if let Some(old_node) = old_lock.nodes.get(old_t) {
                    child_inputs.extend(old_node.inputs.keys().cloned());
                }
                if let Some(new_node) = new.nodes.get(new_t) {
                    child_inputs.extend(new_node.inputs.keys().cloned());
                }
                for child in child_inputs {
                    let old_child = old_lock.resolve_input(old_t, &child).ok();
                    let new_child = new.resolve_input(new_t, &child).ok();
                    match (old_child.as_deref(), new_child.as_deref()) {
                        (None, Some(nc)) => {
                            let ns = format_locked_node_summary(new, nc)
                                .unwrap_or_else(|| format!("'{nc}'"));
                            lines.push(format!("• Added input '{name}/{child}':\n    {ns}"));
                        }
                        (Some(_), None) => {
                            lines.push(format!("• Removed input '{name}/{child}'"));
                        }
                        (Some(oc), Some(nc)) => {
                            let oc_locked =
                                old_lock.nodes.get(oc).and_then(|n| n.locked.as_ref());
                            let nc_locked = new.nodes.get(nc).and_then(|n| n.locked.as_ref());
                            if oc_locked != nc_locked {
                                let os = format_locked_node_summary(old_lock, oc)
                                    .unwrap_or_else(|| format!("'{oc}'"));
                                let ns = format_locked_node_summary(new, nc)
                                    .unwrap_or_else(|| format!("'{nc}'"));
                                lines.push(format!(
                                    "• Updated input '{name}/{child}':\n    {os}\n  → {ns}"
                                ));
                            }
                        }
                        (None, None) => {}
                    }
                }
            }
            (None, None) => {}
        }
    }

    lines
}

fn persist_and_report_lock_update(
    resolved: &ResolvedFlake,
    opts: &CommonOpts,
    commit_lock_file: bool,
    verb: &str,
) -> io::Result<()> {
    if opts.no_write_lock_file {
        return Ok(());
    }
    let Some(ref dir) = resolved.local_dir else {
        return Ok(());
    };
    let mut lock_path = dir.clone();
    if let Some(ref d) = resolved.source_info.subdir {
        lock_path.push(d.trim_start_matches('/'));
    }
    lock_path.push("flake.lock");

    let old_lock = LockFile::from_file(&lock_path).ok();
    if old_lock.as_ref() == Some(&resolved.lock_file) {
        eprintln!(
            "lock file '{}' is already up to date (no input changes)",
            lock_path.display()
        );
        return Ok(());
    }

    resolved.lock_file.write_to_file(&lock_path)?;
    let diff_lines = format_lockfile_diff(old_lock.as_ref(), &resolved.lock_file);
    if old_lock.is_none() {
        if diff_lines.is_empty() {
            eprintln!("wrote lock file '{}'", lock_path.display());
        } else {
            eprintln!("wrote lock file '{}':", lock_path.display());
        }
    } else if diff_lines.is_empty() {
        eprintln!("{verb} lock file '{}'", lock_path.display());
    } else {
        eprintln!("{verb} lock file '{}':", lock_path.display());
    }
    for line in &diff_lines {
        eprintln!("{line}");
    }

    if commit_lock_file {
        let git_dir = lock_path.parent().unwrap_or(dir);
        let _ = Command::new("git")
            .args(["-c", "safe.directory=*", "add", "flake.lock"])
            .current_dir(git_dir)
            .status();
        let _ = Command::new("git")
            .args([
                "-c",
                "safe.directory=*",
                "commit",
                "-m",
                "flake.lock: Update",
                "flake.lock",
            ])
            .current_dir(git_dir)
            .status();
    }
    Ok(())
}

const DEFAULT_FLAKE_CHECK_RSS_LIMIT_BYTES: u64 = 6 * 1024 * 1024 * 1024;
const FLAKE_CHECK_CONCURRENT_MEM_THRESHOLD_BYTES: u64 = 44 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FlakeCheckTarget {
    AttrItems {
        output_key: String,
        system: Option<String>,
        item_kind: String,
        names: Vec<String>,
        start_index: usize,
    },
    Single {
        output_key: String,
        system: Option<String>,
        item_kind: String,
    },
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FlakeCheckWorkerReq {
    opts: CommonOpts,
    eval_expr: String,
    flake_dir: Option<PathBuf>,
    target: FlakeCheckTarget,
    persist_drvs: bool,
    keep_going: bool,
    live_stderr: bool,
    rss_limit_bytes: u64,
    response_path: PathBuf,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct FlakeCheckItemRecord {
    index: usize,
    ok: bool,
    #[serde(default, alias = "drvPath")]
    drv_path: Option<String>,
    #[serde(default, alias = "drvPaths")]
    drv_paths: Vec<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct FlakeCheckWorkerResp {
    records: Vec<FlakeCheckItemRecord>,
    log_lines: Vec<String>,
    next_index: Option<usize>,
    eval_error: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FlakeCheckCacheEntry {
    log_lines: Vec<String>,
    check_drvs: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DiscoveryEntry {
    PerSystemMap {
        systems: BTreeMap<String, DiscoveryPerSys>,
    },
    PerSystemSingle {
        systems: Vec<String>,
    },
    AttrNames {
        names: Vec<String>,
    },
    Single,
    Error {
        error: String,
    },
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DiscoveryPerSys {
    Names { names: Vec<String> },
    Error { error: String },
}

#[derive(serde::Deserialize)]
struct DiscoveryResult {
    #[serde(default)]
    top_error: Option<String>,
    #[serde(default)]
    top_keys: Vec<String>,
    #[serde(default)]
    entries: BTreeMap<String, DiscoveryEntry>,
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn current_process_rss_bytes() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let Some(resident_pages) = statm
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return 0;
    };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 {
        return 0;
    }
    resident_pages.saturating_mul(page_size as u64)
}

fn mem_available_bytes() -> u64 {
    let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
        return 0;
    };
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            return kb.saturating_mul(1024);
        }
    }
    0
}

fn flake_check_rss_limit_bytes() -> u64 {
    if let Ok(val) = std::env::var("RNIX_FLAKE_CHECK_RSS_LIMIT_MB")
        && let Ok(mb) = val.trim().parse::<u64>()
        && mb > 0
    {
        return mb.saturating_mul(1024 * 1024);
    }
    DEFAULT_FLAKE_CHECK_RSS_LIMIT_BYTES
}

fn compute_flake_check_cache_key(
    eval_expr: &str,
    system: &str,
    all_systems: bool,
    store_dir: &Path,
) -> String {
    use sha2::Digest;
    use std::os::unix::ffi::OsStrExt;
    let mut h = sha2::Sha256::new();
    h.update(b"rnix-flake-check-v1\0");
    h.update(eval_expr.as_bytes());
    h.update(b"\0");
    h.update(system.as_bytes());
    h.update(b"\0");
    h.update(if all_systems { b"1" } else { b"0" });
    h.update(b"\0");
    h.update(store_dir.as_os_str().as_bytes());
    data_encoding::HEXLOWER.encode(&h.finalize())
}

fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp_path = parent.join(format!(
        ".flake-check-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if let Ok(bytes) = serde_json::to_vec(value)
        && std::fs::write(&tmp_path, bytes).is_ok()
        && std::fs::rename(&tmp_path, path).is_err()
    {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

fn sanitized_flake_eval_opts(opts: &CommonOpts) -> CommonOpts {
    let mut clean = opts.clone();
    clean.args_expr.clear();
    clean.args_str.clear();
    clean
}

fn emit_flake_check_line(line: &str, live: bool, log_lines: &mut Vec<String>) {
    if live {
        eprintln!("{line}");
    }
    log_lines.push(line.to_string());
}

fn is_local_git_dirty(dir: &Path) -> bool {
    if !dir.join(".git").exists() {
        return false;
    }
    let Ok(out) = Command::new("git")
        .args([
            "-c",
            "safe.directory=*",
            "-C",
            &dir.to_string_lossy(),
            "status",
            "--porcelain",
        ])
        .output()
    else {
        return false;
    };
    out.status.success() && !out.stdout.is_empty()
}

fn flake_check_item_predicates_nix() -> &'static str {
    r#"
  checkDrv = attrPath: v:
    if !(builtins.isAttrs v) || (v.type or null) != "derivation" then
      { ok = false; error = "flake attribute '${attrPath}' is not a derivation"; }
    else if !(v ? drvPath) then
      { ok = false; error = "derivation '${attrPath}' lacks attribute 'drvPath'"; }
    else
      let
        dp = builtins.unsafeDiscardStringContext v.drvPath;
        emitted = builtins.__rnixCheckEmit "derivation evaluated to ${dp}" {
          ok = true;
          drvPath = dp;
        };
      in
        builtins.seq emitted emitted;

  checkNixosConfig = attrPath: v:
    if !(builtins.isAttrs v) then
      { ok = false; error = "NixOS configuration '${attrPath}' is not an attribute set"; }
    else if !(v ? config) then
      { ok = false; error = "attribute 'config' in selection path 'config.system.build.toplevel' not found"; }
    else if !(builtins.isAttrs v.config) || !(v.config ? system) then
      { ok = false; error = "attribute 'system' in selection path 'config.system.build.toplevel' not found"; }
    else if !(builtins.isAttrs v.config.system) || !(v.config.system ? build) then
      { ok = false; error = "attribute 'build' in selection path 'config.system.build.toplevel' not found"; }
    else if !(builtins.isAttrs v.config.system.build) || !(v.config.system.build ? toplevel) then
      { ok = false; error = "attribute 'toplevel' in selection path 'config.system.build.toplevel' not found"; }
    else
      let top = v.config.system.build.toplevel; in
      if !(builtins.isAttrs top) || (top.type or null) != "derivation" then
        { ok = false; error = "attribute 'config.system.build.toplevel' is not a derivation"; }
      else
        { ok = true; };

  checkOverlay = _attrPath: v:
    if !(builtins.isFunction v) then
      { ok = false; error = "overlay is not a function, but ${builtins.typeOf v} instead"; }
    else
      { ok = true; };

  checkNixosModule = _attrPath: v:
    builtins.seq v { ok = true; };

  checkTemplate = attrPath: v:
    if !(builtins.isAttrs v) then
      { ok = false; error = "template '${attrPath}' is not an attribute set"; }
    else if !(v ? path) || (!(builtins.isPath v.path) && !(builtins.isString v.path)) then
      { ok = false; error = "template '${attrPath}' lacks attribute 'path'"; }
    else if !(v ? description) || !(builtins.isString v.description) then
      { ok = false; error = "template '${attrPath}' lacks attribute 'description'"; }
    else
      { ok = true; };

  checkApp = attrPath: v:
    if !(builtins.isAttrs v) then
      { ok = false; error = "app definition '${attrPath}' is not an attribute set"; }
    else if !(v ? program) || !(builtins.isString v.program) then
      { ok = false; error = "expected a string for 'program' in app '${attrPath}'"; }
    else if (v.type or null) != "app" then
      { ok = false; error = "app '${attrPath}' must have type 'app'"; }
    else if !(v ? meta) then
      let w = builtins.__rnixCheckEmit "warning: app '${attrPath}' lacks attribute 'meta'" { ok = true; };
      in builtins.seq w w
    else
      { ok = true; };

  checkBundler = attrPath: v:
    if !(builtins.isFunction v) then
      { ok = false; error = "bundler '${attrPath}' is not a function, but ${builtins.typeOf v} instead"; }
    else
      { ok = true; };

  checkLegacyPackages = attrPath: v:
    if !(builtins.isAttrs v) then
      { ok = false; error = "flake attribute '${attrPath}' is not an attribute set"; }
    else
      { ok = true; };

  checkWhnf = _attrPath: v:
    builtins.seq v { ok = true; };

  checkAttrsetOrWhnf = attrPath: v:
    if !(builtins.isAttrs v) then
      { ok = false; error = "flake output '${attrPath}' is not an attribute set"; }
    else
      { ok = true; };

  walkHydra = attrPath: v:
    if builtins.isAttrs v && (v.type or null) == "derivation" then
      let
        hdr = builtins.__rnixCheckEmit "checking derivation ${attrPath}..." (checkDrv attrPath v);
        res = builtins.seq hdr hdr;
      in
        {
          ok = res.ok;
          drvPaths = if res.ok then [ res.drvPath ] else [];
          errors = if res.ok then [] else [ res.error ];
        }
    else if builtins.isAttrs v then
      let
        ks = builtins.attrNames v;
        step = acc: k:
          if !(acc.ok) && !keepGoing then acc
          else
            let sub = walkHydra "${attrPath}.${k}" (v.${k}); in
            {
              ok = acc.ok && sub.ok;
              drvPaths = acc.drvPaths ++ sub.drvPaths;
              errors = acc.errors ++ sub.errors;
            };
      in
        builtins.foldl' step { ok = true; drvPaths = []; errors = []; } ks
    else
      {
        ok = false;
        drvPaths = [];
        errors = [ "flake attribute '${attrPath}' is not a derivation or attribute set" ];
      };
"#
}

fn item_header_message(item_kind: &str, attr_path: &str) -> String {
    match item_kind {
        "derivation" => format!("checking derivation {attr_path}..."),
        "nixos_config" => format!("checking NixOS configuration '{attr_path}'..."),
        "overlay" => format!("checking overlay '{attr_path}'..."),
        "nixos_module" => format!("checking NixOS module '{attr_path}'..."),
        "app" => format!("checking app '{attr_path}'..."),
        "template" => format!("checking template '{attr_path}'..."),
        "bundler" => format!("checking bundler '{attr_path}'..."),
        "hydra_job" => format!("checking hydraJob '{attr_path}'..."),
        _ => format!("checking '{attr_path}'..."),
    }
}

fn item_check_fn_name(item_kind: &str) -> &'static str {
    match item_kind {
        "derivation" => "checkDrv",
        "nixos_config" => "checkNixosConfig",
        "overlay" => "checkOverlay",
        "nixos_module" => "checkNixosModule",
        "app" => "checkApp",
        "template" => "checkTemplate",
        "bundler" => "checkBundler",
        "legacy_packages" => "checkLegacyPackages",
        "attrs_only" => "checkAttrsetOrWhnf",
        _ => "checkWhnf",
    }
}

fn build_flake_check_target_expr(
    eval_expr: &str,
    target: &FlakeCheckTarget,
    keep_going: bool,
) -> String {
    let helpers = flake_check_item_predicates_nix();
    let keep_going_nix = if keep_going { "true" } else { "false" };

    match target {
        FlakeCheckTarget::AttrItems {
            output_key,
            system,
            item_kind,
            names,
            start_index,
        } => {
            let out_q = serde_json::to_string(output_key).unwrap();
            let (base_sel, prefix) = match system {
                Some(sys) => {
                    let sys_q = serde_json::to_string(sys).unwrap();
                    (format!("outs.{out_q}.{sys_q}"), format!("{output_key}.{sys}"))
                }
                None => (format!("outs.{out_q}"), output_key.clone()),
            };
            let prefix_q = serde_json::to_string(&prefix).unwrap();
            let names_nix = format!(
                "[ {} ]",
                names
                    .iter()
                    .map(|n| serde_json::to_string(n).unwrap())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let kind_q = serde_json::to_string(item_kind).unwrap();
            let check_fn = item_check_fn_name(item_kind);

            let body_eval_nix = if item_kind == "hydra_job" {
                format!(
                    r#"
              let
                rawH = walkHydra attrPath (baseSet.${{name}});
              in
                builtins.seq rawH.ok {{
                  ok = rawH.ok;
                  drvPaths = rawH.drvPaths;
                  error = if rawH.ok then null else builtins.concatStringsSep "\n" rawH.errors;
                }}"#
                )
            } else {
                format!("{check_fn} attrPath (baseSet.${{name}})")
            };

            let eval_item_nix = if keep_going {
                format!(
                    r#"
              let
                t = builtins.tryEval (
                  if !(builtins.hasAttr name baseSet) then
                    {{ ok = false; error = "flake attribute '${{attrPath}}' is missing"; }}
                  else
                    {body_eval_nix}
                );
              in
                if t.success then t.value
                else {{ ok = false; error = "error while evaluating '${{attrPath}}'"; }}"#
                )
            } else {
                format!(
                    r#"
              if !(builtins.hasAttr name baseSet) then
                {{ ok = false; error = "flake attribute '${{attrPath}}' is missing"; }}
              else
                {body_eval_nix}"#
                )
            };

            let header_expr = match item_kind.as_str() {
                "derivation" => r#""checking derivation " + attrPath + "...""#.to_string(),
                "nixos_config" => r#""checking NixOS configuration '" + attrPath + "'...""#.to_string(),
                "overlay" => r#""checking overlay '" + attrPath + "'...""#.to_string(),
                "nixos_module" => r#""checking NixOS module '" + attrPath + "'...""#.to_string(),
                "app" => r#""checking app '" + attrPath + "'...""#.to_string(),
                "template" => r#""checking template '" + attrPath + "'...""#.to_string(),
                "bundler" => r#""checking bundler '" + attrPath + "'...""#.to_string(),
                "hydra_job" => "null".to_string(),
                _ => r#""checking '" + attrPath + "'...""#.to_string(),
            };

            let emit_stmt = if item_kind == "hydra_job" {
                String::new()
            } else {
                format!("_hdr = builtins.__rnixCheckEmit ({header_expr}) null;")
            };
            let seq_hdr = if item_kind == "hydra_job" {
                "evalOne".to_string()
            } else {
                "builtins.seq _hdr evalOne".to_string()
            };

            format!(
                r#"
let
  flake = (
{eval_expr}
  );
  outs = flake.outputs;
  baseSet = {base_sel};
  prefix = {prefix_q};
  names = {names_nix};
  _kind = {kind_q};
  len = builtins.length names;
  keepGoing = {keep_going_nix};
  {helpers}
  go = i:
    if i >= len then null
    else
      let
        name = builtins.elemAt names i;
        attrPath = "${{prefix}}.${{name}}";
        {emit_stmt}
        evalOne = {eval_item_nix};
        res = {seq_hdr};
        _rec = builtins.__rnixCheckRecord (builtins.toJSON {{
          index = i;
          ok = res.ok;
          drvPath = res.drvPath or null;
          drvPaths = res.drvPaths or [];
          error = res.error or null;
        }});
      in
        builtins.seq _rec (
          if (!(res.ok) && !keepGoing) then i + 1
          else if (i + 1 < len) && (builtins.__rnixCheckShouldStop null) then i + 1
          else go (i + 1)
        );
in go {start_index}
"#
            )
        }
        FlakeCheckTarget::Single {
            output_key,
            system,
            item_kind,
        } => {
            let out_q = serde_json::to_string(output_key).unwrap();
            let (target_sel, attr_path) = match system {
                Some(sys) => {
                    let sys_q = serde_json::to_string(sys).unwrap();
                    (format!("outs.{out_q}.{sys_q}"), format!("{output_key}.{sys}"))
                }
                None => (format!("outs.{out_q}"), output_key.clone()),
            };
            let attr_q = serde_json::to_string(&attr_path).unwrap();
            let check_fn = item_check_fn_name(item_kind);
            let header = item_header_message(item_kind, &attr_path);
            let header_q = serde_json::to_string(&header).unwrap();

            let need_item_header = matches!(
                item_kind.as_str(),
                "derivation" | "overlay" | "nixos_module" | "app" | "template" | "bundler"
            );
            let emit_hdr = if need_item_header {
                format!("_hdr = builtins.__rnixCheckEmit {header_q} null;")
            } else {
                String::new()
            };
            let seq_hdr = if need_item_header {
                "builtins.seq _hdr evalOne".to_string()
            } else {
                "evalOne".to_string()
            };
            let body_eval_nix = if keep_going {
                format!(
                    r#"
          let t = builtins.tryEval ({check_fn} attrPath ({target_sel})); in
          if t.success then t.value
          else {{ ok = false; error = "error while evaluating '${{attrPath}}'"; }}"#
                )
            } else {
                format!("{check_fn} attrPath ({target_sel})")
            };

            format!(
                r#"
let
  flake = (
{eval_expr}
  );
  outs = flake.outputs;
  attrPath = {attr_q};
  keepGoing = {keep_going_nix};
  {helpers}
  {emit_hdr}
  evalOne = {body_eval_nix};
  res = {seq_hdr};
  _rec = builtins.__rnixCheckRecord (builtins.toJSON {{
    index = 0;
    ok = res.ok;
    drvPath = res.drvPath or null;
    drvPaths = res.drvPaths or [];
    error = res.error or null;
  }});
in builtins.seq _rec null
"#
            )
        }
    }
}

fn evaluate_flake_check_target_in_process(
    rt: &RnixRuntime,
    opts: &CommonOpts,
    eval_expr: &str,
    flake_dir: Option<&Path>,
    target: &FlakeCheckTarget,
    persist_drvs: bool,
    keep_going: bool,
    live_stderr: bool,
    rss_limit_bytes: u64,
) -> FlakeCheckWorkerResp {
    let expr = build_flake_check_target_expr(eval_expr, target, keep_going);
    let log_lines: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let records: Rc<RefCell<Vec<FlakeCheckItemRecord>>> = Rc::new(RefCell::new(Vec::new()));
    let start_index = match target {
        FlakeCheckTarget::AttrItems { start_index, .. } => *start_index,
        FlakeCheckTarget::Single { .. } => 0,
    };
    let check_rss = rss_limit_bytes > 0;
    let first_done = Rc::new(Cell::new(false));

    let log_clone = Rc::clone(&log_lines);
    let rec_clone = Rc::clone(&records);
    let done_clone = Rc::clone(&first_done);
    let hooks = Rc::new(FlakeCheckHooks {
        on_log: Box::new(move |line: &str| {
            if live_stderr {
                eprintln!("{line}");
            }
            log_clone.borrow_mut().push(line.to_string());
        }),
        on_record: Box::new(move |json_str: &str| {
            if let Ok(rec) = serde_json::from_str::<FlakeCheckItemRecord>(json_str) {
                rec_clone.borrow_mut().push(rec);
                done_clone.set(true);
            }
        }),
        should_stop: Box::new(move || {
            if !check_rss || !first_done.get() {
                return false;
            }
            current_process_rss_bytes() >= rss_limit_bytes
        }),
    });

    let eval_opts = sanitized_flake_eval_opts(opts);
    let eval_res = rt.evaluate_expression_with_options(
        &expr,
        flake_dir.map(Path::to_path_buf),
        None,
        &eval_opts,
        true,
        EvalOutputMode::Json,
        persist_drvs,
        Some(hooks),
    );

    let mut resp = FlakeCheckWorkerResp {
        records: records.borrow().clone(),
        log_lines: log_lines.borrow().clone(),
        next_index: None,
        eval_error: None,
    };

    match eval_res {
        Ok(res) => {
            if !res.errors.is_empty() {
                resp.eval_error = Some(format_eval_errors(&res).to_string());
            } else if let Some(ref val) = res.value
                && let Ok(s) = value_as_string(val)
                && let Ok(next) = serde_json::from_str::<Option<usize>>(&s)
            {
                resp.next_index = next;
            }
        }
        Err(e) => {
            resp.eval_error = Some(e.to_string());
        }
    }

    if resp.eval_error.is_none()
        && let FlakeCheckTarget::AttrItems { names, .. } = target
    {
        // Defensive fallback if `go` terminated early without setting `next_index`
        if let Some(last) = resp.records.iter().max_by_key(|r| r.index) {
            let expected_done = last.index + 1;
            let stop_on_err = !last.ok && !keep_going;
            if !stop_on_err && expected_done > start_index && expected_done < names.len() && resp.next_index.is_none() {
                resp.next_index = Some(expected_done);
            }
        }
    }

    resp
}

fn cmd_flake_check_worker(args: &[String]) -> io::Result<()> {
    let req_path = args.first().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "__flake-check-worker requires a request JSON path",
        )
    })?;
    let req_bytes = std::fs::read(req_path)?;
    let req: FlakeCheckWorkerReq = serde_json::from_slice(&req_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let rt = RnixRuntime::new(&req.opts)?;
    let resp = evaluate_flake_check_target_in_process(
        &rt,
        &req.opts,
        &req.eval_expr,
        req.flake_dir.as_deref(),
        &req.target,
        req.persist_drvs,
        req.keep_going,
        req.live_stderr,
        req.rss_limit_bytes,
    );

    let out_bytes = serde_json::to_vec(&resp)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    std::fs::write(&req.response_path, out_bytes)?;
    Ok(())
}

fn spawn_flake_check_worker(
    work_dir: &Path,
    seq: usize,
    req: &FlakeCheckWorkerReq,
    inherit_stderr: bool,
) -> io::Result<(ChildGuard, PathBuf)> {
    let req_path = work_dir.join(format!("req-{seq}.json"));
    std::fs::write(&req_path, serde_json::to_vec(req).unwrap())?;
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("__flake-check-worker")
        .arg(&req_path)
        .stdout(Stdio::null());
    if inherit_stderr {
        cmd.stderr(Stdio::inherit());
    } else {
        cmd.stderr(Stdio::piped());
    }
    let child = cmd.spawn()?;
    Ok((ChildGuard(Some(child)), req.response_path.clone()))
}

fn collect_worker_response(
    mut guard: ChildGuard,
    resp_path: &Path,
    live_stderr: bool,
) -> io::Result<FlakeCheckWorkerResp> {
    let Some(child) = guard.0.take() else {
        return Err(io::Error::other("flake check worker handle already consumed"));
    };
    let out = child.wait_with_output()?;
    if resp_path.is_file() {
        let bytes = std::fs::read(resp_path)?;
        let resp: FlakeCheckWorkerResp = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if !live_stderr {
            for line in &resp.log_lines {
                eprintln!("{line}");
            }
        }
        return Ok(resp);
    }
    let stderr_tail = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = if stderr_tail.is_empty() {
        format!("flake check worker exited unexpectedly ({})", out.status)
    } else {
        stderr_tail
    };
    Err(io::Error::other(msg))
}

fn discover_flake_outputs(
    rt: &RnixRuntime,
    opts: &CommonOpts,
    eval_expr: &str,
    flake_dir: Option<&Path>,
    system: &str,
    all_systems: bool,
    keep_going: bool,
) -> io::Result<DiscoveryResult> {
    let sys_q = serde_json::to_string(system).unwrap();
    let all_sys_nix = if all_systems { "true" } else { "false" };

    let inspect_top_body = r#"
      let v = outs.${k}; in
      if k == "packages" || k == "checks" || k == "devShells" || k == "apps" || k == "bundlers" then
        if !(builtins.isAttrs v) then
          { kind = "error"; error = "flake output '${k}' is not an attribute set"; }
        else {
          kind = "per_system_map";
          systems = builtins.listToAttrs (map (s: {
            name = s;
            value =
              let sv = v.${s}; in
              if !(builtins.isAttrs sv) then
                { kind = "error"; error = "flake output '${k}.${s}' is not an attribute set"; }
              else
                { kind = "names"; names = builtins.attrNames sv; };
          }) (filterSys v));
        }
      else if k == "formatter" || k == "defaultPackage" || k == "devShell" || k == "defaultApp" || k == "defaultBundler" || k == "legacyPackages" then
        if !(builtins.isAttrs v) then
          { kind = "error"; error = "flake output '${k}' is not an attribute set"; }
        else
          { kind = "per_system_single"; systems = filterSys v; }
      else if k == "nixosConfigurations" || k == "overlays" || k == "nixosModules" || k == "templates" || k == "hydraJobs" then
        if !(builtins.isAttrs v) then
          { kind = "error"; error = "flake output '${k}' is not an attribute set"; }
        else
          { kind = "attr_names"; names = builtins.attrNames v; }
      else
        { kind = "single"; }
"#;

    let wrapped_inspect = if keep_going {
        format!(
            r#"
      let t = builtins.tryEval (
        {inspect_top_body}
      ); in
      if t.success then t.value
      else {{ kind = "error"; error = "error while inspecting flake output '${{k}}'"; }}
"#
        )
    } else {
        inspect_top_body.to_string()
    };

    let discovery_expr = format!(
        r#"
let
  flake = (
{eval_expr}
  );
  outs = flake.outputs;
  sys = {sys_q};
  allSys = {all_sys_nix};
  filterSys = set:
    let keys = builtins.attrNames set; in
    if allSys then keys
    else if builtins.elem sys keys then [ sys ]
    else [];
  inspectTop = k:
    {wrapped_inspect};
in
  if !(builtins.isAttrs outs) then
    {{ top_error = "flake outputs is not an attribute set"; top_keys = []; entries = {{}}; }}
  else
    let topKeys = builtins.attrNames outs; in
    {{
      top_error = null;
      top_keys = topKeys;
      entries = builtins.listToAttrs (map (k: {{ name = k; value = inspectTop k; }}) topKeys);
    }}
"#
    );

    let eval_opts = sanitized_flake_eval_opts(opts);
    let res = rt.evaluate_expression_with_options(
        &discovery_expr,
        flake_dir.map(Path::to_path_buf),
        None,
        &eval_opts,
        true,
        EvalOutputMode::Json,
        false,
        None,
    )?;
    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let json_str = value_as_string(
        res.value
            .as_ref()
            .ok_or_else(|| io::Error::other("flake check discovery produced no value"))?,
    )?;
    serde_json::from_str::<DiscoveryResult>(&json_str)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn deprecation_warning_for_output(k: &str) -> Option<&'static str> {
    match k {
        "defaultPackage" => Some("warning: flake output attribute 'defaultPackage' is deprecated; use 'packages.<system>.default' instead"),
        "devShell" => Some("warning: flake output attribute 'devShell' is deprecated; use 'devShells.<system>.default' instead"),
        "defaultApp" => Some("warning: flake output attribute 'defaultApp' is deprecated; use 'apps.<system>.default' instead"),
        "overlay" => Some("warning: flake output attribute 'overlay' is deprecated; use 'overlays.default' instead"),
        "nixosModule" => Some("warning: flake output attribute 'nixosModule' is deprecated; use 'nixosModules.default' instead"),
        "defaultTemplate" => Some("warning: flake output attribute 'defaultTemplate' is deprecated; use 'templates.default' instead"),
        "defaultBundler" => Some("warning: flake output attribute 'defaultBundler' is deprecated; use 'bundlers.<system>.default' instead"),
        _ => None,
    }
}

fn is_known_flake_output(k: &str) -> bool {
    matches!(
        k,
        "lib"
            | "nixosConfigurations"
            | "darwinConfigurations"
            | "homeConfigurations"
            | "overlays"
            | "overlay"
            | "nixosModules"
            | "nixosModule"
            | "packages"
            | "defaultPackage"
            | "legacyPackages"
            | "checks"
            | "devShells"
            | "devShell"
            | "formatter"
            | "apps"
            | "defaultApp"
            | "templates"
            | "defaultTemplate"
            | "bundlers"
            | "defaultBundler"
            | "hydraJobs"
            | "schemas"
    )
}

fn ordered_flake_output_keys(top_keys: &[String]) -> Vec<String> {
    const CANONICAL_ORDER: &[&str] = &[
        "lib",
        "nixosConfigurations",
        "darwinConfigurations",
        "homeConfigurations",
        "overlays",
        "overlay",
        "nixosModules",
        "nixosModule",
        "packages",
        "defaultPackage",
        "legacyPackages",
        "checks",
        "devShells",
        "devShell",
        "formatter",
        "apps",
        "defaultApp",
        "templates",
        "defaultTemplate",
        "bundlers",
        "defaultBundler",
        "hydraJobs",
        "schemas",
    ];
    let present: BTreeSet<&str> = top_keys.iter().map(String::as_str).collect();
    let mut ordered = Vec::with_capacity(top_keys.len());
    for &k in CANONICAL_ORDER {
        if present.contains(k) {
            ordered.push(k.to_string());
        }
    }
    for k in top_keys {
        if !is_known_flake_output(k) {
            ordered.push(k.clone());
        }
    }
    ordered
}

fn target_is_heavy(target: &FlakeCheckTarget) -> bool {
    match target {
        FlakeCheckTarget::AttrItems {
            output_key,
            item_kind,
            ..
        } => {
            matches!(
                item_kind.as_str(),
                "derivation" | "nixos_config" | "hydra_job"
            ) || matches!(
                output_key.as_str(),
                "packages" | "checks" | "devShells" | "nixosConfigurations" | "hydraJobs"
            )
        }
        FlakeCheckTarget::Single {
            output_key,
            item_kind,
            ..
        } => {
            item_kind == "derivation"
                || matches!(
                    output_key.as_str(),
                    "formatter" | "defaultPackage" | "devShell"
                )
        }
    }
}

fn build_targets_for_output(key: &str, entry: &DiscoveryEntry) -> Result<Vec<FlakeCheckTarget>, String> {
    match entry {
        DiscoveryEntry::Error { error } => Err(error.clone()),
        DiscoveryEntry::PerSystemMap { systems } => {
            let item_kind = match key {
                "packages" | "checks" | "devShells" => "derivation",
                "apps" => "app",
                "bundlers" => "bundler",
                _ => "whnf",
            };
            let mut out = Vec::new();
            for (sys, ps) in systems {
                match ps {
                    DiscoveryPerSys::Error { error } => return Err(error.clone()),
                    DiscoveryPerSys::Names { names } => {
                        if !names.is_empty() {
                            out.push(FlakeCheckTarget::AttrItems {
                                output_key: key.to_string(),
                                system: Some(sys.clone()),
                                item_kind: item_kind.to_string(),
                                names: names.clone(),
                                start_index: 0,
                            });
                        }
                    }
                }
            }
            Ok(out)
        }
        DiscoveryEntry::PerSystemSingle { systems } => {
            let item_kind = match key {
                "formatter" | "defaultPackage" | "devShell" => "derivation",
                "defaultApp" => "app",
                "defaultBundler" => "bundler",
                "legacyPackages" => "legacy_packages",
                _ => "whnf",
            };
            Ok(systems
                .iter()
                .map(|sys| FlakeCheckTarget::Single {
                    output_key: key.to_string(),
                    system: Some(sys.clone()),
                    item_kind: item_kind.to_string(),
                })
                .collect())
        }
        DiscoveryEntry::AttrNames { names } => {
            if names.is_empty() {
                return Ok(Vec::new());
            }
            let item_kind = match key {
                "nixosConfigurations" => "nixos_config",
                "overlays" => "overlay",
                "nixosModules" => "nixos_module",
                "templates" => "template",
                "hydraJobs" => "hydra_job",
                _ => "whnf",
            };
            Ok(vec![FlakeCheckTarget::AttrItems {
                output_key: key.to_string(),
                system: None,
                item_kind: item_kind.to_string(),
                names: names.clone(),
                start_index: 0,
            }])
        }
        DiscoveryEntry::Single => {
            let item_kind = match key {
                "overlay" => "overlay",
                "nixosModule" => "nixos_module",
                "defaultTemplate" => "template",
                "darwinConfigurations" | "homeConfigurations" | "schemas" => "attrs_only",
                _ => "whnf",
            };
            Ok(vec![FlakeCheckTarget::Single {
                output_key: key.to_string(),
                system: None,
                item_kind: item_kind.to_string(),
            }])
        }
    }
}

fn cmd_flake_check(
    rt: &RnixRuntime,
    opts: &CommonOpts,
    flake_ref: &str,
    no_build: bool,
    all_systems: bool,
) -> io::Result<()> {
    let fopts = flake_opts_from_common(opts, true, false);
    let resolved = resolve_flake_graph(Rc::clone(&rt.store_io), flake_ref, &fopts)?;

    if !opts.no_warn_dirty
        && let Some(ref dir) = resolved.local_dir
        && is_local_git_dirty(dir)
    {
        eprintln!("warning: Git tree '{}' is dirty", dir.display());
    }

    let cache_enabled = !opts.impure
        && !opts.no_eval_cache
        && !opts.refresh
        && !opts.recreate_lock_file
        && opts.args_expr.is_empty()
        && opts.args_str.is_empty();
    let cache_file = if cache_enabled {
        default_eval_cache_dir().map(|d| {
            let key = compute_flake_check_cache_key(
                &resolved.eval_expr,
                &rt.config.system,
                all_systems,
                rt.local_store.store_dir(),
            );
            d.join(format!("{key}.json"))
        })
    } else {
        None
    };

    if let Some(ref cf) = cache_file
        && let Ok(bytes) = std::fs::read(cf)
        && let Ok(entry) = serde_json::from_slice::<FlakeCheckCacheEntry>(&bytes)
        && let Ok(check_sps) = entry
            .check_drvs
            .iter()
            .map(|p| StorePath::from_absolute_path(p.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
    {
        let cache_usable =
            check_sps.is_empty() || no_build || all_drv_paths_valid(rt, &check_sps);
        if cache_usable {
            for line in &entry.log_lines {
                eprintln!("{line}");
            }
            if !no_build {
                realize_flake_check_drvs(rt, &check_sps, opts.keep_going)?;
            }
            eprintln!("all checks passed!");
            return Ok(());
        }
    }

    let mut all_log_lines: Vec<String> = Vec::new();
    emit_flake_check_line("evaluating flake...", true, &mut all_log_lines);

    let flake_dir = resolved.flake_nix_path.parent().map(Path::to_path_buf);
    let discovery = discover_flake_outputs(
        rt,
        opts,
        &resolved.eval_expr,
        flake_dir.as_deref(),
        &rt.config.system,
        all_systems,
        opts.keep_going,
    )?;
    if let Some(err) = discovery.top_error {
        return Err(io::Error::other(err));
    }
    rt.release_eval_memory();

    let ordered_keys = ordered_flake_output_keys(&discovery.top_keys);

    struct OutputPlan {
        key: String,
        targets: Result<Vec<FlakeCheckTarget>, String>,
    }
    let mut plans = Vec::with_capacity(ordered_keys.len());
    let mut has_nixos_configs = false;
    let mut total_heavy_items = 0usize;
    let mut packages_has_heavy = false;
    let mut first_checks_target: Option<FlakeCheckTarget> = None;

    for key in ordered_keys {
        if key == "nixosConfigurations" {
            has_nixos_configs = true;
        }
        let targets = if !is_known_flake_output(&key) {
            Ok(Vec::new())
        } else if let Some(entry) = discovery.entries.get(&key) {
            build_targets_for_output(&key, entry)
        } else {
            Ok(Vec::new())
        };
        if let Ok(ref tlist) = targets {
            for t in tlist {
                if target_is_heavy(t) {
                    let count = match t {
                        FlakeCheckTarget::AttrItems { names, .. } => names.len(),
                        FlakeCheckTarget::Single { .. } => 1,
                    };
                    total_heavy_items += count;
                    if key == "packages" {
                        packages_has_heavy = true;
                    }
                    if key == "checks" && first_checks_target.is_none() {
                        first_checks_target = Some(t.clone());
                    }
                }
            }
        }
        plans.push(OutputPlan { key, targets });
    }

    let force_isolated =
        std::env::var("RNIX_FLAKE_CHECK_FORCE_ISOLATED").as_deref() == Ok("1");
    let use_isolated = force_isolated || has_nixos_configs || total_heavy_items > 8;
    let rss_limit_bytes = flake_check_rss_limit_bytes();

    let worker_tmp = if use_isolated {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let mut worker_seq = 0usize;

    let allow_parallel = use_isolated
        && std::env::var("RNIX_FLAKE_CHECK_SEQUENTIAL").as_deref() != Ok("1")
        && rt.config.max_jobs > 1
        && mem_available_bytes() >= FLAKE_CHECK_CONCURRENT_MEM_THRESHOLD_BYTES
        && packages_has_heavy
        && first_checks_target.is_some();
    let mut bg_checks: Option<(FlakeCheckTarget, ChildGuard, PathBuf)> = None;

    let mut check_drv_strings: Vec<String> = Vec::new();
    let mut collected_errors: Vec<String> = Vec::new();

    for plan in plans {
        let key = plan.key;
        emit_flake_check_line(
            &format!("checking flake output '{key}'..."),
            true,
            &mut all_log_lines,
        );

        if !is_known_flake_output(&key) {
            emit_flake_check_line(
                &format!("warning: unknown flake output '{key}'"),
                true,
                &mut all_log_lines,
            );
            continue;
        }
        if let Some(warn_msg) = deprecation_warning_for_output(&key) {
            emit_flake_check_line(warn_msg, true, &mut all_log_lines);
        }

        let targets = match plan.targets {
            Ok(ts) => ts,
            Err(err_msg) => {
                if opts.keep_going {
                    let _ = report_error(&io::Error::other(err_msg.clone()));
                    collected_errors.push(err_msg);
                    continue;
                }
                return Err(io::Error::other(err_msg));
            }
        };

        // Overlap the first `checks` heavy slice in a single background worker when `packages`
        // runs and plenty of RAM (>44 GiB) is available.
        if key == "packages" && allow_parallel && bg_checks.is_none()
            && let Some(ref bg_target) = first_checks_target
            && let Some(ref wd) = worker_tmp
        {
            worker_seq += 1;
            let resp_path = wd.path().join(format!("resp-{worker_seq}.json"));
            let bg_req = FlakeCheckWorkerReq {
                opts: sanitized_flake_eval_opts(opts),
                eval_expr: resolved.eval_expr.clone(),
                flake_dir: flake_dir.clone(),
                target: bg_target.clone(),
                persist_drvs: !no_build,
                keep_going: opts.keep_going,
                live_stderr: false,
                rss_limit_bytes,
                response_path: resp_path,
            };
            if let Ok((guard, rp)) = spawn_flake_check_worker(wd.path(), worker_seq, &bg_req, false) {
                bg_checks = Some((bg_target.clone(), guard, rp));
            }
        }

        let persist_drvs = !no_build && key == "checks";

        for (t_idx, target) in targets.into_iter().enumerate() {
            let run_isolated = use_isolated && target_is_heavy(&target);
            let mut cur_target = target;
            let mut consumed_bg = false;

            loop {
                let resp = if key == "checks"
                    && t_idx == 0
                    && !consumed_bg
                    && let Some((_, guard, rp)) = bg_checks.take()
                {
                    consumed_bg = true;
                    collect_worker_response(guard, &rp, false)?
                } else if run_isolated {
                    let wd = worker_tmp.as_ref().unwrap();
                    worker_seq += 1;
                    let resp_path = wd.path().join(format!("resp-{worker_seq}.json"));
                    let req = FlakeCheckWorkerReq {
                        opts: sanitized_flake_eval_opts(opts),
                        eval_expr: resolved.eval_expr.clone(),
                        flake_dir: flake_dir.clone(),
                        target: cur_target.clone(),
                        persist_drvs,
                        keep_going: opts.keep_going,
                        live_stderr: true,
                        rss_limit_bytes,
                        response_path: resp_path,
                    };
                    let (guard, rp) = spawn_flake_check_worker(wd.path(), worker_seq, &req, true)?;
                    collect_worker_response(guard, &rp, true)?
                } else {
                    let r = evaluate_flake_check_target_in_process(
                        rt,
                        opts,
                        &resolved.eval_expr,
                        flake_dir.as_deref(),
                        &cur_target,
                        persist_drvs,
                        opts.keep_going,
                        true,
                        0,
                    );
                    rt.release_eval_memory();
                    r
                };

                all_log_lines.extend(resp.log_lines.iter().cloned());

                for rec in &resp.records {
                    if rec.ok {
                        if key == "checks" {
                            if let Some(ref dp) = rec.drv_path {
                                check_drv_strings.push(dp.clone());
                            }
                            check_drv_strings.extend(rec.drv_paths.iter().cloned());
                        }
                    } else if let Some(ref err_msg) = rec.error {
                        if opts.keep_going {
                            let _ = report_error(&io::Error::other(err_msg.clone()));
                            collected_errors.push(err_msg.clone());
                        } else {
                            return Err(io::Error::other(err_msg.clone()));
                        }
                    }
                }

                if let Some(eval_err) = resp.eval_error {
                    if opts.keep_going {
                        let _ = report_error(&io::Error::other(eval_err.clone()));
                        collected_errors.push(eval_err);
                        if let FlakeCheckTarget::AttrItems {
                            ref names,
                            start_index,
                            ..
                        } = cur_target
                        {
                            let next = start_index + resp.records.len() + 1;
                            if next < names.len() {
                                if let FlakeCheckTarget::AttrItems {
                                    start_index: ref mut si,
                                    ..
                                } = cur_target
                                {
                                    *si = next;
                                }
                                continue;
                            }
                        }
                        break;
                    }
                    return Err(io::Error::other(eval_err));
                }

                if let Some(next_idx) = resp.next_index {
                    if let FlakeCheckTarget::AttrItems {
                        ref names,
                        start_index,
                        ..
                    } = cur_target
                    {
                        let stopped_early = resp
                            .records
                            .last()
                            .is_some_and(|r| !r.ok && !opts.keep_going);
                        if !stopped_early && next_idx > start_index && next_idx < names.len() {
                            if let FlakeCheckTarget::AttrItems {
                                start_index: ref mut si,
                                ..
                            } = cur_target
                            {
                                *si = next_idx;
                            }
                            continue;
                        }
                    }
                }

                break;
            }
        }
    }
    drop(bg_checks);
    drop(worker_tmp);

    if !no_build {
        let check_sps: Vec<StorePath> = check_drv_strings
            .iter()
            .map(|p| {
                StorePath::from_absolute_path(p.as_bytes())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            })
            .collect::<io::Result<Vec<_>>>()?;
        if let Err(e) = realize_flake_check_drvs(rt, &check_sps, opts.keep_going) {
            if opts.keep_going {
                let _ = report_error(&e);
                collected_errors.push(e.to_string());
                if !is_build_err_only(&collected_errors) {
                    return Err(io::Error::other(
                        "some errors were encountered during the evaluation",
                    ));
                }
                return Err(e);
            } else {
                return Err(e);
            }
        }
    }

    if !collected_errors.is_empty() {
        return Err(io::Error::other(
            "some errors were encountered during the evaluation",
        ));
    }

    if let Some(ref cf) = cache_file {
        let entry = FlakeCheckCacheEntry {
            log_lines: all_log_lines,
            check_drvs: check_drv_strings,
        };
        write_json_atomic(cf, &entry);
    }

    eprintln!("all checks passed!");
    Ok(())
}

fn realize_flake_check_drvs(
    rt: &RnixRuntime,
    check_sps: &[StorePath],
    keep_going: bool,
) -> io::Result<()> {
    for sp in check_sps {
        eprintln!("checking derivation '{}'...", sp.to_absolute_path());
    }
    let targets: Vec<(StorePath, Option<Vec<OutputName>>)> =
        check_sps.iter().map(|sp| (sp.clone(), None)).collect();
    let results = rt.realize_drvs_batch(&targets, false);
    let mut combined_exit: u8 = 0;
    let mut failed_count: usize = 0;
    let mut first_err: Option<io::Error> = None;
    for res in results {
        if let Err(e) = res {
            if keep_going {
                let _ = report_error(&e);
                combined_exit = combine_build_exit_codes(combined_exit, exit_code_for_error(&e));
                failed_count += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
            } else {
                return Err(e);
            }
        }
    }
    if failed_count > 1 {
        return Err(RnixError::combined_build_failure(combined_exit, failed_count));
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(())
}

fn is_build_err_only(errs: &[String]) -> bool {
    errs.len() == 1
        || errs.iter().all(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("builder for ")
                || l.contains("build of '")
                || l.contains("builds failed")
                || l.contains("build failed")
                || l.contains("hash mismatch")
                || l.contains("timed out")
                || l.contains("may not be deterministic")
        })
}

fn print_flake_show_tree(v: &JsonValue, prefix: &str) {
    if let Some(obj) = v.as_object() {
        let len = obj.len();
        for (idx, (k, val)) in obj.iter().enumerate() {
            let last = idx + 1 == len;
            let branch = if last { "└───" } else { "├───" };
            let next_prefix = format!("{prefix}{}", if last { "    " } else { "│   " });
            if let Some(inner) = val.as_object() {
                if let Some(t) = inner.get("type").and_then(|x| x.as_str()) {
                    if t == "derivation" {
                        let name = inner.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        println!("{prefix}{branch}{k}: package '{name}'");
                    } else {
                        println!("{prefix}{branch}{k}: {t}");
                    }
                } else {
                    println!("{prefix}{branch}{k}");
                    print_flake_show_tree(val, &next_prefix);
                }
            } else {
                println!("{prefix}{branch}{k}: {val}");
            }
        }
    }
}

// === `nix copy` ===

fn cmd_copy(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut from_uri: Option<String> = None;
    let mut to_uri: Option<String> = None;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--from" => {
                i += 1;
                from_uri = args.get(i).cloned();
            }
            "--to" => {
                i += 1;
                to_uri = args.get(i).cloned();
            }
            "--no-check-sigs" => {
                opts.options.push(("require-sigs".into(), "false".into()));
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if let Some(ref from) = from_uri {
        // Pull from binary cache / store into current store
        opts.options.push(("extra-substituters".into(), from.clone()));
        let rt = RnixRuntime::new(&opts)?;
        for p in &positionals {
            let sp = rt.parse_store_path_arg(p)?;
            rt.realize_store_path(&sp)?;
        }
        return Ok(());
    }

    let to = to_uri.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "nix copy requires --to <store> or --from <store>")
    })?;

    let rt = RnixRuntime::new(&opts)?;
    if let Some(path_part) = to.strip_prefix("file://") {
        let (dir_part, query_part) = path_part.split_once('?').unwrap_or((path_part, ""));
        let mut compression = "none".to_string();
        let mut priority: u32 = 40;
        let mut secret_key: Option<PathBuf> = None;
        for (k, v) in url::form_urlencoded::parse(query_part.as_bytes()) {
            match k.as_ref() {
                "compression" => compression = v.into_owned(),
                "priority" => {
                    priority = v.parse().map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("invalid cache priority '{v}'"),
                        )
                    })?;
                }
                "secret-key" => secret_key = Some(PathBuf::from(v.as_ref())),
                "parallel-compression" => {}
                _ => {}
            }
        }
        export_closure_to_binary_cache_with_options(
            &rt,
            Path::new(dir_part),
            &positionals,
            &compression,
            priority,
            secret_key.as_deref(),
        )?;
        Ok(())
    } else if to.starts_with("local?") || to.starts_with('/') {
        let mut dest_cfg = rt.config.clone();
        crate::runtime::apply_store_uri_to_config(&to, &mut dest_cfg);
        let roots: Vec<StorePath> = positionals
            .iter()
            .map(|p| rt.parse_store_path_arg(p))
            .collect::<io::Result<_>>()?;
        rnix_local_store::copy_closure_between_stores(
            rt.local_store.store_dir(),
            rt.local_store.state_dir(),
            &dest_cfg.store_dir,
            &dest_cfg.state_dir,
            &roots,
        )?;
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("nix copy --to '{to}' currently supports file:// binary caches and local?root=<dir> stores"),
        ))
    }
}

// === `nix develop` / `nix shell` / `nix run` ===

fn cmd_develop(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut cmd_exec: Option<Vec<String>> = None;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-c" | "--command" => {
                cmd_exec = Some(args[i + 1..].to_vec());
                break;
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let inst_str = positionals.first().map(|s| s.as_str()).unwrap_or(".");
    let inst = FlakeInstallable::parse(inst_str);
    let sel = build_flake_candidate_selector(&inst, InstallableKind::DevShell, &rt.config.system);
    let (_resolved, res) = resolve_and_eval_flake_expr(
        &rt,
        &inst.flake_ref,
        &sel,
        &opts,
        true,
        true,
        EvalOutputMode::ExtractDrvPaths,
    )?;
    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let paths: Vec<String> = serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let drv_sp = StorePath::from_absolute_path(
        paths
            .first()
            .ok_or_else(|| io::Error::other("devShell produced no derivation"))?
            .as_bytes(),
    )
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let drv = rt
        .tokio_rt
        .block_on(rt.store_io.scheduler.load_derivation(&drv_sp))?;

    // Build all input derivations of the devShell
    let mut bin_paths = Vec::new();
    for in_drv in drv.input_derivations().keys() {
        let outs = rt.realize_drv(in_drv, None, false)?;
        for (_, sp) in outs {
            let b = rt.local_store.real_path(&sp).join("bin");
            if b.exists() {
                bin_paths.push(b.to_string_lossy().into_owned());
            }
        }
    }

    let mut path_env = bin_paths.join(":");
    if let Ok(cur) = std::env::var("PATH")
        && !cur.is_empty()
    {
        if !path_env.is_empty() {
            path_env.push(':');
        }
        path_env.push_str(&cur);
    }

    let mut command = if let Some(ref c) = cmd_exec {
        if c.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "-c requires a command"));
        }
        let mut cmd = Command::new(&c[0]);
        cmd.args(&c[1..]);
        cmd
    } else {
        Command::new(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()))
    };
    for (k, v) in drv.environment() {
        if matches!(k.as_str(), "out" | "builder" | "args" | "PATH") {
            continue;
        }
        command.env(k, String::from_utf8_lossy(v).as_ref());
    }
    command.env("PATH", &path_env);
    command.env("IN_NIX_SHELL", "impure");

    let status = command.status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn cmd_shell(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut cmd_exec: Option<Vec<String>> = None;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-c" | "--command" => {
                cmd_exec = Some(args[i + 1..].to_vec());
                break;
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let mut bin_paths = Vec::new();

    for inst_str in &positionals {
        let inst = FlakeInstallable::parse(inst_str);
        let sel = build_flake_candidate_selector(&inst, InstallableKind::Build, &rt.config.system);
        let (_resolved, res) = resolve_and_eval_flake_expr(
            &rt,
            &inst.flake_ref,
            &sel,
            &opts,
            true,
            true,
            EvalOutputMode::ExtractDrvPaths,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let paths: Vec<String> = serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        for p in paths {
            let drv_sp = StorePath::from_absolute_path(p.as_bytes())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            for (_, out_sp) in rt.realize_drv(&drv_sp, None, false)? {
                let b = rt.local_store.real_path(&out_sp).join("bin");
                if b.exists() {
                    bin_paths.push(b.to_string_lossy().into_owned());
                }
            }
        }
    }

    let mut path_env = bin_paths.join(":");
    if let Ok(cur) = std::env::var("PATH")
        && !cur.is_empty()
    {
        if !path_env.is_empty() {
            path_env.push(':');
        }
        path_env.push_str(&cur);
    }

    let mut command = if let Some(ref c) = cmd_exec {
        if c.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "-c requires a command"));
        }
        let mut cmd = Command::new(&c[0]);
        cmd.args(&c[1..]);
        cmd
    } else {
        Command::new(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()))
    };
    command.env("PATH", &path_env);

    let status = command.status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn cmd_run(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut positionals = Vec::new();
    let mut forwarded = Vec::new();
    let mut after_sep = false;

    let mut i = 0;
    while i < args.len() {
        if after_sep {
            forwarded.push(args[i].clone());
            i += 1;
            continue;
        }
        if args[i] == "--" {
            after_sep = true;
            i += 1;
            continue;
        }
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        positionals.push(args[i].clone());
        i += 1;
    }

    let inst_str = positionals.first().map(|s| s.as_str()).unwrap_or(".");
    let rt = RnixRuntime::new(&opts)?;
    let inst = FlakeInstallable::parse(inst_str);
    let sel = build_flake_candidate_selector(&inst, InstallableKind::App, &rt.config.system);

    let inspect = format!(
        r#"let v = ({sel}); in
if builtins.isAttrs v && (v.type or null) == "app" && (v ? program) then
  {{ kind = "app"; program = builtins.unsafeDiscardStringContext (toString v.program); }}
else if builtins.isAttrs v && (v.type or null) == "derivation" && (v ? drvPath) then
  {{ kind = "drv"; drvPath = builtins.unsafeDiscardStringContext v.drvPath; mainProgram = v.meta.mainProgram or v.pname or null; }}
else
  throw "installable is neither an app nor a derivation""#
    );

    let (_resolved, res) = resolve_and_eval_flake_expr(
        &rt,
        &inst.flake_ref,
        &inspect,
        &opts,
        true,
        true,
        EvalOutputMode::Json,
    )?;
    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let info: JsonValue = serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let program_path: PathBuf = if info.get("kind").and_then(|v| v.as_str()) == Some("app") {
        let prog_str = info
            .get("program")
            .and_then(|v| v.as_str())
            .ok_or_else(|| io::Error::other("app missing program"))?;
        // Realize store path of program if it is inside the store
        if let Ok((sp, sub)) = StorePath::from_absolute_path_full(prog_str) {
            rt.realize_store_path(&sp)?;
            let real = rt.local_store.real_path(&sp);
            if sub.as_os_str().is_empty() {
                real
            } else {
                real.join(sub)
            }
        } else {
            PathBuf::from(prog_str)
        }
    } else {
        let drv_str = info
            .get("drvPath")
            .and_then(|v| v.as_str())
            .ok_or_else(|| io::Error::other("missing drvPath"))?;
        let drv_sp = StorePath::from_absolute_path(drv_str.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let outs = rt.realize_drv(&drv_sp, None, false)?;
        let (_, out_sp) = outs
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("derivation produced no outputs"))?;
        let out_real = rt.local_store.real_path(&out_sp);
        if out_real.is_file() {
            out_real
        } else {
            let bin_dir = out_real.join("bin");
            if let Some(mp) = info.get("mainProgram").and_then(|v| v.as_str())
                && bin_dir.join(mp).exists()
            {
                bin_dir.join(mp)
            } else {
                let mut bins = Vec::new();
                if let Ok(rd) = std::fs::read_dir(&bin_dir) {
                    for e in rd.flatten() {
                        bins.push(e.path());
                    }
                }
                bins.sort();
                bins.into_iter().next().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("no executable found in '{}'", bin_dir.display()),
                    )
                })?
            }
        }
    };

    let status = Command::new(&program_path).args(&forwarded).status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

// === `nix profile` ===

fn cmd_profile(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("--help");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    let mut profile_override: Option<PathBuf> = None;
    let mut json_out = false;
    let mut positionals = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        if try_parse_common_flag(rest, &mut i, &mut opts)? {
            continue;
        }
        match rest[i].as_str() {
            "--profile" => {
                i += 1;
                profile_override = rest.get(i).map(PathBuf::from);
            }
            "--json" => json_out = true,
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let profile = profile_override.unwrap_or_else(|| {
        rt.local_store.state_dir().join("profiles/profile")
    });

    match sub {
        "list" => {
            let gens = profiles::list_generations(&profile)?;
            if json_out {
                let cur = gens.iter().find(|g| g.current);
                println!(
                    "{}",
                    json!({
                        "version": 3,
                        "current": cur.map(|g| g.target.to_string_lossy().into_owned()),
                    })
                );
            } else if let Some(cur) = gens.iter().find(|g| g.current) {
                println!("Generation {}: {}", cur.number, cur.target.display());
            } else {
                println!("(profile is empty)");
            }
            Ok(())
        }
        "history" => {
            for g in profiles::list_generations(&profile)? {
                let mark = if g.current { " (current)" } else { "" };
                println!("Version {}{}: {}", g.number, mark, g.target.display());
            }
            Ok(())
        }
        "rollback" => {
            let g = profiles::rollback(&profile)?;
            eprintln!("rolled back to generation {} -> {}", g.number, g.target.display());
            Ok(())
        }
        "wipe-history" => {
            let deleted = profiles::delete_generations(&profile, &["old".to_string()])?;
            eprintln!("removed {} old generations", deleted.len());
            Ok(())
        }
        "install" => {
            for inst_str in &positionals {
                let inst = FlakeInstallable::parse(inst_str);
                let sel =
                    build_flake_candidate_selector(&inst, InstallableKind::Build, &rt.config.system);
                let (_resolved, res) = resolve_and_eval_flake_expr(
                    &rt,
                    &inst.flake_ref,
                    &sel,
                    &opts,
                    true,
                    true,
                    EvalOutputMode::ExtractDrvPaths,
                )?;
                if !res.errors.is_empty() {
                    return Err(format_eval_errors(&res));
                }
                let paths: Vec<String> =
                    serde_json::from_str(&value_as_string(res.value.as_ref().unwrap())?)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                for p in paths {
                    let drv_sp = StorePath::from_absolute_path(p.as_bytes())
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    let outs = rt.realize_drv(&drv_sp, None, false)?;
                    if let Some((_, out_sp)) = outs.first() {
                        let g = profiles::create_generation(
                            &profile,
                            &rt.local_store.real_path(out_sp),
                        )?;
                        eprintln!(
                            "installed {} -> generation {}",
                            out_sp.to_absolute_path(),
                            g.number
                        );
                    }
                }
            }
            Ok(())
        }
        "remove" => {
            let deleted = profiles::delete_generations(&profile, &positionals)?;
            eprintln!("removed generations: {:?}", deleted);
            Ok(())
        }
        _ => {
            println!("Usage: nix profile <list|install|remove|history|rollback|wipe-history>");
            Ok(())
        }
    }
}

// === `nix repl` ===

fn cmd_repl(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut i = 0;
    let mut preload = Vec::new();
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        preload.push(args[i].clone());
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let mut bindings: BTreeMap<String, String> = BTreeMap::new();
    let mut scopes: Vec<String> = Vec::new();

    for p in &preload {
        let abs = std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
        scopes.push(format!("import {}", abs.display()));
    }

    println!("Welcome to {RNIX_VERSION}. Type :? for help.");

    let mut rl = rustyline::DefaultEditor::new().map_err(io::Error::other)?;
    loop {
        let line = match rl.readline("nix-repl> ") {
            Ok(l) => l,
            Err(rustyline::error::ReadlineError::Eof | rustyline::error::ReadlineError::Interrupted) => {
                break;
            }
            Err(e) => return Err(io::Error::other(e)),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let _ = rl.add_history_entry(trimmed);

        if trimmed == ":q" || trimmed == ":quit" {
            break;
        }
        if trimmed == ":?" || trimmed == ":help" {
            println!("Commands:\n  :l <path>    Load Nix file into scope\n  :lf <flake>  Load flake into scope\n  :p <expr>    Evaluate and print strictly\n  :b <expr>    Build derivation\n  :t <expr>    Show type of expression\n  :q           Exit REPL");
            continue;
        }
        if let Some(path_s) = trimmed.strip_prefix(":l ") {
            let abs = std::fs::canonicalize(path_s.trim())
                .unwrap_or_else(|_| PathBuf::from(path_s.trim()));
            scopes.push(format!("import {}", abs.display()));
            println!("Loaded {}", abs.display());
            continue;
        }
        if let Some(flake_s) = trimmed.strip_prefix(":lf ") {
            let fopts = flake_opts_from_common(&opts, true, false);
            match resolve_flake_graph(Rc::clone(&rt.store_io), flake_s.trim(), &fopts) {
                Ok(resolved) => {
                    scopes.push(format!("({})", resolved.eval_expr));
                    println!("Loaded flake {}", flake_s.trim());
                }
                Err(e) => {
                    let _ = report_error(&e);
                }
            }
            continue;
        }

        // Assignment `ident = expr`
        if let Some((lhs, rhs)) = trimmed.split_once('=')
            && !rhs.starts_with('=')
            && !lhs.contains(' ')
            && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && !lhs.is_empty()
        {
            bindings.insert(lhs.trim().to_string(), rhs.trim().to_string());
            continue;
        }

        let (strict, build_mode, expr_body) = if let Some(rest) = trimmed.strip_prefix(":p ") {
            (true, false, rest.to_string())
        } else if let Some(rest) = trimmed.strip_prefix(":b ") {
            (true, true, rest.to_string())
        } else if let Some(rest) = trimmed.strip_prefix(":t ") {
            (true, false, format!("builtins.typeOf ({rest})"))
        } else {
            (false, false, trimmed.to_string())
        };

        let mut full_expr = String::new();
        for s in &scopes {
            full_expr.push_str(&format!("with ({s});\n"));
        }
        if !bindings.is_empty() {
            full_expr.push_str("let\n");
            for (k, v) in &bindings {
                full_expr.push_str(&format!("  {k} = ({v});\n"));
            }
            full_expr.push_str("in\n");
        }
        full_expr.push_str(&expr_body);

        let mode = if build_mode {
            EvalOutputMode::ExtractDrvPaths
        } else {
            EvalOutputMode::NixValue
        };
        match rt.evaluate_expression(&full_expr, None, None, &opts, strict, mode) {
            Ok(res) if res.errors.is_empty() => {
                if let Some(val) = res.value {
                    if build_mode {
                        if let Ok(js) = value_as_string(&val)
                            && let Ok(paths) = serde_json::from_str::<Vec<String>>(&js)
                        {
                            for p in paths {
                                if let Ok(sp) = StorePath::from_absolute_path(p.as_bytes()) {
                                    match rt.realize_drv(&sp, None, false) {
                                        Ok(outs) => {
                                            for (n, o) in outs {
                                                println!("  {n} -> {}", o.to_absolute_path());
                                            }
                                        }
                                        Err(e) => {
                                            let _ = report_error(&e);
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        println!("{val}");
                    }
                }
            }
            Ok(res) => {
                let _ = report_error(&format_eval_errors(&res));
            }
            Err(e) => {
                let _ = report_error(&e);
            }
        }
    }
    Ok(())
}

// === `nix daemon` / `nix-daemon` ===

struct StdioStream {
    stdin: tokio::io::Stdin,
    stdout: tokio::io::Stdout,
}

impl AsyncRead for StdioStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stdin).poll_read(cx, buf)
    }
}

impl AsyncWrite for StdioStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.stdout).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stdout).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stdout).poll_shutdown(cx)
    }
}

/// Start the RNIX Nix daemon (Unix socket or `--stdio`), speaking full protocol 1.37!
pub fn run_nix_daemon(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut stdio_mode = false;
    let mut socket_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--stdio" => stdio_mode = true,
            "--listen" | "--socket" => {
                i += 1;
                socket_override = args.get(i).map(PathBuf::from);
            }
            "--daemon" => {}
            "-h" | "--help" => {
                println!(
                    "Usage: nix-daemon [--stdio | --listen <unix-socket>] [--store <store>]"
                );
                return Ok(());
            }
            _ => {}
        }
        i += 1;
    }

    let rt = RnixRuntime::new_local(&opts)?;
    let substituters: Vec<Url> = rt
        .config
        .substituters
        .iter()
        .filter_map(|s| Url::parse(s).ok())
        .collect();
    let sched_cfg = SchedulerConfig {
        substituters,
        trusted_public_keys: rt.config.trusted_public_keys.clone(),
        require_sigs: rt.config.require_sigs,
        build_cores: (rt.config.cores > 0).then_some(rt.config.cores),
        print_build_logs: opts.print_build_logs,
        fallback: rt.config.fallback,
        allow_local_builds: rt.config.max_jobs > 0,
        narinfo_cache_negative_ttl: rt.config.narinfo_cache_negative_ttl,
        build_timeout: rt.config.timeout,
        http_connections: rt.config.http_connections,
    };
    let daemon_io = Arc::new(nix_daemon::SnixDaemon::with_local_store_concurrency(
        rt.local_store.clone(),
        rt.build_service.clone(),
        vec![],
        sched_cfg,
        rt.config.max_jobs,
    ));

    if stdio_mode {
        rt.tokio_rt.block_on(async move {
            let stream = StdioStream {
                stdin: tokio::io::stdin(),
                stdout: tokio::io::stdout(),
            };
            let mut handler =
                nix_compat::nix_daemon::handler::NixDaemon::initialize(daemon_io, stream).await?;
            match handler.handle_client().await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
                Err(e) => Err(e),
            }
        })
    } else {
        rt.tokio_rt.block_on(async move {
            let listener = if socket_override.is_none()
                && let Some(std_listener) = try_systemd_listen_socket()?
            {
                eprintln!("rnix-daemon inherited systemd socket-activated listener (fd 3)");
                tokio::net::UnixListener::from_std(std_listener)?
            } else {
                let sock_path = socket_override
                    .unwrap_or_else(|| rt.local_store.state_dir().join("daemon-socket/socket"));
                if let Some(parent) = sock_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if sock_path.exists() {
                    let _ = std::fs::remove_file(&sock_path);
                }
                let l = tokio::net::UnixListener::bind(&sock_path)?;
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o666));
                eprintln!("rnix-daemon listening on {}", sock_path.display());
                l
            };
            loop {
                let (stream, _) = listener.accept().await?;
                let peer_fd = dup_nonblocking_cloexec(&stream);
                let io_clone = daemon_io.clone();
                tokio::spawn(async move {
                    match nix_compat::nix_daemon::handler::NixDaemon::initialize(io_clone, stream)
                        .await
                    {
                        Ok(mut handler) => {
                            if let Some(fd) = peer_fd {
                                tokio::select! {
                                    res = handler.handle_client() => {
                                        if let Err(e) = res
                                            && e.kind() != io::ErrorKind::UnexpectedEof
                                        {
                                            tracing::warn!(err = %e, "client session ended");
                                        }
                                    }
                                    _ = wait_unix_peer_disconnect(fd) => {
                                        tracing::debug!("client disconnected; cancelling active daemon request");
                                    }
                                }
                            } else if let Err(e) = handler.handle_client().await
                                && e.kind() != io::ErrorKind::UnexpectedEof
                            {
                                tracing::warn!(err = %e, "client session ended");
                            }
                        }
                        Err(e) => {
                            tracing::debug!(err = %e, "client handshake ended");
                        }
                    }
                    unsafe { mi_collect(false); }
                });
            }
        })
    }
}

fn dup_nonblocking_cloexec(stream: &tokio::net::UnixStream) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let dup_raw = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_raw < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(dup_raw) };
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    Some(fd)
}

/// Completes when the peer closes its end of the Unix socket (`EPOLLHUP` / `EPOLLERR`),
/// leaving half-closed writers (`Shutdown::Write`) undisturbed until full disconnect.
pub(crate) async fn wait_unix_peer_disconnect(fd: std::os::fd::OwnedFd) {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use tokio::io::Interest;
    use tokio::io::unix::AsyncFd;

    let ep_raw = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if ep_raw < 0 {
        futures::future::pending::<()>().await;
        return;
    }
    let ep_fd = unsafe { OwnedFd::from_raw_fd(ep_raw) };
    let mut ev = libc::epoll_event { events: 0, u64: 0 };
    if unsafe { libc::epoll_ctl(ep_fd.as_raw_fd(), libc::EPOLL_CTL_ADD, fd.as_raw_fd(), &mut ev) } < 0 {
        futures::future::pending::<()>().await;
        return;
    }

    let Ok(async_ep) = AsyncFd::with_interest(ep_fd, Interest::READABLE) else {
        futures::future::pending::<()>().await;
        return;
    };
    let _keep_peer = fd;
    loop {
        let Ok(mut guard) = async_ep.readable().await else {
            return;
        };
        let mut out = libc::epoll_event { events: 0, u64: 0 };
        let rc = unsafe { libc::epoll_wait(async_ep.get_ref().as_raw_fd(), &mut out, 1, 0) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if rc > 0 && (out.events & (libc::EPOLLHUP as u32 | libc::EPOLLERR as u32)) != 0 {
            return;
        }
        guard.clear_ready();
    }
}

/// Check for systemd socket activation (`LISTEN_PID` + `LISTEN_FDS` >= 1, fd 3).
fn try_systemd_listen_socket() -> io::Result<Option<std::os::unix::net::UnixListener>> {
    let listen_pid = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok());
    let listen_fds = std::env::var("LISTEN_FDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok());
    if listen_pid == Some(std::process::id()) && listen_fds.unwrap_or(0) >= 1 {
        use std::os::fd::FromRawFd;
        // Safety: systemd passes SD_LISTEN_FDS_START (fd 3) as an open listening Unix socket
        // when LISTEN_PID matches our PID and LISTEN_FDS >= 1.
        let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(3) };
        std_listener.set_nonblocking(true)?;
        return Ok(Some(std_listener));
    }
    Ok(None)
}

// === `nix show-config` ===

fn cmd_show_config(mut opts: CommonOpts, args: &[String]) -> io::Result<()> {
    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        i += 1;
    }
    let cfg = opts.build_config()?;
    println!("auto-optimise-store = {}", cfg.auto_optimise_store);
    println!("cores = {}", cfg.cores);
    println!("experimental-features = {}", cfg.experimental_features.join(" "));
    println!("fallback = {}", cfg.fallback);
    println!("keep-derivations = {}", cfg.keep_derivations);
    println!("keep-failed = {}", cfg.keep_failed);
    println!("keep-outputs = {}", cfg.keep_outputs);
    println!("max-jobs = {}", cfg.max_jobs);
    println!("narinfo-cache-negative-ttl = {}", cfg.narinfo_cache_negative_ttl);
    println!("require-sigs = {}", cfg.require_sigs);
    println!("sandbox = {:?}", cfg.sandbox);
    println!("store = {}", cfg.store_uri);
    println!("substituters = {}", cfg.substituters.join(" "));
    println!("system = {}", cfg.system);
    println!("system-features = {}", cfg.system_features.join(" "));
    println!(
        "trusted-public-keys = {}",
        cfg.trusted_public_keys
            .iter()
            .map(|k| k.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!("trusted-users = {}", cfg.trusted_users.join(" "));
    Ok(())
}

fn parse_size_bytes(s: &str) -> io::Result<u64> {
    let s = s.trim();
    if let Some(n) = s.strip_suffix('G').or_else(|| s.strip_suffix("GiB")) {
        return n
            .parse::<u64>()
            .map(|v| v * 1024 * 1024 * 1024)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid size '{s}'")));
    }
    if let Some(n) = s.strip_suffix('M').or_else(|| s.strip_suffix("MiB")) {
        return n
            .parse::<u64>()
            .map(|v| v * 1024 * 1024)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid size '{s}'")));
    }
    if let Some(n) = s.strip_suffix('K').or_else(|| s.strip_suffix("KiB")) {
        return n
            .parse::<u64>()
            .map(|v| v * 1024)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid size '{s}'")));
    }
    s.parse::<u64>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid size '{s}'")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use nix_compat::derived_path::DerivedPath;
    use nix_compat::nix_daemon::types::BuildMode;
    use nix_compat::nix_daemon::worker_protocol::{ClientSettings, Operation, STDERR_LAST};
    use nix_compat::store_path::StorePath;
    use nix_compat::wire::ProtocolVersion;
    use nix_compat::wire::de::{NixRead, NixReader};
    use nix_compat::wire::ser::{NixWrite, NixWriterBuilder};
    use rnix_local_store::config::FullNixConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn wait_unix_peer_disconnect_ignores_half_close_and_cancels_on_close() {
        let (server, mut client) = tokio::net::UnixStream::pair().unwrap();
        let peer_fd = dup_nonblocking_cloexec(&server).expect("dup_nonblocking_cloexec");

        let mut task = tokio::spawn(async move {
            tokio::select! {
                _ = futures::future::pending::<()>() => "pending",
                _ = wait_unix_peer_disconnect(peer_fd) => "disconnected",
            }
        });

        // Half-close write end of client: server sees EPOLLIN/EOF if reading,
        // wait_unix_peer_disconnect must NOT treat SHUT_WR as full client disconnect.
        client.shutdown().await.unwrap();
        let early = tokio::time::timeout(Duration::from_millis(120), &mut task).await;
        assert!(
            early.is_err(),
            "wait_unix_peer_disconnect should not trigger on SHUT_WR half-close"
        );

        // Full close on client side must cancel pending() promptly.
        drop(client);
        let outcome = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("peer close must cancel task within timeout")
            .unwrap();
        assert_eq!(outcome, "disconnected");
    }

    #[tokio::test]
    async fn daemon_client_build_paths_rejects_zero_status() {
        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("mock-daemon.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let server_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let magic1 = stream.read_u64_le().await.unwrap();
            assert_eq!(magic1, 0x6e69_7863);
            stream.write_u64_le(0x6478_696f).await.unwrap();
            let proto = ProtocolVersion::from_parts(1, 37);
            stream.write_u64_le(u64::from(proto)).await.unwrap();
            stream.flush().await.unwrap();

            let _client_proto = stream.read_u64_le().await.unwrap();
            let _cpu_affinity = stream.read_u64_le().await.unwrap();
            let _reserve_space = stream.read_u64_le().await.unwrap();

            let (rh, wh) = tokio::io::split(stream);
            let mut reader = NixReader::builder().set_version(proto).build(rh);
            let mut writer = NixWriterBuilder::default().set_version(proto).build(wh);

            writer.write_value(&"2.28.0-rnix").await.unwrap();
            writer.write_number(1).await.unwrap();
            writer.write_number(STDERR_LAST).await.unwrap();
            writer.flush().await.unwrap();

            let op: Operation = reader.read_value().await.unwrap();
            assert_eq!(op, Operation::SetOptions);
            let _settings: ClientSettings = reader.read_value().await.unwrap();
            writer.write_number(STDERR_LAST).await.unwrap();
            writer.flush().await.unwrap();

            let op: Operation = reader.read_value().await.unwrap();
            assert_eq!(op, Operation::BuildPaths);
            let _paths: Vec<DerivedPath> = reader.read_value().await.unwrap();
            let _mode: BuildMode = reader.read_value().await.unwrap();
            writer.write_number(STDERR_LAST).await.unwrap();
            writer.write_number(0).await.unwrap(); // status 0 = failure
            writer.flush().await.unwrap();
        });

        let client = crate::daemon_client::DaemonClient::connect(
            &sock_path,
            &FullNixConfig::default(),
            &[],
            false,
        )
        .await
        .unwrap();
        let sp = StorePath::from_bytes(b"00000000000000000000000000000000-test").unwrap();
        let err = client
            .build_paths(&[DerivedPath::Opaque(sp)], BuildMode::Normal)
            .await
            .expect_err("BuildPaths returning status 0 must fail");
        assert!(err.to_string().contains("status 0"), "err: {err}");
        server_task.await.unwrap();
    }

    #[test]
    fn flake_drv_eval_cache_hits_and_invalidates_on_change_flag_or_deleted_drv() {
        let tmp = tempfile::tempdir().unwrap();
        let store_root = tmp.path().join("root");
        let flake_dir = tmp.path().join("flake");
        let cache_dir = tmp.path().join("eval-cache");
        std::fs::create_dir_all(&flake_dir).unwrap();

        let write_flake = |tag: &str| {
            std::fs::write(
                flake_dir.join("flake.nix"),
                format!(
                    r#"{{
  outputs = {{ self }}: {{
    packages.x86_64-linux.default = derivation {{
      name = "cache-test-{tag}";
      system = "x86_64-linux";
      builder = "/bin/sh";
      args = [ "-c" "echo {tag} > $out" ];
    }};
  }};
}}"#
                ),
            )
            .unwrap();
        };
        write_flake("v1");

        let mut opts = CommonOpts {
            store_override: Some(store_root.display().to_string()),
            options: vec![(
                "system".to_string(),
                "x86_64-linux".to_string(),
            )],
            ..Default::default()
        };
        let rt = RnixRuntime::new_local(&opts).unwrap();
        let flake_ref = format!("path:{}", flake_dir.display());
        let selector = r#"flake.packages."x86_64-linux".default"#;

        // 1. Cold miss creates cache entry and persists `.drv`.
        let (_, paths1) = resolve_and_eval_flake_drv_paths_with_cache_dir(
            &rt,
            &flake_ref,
            selector,
            &opts,
            false,
            Some(&cache_dir),
        )
        .unwrap();
        assert_eq!(paths1.len(), 1);
        let cache_entries_1: Vec<_> = std::fs::read_dir(&cache_dir).unwrap().flatten().collect();
        assert_eq!(cache_entries_1.len(), 1);

        // Corrupt the cache file content cleanly ONLY after testing hit, or verify hit returns exact drv:
        // Replace flake.nix? No! First verify deleting nothing still hits cache even if we verify drv still valid:
        let (_, paths2) = resolve_and_eval_flake_drv_paths_with_cache_dir(
            &rt,
            &flake_ref,
            selector,
            &opts,
            false,
            Some(&cache_dir),
        )
        .unwrap();
        assert_eq!(paths2, paths1);

        // 2. `--no-eval-cache` forces fresh evaluation (and ignores/bypasses cache).
        opts.no_eval_cache = true;
        let (_, paths_nocache) = resolve_and_eval_flake_drv_paths_with_cache_dir(
            &rt,
            &flake_ref,
            selector,
            &opts,
            false,
            Some(&cache_dir),
        )
        .unwrap();
        assert_eq!(paths_nocache, paths1);
        opts.no_eval_cache = false;

        // 3. Deleting the cached `.drv` from disk invalidates the cache hit and triggers re-evaluation + rewrite.
        let disk_drv = rt.local_store.real_path(&paths1[0]);
        assert!(disk_drv.exists());
        std::fs::remove_file(&disk_drv).unwrap();
        let (_, paths_rebuilt) = resolve_and_eval_flake_drv_paths_with_cache_dir(
            &rt,
            &flake_ref,
            selector,
            &opts,
            false,
            Some(&cache_dir),
        )
        .unwrap();
        assert_eq!(paths_rebuilt, paths1);
        assert!(disk_drv.exists(), "miss recovery must re-persist `.drv` to disk");

        // 4. Changing source produces a different cache key and a different derivation path.
        write_flake("v2");
        let (_, paths_v2) = resolve_and_eval_flake_drv_paths_with_cache_dir(
            &rt,
            &flake_ref,
            selector,
            &opts,
            false,
            Some(&cache_dir),
        )
        .unwrap();
        assert_ne!(paths_v2, paths1);
        let cache_entries_2: Vec<_> = std::fs::read_dir(&cache_dir).unwrap().flatten().collect();
        assert_eq!(cache_entries_2.len(), 2);
    }

    #[test]
    fn nix_key_convert_generate_and_sign_roundtrip() {
        // Exact official vector from `nix key convert-secret-to-public --help`
        let sample_secret = "cache.example.org-0:E7lAO+MsPwTFfPXsdPtW8GKui/5ho4KQHVcAGnX+Tti1V4dUxoVoqLyWJ4YESuZJwQ67GVIksDt47og+tPVUZw==\n";
        let expected_pub = "cache.example.org-0:tVeHVMaFaKi8lieGBErmScEOuxlSJLA7eO6IPrT1VGc=";
        assert_eq!(convert_nix_secret_to_public(sample_secret).unwrap(), expected_pub);

        let sk = generate_nix_secret_key("ringo-test-1").unwrap();
        let pk = convert_nix_secret_to_public(&format!("{sk}\n")).unwrap();
        assert!(pk.starts_with("ringo-test-1:"));

        let sig = sign_nix_fingerprint(&sk, b"test-fingerprint").unwrap();
        let vk = nix_compat::narinfo::VerifyingKey::parse(&pk).unwrap();
        assert!(vk.verify("test-fingerprint", &sig.as_ref()));
        assert!(!vk.verify("wrong-fingerprint", &sig.as_ref()));
    }

    #[test]
    fn nix_key_rejects_malformed_inputs() {
        assert!(generate_nix_secret_key("").is_err());
        assert!(generate_nix_secret_key("bad:name").is_err());
        assert!(generate_nix_secret_key("bad name").is_err());

        assert!(convert_nix_secret_to_public("no-colon").is_err());
        assert!(convert_nix_secret_to_public(":AAAA").is_err());
        assert!(convert_nix_secret_to_public("k:not!valid!base64").is_err());
        assert!(convert_nix_secret_to_public("k:AAAA").is_err());

        // Corrupt 1 bit in public half of otherwise valid keypair
        let sk = generate_nix_secret_key("corrupt-1").unwrap();
        let (name, b64) = sk.split_once(':').unwrap();
        let mut raw = data_encoding::BASE64.decode(b64.as_bytes()).unwrap();
        raw[63] ^= 0xff;
        let bad = format!("{name}:{}", data_encoding::BASE64.encode(&raw));
        assert!(convert_nix_secret_to_public(&bad).is_err());
    }

    #[test]
    fn format_lockfile_diff_reports_added_updated_transitive_and_noop() {
        let old_lock = LockFile::from_json_str(
            r#"{
  "nodes": {
    "nixpkgs": {
      "locked": {
        "lastModified": 1798000000,
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "owner": "NixOS",
        "repo": "nixpkgs",
        "rev": "1111111111111111111111111111111111111111",
        "type": "github"
      }
    },
    "nixpkgs_2": {
      "locked": {
        "lastModified": 1798000000,
        "narHash": "sha256-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=",
        "owner": "NixOS",
        "repo": "nixpkgs",
        "rev": "2222222222222222222222222222222222222222",
        "type": "github"
      }
    },
    "ringo": {
      "inputs": {
        "nixpkgs": "nixpkgs_2"
      },
      "locked": {
        "lastModified": 1798000000,
        "narHash": "sha256-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC=",
        "owner": "hatake716",
        "repo": "ringo",
        "rev": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "type": "github"
      }
    },
    "root": {
      "inputs": {
        "nixpkgs": "nixpkgs",
        "ringo": "ringo"
      }
    }
  },
  "root": "root",
  "version": 7
}"#,
        )
        .unwrap();

        let new_lock = LockFile::from_json_str(
            r#"{
  "nodes": {
    "nixpkgs": {
      "locked": {
        "lastModified": 1798271609,
        "narHash": "sha256-DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD=",
        "owner": "NixOS",
        "repo": "nixpkgs",
        "rev": "3333333333333333333333333333333333333333",
        "type": "github"
      }
    },
    "nixpkgs_2": {
      "locked": {
        "lastModified": 1798271609,
        "narHash": "sha256-EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE=",
        "owner": "NixOS",
        "repo": "nixpkgs",
        "rev": "4444444444444444444444444444444444444444",
        "type": "github"
      }
    },
    "ringo": {
      "inputs": {
        "nixpkgs": "nixpkgs_2"
      },
      "locked": {
        "lastModified": 1798271609,
        "narHash": "sha256-FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF=",
        "owner": "hatake716",
        "repo": "ringo",
        "rev": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "type": "github"
      }
    },
    "root": {
      "inputs": {
        "nixpkgs": "nixpkgs",
        "ringo": "ringo"
      }
    }
  },
  "root": "root",
  "version": 7
}"#,
        )
        .unwrap();

        let added = format_lockfile_diff(None, &old_lock).join("\n");
        assert!(added.contains("• Added input 'nixpkgs':"), "{added}");
        assert!(added.contains("• Added input 'ringo':"), "{added}");

        assert!(format_lockfile_diff(Some(&old_lock), &old_lock).is_empty());

        let updated = format_lockfile_diff(Some(&old_lock), &new_lock).join("\n");
        assert!(updated.contains("• Updated input 'nixpkgs':"), "{updated}");
        assert!(updated.contains("• Updated input 'ringo':"), "{updated}");
        assert!(
            updated.contains("• Updated input 'ringo/nixpkgs':"),
            "{updated}"
        );
        assert!(updated.contains("3333333333333333333333333333333333333333"));
        assert!(updated.contains("4444444444444444444444444444444444444444"));
    }

    #[test]
    fn try_parse_common_flag_sets_recreate_lock_file() {
        let mut opts = CommonOpts::default();
        let args = vec!["--recreate-lock-file".to_string()];
        let mut idx = 0;
        assert!(try_parse_common_flag(&args, &mut idx, &mut opts).unwrap());
        assert_eq!(idx, 1);
        assert!(opts.recreate_lock_file);
        assert!(flake_opts_from_common(&opts, true, false).recreate_lock_file);
    }
}
