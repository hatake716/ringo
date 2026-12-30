//! Classic Nix CLI drop-in applets:
//! - `nix-instantiate`
//! - `nix-build`
//! - `nix-store`
//! - `nix-hash`
//! - `nix-env`
//! - `nix-shell`
//! - `nix-prefetch-url`
//! - `nix-collect-garbage`
//! - `nix-copy-closure`
//! - `nix-channel`

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use nix_compat::nixbase32;
use nix_compat::nixhash::{CAHash, HashAlgo, NixHash};
use nix_compat::store_path::{
    StorePath, StorePathName, build_ca_path, build_git_ca_path, compress_hash,
};
use rnix_local_store::gc::GcAction;
use rnix_local_store::profiles::{self, atomic_symlink};
use snix_build_glue::fetchers::{Fetch, format_nix_timestamp};
use snix_store::nar::{FsHashMode, compute_fs_hash};
use snix_store::path_info::PathInfo;
use snix_store::pathinfoservice::PathInfoService;
use url::Url;

use std::rc::Rc;

use crate::diagnostics::{RnixError, combine_build_exit_codes, exit_code_for_error, report_error};
use crate::runtime::{
    CommonOpts, EvalOutputMode, EvalWorkerFactory, RnixRuntime, format_eval_errors,
    parallel_eval_worker_limit, print_missing_paths_summary, sign_nix_fingerprint,
    try_parse_common_flag, value_as_string,
};

/// `nix-instantiate` drop-in CLI.
pub fn run_nix_instantiate(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut eval_mode = false;
    let mut strict = false;
    let mut json = false;
    let mut xml = false;
    let mut raw = false;
    let mut parse_only = false;
    let mut find_file = false;
    let mut expr_mode = false;
    let mut attr_paths: Vec<String> = Vec::new();
    let mut add_root: Option<PathBuf> = None;
    let mut indirect = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--eval" => eval_mode = true,
            "--strict" => strict = true,
            "--json" => json = true,
            "--xml" => xml = true,
            "--raw" => raw = true,
            "--parse" => parse_only = true,
            "--find-file" => find_file = true,
            "-E" | "--expr" => expr_mode = true,
            "--indirect" => indirect = true,
            "--read-write-mode" => {}
            "-A" | "--attr" => {
                i += 1;
                let a = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "-A requires an attribute path")
                })?;
                attr_paths.push(a.clone());
            }
            "--add-root" => {
                i += 1;
                let r = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--add-root requires a path")
                })?;
                add_root = Some(PathBuf::from(r));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: nix-instantiate [--eval] [--strict] [--json|--xml|--raw] [-E] [-A attr] [-I path] [--arg k v] [--argstr k v] [--add-root path] [--find-file] [FILES...]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if find_file {
        let rt = RnixRuntime::new(&opts)?;
        for target in &positionals {
            let expr = format!(
                "builtins.findFile builtins.nixPath {}",
                serde_json::to_string(target).unwrap()
            );
            let res = rt.evaluate_expression(&expr, None, None, &opts, true, EvalOutputMode::Raw)?;
            if !res.errors.is_empty() {
                return Err(format_eval_errors(&res));
            }
            let val = res.value.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("file '{target}' was not found in the Nix search path"),
                )
            })?;
            println!("{}", value_as_string(&val)?);
        }
        return Ok(());
    }

    let targets = load_nix_inputs(&positionals, expr_mode)?;

    if parse_only {
        let rt = RnixRuntime::new(&opts)?;
        for (code, path) in &targets {
            let io: Box<dyn snix_eval::EvalIO> = Box::new(snix_glue::snix_io::SnixIO::new(
                std::rc::Rc::clone(&rt.store_io) as std::rc::Rc<dyn snix_eval::EvalIO>,
            ));
            let mut eval_builder = snix_eval::Evaluation::builder(io)
                .enable_import()
                .mode(snix_eval::EvalMode::Lazy);
            eval_builder =
                snix_glue::builtins::add_derivation_builtins(eval_builder, std::rc::Rc::clone(&rt.store_io));
            eval_builder =
                snix_glue::builtins::add_fetcher_builtins(eval_builder, std::rc::Rc::clone(&rt.store_io));
            eval_builder =
                snix_glue::builtins::add_import_builtins(eval_builder, std::rc::Rc::clone(&rt.store_io));
            let parsed = eval_builder.build().compile_only(code, path.clone());
            if !parsed.errors.is_empty() {
                return Err(format_eval_errors(&parsed));
            }
            if let Some(ref e) = parsed.expr {
                println!("{}", snix_eval::pretty_print_expr(e));
            }
        }
        return Ok(());
    }

    let rt = RnixRuntime::new(&opts)?;
    let attrs_to_eval: Vec<Option<&str>> = if attr_paths.is_empty() {
        vec![None]
    } else {
        attr_paths.iter().map(|s| Some(s.as_str())).collect()
    };

    if eval_mode {
        let mode = if json {
            EvalOutputMode::Json
        } else if xml {
            EvalOutputMode::Xml
        } else if raw {
            EvalOutputMode::Raw
        } else {
            EvalOutputMode::NixValue
        };
        let eff_strict = strict || json || xml;

        let eval_one_target = |factory: &EvalWorkerFactory,
                               store_io: &Rc<snix_glue::snix_store_io::SnixStoreIO>,
                               code: &str,
                               src_path: &Option<PathBuf>|
         -> io::Result<Vec<(bool, String)>> {
            if (json || xml || raw) && attrs_to_eval.len() >= 2 {
                let strs = factory.evaluate_multi_attr_formatted(
                    store_io,
                    code,
                    src_path.clone(),
                    &attrs_to_eval,
                    eff_strict,
                    mode,
                )?;
                return Ok(strs.into_iter().map(|s| (raw, s)).collect());
            }
            let mut out = Vec::with_capacity(attrs_to_eval.len());
            for ap in &attrs_to_eval {
                let res = factory.evaluate_expression_with_options(
                    store_io,
                    code,
                    src_path.clone(),
                    *ap,
                    eff_strict,
                    mode,
                    true,
                    None,
                )?;
                if !res.errors.is_empty() {
                    return Err(format_eval_errors(&res));
                }
                let val = res
                    .value
                    .ok_or_else(|| io::Error::other("no value produced"))?;
                if json || xml || raw {
                    out.push((raw, value_as_string(&val)?));
                } else {
                    out.push((false, val.to_string()));
                }
            }
            Ok(out)
        };

        let factory = rt.eval_worker_factory(&opts);
        let n_workers = parallel_eval_worker_limit(targets.len());
        let all_outputs: Vec<Vec<(bool, String)>> = if n_workers >= 2 {
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let slots: Vec<std::sync::Mutex<Option<io::Result<Vec<(bool, String)>>>>> =
                (0..targets.len()).map(|_| std::sync::Mutex::new(None)).collect();
            std::thread::scope(|s| {
                for _ in 0..n_workers {
                    let factory = &factory;
                    let targets = &targets;
                    let next_idx = &next_idx;
                    let slots = &slots;
                    s.spawn(move || {
                        let store_io = factory.build_store_io();
                        loop {
                            let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some((code, src_path)) = targets.get(idx) else {
                                break;
                            };
                            let r = eval_one_target(factory, &store_io, code, src_path);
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
            let mut res_all = Vec::with_capacity(targets.len());
            for (code, src_path) in &targets {
                res_all.push(eval_one_target(&factory, &rt.store_io, code, src_path)?);
            }
            res_all
        };

        for group in all_outputs {
            for (is_raw, s) in group {
                if is_raw {
                    print!("{s}");
                } else {
                    println!("{s}");
                }
            }
        }
    } else {
        let eval_one_target = |factory: &EvalWorkerFactory,
                               store_io: &Rc<snix_glue::snix_store_io::SnixStoreIO>,
                               code: &str,
                               src_path: &Option<PathBuf>|
         -> io::Result<Vec<StorePath>> {
            if attrs_to_eval.len() >= 2 {
                let groups = factory.evaluate_multi_attr_drv_paths(
                    store_io,
                    code,
                    src_path.clone(),
                    &attrs_to_eval,
                )?;
                return Ok(groups.into_iter().flatten().collect());
            }
            let mut out = Vec::new();
            for ap in &attrs_to_eval {
                let res = factory.evaluate_expression_with_options(
                    store_io,
                    code,
                    src_path.clone(),
                    *ap,
                    true,
                    EvalOutputMode::ExtractDrvPaths,
                    true,
                    None,
                )?;
                if !res.errors.is_empty() {
                    return Err(format_eval_errors(&res));
                }
                let val = res.value.ok_or_else(|| io::Error::other("no drv produced"))?;
                let json_str = value_as_string(&val)?;
                let drv_paths: Vec<String> = serde_json::from_str(&json_str)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                for drv_str in drv_paths {
                    out.push(
                        StorePath::from_absolute_path(drv_str.as_bytes())
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
                    );
                }
            }
            Ok(out)
        };

        let factory = rt.eval_worker_factory(&opts);
        let n_workers = parallel_eval_worker_limit(targets.len());
        let all_drvs: Vec<Vec<StorePath>> = if n_workers >= 2 {
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let slots: Vec<std::sync::Mutex<Option<io::Result<Vec<StorePath>>>>> =
                (0..targets.len()).map(|_| std::sync::Mutex::new(None)).collect();
            std::thread::scope(|s| {
                for _ in 0..n_workers {
                    let factory = &factory;
                    let targets = &targets;
                    let next_idx = &next_idx;
                    let slots = &slots;
                    s.spawn(move || {
                        let store_io = factory.build_store_io();
                        loop {
                            let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some((code, src_path)) = targets.get(idx) else {
                                break;
                            };
                            let r = eval_one_target(factory, &store_io, code, src_path);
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
            let mut res_all = Vec::with_capacity(targets.len());
            for (code, src_path) in &targets {
                res_all.push(eval_one_target(&factory, &rt.store_io, code, src_path)?);
            }
            res_all
        };

        let mut root_idx = 0usize;
        for drvs in all_drvs {
            for sp in drvs {
                if let Some(ref root_base) = add_root {
                    let link = numbered_link(root_base, root_idx);
                    root_idx += 1;
                    if indirect {
                        rt.add_perm_root(&sp, &link)?;
                    } else {
                        atomic_symlink(&rt.local_store.real_path(&sp), &link)?;
                    }
                    println!("{}", link.display());
                } else {
                    println!("{}", sp.to_absolute_path());
                }
            }
        }
    }

    Ok(())
}

/// `nix-build` drop-in CLI.
pub fn run_nix_build(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut expr_mode = false;
    let mut attr_paths: Vec<String> = Vec::new();
    let mut out_link: Option<PathBuf> = Some(PathBuf::from("result"));
    let mut dry_run = false;
    let mut check = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-E" | "--expr" => expr_mode = true,
            "--no-out-link" | "--no-link" => out_link = None,
            "--dry-run" => dry_run = true,
            "--check" => check = true,
            "-o" | "--out-link" => {
                i += 1;
                let p = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "-o requires a path")
                })?;
                out_link = Some(PathBuf::from(p));
            }
            "-A" | "--attr" => {
                i += 1;
                let a = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "-A requires an attribute path")
                })?;
                attr_paths.push(a.clone());
            }
            "-h" | "--help" => {
                println!(
                    "Usage: nix-build [-E] [-A attr] [-I path] [--arg k v] [--argstr k v] [-o link | --no-out-link] [--dry-run] [--check] [FILES...]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let targets = load_nix_inputs(&positionals, expr_mode)?;
    let rt = RnixRuntime::new(&opts)?;
    let attrs_to_eval: Vec<Option<&str>> = if attr_paths.is_empty() {
        vec![None]
    } else {
        attr_paths.iter().map(|s| Some(s.as_str())).collect()
    };

    let eval_one_target = |factory: &EvalWorkerFactory,
                           store_io: &Rc<snix_glue::snix_store_io::SnixStoreIO>,
                           code: &str,
                           src_path: &Option<PathBuf>|
     -> io::Result<Vec<StorePath>> {
        if attrs_to_eval.len() >= 2 {
            let groups = factory.evaluate_multi_attr_drv_paths(
                store_io,
                code,
                src_path.clone(),
                &attrs_to_eval,
            )?;
            return Ok(groups.into_iter().flatten().collect());
        }
        let mut out = Vec::new();
        for ap in &attrs_to_eval {
            let res = factory.evaluate_expression_with_options(
                store_io,
                code,
                src_path.clone(),
                *ap,
                true,
                EvalOutputMode::ExtractDrvPaths,
                true,
                None,
            )?;
            if !res.errors.is_empty() {
                return Err(format_eval_errors(&res));
            }
            let val = res.value.ok_or_else(|| io::Error::other("no drv produced"))?;
            let json_str = value_as_string(&val)?;
            let paths: Vec<String> = serde_json::from_str(&json_str)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            for p in paths {
                let sp = StorePath::from_absolute_path(p.as_bytes())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                out.push(sp);
            }
        }
        Ok(out)
    };

    let factory = rt.eval_worker_factory(&opts);
    let n_workers = parallel_eval_worker_limit(targets.len());
    let drv_paths: Vec<StorePath> = if n_workers >= 2 {
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<io::Result<Vec<StorePath>>>>> =
            (0..targets.len()).map(|_| std::sync::Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for _ in 0..n_workers {
                let factory = &factory;
                let targets = &targets;
                let next_idx = &next_idx;
                let slots = &slots;
                s.spawn(move || {
                    let store_io = factory.build_store_io();
                    loop {
                        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((code, src_path)) = targets.get(idx) else {
                            break;
                        };
                        let r = eval_one_target(factory, &store_io, code, src_path);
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
            .into_iter()
            .flatten()
            .collect()
    } else {
        let mut out = Vec::new();
        for (code, src_path) in &targets {
            out.extend(eval_one_target(&factory, &rt.store_io, code, src_path)?);
        }
        out
    };

    if dry_run {
        let summary = rt.query_missing_derivations(&drv_paths)?;
        print_missing_paths_summary(&summary);
        return Ok(());
    }

    let mut link_idx = 0usize;
    let mut combined_exit: u8 = 0;
    let mut failed_count: usize = 0;
    let targets: Vec<(StorePath, Option<Vec<nix_compat::derivation::OutputName>>)> = drv_paths
        .iter()
        .map(|d| (d.clone(), None))
        .collect();
    let realized_list = rt.realize_drvs_batch(&targets, check);
    for res in realized_list {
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
        for (out_name, out_sp) in outputs {
            if let Some(ref base) = out_link {
                let link = if out_name.as_str() == "out" {
                    numbered_link(base, link_idx)
                } else {
                    let suffixed = PathBuf::from(format!("{}-{}", base.display(), out_name));
                    numbered_link(&suffixed, link_idx)
                };
                rt.add_perm_root(&out_sp, &link)?;
            }
            println!("{}", out_sp.to_absolute_path());
            if out_name.as_str() == "out" {
                link_idx += 1;
            }
        }
    }

    if failed_count > 0 {
        return Err(RnixError::combined_build_failure(combined_exit, failed_count));
    }

    Ok(())
}

/// `nix-store` drop-in CLI.
pub fn run_nix_store(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut op: Option<String> = None;
    let mut query_kind = "outputs".to_string();
    let mut add_root: Option<PathBuf> = None;
    let mut indirect = false;
    let mut check = false;
    let mut check_contents = false;
    let mut dry_run = false;
    let mut recursive = false;
    let mut reregister = false;
    let mut hash_given = false;
    let mut sigs_given = false;
    let mut hash_algo: Option<String> = None;
    let mut key_file: Option<PathBuf> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        let cur = args[i].as_str();
        if cur.starts_with('-')
            && !cur.starts_with("--")
            && cur.len() > 2
            && cur[1..].chars().all(|c| matches!(c, 'r' | 'q' | 'R' | 'd' | 'l'))
        {
            for ch in cur[1..].chars() {
                match ch {
                    'r' => op = Some("realise".into()),
                    'q' => op = Some("query".into()),
                    'R' => query_kind = "requisites".into(),
                    'd' => query_kind = "deriver".into(),
                    'l' => op = Some("read-log".into()),
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        match cur {
            "-r" | "--realise" => op = Some("realise".into()),
            "-q" | "--query" => op = Some("query".into()),
            "--add" => op = Some("add".into()),
            "--add-fixed" => {
                op = Some("add-fixed".into());
                i += 1;
                if let Some(a) = args.get(i) {
                    hash_algo = Some(a.clone());
                }
            }
            "--dump" => op = Some("dump".into()),
            "--restore" => op = Some("restore".into()),
            "--load-db" => {
                op = Some("load-db".into());
                hash_given = true;
            }
            "--dump-db" => op = Some("dump-db".into()),
            "--register-validity" => op = Some("register-validity".into()),
            "--reregister" => reregister = true,
            "--hash-given" => hash_given = true,
            "--sigs-given" => sigs_given = true,
            "--gc" => op = Some("gc".into()),
            "--delete" => op = Some("delete".into()),
            "--optimise" | "--optimize" => op = Some("optimise".into()),
            "--verify" => op = Some("verify".into()),
            "--generate-binary-cache-key" => op = Some("gen-key".into()),
            "--sign-path" => op = Some("sign".into()),
            "--print-env" => op = Some("print-env".into()),
            "--read-log" | "-l" => op = Some("read-log".into()),
            // Query subflags
            "--outputs" => query_kind = "outputs".into(),
            "--requisites" | "-R" => query_kind = "requisites".into(),
            "--references" => query_kind = "references".into(),
            "--referrers" => query_kind = "referrers".into(),
            "--referrers-closure" => query_kind = "referrers-closure".into(),
            "--deriver" | "-d" => query_kind = "deriver".into(),
            "--valid-derivers" => query_kind = "valid-derivers".into(),
            "--hash" => query_kind = "hash".into(),
            "--size" => query_kind = "size".into(),
            "--roots" => query_kind = "roots".into(),
            "--tree" => query_kind = "tree".into(),
            "--graph" => query_kind = "graph".into(),
            "--binding" => {
                query_kind = "binding".into();
                i += 1;
                if let Some(b) = args.get(i) {
                    positionals.insert(0, b.clone());
                }
            }
            "--print-live" => query_kind = "gc-live".into(),
            "--print-dead" => query_kind = "gc-dead".into(),
            "--print-roots" => query_kind = "gc-roots".into(),
            "--check" => check = true,
            "--check-contents" => check_contents = true,
            "--dry-run" => dry_run = true,
            "--recursive" => recursive = true,
            "--indirect" => indirect = true,
            "--add-root" => {
                i += 1;
                if let Some(r) = args.get(i) {
                    add_root = Some(PathBuf::from(r));
                }
            }
            "-k" | "--key-file" => {
                i += 1;
                if let Some(k) = args.get(i) {
                    key_file = Some(PathBuf::from(k));
                }
            }
            "-h" | "--help" => {
                println!(
                    "Usage: nix-store [-r|--realise | -q|--query | --add | --add-fixed | --dump | --restore | --load-db | --dump-db | --register-validity | --gc | --delete | --optimise | --verify | --generate-binary-cache-key | --sign-path] [ARGS...]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let op = op.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "nix-store: no operation specified"))?;

    if op == "gen-key" {
        if positionals.len() < 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: nix-store --generate-binary-cache-key <key-name> <secret-key-file> <public-key-file>",
            ));
        }
        let key_name = &positionals[0];
        let sec_path = Path::new(&positionals[1]);
        let pub_path = Path::new(&positionals[2]);
        let mut seed = [0u8; 32];
        let mut urandom = std::fs::File::open("/dev/urandom")?;
        urandom.read_exact(&mut seed)?;
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        let verifying = signing.verifying_key();
        let mut sk_bytes = [0u8; 64];
        sk_bytes[..32].copy_from_slice(signing.as_bytes());
        sk_bytes[32..].copy_from_slice(verifying.as_bytes());
        let sk_b64 = data_encoding::BASE64.encode(&sk_bytes);
        let pk_b64 = data_encoding::BASE64.encode(verifying.as_bytes());
        std::fs::write(sec_path, format!("{key_name}:{sk_b64}\n"))?;
        std::fs::write(pub_path, format!("{key_name}:{pk_b64}\n"))?;
        return Ok(());
    }

    if op == "dump" {
        let target = positionals.first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "nix-store --dump requires a path")
        })?;
        let cfg = opts.build_config()?;
        nix_compat::store_path::set_global_store_dir(&cfg.logical_store_dir);
        let target_path = Path::new(target);
        if target_path.symlink_metadata().is_ok() {
            let mut stdout = io::stdout().lock();
            snix_store::nar::write_fs_to_nar(target_path, &mut stdout)?;
            io::Write::flush(&mut stdout)?;
            return Ok(());
        }
        let rt = RnixRuntime::new(&opts)?;
        rt.tokio_rt.block_on(async {
            let mut nar_reader = snix_store::nar::stream_disk_path_as_nar(PathBuf::from(target))?;
            let mut stdout = tokio::io::stdout();
            tokio::io::copy(&mut nar_reader, &mut stdout).await?;
            tokio::io::AsyncWriteExt::flush(&mut stdout).await?;
            Ok::<_, io::Error>(())
        })?;
        return Ok(());
    }

    if op == "restore" {
        let target = positionals.first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "nix-store --restore requires a destination path")
        })?;
        let rt = RnixRuntime::new(&opts)?;
        rt.tokio_rt.block_on(async {
            let mut stdin = tokio::io::stdin();
            let _ = snix_store::nar::extract_nar_to_disk_and_hash(
                &mut stdin,
                Path::new(target),
                &None,
            )
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
            Ok::<_, io::Error>(())
        })?;
        return Ok(());
    }

    if op == "load-db" || op == "register-validity" {
        let cfg = opts.build_config()?;
        nix_compat::store_path::set_global_store_dir(&cfg.logical_store_dir);
        let db = rnix_local_store::db::NixDb::open(&cfg.state_dir.join("db"))?;
        let stdin = io::stdin();
        let mut records = parse_validity_records(
            io::BufReader::new(stdin.lock()),
            &cfg.store_dir,
            hash_given,
            sigs_given,
        )?;
        if !reregister && !records.is_empty() {
            let candidate_paths: Vec<StorePath> =
                records.iter().map(|r| r.store_path.clone()).collect();
            let existing = db.query_valid_paths_set(&candidate_paths)?;
            records.retain(|r| !existing.contains(&r.store_path));
        }
        db.register_valid_paths_batch(&records)?;
        return Ok(());
    }

    if op == "dump-db" {
        let cfg = opts.build_config()?;
        nix_compat::store_path::set_global_store_dir(&cfg.logical_store_dir);
        let db = rnix_local_store::db::NixDb::open(&cfg.state_dir.join("db"))?;
        let targets: Vec<StorePath> = if positionals.is_empty() {
            db.query_all_valid_paths()?
        } else {
            positionals
                .iter()
                .map(|p| {
                    StorePath::from_absolute_path(p.as_bytes()).or_else(|e| {
                        let canon = std::fs::canonicalize(p).map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("invalid store path '{p}': {e}"),
                            )
                        })?;
                        let canon_s = canon.to_string_lossy();
                        StorePath::from_absolute_path(canon_s.as_bytes()).map_err(|e2| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("invalid store path '{canon_s}': {e2}"),
                            )
                        })
                    })
                })
                .collect::<io::Result<Vec<_>>>()?
        };

        let stdout = io::stdout();
        let mut out = io::BufWriter::new(stdout.lock());
        for sp in &targets {
            let Some(rec) = db.query_path_info(sp)? else {
                if !positionals.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("path '{}' is not valid", sp.to_absolute_path()),
                    ));
                }
                continue;
            };
            writeln!(out, "{}", rec.store_path.to_absolute_path())?;
            writeln!(
                out,
                "sha256:{}",
                data_encoding::HEXLOWER.encode(&rec.nar_sha256)
            )?;
            writeln!(out, "{}", rec.nar_size)?;
            writeln!(
                out,
                "{}",
                rec.deriver
                    .as_ref()
                    .map(|d| d.to_absolute_path())
                    .unwrap_or_default()
            )?;
            writeln!(out, "{}", rec.references.len())?;
            for r in &rec.references {
                writeln!(out, "{}", r.to_absolute_path())?;
            }
        }
        out.flush()?;
        return Ok(());
    }

    let rt = RnixRuntime::new(&opts)?;

    match op.as_str() {
        "realise" => {
            if dry_run {
                for p in &positionals {
                    let (path_part, _) = p.split_once('!').unwrap_or((p.as_str(), ""));
                    let sp = rt.parse_store_path_arg(path_part)?;
                    if sp.name().is_drv() {
                        let summary = rt.query_missing_derivations(std::slice::from_ref(&sp))?;
                        print_missing_paths_summary(&summary);
                    }
                }
            } else {
                enum RealiseItem {
                    Drv(usize),
                    Opaque(StorePath),
                }
                let mut drv_targets: Vec<(StorePath, Option<Vec<nix_compat::derivation::OutputName>>)> =
                    Vec::new();
                let mut items: Vec<RealiseItem> = Vec::with_capacity(positionals.len());
                for p in &positionals {
                    let (path_part, outs_part) = p.split_once('!').unwrap_or((p.as_str(), ""));
                    let sp = rt.parse_store_path_arg(path_part)?;
                    if sp.name().is_drv() {
                        let req_outs: Option<Vec<nix_compat::derivation::OutputName>> =
                            if outs_part.is_empty() {
                                None
                            } else {
                                Some(
                                    outs_part
                                        .split(',')
                                        .map(|s| s.parse())
                                        .collect::<Result<_, _>>()
                                        .map_err(|e| {
                                            io::Error::new(
                                                io::ErrorKind::InvalidInput,
                                                format!("{e}"),
                                            )
                                        })?,
                                )
                            };
                        let idx = drv_targets.len();
                        drv_targets.push((sp, req_outs));
                        items.push(RealiseItem::Drv(idx));
                    } else {
                        items.push(RealiseItem::Opaque(sp));
                    }
                }

                let mut drv_results: Vec<Option<io::Result<Vec<(nix_compat::derivation::OutputName, StorePath)>>>> =
                    rt.realize_drvs_batch(&drv_targets, check)
                        .into_iter()
                        .map(Some)
                        .collect();

                let mut link_idx = 0usize;
                let mut combined_exit: u8 = 0;
                let mut failed_count: usize = 0;
                for item in items {
                    match item {
                        RealiseItem::Drv(idx) => {
                            let outputs = match drv_results[idx].take().expect("unique drv idx") {
                                Ok(v) => v,
                                Err(e) if opts.keep_going => {
                                    let _ = report_error(&e);
                                    combined_exit = combine_build_exit_codes(
                                        combined_exit,
                                        exit_code_for_error(&e),
                                    );
                                    failed_count += 1;
                                    continue;
                                }
                                Err(e) => return Err(e),
                            };
                            for (_name, out_sp) in outputs {
                                if let Some(ref root_base) = add_root {
                                    let link = numbered_link(root_base, link_idx);
                                    link_idx += 1;
                                    if indirect {
                                        rt.add_perm_root(&out_sp, &link)?;
                                    } else {
                                        atomic_symlink(&rt.local_store.real_path(&out_sp), &link)?;
                                    }
                                }
                                println!("{}", out_sp.to_absolute_path());
                            }
                        }
                        RealiseItem::Opaque(sp) => {
                            if let Err(e) = rt.realize_store_path(&sp) {
                                if opts.keep_going {
                                    let _ = report_error(&e);
                                    combined_exit = combine_build_exit_codes(
                                        combined_exit,
                                        exit_code_for_error(&e),
                                    );
                                    failed_count += 1;
                                    continue;
                                }
                                return Err(e);
                            }
                            if let Some(ref root_base) = add_root {
                                let link = numbered_link(root_base, link_idx);
                                link_idx += 1;
                                if indirect {
                                    rt.add_perm_root(&sp, &link)?;
                                } else {
                                    atomic_symlink(&rt.local_store.real_path(&sp), &link)?;
                                }
                            }
                            println!("{}", sp.to_absolute_path());
                        }
                    }
                }
                if failed_count > 0 {
                    return Err(RnixError::combined_build_failure(combined_exit, failed_count));
                }
            }
        }
        "add" | "add-fixed" => {
            let algo = hash_algo
                .as_deref()
                .map(|s| s.parse::<HashAlgo>())
                .transpose()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?
                .unwrap_or(HashAlgo::Sha256);
            let is_recursive = op == "add" || recursive;
            for path_str in &positionals {
                let sp = add_path_to_local_store(&rt, Path::new(path_str), None, is_recursive, algo)?;
                println!("{}", sp.to_absolute_path());
            }
        }
        "query" => match query_kind.as_str() {
            "roots" => {
                for (link, sp) in rt.local_store.find_roots()? {
                    println!("{} -> {}", link.display(), sp.to_absolute_path());
                }
            }
            "outputs" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    let drv = rt.tokio_rt.block_on(rt.store_io.scheduler.load_derivation(&sp))?;
                    for out in drv.outputs().store_paths() {
                        println!("{}", out.to_absolute_path());
                    }
                }
            }
            "references" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    if let Some(rec) = rt.local_store.db.query_path_info(&sp)? {
                        for r in rec.references {
                            println!("{}", r.to_absolute_path());
                        }
                    }
                }
            }
            "requisites" => {
                let sps: Vec<StorePath> = positionals
                    .iter()
                    .map(|p| rt.parse_store_path_arg(p))
                    .collect::<io::Result<_>>()?;
                for r in rt.local_store.db.query_requisites(&sps)? {
                    println!("{}", r.to_absolute_path());
                }
            }
            "referrers" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    for r in rt.local_store.db.query_referrers(&sp)? {
                        println!("{}", r.to_absolute_path());
                    }
                }
            }
            "referrers-closure" => {
                let mut visited = BTreeSet::new();
                let mut queue: std::collections::VecDeque<StorePath> = positionals
                    .iter()
                    .map(|p| rt.parse_store_path_arg(p))
                    .collect::<io::Result<_>>()?;
                while let Some(cur) = queue.pop_front() {
                    if !visited.insert(cur.clone()) {
                        continue;
                    }
                    for r in rt.local_store.db.query_referrers(&cur)? {
                        queue.push_back(r);
                    }
                }
                for p in visited {
                    println!("{}", p.to_absolute_path());
                }
            }
            "deriver" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    if let Some(rec) = rt.local_store.db.query_path_info(&sp)? {
                        match rec.deriver {
                            Some(d) => println!("{}", d.to_absolute_path()),
                            None => println!("unknown-deriver"),
                        }
                    }
                }
            }
            "valid-derivers" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    for d in rt.local_store.db.query_valid_derivers(&sp)? {
                        println!("{}", d.to_absolute_path());
                    }
                }
            }
            "hash" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    if let Some(rec) = rt.local_store.db.query_path_info(&sp)? {
                        println!("sha256:{}", nixbase32::encode(&rec.nar_sha256));
                    }
                }
            }
            "size" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    if let Some(rec) = rt.local_store.db.query_path_info(&sp)? {
                        println!("{}", rec.nar_size);
                    }
                }
            }
            "tree" => {
                for p in &positionals {
                    let sp = rt.parse_store_path_arg(p)?;
                    let mut seen = BTreeSet::new();
                    print_store_tree(&rt, &sp, "", &mut seen)?;
                }
            }
            "graph" => {
                println!("digraph G {{");
                let sps: Vec<StorePath> = positionals
                    .iter()
                    .map(|p| rt.parse_store_path_arg(p))
                    .collect::<io::Result<_>>()?;
                for sp in rt.local_store.db.query_requisites(&sps)? {
                    if let Some(rec) = rt.local_store.db.query_path_info(&sp)? {
                        for r in rec.references {
                            println!("  \"{}\" -> \"{}\";", sp, r);
                        }
                    }
                }
                println!("}}");
            }
            "binding" => {
                if positionals.len() < 2 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--binding requires <attr> <drv>",
                    ));
                }
                let attr = &positionals[0];
                let sp = rt.parse_store_path_arg(&positionals[1])?;
                let drv = rt.tokio_rt.block_on(rt.store_io.scheduler.load_derivation(&sp))?;
                if let Some(v) = drv.environment().get(attr) {
                    println!("{}", String::from_utf8_lossy(v));
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("derivation '{sp}' has no environment binding '{attr}'"),
                    ));
                }
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("unsupported nix-store --query mode '{other}'"),
                ));
            }
        },
        "gc" => {
            if query_kind == "gc-roots" {
                for (link, sp) in rt.local_store.find_roots()? {
                    println!("{} -> {}", link.display(), sp.to_absolute_path());
                }
                return Ok(());
            }
            let action = match query_kind.as_str() {
                "gc-live" => GcAction::ReturnLive,
                "gc-dead" => GcAction::ReturnDead,
                _ => GcAction::DeleteDead,
            };
            let res = rt.collect_garbage(action, &[], 0)?;
            for p in &res.paths {
                println!("{}", p.to_absolute_path());
            }
            if action == GcAction::DeleteDead {
                eprintln!(
                    "{} store paths deleted, {:.2} MiB freed",
                    res.paths.len(),
                    res.bytes_freed as f64 / (1024.0 * 1024.0)
                );
            }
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
            eprintln!(
                "{} store paths deleted, {:.2} MiB freed",
                res.paths.len(),
                res.bytes_freed as f64 / (1024.0 * 1024.0)
            );
        }
        "optimise" => {
            if let Some(res) = rt.optimise_store()? {
                eprintln!(
                    "{:.2} MiB freed by hard-linking {} files",
                    res.bytes_saved as f64 / (1024.0 * 1024.0),
                    res.files_deduplicated
                );
            }
        }
        "verify" => {
            rt.verify_store(check_contents)?;
        }
        "sign" => {
            let kf = key_file.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--sign-path requires -k <key-file>")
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
        }
        "print-env" => {
            let p = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--print-env requires a .drv path")
            })?;
            let sp = rt.parse_store_path_arg(p)?;
            let drv = rt.tokio_rt.block_on(rt.store_io.scheduler.load_derivation(&sp))?;
            for (k, v) in drv.environment() {
                println!(
                    "export {}={}",
                    k,
                    shell_quote(&String::from_utf8_lossy(v))
                );
            }
        }
        "read-log" => {
            for p in &positionals {
                let sp = rt.parse_store_path_arg(p)?;
                let log_dir = rt.config.log_dir.join("drvs");
                let b32 = nixbase32::encode(sp.digest());
                let cand = log_dir.join(&b32[..2]).join(format!("{}.bz2", &b32[2..]));
                if cand.exists() {
                    let data = std::fs::read(&cand)?;
                    io::stdout().write_all(&data)?;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("build log of '{}' is not available", sp.to_absolute_path()),
                    ));
                }
            }
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported nix-store operation '{other}'"),
            ));
        }
    }

    Ok(())
}

fn read_trimmed_line(reader: &mut impl io::BufRead) -> io::Result<Option<String>> {
    let mut buf = String::new();
    let n = reader.read_line(&mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(buf.trim_end_matches(['\r', '\n']).to_string()))
}

fn read_required_line(reader: &mut impl io::BufRead, field: &str) -> io::Result<String> {
    read_trimmed_line(reader)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("unexpected EOF while reading {field}"),
        )
    })
}

/// Parse Nix path registration records from `nix-store --load-db` or `--register-validity` stdin.
fn parse_validity_records(
    mut reader: impl io::BufRead,
    store_dir: &Path,
    hash_given: bool,
    sigs_given: bool,
) -> io::Result<Vec<rnix_local_store::db::DbPathRecord>> {
    let mut records = Vec::new();
    loop {
        let Some(path_line) = read_trimmed_line(&mut reader)? else {
            break;
        };
        let path_str = path_line.trim();
        if path_str.is_empty() {
            continue;
        }
        let store_path = StorePath::from_absolute_path(path_str.as_bytes()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid store path '{path_str}': {e}"),
            )
        })?;

        let (nar_sha256, nar_size) = if hash_given {
            let hash_line = read_required_line(&mut reader, "NAR hash")?;
            let hash_str = hash_line.trim();
            let nix_hash = NixHash::from_str(hash_str, Some(HashAlgo::Sha256)).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid SHA-256 hash '{hash_str}' for {store_path}: {e}"),
                )
            })?;
            let NixHash::Sha256(digest) = nix_hash else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected sha256 hash for {store_path}"),
                ));
            };
            let size_line = read_required_line(&mut reader, "NAR size")?;
            let size_str = size_line.trim();
            let nar_size = size_str.parse::<u64>().map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid NAR size '{size_str}' for {store_path}: {e}"),
                )
            })?;
            (digest, nar_size)
        } else {
            let disk_path = store_dir.join(store_path.to_string());
            let scan = snix_store::nar::scan_and_hash_path_sync(
                &disk_path,
                &[],
                snix_store::nar::DiskExtraHash::None,
            )?;
            (scan.nar_sha256, scan.nar_size)
        };

        let deriver_line = read_required_line(&mut reader, "deriver")?;
        let deriver_str = deriver_line.trim();
        let deriver = if deriver_str.is_empty() {
            None
        } else {
            Some(
                StorePath::from_absolute_path(deriver_str.as_bytes()).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid deriver path '{deriver_str}': {e}"),
                    )
                })?,
            )
        };

        let nr_refs_line = read_required_line(&mut reader, "reference count")?;
        let nr_refs_str = nr_refs_line.trim();
        let nr_refs = nr_refs_str.parse::<usize>().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid reference count '{nr_refs_str}' for {store_path}: {e}"),
            )
        })?;
        let mut references = Vec::with_capacity(nr_refs);
        let mut seen_refs = std::collections::HashSet::with_capacity(nr_refs);
        for _ in 0..nr_refs {
            let ref_line = read_required_line(&mut reader, "reference path")?;
            let ref_str = ref_line.trim();
            let ref_sp = StorePath::from_absolute_path(ref_str.as_bytes()).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid reference path '{ref_str}': {e}"),
                )
            })?;
            if seen_refs.insert(ref_sp.clone()) {
                references.push(ref_sp);
            }
        }

        let mut signatures = Vec::new();
        if sigs_given {
            let nr_sigs_line = read_required_line(&mut reader, "signature count")?;
            let nr_sigs_str = nr_sigs_line.trim();
            let nr_sigs = nr_sigs_str.parse::<usize>().map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid signature count '{nr_sigs_str}' for {store_path}: {e}"),
                )
            })?;
            for _ in 0..nr_sigs {
                let sig_line = read_required_line(&mut reader, "signature")?;
                let sig_str = sig_line.trim();
                let sig =
                    nix_compat::narinfo::Signature::<String>::parse(sig_str).map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("invalid signature '{sig_str}': {e}"),
                        )
                    })?;
                signatures.push(sig);
            }
        }

        records.push(rnix_local_store::db::DbPathRecord {
            store_path,
            nar_sha256,
            nar_size,
            registration_time: 0,
            deriver,
            ultimate: false,
            signatures,
            ca: None,
            references,
        });
    }
    Ok(records)
}

/// `nix-hash` drop-in CLI.
pub fn run_nix_hash(args: &[String]) -> io::Result<()> {
    let mut explicit_algo: Option<HashAlgo> = None;
    let mut flat = false;
    let mut fmt = "base16";
    let mut convert_to: Option<&str> = None;
    let mut truncate = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--type" => {
                i += 1;
                let t = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--type requires md5|sha1|sha256|sha512")
                })?;
                let parsed = t
                    .parse::<HashAlgo>()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
                explicit_algo = Some(parsed);
            }
            "--flat" => flat = true,
            "--base32" => fmt = "base32",
            "--base16" => fmt = "base16",
            "--base64" => fmt = "base64",
            "--sri" => fmt = "sri",
            "--to-base16" => convert_to = Some("base16"),
            "--to-base32" => convert_to = Some("base32"),
            "--to-base64" => convert_to = Some("base64"),
            "--to-sri" => convert_to = Some("sri"),
            "--truncate" => truncate = true,
            "-h" | "--help" => {
                println!(
                    "Usage: nix-hash [--type md5|sha1|sha256|sha512] [--flat] [--base16|--base32|--base64|--sri] [--to-base16|--to-base32|--to-base64|--to-sri] PATHS..."
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if let Some(target_fmt) = convert_to {
        for h_str in &positionals {
            let hash = NixHash::from_str(h_str, explicit_algo)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid hash '{h_str}': {e}")))?;
            println!("{}", format_nix_hash(&hash, target_fmt, truncate));
        }
        return Ok(());
    }

    let algo = explicit_algo.unwrap_or(HashAlgo::Md5);
    for p_str in &positionals {
        let hash = compute_path_hash(Path::new(p_str), flat, algo)?;
        println!("{}", format_nix_hash(&hash, fmt, truncate));
    }
    Ok(())
}

/// `nix-env` drop-in CLI (profile generation management + `--set`, `-i`/`-iA`, `-e`, `-q`).
pub fn run_nix_env(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut profile: Option<PathBuf> = None;
    let mut file: Option<PathBuf> = None;
    let mut action: Option<String> = None;
    let mut by_attr = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-p" | "--profile" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    profile = Some(PathBuf::from(p));
                }
            }
            "-f" | "--file" => {
                i += 1;
                if let Some(f) = args.get(i) {
                    file = Some(PathBuf::from(f));
                }
            }
            "--set" => action = Some("set".into()),
            "--list-generations" => action = Some("list-generations".into()),
            "--switch-generation" | "-G" => action = Some("switch-generation".into()),
            "--rollback" => action = Some("rollback".into()),
            "--delete-generations" => action = Some("delete-generations".into()),
            "-i" | "--install" => action = Some("install".into()),
            "-iA" => {
                action = Some("install".into());
                by_attr = true;
            }
            "-A" | "--attr" => by_attr = true,
            "-e" | "--uninstall" => action = Some("uninstall".into()),
            "-q" | "--query" => action = Some("query".into()),
            "-h" | "--help" => {
                println!(
                    "Usage: nix-env [-p profile] [--set path | --list-generations | --switch-generation N | --rollback | --delete-generations spec | -iA attr]"
                );
                return Ok(());
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let cfg = opts.build_config()?;
    let profile_path = profile.unwrap_or_else(|| {
        let user = std::env::var("USER").unwrap_or_else(|_| "root".into());
        if user == "root" {
            cfg.state_dir.join("profiles/default")
        } else {
            cfg.state_dir
                .join("profiles/per-user")
                .join(user)
                .join("profile")
        }
    });

    match action.as_deref() {
        Some("set") => {
            let target = positionals.first().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "nix-env --set requires a path")
            })?;
            let resolved_target = if StorePath::from_absolute_path(target.as_bytes()).is_ok() {
                PathBuf::from(target)
            } else {
                std::fs::canonicalize(target).unwrap_or_else(|_| PathBuf::from(target))
            };
            let resolved_target_str = resolved_target.to_string_lossy();
            if opts.store_override.is_some()
                && let Ok(target_sp) = StorePath::from_absolute_path(resolved_target_str.as_bytes())
            {
                let default_cfg = rnix_local_store::config::FullNixConfig::load_default();
                let target_entry = target_sp.to_string();
                let mut copied_from_local = false;

                if default_cfg.store_dir != cfg.store_dir
                    && default_cfg.store_dir.join(&target_entry).symlink_metadata().is_ok()
                {
                    rnix_local_store::copy_closure_between_stores(
                        &default_cfg.store_dir,
                        &default_cfg.state_dir,
                        &cfg.store_dir,
                        &cfg.state_dir,
                        std::slice::from_ref(&target_sp),
                    )?;
                    copied_from_local = true;
                } else {
                    for sub in &cfg.substituters {
                        let (cand_store, cand_state) = if sub == "auto" || sub.starts_with("auto?")
                        {
                            (default_cfg.store_dir.clone(), default_cfg.state_dir.clone())
                        } else if sub.starts_with("local?")
                            || sub.starts_with('/')
                            || sub.starts_with("file://")
                        {
                            let mut src_cfg = cfg.clone();
                            crate::runtime::apply_store_uri_to_config(sub, &mut src_cfg);
                            (src_cfg.store_dir, src_cfg.state_dir)
                        } else {
                            continue;
                        };
                        if cand_store != cfg.store_dir
                            && cand_store.join(&target_entry).symlink_metadata().is_ok()
                        {
                            rnix_local_store::copy_closure_between_stores(
                                &cand_store,
                                &cand_state,
                                &cfg.store_dir,
                                &cfg.state_dir,
                                std::slice::from_ref(&target_sp),
                            )?;
                            copied_from_local = true;
                            break;
                        }
                    }
                }

                if !copied_from_local
                    && cfg.store_dir.join(&target_entry).symlink_metadata().is_err()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "store path '{}' not found in destination store '{}' or local source store",
                            target_sp.to_absolute_path(),
                            cfg.store_dir.display()
                        ),
                    ));
                }
            }
            let generation = profiles::create_generation(&profile_path, &resolved_target)?;
            eprintln!(
                "created generation {} -> {}",
                generation.number,
                generation.target.display()
            );
        }
        Some("list-generations") => {
            for g in profiles::list_generations(&profile_path)? {
                let cur = if g.current { "   (current)" } else { "" };
                println!(
                    "{:>4}   {}{}",
                    g.number,
                    format_nix_timestamp(g.created_unix as i64),
                    cur
                );
            }
        }
        Some("switch-generation") => {
            let num: u64 = positionals
                .first()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--switch-generation requires a number")
                })?
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid generation number"))?;
            let g = profiles::switch_generation(&profile_path, num)?;
            eprintln!("switching profile '{}' to generation {}", profile_path.display(), g.number);
        }
        Some("rollback") => {
            let g = profiles::rollback(&profile_path)?;
            eprintln!("switching profile '{}' to generation {}", profile_path.display(), g.number);
        }
        Some("delete-generations") => {
            let specs: Vec<String> = if positionals.is_empty() {
                vec!["old".to_string()]
            } else {
                positionals.clone()
            };
            let deleted = profiles::delete_generations(&profile_path, &specs)?;
            for num in deleted {
                eprintln!("removing profile version {num}");
            }
        }
        Some("install") => {
            let rt = RnixRuntime::new(&opts)?;
            let src_file = file
                .map(|f| format!("import {}", f.display()))
                .unwrap_or_else(|| "import <nixpkgs> {}".to_string());
            for item in &positionals {
                let attr = if by_attr { Some(item.as_str()) } else { None };
                let res = rt.evaluate_expression(
                    &src_file,
                    None,
                    attr,
                    &opts,
                    true,
                    EvalOutputMode::ExtractDrvPaths,
                )?;
                if !res.errors.is_empty() {
                    return Err(format_eval_errors(&res));
                }
                let json_str = value_as_string(&res.value.unwrap())?;
                let drvs: Vec<String> = serde_json::from_str(&json_str)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                for drv_s in drvs {
                    let drv_sp = StorePath::from_absolute_path(drv_s.as_bytes())
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    let outs = rt.realize_drv(&drv_sp, None, false)?;
                    if let Some((_, out_sp)) = outs.first() {
                        let generation = profiles::create_generation(
                            &profile_path,
                            &rt.local_store.real_path(out_sp),
                        )?;
                        eprintln!(
                            "installed {} as generation {}",
                            out_sp.to_absolute_path(),
                            generation.number
                        );
                    }
                }
            }
        }
        Some("query") => {
            if let Ok(target) = std::fs::read_link(&profile_path) {
                println!("{}", target.display());
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "nix-env: please specify an operation (--set, --list-generations, --switch-generation, --rollback, --delete-generations, -iA, -q)",
            ));
        }
    }
    Ok(())
}

/// `nix-shell` drop-in CLI.
pub fn run_nix_shell(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut packages: Vec<String> = Vec::new();
    let mut run_cmd: Option<String> = None;
    let mut pure = false;
    let mut attr: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-p" | "--packages" => {
                i += 1;
                while i < args.len() && !args[i].starts_with('-') {
                    packages.push(args[i].clone());
                    i += 1;
                }
                continue;
            }
            "--run" | "--command" => {
                i += 1;
                if let Some(c) = args.get(i) {
                    run_cmd = Some(c.clone());
                }
            }
            "--pure" => pure = true,
            "-A" | "--attr" => {
                i += 1;
                if let Some(a) = args.get(i) {
                    attr = Some(a.clone());
                }
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    let (expr, src_path) = if !packages.is_empty() {
        let pkg_list = packages
            .iter()
            .map(|p| format!("pkgs.{p}"))
            .collect::<Vec<_>>()
            .join(" ");
        (
            format!("let pkgs = import <nixpkgs> {{}}; in pkgs.mkShell {{ buildInputs = [ {pkg_list} ]; }}"),
            None,
        )
    } else if let Some(f) = positionals.first() {
        let p = PathBuf::from(f);
        (std::fs::read_to_string(&p)?, Some(p))
    } else if Path::new("shell.nix").exists() {
        (std::fs::read_to_string("shell.nix")?, Some(PathBuf::from("shell.nix")))
    } else if Path::new("default.nix").exists() {
        (std::fs::read_to_string("default.nix")?, Some(PathBuf::from("default.nix")))
    } else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "nix-shell: no shell.nix, default.nix, or -p packages specified",
        ));
    };

    let res = rt.evaluate_expression(
        &expr,
        src_path,
        attr.as_deref(),
        &opts,
        true,
        EvalOutputMode::ExtractDrvPaths,
    )?;
    if !res.errors.is_empty() {
        return Err(format_eval_errors(&res));
    }
    let json_str = value_as_string(&res.value.unwrap())?;
    let drvs: Vec<String> = serde_json::from_str(&json_str)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut path_dirs: Vec<String> = Vec::new();
    let mut extra_env: BTreeMap<String, String> = BTreeMap::new();
    for drv_s in drvs {
        let drv_sp = StorePath::from_absolute_path(drv_s.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let drv = rt
            .tokio_rt
            .block_on(rt.store_io.scheduler.load_derivation(&drv_sp))?;
        for (in_drv, outs) in drv.input_derivations() {
            let req: Vec<_> = outs.iter().cloned().collect();
            let built = rt.realize_drv(in_drv, Some(&req), false)?;
            for (_, out_sp) in built {
                let bin_dir = rt.local_store.real_path(&out_sp).join("bin");
                if bin_dir.is_dir() {
                    path_dirs.push(bin_dir.to_string_lossy().into_owned());
                }
            }
        }
        for (k, v) in drv.environment() {
            if !matches!(k.as_str(), "builder" | "out" | "outputs" | "system") {
                extra_env.insert(k.clone(), String::from_utf8_lossy(v).into_owned());
            }
        }
    }

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut cmd = Command::new(&shell);
    if pure {
        cmd.env_clear();
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let existing_path = if pure {
        String::new()
    } else {
        std::env::var("PATH").unwrap_or_default()
    };
    if !path_dirs.is_empty() {
        let joined = if existing_path.is_empty() {
            path_dirs.join(":")
        } else {
            format!("{}:{existing_path}", path_dirs.join(":"))
        };
        cmd.env("PATH", joined);
    }
    if let Some(script) = run_cmd {
        cmd.arg("-c").arg(script);
    }
    let status = cmd.status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// `nix-prefetch-url` drop-in CLI.
pub fn run_nix_prefetch_url(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut unpack = false;
    let mut executable = false;
    let mut print_path = false;
    let mut hash_algo = HashAlgo::Sha256;
    let mut name: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "--unpack" => unpack = true,
            "--executable" => executable = true,
            "--print-path" => print_path = true,
            "--name" => {
                i += 1;
                if let Some(n) = args.get(i) {
                    name = Some(n.clone());
                }
            }
            "--type" => {
                i += 1;
                let t = args.get(i).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--type requires md5|sha1|sha256|sha512",
                    )
                })?;
                hash_algo = t
                    .parse()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
            }
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let url_str = positionals.first().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: nix-prefetch-url [--unpack] [--executable] [--print-path] [--type ALGO] <url>",
        )
    })?;
    let url = Url::parse(url_str)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid url '{url_str}': {e}")))?;

    let sp_name = name.unwrap_or_else(|| {
        url.path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .unwrap_or("source")
            .to_string()
    });
    let sp_name_buf = sp_name
        .parse::<nix_compat::store_path::StorePathNameBuf>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;

    let rt = RnixRuntime::new(&opts)?;
    let (sp, _meta, actual_hash) = rt
        .tokio_rt
        .block_on(async {
            if unpack {
                rt.store_io
                    .scheduler
                    .fetcher
                    .ingest_tarball_with_algo(sp_name_buf.as_name(), url, hash_algo)
                    .await
            } else {
                rt.store_io
                    .scheduler
                    .fetcher
                    .ingest_url_with_algo(sp_name_buf.as_name(), url, hash_algo, executable)
                    .await
            }
        })
        .map_err(|e| io::Error::other(e.to_string()))?;

    println!("{}", nixbase32::encode(actual_hash.digest_as_bytes()));
    if print_path {
        println!("{}", sp.to_absolute_path());
    }
    Ok(())
}

/// `nix-collect-garbage` drop-in CLI.
pub fn run_nix_collect_garbage(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut delete_old = false;
    let mut older_than: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if try_parse_common_flag(args, &mut i, &mut opts)? {
            continue;
        }
        match args[i].as_str() {
            "-d" | "--delete-old" => delete_old = true,
            "--delete-older-than" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    older_than = Some(s.clone());
                }
            }
            _ => {}
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    if delete_old || older_than.is_some() {
        let spec = vec![older_than.unwrap_or_else(|| "old".to_string())];
        let prof_root = rt.config.state_dir.join("profiles");
        if prof_root.exists() {
            for entry in std::fs::read_dir(&prof_root)? {
                let p = entry?.path();
                if p.is_symlink() {
                    let _ = profiles::delete_generations(&p, &spec);
                }
            }
        }
    }

    let res = rt.collect_garbage(GcAction::DeleteDead, &[], 0)?;
    eprintln!(
        "{} store paths deleted, {:.2} MiB freed",
        res.paths.len(),
        res.bytes_freed as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

/// `nix-copy-closure` drop-in CLI (supports local binary cache `file://` and HTTP substituters).
pub fn run_nix_copy_closure(args: &[String]) -> io::Result<()> {
    let mut opts = CommonOpts::default();
    let mut from_uri: Option<String> = None;
    let mut to_uri: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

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
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    let rt = RnixRuntime::new(&opts)?;
    if let Some(from) = from_uri {
        let url = Url::parse(&from)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid --from '{from}': {e}")))?;
        for p in &positionals {
            let sp = rt.parse_store_path_arg(p)?;
            rt.tokio_rt
                .block_on(rt.store_io.scheduler.fetcher.fetch_closure_metadata(&url, &sp))
                .map_err(|e| io::Error::other(e.to_string()))?;
            println!("{}", sp.to_absolute_path());
        }
    } else if let Some(to) = to_uri {
        let dest_dir = to.strip_prefix("file://").unwrap_or(&to);
        export_closure_to_binary_cache(&rt, Path::new(dest_dir), &positionals)?;
    }
    Ok(())
}

/// `nix-channel` drop-in CLI.
pub fn run_nix_channel(args: &[String]) -> io::Result<()> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let channels_file = PathBuf::from(&home).join(".nix-channels");
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("--list");

    let mut entries: Vec<(String, String)> = if channels_file.exists() {
        std::fs::read_to_string(&channels_file)?
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                Some((parts.next()?.to_string(), parts.next()?.to_string()))
            })
            .collect()
    } else {
        vec![]
    };

    match cmd {
        "--list" => {
            for (url, name) in &entries {
                println!("{name} {url}");
            }
        }
        "--add" => {
            if args.len() < 3 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: nix-channel --add <url> <name>",
                ));
            }
            let url = &args[1];
            let name = &args[2];
            entries.retain(|(_, n)| n != name);
            entries.push((url.clone(), name.clone()));
            let out: String = entries.iter().map(|(u, n)| format!("{u} {n}\n")).collect();
            std::fs::write(&channels_file, out)?;
        }
        "--remove" => {
            if args.len() < 2 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: nix-channel --remove <name>",
                ));
            }
            let name = &args[1];
            entries.retain(|(_, n)| n != name);
            let out: String = entries.iter().map(|(u, n)| format!("{u} {n}\n")).collect();
            std::fs::write(&channels_file, out)?;
        }
        "--update" => {
            let rt = RnixRuntime::new(&CommonOpts::default())?;
            let filter: Option<&str> = args.get(1).map(|s| s.as_str());
            for (url_str, name) in &entries {
                if let Some(f) = filter
                    && f != name
                {
                    continue;
                }
                let url = Url::parse(url_str)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
                let sp_name: nix_compat::store_path::StorePathNameBuf = name
                    .parse()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;
                let (sp, _) = rt
                    .tokio_rt
                    .block_on(rt.store_io.scheduler.fetcher.ingest_and_persist_metadata(
                        sp_name.as_name(),
                        Fetch::Tarball {
                            url,
                            exp_nar_sha256: None,
                        },
                    ))
                    .map_err(|e| io::Error::other(e.to_string()))?;
                eprintln!("unpacked channel '{name}' -> {}", sp.to_absolute_path());
            }
        }
        _ => {
            println!("Usage: nix-channel [--add url name | --remove name | --list | --update [name]]");
        }
    }
    Ok(())
}

// === Shared helpers ===

pub fn load_nix_inputs(
    positionals: &[String],
    expr_mode: bool,
) -> io::Result<Vec<(String, Option<PathBuf>)>> {
    if expr_mode {
        if positionals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "-E requires at least one Nix expression",
            ));
        }
        Ok(positionals.iter().map(|e| (e.clone(), None)).collect())
    } else if positionals.is_empty() {
        let p = PathBuf::from("default.nix");
        let code = std::fs::read_to_string(&p)?;
        Ok(vec![(code, Some(p))])
    } else {
        let mut out = Vec::with_capacity(positionals.len());
        for p_str in positionals {
            if p_str == "-" {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                out.push((buf, None));
            } else {
                let mut p = PathBuf::from(p_str);
                if p.is_dir() {
                    p.push("default.nix");
                }
                let code = std::fs::read_to_string(&p)?;
                out.push((code, Some(p)));
            }
        }
        Ok(out)
    }
}

pub fn numbered_link(base: &Path, idx: usize) -> PathBuf {
    if idx == 0 {
        base.to_path_buf()
    } else {
        PathBuf::from(format!("{}-{}", base.display(), idx + 1))
    }
}

pub fn add_path_to_local_store(
    rt: &RnixRuntime,
    src: &Path,
    name_override: Option<&str>,
    recursive: bool,
    algo: HashAlgo,
) -> io::Result<StorePath> {
    let mode = if recursive {
        FsHashMode::Recursive
    } else {
        FsHashMode::Flat
    };
    add_path_to_local_store_with_mode(rt, src, name_override, mode, algo)
}

pub fn add_path_to_local_store_with_mode(
    rt: &RnixRuntime,
    src: &Path,
    name_override: Option<&str>,
    mode: FsHashMode,
    algo: HashAlgo,
) -> io::Result<StorePath> {
    let file_name = name_override
        .map(String::from)
        .or_else(|| src.file_name().and_then(|s| s.to_str()).map(String::from))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no basename"))?;
    let sp_name = StorePathName::from_str(&file_name)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid name '{file_name}': {e}")))?;

    rt.tokio_rt.block_on(async {
        let extra_req = match mode {
            FsHashMode::Flat => snix_store::nar::DiskExtraHash::Flat(algo),
            FsHashMode::Recursive if algo != HashAlgo::Sha256 => {
                snix_store::nar::DiskExtraHash::Recursive(algo)
            }
            FsHashMode::Recursive => snix_store::nar::DiskExtraHash::None,
            FsHashMode::Git => snix_store::nar::DiskExtraHash::Git(algo),
        };
        let scan = snix_store::nar::scan_and_hash_path(src.to_path_buf(), vec![], extra_req).await?;
        let nar_size = scan.nar_size;
        let nar_sha256 = scan.nar_sha256;

        let (ca_hash, store_path) = match mode {
            FsHashMode::Recursive => {
                let h = scan.extra_hash.unwrap_or(NixHash::Sha256(nar_sha256));
                let sp = build_ca_path(
                    sp_name,
                    true,
                    &h,
                    std::iter::empty::<nix_compat::store_path::StorePathRef<'_>>(),
                    false,
                )
                .to_owned();
                (CAHash::Nar(h), sp)
            }
            FsHashMode::Flat => {
                let h = scan.extra_hash.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "flat hash requires a regular file")
                })?;
                let sp = build_ca_path(
                    sp_name,
                    false,
                    &h,
                    std::iter::empty::<nix_compat::store_path::StorePathRef<'_>>(),
                    false,
                )
                .to_owned();
                (CAHash::Flat(h), sp)
            }
            FsHashMode::Git => {
                let h = scan.extra_hash.ok_or_else(|| {
                    io::Error::other("git hash computation returned no digest")
                })?;
                let sp = build_git_ca_path(sp_name, &h).to_owned();
                (CAHash::Git(h), sp)
            }
        };

        let meta = snix_store::path_info::PathMetadata {
            store_path: store_path.clone(),
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca_hash.clone()),
        };

        if rt
            .path_info_service
            .put_from_disk(
                meta,
                src.to_path_buf(),
                snix_store::path_info::DiskTransferMode::Copy,
            )
            .await
            .map_err(io::Error::other)?
            .is_none()
        {
            let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                rt.local_store.blob_engine.clone(),
                rt.local_store.directory_service.clone(),
                src,
                None,
            )
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;

            rt.path_info_service
                .put(PathInfo {
                    store_path: store_path.clone(),
                    node,
                    references: vec![],
                    nar_size,
                    nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(ca_hash),
                })
                .await
                .map_err(io::Error::other)?;
        }

        Ok(store_path)
    })
}

pub fn compute_path_hash(path: &Path, flat: bool, algo: HashAlgo) -> io::Result<NixHash> {
    let mode = if flat {
        FsHashMode::Flat
    } else {
        FsHashMode::Recursive
    };
    compute_path_hash_with_mode(path, mode, algo)
}

pub fn compute_path_hash_with_mode(
    path: &Path,
    mode: FsHashMode,
    algo: HashAlgo,
) -> io::Result<NixHash> {
    compute_fs_hash(path, mode, algo)
}

pub fn format_nix_hash(hash: &NixHash, fmt: &str, truncate: bool) -> String {
    let raw = hash.digest_as_bytes();
    let compressed;
    let slice = if truncate && raw.len() > 20 {
        compressed = compress_hash::<20>(raw);
        &compressed[..]
    } else {
        raw
    };
    match fmt {
        "sri" => format!("{}-{}", hash.algo(), data_encoding::BASE64.encode(slice)),
        "base32" | "nix32" => nixbase32::encode(slice),
        "base64" => data_encoding::BASE64.encode(slice),
        _ => data_encoding::HEXLOWER.encode(slice),
    }
}

struct HashingWriter<W> {
    inner: W,
    hasher: sha2::Sha256,
    bytes: u64,
}

impl<W> HashingWriter<W> {
    fn new(inner: W) -> Self {
        use sha2::Digest;
        Self {
            inner,
            hasher: sha2::Sha256::new(),
            bytes: 0,
        }
    }

    fn finish(self) -> (W, [u8; 32], u64) {
        use sha2::Digest;
        (self.inner, self.hasher.finalize().into(), self.bytes)
    }
}

impl<W: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for HashingWriter<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        use sha2::Digest;
        let this = &mut *self;
        match std::pin::Pin::new(&mut this.inner).poll_write(cx, buf) {
            std::task::Poll::Ready(Ok(n)) => {
                this.hasher.update(&buf[..n]);
                this.bytes += n as u64;
                std::task::Poll::Ready(Ok(n))
            }
            other => other,
        }
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub fn export_closure_to_binary_cache(
    rt: &RnixRuntime,
    dest_dir: &Path,
    path_args: &[String],
) -> io::Result<()> {
    export_closure_to_binary_cache_with_options(rt, dest_dir, path_args, "none", 40, None)
}

pub fn export_closure_to_binary_cache_with_options(
    rt: &RnixRuntime,
    dest_dir: &Path,
    path_args: &[String],
    compression: &str,
    priority: u32,
    secret_key_path: Option<&Path>,
) -> io::Result<()> {
    if compression != "none" && compression != "zstd" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported binary cache compression '{compression}' (expected 'none' or 'zstd')"),
        ));
    }
    let secret_key_text = secret_key_path.map(std::fs::read_to_string).transpose()?;

    std::fs::create_dir_all(dest_dir.join("nar"))?;
    let cache_info = dest_dir.join("nix-cache-info");
    if !cache_info.exists() || priority != 40 {
        std::fs::write(
            &cache_info,
            format!("StoreDir: /nix/store\nWantMassQuery: 1\nPriority: {priority}\n"),
        )?;
    }

    let roots: Vec<StorePath> = path_args
        .iter()
        .map(|p| rt.parse_store_path_arg(p))
        .collect::<io::Result<_>>()?;
    let closure = rt.local_store.db.query_requisites(&roots)?;

    rt.tokio_rt.block_on(async {
        for sp in closure {
            let Some(pi) = rt.local_store.get_metadata(*sp.digest()).await.map_err(io::Error::other)? else {
                continue;
            };
            let nar_b32 = nixbase32::encode(&pi.nar_sha256);
            let hash_part = nixbase32::encode(sp.digest());

            let (nar_rel, file_hash_b32, file_size) = if compression == "zstd" {
                let reader =
                    snix_store::nar::stream_disk_path_as_nar(rt.local_store.real_path(&sp))?;
                let tmp_nar_path = dest_dir.join(format!("nar/.tmp-{hash_part}-{}.nar.zst", std::process::id()));
                let tmp_file = tokio::fs::File::create(&tmp_nar_path).await?;
                let mut hw = HashingWriter::new(tmp_file);
                if let Err(e) = snix_store::decompression::copy_zstd_compressed(reader, &mut hw).await {
                    let _ = tokio::fs::remove_file(&tmp_nar_path).await;
                    return Err(e);
                }
                let (mut file, file_sha, fsize) = hw.finish();
                tokio::io::AsyncWriteExt::flush(&mut file).await?;
                drop(file);
                let fb32 = nixbase32::encode(&file_sha);
                let rel = format!("nar/{fb32}.nar.zst");
                let final_path = dest_dir.join(&rel);
                if final_path.exists() {
                    let _ = tokio::fs::remove_file(&tmp_nar_path).await;
                } else {
                    tokio::fs::rename(&tmp_nar_path, &final_path).await?;
                }
                (rel, fb32, fsize)
            } else {
                let rel = format!("nar/{nar_b32}.nar");
                let nar_path = dest_dir.join(&rel);
                if !nar_path.exists() {
                    let mut reader =
                        snix_store::nar::stream_disk_path_as_nar(rt.local_store.real_path(&sp))?;
                    let mut file = tokio::fs::File::create(&nar_path).await?;
                    tokio::io::copy(&mut reader, &mut file).await?;
                }
                (rel, nar_b32.clone(), pi.nar_size)
            };

            let mut sorted_refs: Vec<StorePath> = pi.references.iter().cloned().collect();
            sorted_refs.sort_by_key(|a| a.to_string());

            let mut narinfo = format!(
                "StorePath: {}\nURL: {}\nCompression: {}\nFileHash: sha256:{}\nFileSize: {}\nNarHash: sha256:{}\nNarSize: {}\n",
                sp.to_absolute_path(),
                nar_rel,
                compression,
                file_hash_b32,
                file_size,
                nar_b32,
                pi.nar_size,
            );
            if !sorted_refs.is_empty() {
                let refs = sorted_refs
                    .iter()
                    .map(|r| r.to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                narinfo.push_str(&format!("References: {refs}\n"));
            }
            if let Some(ref drv) = pi.deriver {
                if drv.name().is_drv() {
                    narinfo.push_str(&format!("Deriver: {}\n", drv));
                } else {
                    narinfo.push_str(&format!("Deriver: {}.drv\n", drv));
                }
            }
            let mut sigs: Vec<String> = pi.signatures.iter().map(|s| s.to_string()).collect();
            if let Some(ref sk_text) = secret_key_text {
                let abs_refs = sorted_refs
                    .iter()
                    .map(|r| r.to_absolute_path())
                    .collect::<Vec<_>>()
                    .join(",");
                let fp = format!(
                    "1;{};sha256:{nar_b32};{};{abs_refs}",
                    sp.to_absolute_path(),
                    pi.nar_size,
                );
                let new_sig = sign_nix_fingerprint(sk_text, fp.as_bytes())?.to_string();
                if !sigs.iter().any(|s| s == &new_sig) {
                    sigs.push(new_sig);
                }
            }
            for sig in &sigs {
                narinfo.push_str(&format!("Sig: {sig}\n"));
            }
            if let Some(ref ca) = pi.ca {
                narinfo.push_str(&format!("CA: {ca}\n"));
            }
            std::fs::write(dest_dir.join(format!("{hash_part}.narinfo")), narinfo)?;
        }
        Ok::<_, io::Error>(())
    })
}

fn print_store_tree(
    rt: &RnixRuntime,
    sp: &StorePath,
    prefix: &str,
    seen: &mut BTreeSet<StorePath>,
) -> io::Result<()> {
    let already = !seen.insert(sp.clone());
    if already {
        println!("{prefix}{} [...]", sp.to_absolute_path());
        return Ok(());
    }
    println!("{prefix}{}", sp.to_absolute_path());
    if let Some(rec) = rt.local_store.db.query_path_info(sp)? {
        let refs: Vec<_> = rec.references.into_iter().filter(|r| r != sp).collect();
        let count = refs.len();
        for (i, r) in refs.into_iter().enumerate() {
            let branch = if i + 1 == count { "└───" } else { "├───" };
            let next_prefix = format!("{prefix}{branch}");
            print_store_tree(rt, &r, &next_prefix, seen)?;
        }
    }
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
