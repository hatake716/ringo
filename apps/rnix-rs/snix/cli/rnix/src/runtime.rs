//! Shared runtime, store initialization, Nix evaluation helpers, and derivation persistence
//! used by all RNIX multi-call commands (`nix`, `nix-build`, `nix-instantiate`, `nix-store`,
//! `nix-env`, `nix-shell`, `nix-hash`, `nix-daemon`, `nixos-rebuild`, etc.).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use clap::Parser;
use nix_compat::derivation::OutputName;
use nix_compat::store_path::StorePath;
use rnix_local_store::LocalNixStore;
use rnix_local_store::config::FullNixConfig;
use snix_build::buildservice::{BuildService, LocalBwrapBuildService, LocalBwrapConfig};
use snix_build_glue::scheduler::SchedulerConfig;
use snix_eval::{EvalIO, EvalMode, Value};
use snix_glue::builtins::{add_derivation_builtins, add_fetcher_builtins, add_import_builtins};
use snix_glue::configure_nix_path;
use snix_glue::snix_io::SnixIO;
use snix_glue::snix_store_io::SnixStoreIO;
use snix_store::pathinfoservice::PathInfoService;
use snix_store::utils::{ServiceUrlsMemory, construct_services};
use url::Url;

/// Common CLI evaluation / store options shared across classic and modern Nix commands.
#[derive(Clone, Debug, Default)]
pub struct CommonOpts {
    pub store_override: Option<String>,
    pub options: Vec<(String, String)>,
    pub nix_path_entries: Vec<String>,
    pub args_expr: Vec<(String, String)>,
    pub args_str: Vec<(String, String)>,
    pub impure: bool,
    pub show_trace: bool,
    pub max_jobs: Option<usize>,
    pub cores: Option<usize>,
    pub keep_failed: bool,
    pub print_build_logs: bool,
    pub override_inputs: BTreeMap<String, String>,
    pub update_inputs: Vec<String>,
    pub no_write_lock_file: bool,
}

impl CommonOpts {
    /// Merge `nix.conf`, env vars, `--store`, and `--option` flags into a [`FullNixConfig`].
    pub fn build_config(&self) -> io::Result<FullNixConfig> {
        let mut cfg = FullNixConfig::load_default();
        for (k, v) in &self.options {
            cfg.set_option(k, v)?;
        }
        if let Some(j) = self.max_jobs {
            cfg.max_jobs = j;
        }
        if let Some(c) = self.cores {
            cfg.cores = c;
        }
        if self.keep_failed {
            cfg.keep_failed = true;
        }
        if let Some(ref s) = self.store_override {
            cfg.store_uri = s.clone();
            apply_store_uri_to_config(s, &mut cfg);
        }
        Ok(cfg)
    }

    /// Build the effective `NIX_PATH` string combining `-I` entries and `$NIX_PATH`.
    pub fn effective_nix_path(&self) -> Option<String> {
        let mut parts: Vec<String> = self.nix_path_entries.clone();
        if let Ok(env_np) = std::env::var("NIX_PATH")
            && !env_np.is_empty()
        {
            parts.push(env_np);
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(":"))
        }
    }
}

/// Parse `--store <uri>` (supporting bare directory path `/tmp/root`, `local?root=/tmp/root`, `auto`, `local`).
pub fn apply_store_uri_to_config(uri: &str, cfg: &mut FullNixConfig) {
    if uri == "auto" || uri == "local" || uri == "daemon" {
        return;
    }
    if let Some(rest) = uri.strip_prefix("local?") {
        for pair in rest.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "root" => {
                        let r = PathBuf::from(v);
                        cfg.store_dir = r.join("nix/store");
                        cfg.state_dir = r.join("nix/var/nix");
                        cfg.log_dir = r.join("nix/var/log/nix");
                    }
                    "store" => cfg.store_dir = PathBuf::from(v),
                    "state" => cfg.state_dir = PathBuf::from(v),
                    "log" => cfg.log_dir = PathBuf::from(v),
                    _ => {}
                }
            }
        }
        return;
    }
    if let Some(path) = uri.strip_prefix("file://") {
        let r = PathBuf::from(path);
        cfg.store_dir = r.join("nix/store");
        cfg.state_dir = r.join("nix/var/nix");
        cfg.log_dir = r.join("nix/var/log/nix");
        return;
    }
    if uri.starts_with('/') || uri.starts_with('.') {
        let r = PathBuf::from(uri);
        cfg.store_dir = r.join("nix/store");
        cfg.state_dir = r.join("nix/var/nix");
        cfg.log_dir = r.join("nix/var/log/nix");
    }
}

/// Live RNIX runtime owning the Tokio runtime, `LocalNixStore`, `LocalBwrapBuildService`, and `SnixStoreIO`.
pub struct RnixRuntime {
    pub tokio_rt: tokio::runtime::Runtime,
    pub config: FullNixConfig,
    pub local_store: Arc<LocalNixStore>,
    pub build_service: Arc<dyn BuildService>,
    pub store_io: Rc<SnixStoreIO>,
}

impl RnixRuntime {
    pub fn new(opts: &CommonOpts) -> io::Result<Self> {
        let config = opts.build_config()?;
        let tokio_rt = tokio::runtime::Runtime::new()?;

        let (blob_engine, directory_service, nar_calculation_service) = tokio_rt
            .block_on(async {
                let (
                    _blob_store,
                    _chunk_store,
                    blob_engine,
                    directory_service,
                    _mem_pi,
                    nar_calculation_service,
                ) = construct_services(ServiceUrlsMemory::parse_from(std::iter::empty::<&str>()))
                    .await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>((
                    blob_engine,
                    directory_service,
                    nar_calculation_service,
                ))
            })
            .map_err(|e| io::Error::other(e.to_string()))?;

        let local_store = Arc::new(LocalNixStore::open(
            config.store_dir.clone(),
            config.state_dir.clone(),
            blob_engine.clone(),
            directory_service.clone(),
            nar_calculation_service.clone(),
        )?);

        let preferred_build_workdir = config.state_dir.join("rnix-builds");
        let build_workdir = if std::fs::create_dir_all(&preferred_build_workdir).is_ok() {
            preferred_build_workdir
        } else {
            std::env::temp_dir().join(format!("rnix-builds-{}", std::process::id()))
        };
        let build_service: Arc<dyn BuildService> = tokio_rt.block_on(async {
            let svc = LocalBwrapBuildService::new(
                build_workdir,
                blob_engine.clone(),
                directory_service.clone(),
                LocalBwrapConfig {
                    concurrent_builds: config.max_jobs,
                    mount_kvm: false,
                    local_store_dir: Some(config.store_dir.clone()),
                    keep_failed: config.keep_failed,
                },
            )
            .await?;
            Ok::<Arc<dyn BuildService>, io::Error>(Arc::new(svc))
        })?;

        let store_io = Rc::new(SnixStoreIO::new(
            blob_engine,
            directory_service,
            local_store.clone() as Arc<dyn PathInfoService>,
            nar_calculation_service,
            build_service.clone(),
            tokio_rt.handle().clone(),
            vec![],
        ));

        let substituters: Vec<Url> = config
            .substituters
            .iter()
            .filter_map(|s| Url::parse(s).ok())
            .collect();
        store_io.scheduler.set_config(SchedulerConfig {
            substituters,
            trusted_public_keys: config.trusted_public_keys.clone(),
            require_sigs: config.require_sigs,
            build_cores: (config.cores > 0).then_some(config.cores),
            print_build_logs: opts.print_build_logs,
        });

        Ok(Self {
            tokio_rt,
            config,
            local_store,
            build_service,
            store_io,
        })
    }

    /// Evaluate a Nix expression (wrapping with `--arg`/`--argstr` auto-calling and optional `-A` attrpath
    /// and optional `--json`/`--xml` formatting inside a single VM).
    pub fn evaluate_expression(
        &self,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_path: Option<&str>,
        opts: &CommonOpts,
        strict: bool,
        output_mode: EvalOutputMode,
    ) -> io::Result<snix_eval::EvaluationResult> {
        let (effective_raw, effective_location) = if !opts.args_expr.is_empty()
            && let Some(ref sp) = source_path
            && sp.exists()
        {
            let canon = std::fs::canonicalize(sp).unwrap_or_else(|_| sp.clone());
            let import_expr = format!("import {}", canon.display());
            let cwd_loc = std::env::current_dir().ok();
            (import_expr, cwd_loc)
        } else {
            (raw_expr.to_string(), source_path)
        };

        let wrapped = wrap_with_autoargs_and_attr(
            &effective_raw,
            attr_path,
            &opts.args_expr,
            &opts.args_str,
            output_mode,
        );

        let io = Rc::new(SnixIO::new(Rc::clone(&self.store_io) as Rc<dyn EvalIO>)) as Rc<dyn EvalIO>;
        let mut eval_builder = snix_eval::Evaluation::builder(io)
            .enable_import()
            .mode(if strict {
                EvalMode::Strict
            } else {
                EvalMode::Lazy
            });
        // Always include impure builtins unless strictly pure flake eval disabled them
        eval_builder = eval_builder.add_builtins(snix_eval::builtins::impure_builtins());
        eval_builder = configure_nix_path(eval_builder, &opts.effective_nix_path());
        eval_builder = add_derivation_builtins(eval_builder, Rc::clone(&self.store_io));
        eval_builder = add_fetcher_builtins(eval_builder, Rc::clone(&self.store_io));
        eval_builder = add_import_builtins(eval_builder, Rc::clone(&self.store_io));

        let eval = eval_builder.build();
        let res = eval.evaluate(&wrapped, effective_location);

        // Persist all instantiated derivations into LocalNixStore so `.drv` files exist on disk!
        self.persist_known_derivations()?;

        Ok(res)
    }

    /// Persist every known derivation in `store_io.scheduler.known_paths` into `LocalNixStore`
    /// in dependency order so `.drv` files exist on disk and in `db.sqlite`.
    pub fn persist_known_derivations(&self) -> io::Result<()> {
        let drvs: Vec<(StorePath, nix_compat::derivation::Derivation)> = {
            let kp = self.store_io.scheduler.known_paths.read();
            kp.get_derivations()
                .map(|(sp, drv)| (sp.to_owned(), drv.clone()))
                .collect()
        };
        if drvs.is_empty() {
            return Ok(());
        }

        // Order derivations so referenced input derivations are registered before dependents
        let drv_map: BTreeMap<StorePath, nix_compat::derivation::Derivation> =
            drvs.into_iter().collect();
        let mut visited = BTreeSet::new();
        let mut ordered = Vec::with_capacity(drv_map.len());
        fn visit(
            sp: &StorePath,
            map: &BTreeMap<StorePath, nix_compat::derivation::Derivation>,
            visited: &mut BTreeSet<StorePath>,
            ordered: &mut Vec<StorePath>,
        ) {
            if !visited.insert(sp.clone()) {
                return;
            }
            if let Some(drv) = map.get(sp) {
                for dep in drv.input_derivations().keys() {
                    if map.contains_key(dep) {
                        visit(dep, map, visited, ordered);
                    }
                }
                ordered.push(sp.clone());
            }
        }
        for sp in drv_map.keys() {
            visit(sp, &drv_map, &mut visited, &mut ordered);
        }

        self.tokio_rt.block_on(async {
            for sp in ordered {
                if self.local_store.has(*sp.digest()).await.unwrap_or(false) {
                    continue;
                }
                let drv = &drv_map[&sp];
                let aterm = drv.as_unverified().to_aterm_bytes();
                let mut refs: Vec<StorePath> = drv.input_sources().iter().cloned().collect();
                refs.extend(drv.input_derivations().keys().cloned());
                let outs: BTreeMap<String, StorePath> = drv
                    .outputs()
                    .iter()
                    .map(|(n, p)| (n.as_str().to_string(), p.clone()))
                    .collect();
                self.local_store
                    .write_derivation(&sp, &aterm, refs, &outs)
                    .await?;
            }
            Ok::<_, io::Error>(())
        })
    }

    /// Realize a derivation `.drv` path (building if necessary) and return its output paths in order.
    pub fn realize_drv(
        &self,
        drv_path: &StorePath,
        requested_outputs: Option<&[OutputName]>,
        check_mode: bool,
    ) -> io::Result<Vec<(OutputName, StorePath)>> {
        self.tokio_rt.block_on(async {
            let drv = self.store_io.scheduler.load_derivation(drv_path).await?;
            let _built = self
                .store_io
                .scheduler
                .realize_derivation_outputs(drv_path, check_mode)
                .await?;
            let mut result = Vec::new();
            match requested_outputs {
                Some(names) if !names.is_empty() => {
                    for name in names {
                        let sp = drv.outputs().get(name).ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                format!("derivation '{drv_path}' has no output '{name}'"),
                            )
                        })?;
                        result.push((name.clone(), sp.clone()));
                    }
                }
                _ => {
                    for (name, sp) in drv.outputs().iter() {
                        result.push((name.clone(), sp.clone()));
                    }
                }
            }
            Ok(result)
        })
    }

    /// Resolve a filesystem path or store path argument to a `StorePath`.
    pub fn parse_store_path_arg(&self, arg: &str) -> io::Result<StorePath> {
        let p = Path::new(arg);
        if let Ok(canon) = std::fs::canonicalize(p) {
            if let Ok(rel) = canon.strip_prefix(self.local_store.store_dir())
                && let Some(first) = rel.components().next()
                && let Ok(sp) = StorePath::from_bytes(first.as_os_str().as_encoded_bytes())
            {
                return Ok(sp);
            }
            if let Ok((sp, _)) = StorePath::from_absolute_path_full(&canon) {
                return Ok(sp);
            }
        }
        if let Ok(rel) = p.strip_prefix(self.local_store.store_dir())
            && let Some(first) = rel.components().next()
            && let Ok(sp) = StorePath::from_bytes(first.as_os_str().as_encoded_bytes())
        {
            return Ok(sp);
        }
        if let Ok((sp, _)) = StorePath::from_absolute_path_full(arg) {
            return Ok(sp);
        }
        StorePath::from_bytes(arg.as_bytes()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("'{arg}' is not a valid store path: {e}"),
            )
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalOutputMode {
    NixValue,
    Json,
    Xml,
    Raw,
    /// Extract derivation `.drv` path(s) from a derivation or list/attrset of derivations.
    ExtractDrvPaths,
}

/// Format an attribute path selector (`a.b."c.d"`) safely onto a base expression.
pub fn format_attr_selector(base: &str, attr_path: &str) -> String {
    let segs = snix_glue::flakes::installable::parse_attr_path(attr_path);
    let mut out = format!("({base})");
    for seg in segs {
        let escaped = serde_json::to_string(&seg).unwrap();
        out.push('.');
        out.push_str(&escaped);
    }
    out
}

/// Wrap an expression with Nix's `--arg`/`--argstr` auto-calling logic (identical to C++ Nix
/// `autoCallFunction`, passing `--arg`/`--argstr` and calling functions with default args),
/// optional `-A` attribute selection, and optional JSON/XML/Raw/DrvPath extraction.
fn wrap_with_autoargs_and_attr(
    raw_expr: &str,
    attr_path: Option<&str>,
    args_expr: &[(String, String)],
    args_str: &[(String, String)],
    output_mode: EvalOutputMode,
) -> String {
    let mut arg_bindings = String::new();
    for (k, expr) in args_expr {
        let k_q = serde_json::to_string(k).unwrap();
        arg_bindings.push_str(&format!("  {k_q} = ({expr});\n"));
    }
    for (k, val) in args_str {
        let k_q = serde_json::to_string(k).unwrap();
        let v_q = serde_json::to_string(val).unwrap();
        arg_bindings.push_str(&format!("  {k_q} = {v_q};\n"));
    }

    let auto_call_needed = !args_expr.is_empty()
        || !args_str.is_empty()
        || attr_path.is_some()
        || matches!(output_mode, EvalOutputMode::ExtractDrvPaths);

    let base_val = if auto_call_needed {
        format!(
            r#"let
  __rnix_args = {{
{arg_bindings}  }};
  __rnix_autoCall = f:
    if builtins.isFunction f then
      let
        formals = builtins.functionArgs f;
      in
        if formals == {{}} then f __rnix_args
        else f (builtins.intersectAttrs formals __rnix_args)
    else f;
  __rnix_raw = (
{raw_expr}
  );
  __rnix_root = __rnix_autoCall __rnix_raw;
in __rnix_root"#
        )
    } else {
        format!("(\n{raw_expr}\n)")
    };

    let selected = match attr_path {
        Some(ap) if !ap.is_empty() => {
            let sel = format_attr_selector(&base_val, ap);
            if !args_expr.is_empty() || !args_str.is_empty() {
                format!(
                    r#"let
  __rnix_args2 = {{
{arg_bindings}  }};
  __rnix_v = ({sel});
in
  if builtins.isFunction __rnix_v then
    let formals = builtins.functionArgs __rnix_v; in
    if formals == {{}} then __rnix_v __rnix_args2
    else __rnix_v (builtins.intersectAttrs formals __rnix_args2)
  else __rnix_v"#
                )
            } else {
                sel
            }
        }
        _ => base_val,
    };

    match output_mode {
        EvalOutputMode::NixValue => selected,
        EvalOutputMode::Json => format!("builtins.toJSON ({selected})"),
        EvalOutputMode::Xml => format!("builtins.toXML ({selected})"),
        EvalOutputMode::Raw => format!("builtins.toString ({selected})"),
        EvalOutputMode::ExtractDrvPaths => format!(
            r#"let
  __rnix_collect = v:
    if builtins.isAttrs v && (v.type or null) == "derivation" && (v ? drvPath) then
      [ (builtins.unsafeDiscardStringContext v.drvPath) ]
    else if builtins.isList v then
      builtins.concatLists (map __rnix_collect v)
    else if builtins.isAttrs v && (v.recurseForDerivations or false) then
      builtins.concatLists (map (k: __rnix_collect v.${{k}}) (builtins.attrNames v))
    else if builtins.isAttrs v && (v ? drvPath) then
      [ (builtins.unsafeDiscardStringContext v.drvPath) ]
    else
      throw "value is not a derivation (type: ${{builtins.typeOf v}})";
in builtins.toJSON (__rnix_collect ({selected}))"#
        ),
    }
}

/// Extract a Rust `String` from an evaluated `Value::String`.
pub fn value_as_string(v: &Value) -> io::Result<String> {
    match v {
        Value::String(s) => Ok(String::from_utf8_lossy(s.as_bytes()).into_owned()),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected string value, got {}", other.type_of()),
        )),
    }
}

/// Format all evaluation errors nicely to stderr and return an `io::Error`.
pub fn format_eval_errors(res: &snix_eval::EvaluationResult) -> io::Error {
    let mut msg = String::new();
    for err in &res.errors {
        msg.push_str(&err.fancy_format_str());
        msg.push('\n');
    }
    if msg.is_empty() {
        msg = "evaluation failed".to_string();
    }
    io::Error::other(msg)
}

/// Parse common Nix CLI flags from `args[idx]`, advancing `idx` when consumed.
/// Returns `Ok(true)` if the flag was consumed as a common option.
pub fn try_parse_common_flag(
    args: &[String],
    idx: &mut usize,
    opts: &mut CommonOpts,
) -> io::Result<bool> {
    let arg = args[*idx].as_str();
    match arg {
        "--store" => {
            *idx += 1;
            let val = args.get(*idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--store requires an argument")
            })?;
            opts.store_override = Some(val.clone());
            *idx += 1;
            Ok(true)
        }
        "--option" => {
            let k = args.get(*idx + 1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--option requires <name> <value>")
            })?;
            let v = args.get(*idx + 2).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--option requires <name> <value>")
            })?;
            opts.options.push((k.clone(), v.clone()));
            *idx += 3;
            Ok(true)
        }
        "-I" | "--include" => {
            *idx += 1;
            let val = args.get(*idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "-I requires a path")
            })?;
            opts.nix_path_entries.push(val.clone());
            *idx += 1;
            Ok(true)
        }
        "--arg" => {
            let k = args.get(*idx + 1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--arg requires <name> <expr>")
            })?;
            let v = args.get(*idx + 2).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--arg requires <name> <expr>")
            })?;
            opts.args_expr.push((k.clone(), v.clone()));
            *idx += 3;
            Ok(true)
        }
        "--argstr" => {
            let k = args.get(*idx + 1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--argstr requires <name> <val>")
            })?;
            let v = args.get(*idx + 2).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--argstr requires <name> <val>")
            })?;
            opts.args_str.push((k.clone(), v.clone()));
            *idx += 3;
            Ok(true)
        }
        "--impure" => {
            opts.impure = true;
            *idx += 1;
            Ok(true)
        }
        "--show-trace" => {
            opts.show_trace = true;
            *idx += 1;
            Ok(true)
        }
        "-j" | "--max-jobs" => {
            *idx += 1;
            let val = args.get(*idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--max-jobs requires a value")
            })?;
            if val == "auto" {
                opts.max_jobs = Some(
                    std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4),
                );
            } else {
                opts.max_jobs = Some(val.parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid -j '{val}'"))
                })?);
            }
            *idx += 1;
            Ok(true)
        }
        "--cores" => {
            *idx += 1;
            let val = args.get(*idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--cores requires a value")
            })?;
            opts.cores = Some(val.parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, format!("invalid --cores '{val}'"))
            })?);
            *idx += 1;
            Ok(true)
        }
        "-K" | "--keep-failed" => {
            opts.keep_failed = true;
            *idx += 1;
            Ok(true)
        }
        "-L" | "--print-build-logs" => {
            opts.print_build_logs = true;
            *idx += 1;
            Ok(true)
        }
        "--override-input" => {
            let k = args.get(*idx + 1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--override-input requires <input> <flakeref>",
                )
            })?;
            let v = args.get(*idx + 2).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--override-input requires <input> <flakeref>",
                )
            })?;
            opts.override_inputs.insert(k.clone(), v.clone());
            *idx += 3;
            Ok(true)
        }
        "--update-input" => {
            *idx += 1;
            let val = args.get(*idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--update-input requires a name")
            })?;
            opts.update_inputs.push(val.clone());
            *idx += 1;
            Ok(true)
        }
        "--no-write-lock-file" | "--no-update-lock-file" => {
            opts.no_write_lock_file = true;
            *idx += 1;
            Ok(true)
        }
        "--extra-experimental-features" => {
            *idx += 1;
            if let Some(v) = args.get(*idx) {
                opts.options
                    .push(("extra-experimental-features".into(), v.clone()));
                *idx += 1;
            }
            Ok(true)
        }
        "--extra-substituters" => {
            *idx += 1;
            if let Some(v) = args.get(*idx) {
                opts.options.push(("extra-substituters".into(), v.clone()));
                *idx += 1;
            }
            Ok(true)
        }
        "--extra-trusted-public-keys" => {
            *idx += 1;
            if let Some(v) = args.get(*idx) {
                opts.options
                    .push(("extra-trusted-public-keys".into(), v.clone()));
                *idx += 1;
            }
            Ok(true)
        }
        // Silently accept common cosmetic / compatibility flags so drop-in scripts never break
        "-v" | "--verbose" | "-Q" | "--quiet" | "--no-warn-dirty" | "--fallback"
        | "--keep-going" | "--refresh" | "--offline" | "--accept-flake-config"
        | "--no-eval-cache" | "--recreate-lock-file" => {
            *idx += 1;
            Ok(true)
        }
        _ => {
            if let Some(rest) = arg.strip_prefix("--store=") {
                opts.store_override = Some(rest.to_string());
                *idx += 1;
                return Ok(true);
            }
            if let Some(rest) = arg.strip_prefix("--extra-experimental-features=") {
                opts.options
                    .push(("extra-experimental-features".into(), rest.to_string()));
                *idx += 1;
                return Ok(true);
            }
            if let Some(rest) = arg.strip_prefix("--extra-substituters=") {
                opts.options
                    .push(("extra-substituters".into(), rest.to_string()));
                *idx += 1;
                return Ok(true);
            }
            if let Some(rest) = arg.strip_prefix("--extra-trusted-public-keys=") {
                opts.options
                    .push(("extra-trusted-public-keys".into(), rest.to_string()));
                *idx += 1;
                return Ok(true);
            }
            Ok(false)
        }
    }
}

/// Sign a Nix binary-cache fingerprint using a Nix secret key string (`<name>:<base64-64bytes>`).
pub fn sign_nix_fingerprint(
    key_text: &str,
    fingerprint: &[u8],
) -> io::Result<nix_compat::narinfo::Signature<String>> {
    use ed25519_dalek::Signer;
    let (key_name, b64) = key_text
        .trim()
        .split_once(':')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid signing key format"))?;
    let raw = data_encoding::BASE64
        .decode(b64.as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid base64 key: {e}")))?;
    if raw.len() != 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected 64-byte ed25519 keypair, got {} bytes", raw.len()),
        ));
    }
    let seed: [u8; 32] = raw[..32].try_into().unwrap();
    let sk = ed25519_dalek::SigningKey::from_bytes(&seed);
    let sig = sk.sign(fingerprint);
    let sig_str = format!("{key_name}:{}", data_encoding::BASE64.encode(&sig.to_bytes()));
    nix_compat::narinfo::Signature::<String>::parse(&sig_str)
        .map_err(|e| io::Error::other(e.to_string()))
}
