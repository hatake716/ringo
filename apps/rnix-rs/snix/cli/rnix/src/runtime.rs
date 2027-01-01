//! Shared runtime, store initialization, Nix evaluation helpers, and derivation persistence
//! used by all RNIX multi-call commands (`nix`, `nix-build`, `nix-instantiate`, `nix-store`,
//! `nix-env`, `nix-shell`, `nix-hash`, `nix-daemon`, `nixos-rebuild`, etc.).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use clap::Parser;
use nix_compat::derivation::OutputName;
use nix_compat::derived_path::{DerivedPath, OutputSpec};
use nix_compat::nix_daemon::types::BuildMode;
use nix_compat::store_path::StorePath;
use rnix_local_store::LocalNixStore;
use rnix_local_store::config::FullNixConfig;
use rnix_local_store::gc::GcAction;
use snix_build::buildservice::{BuildService, LocalBwrapBuildService, LocalBwrapConfig};
use snix_build_glue::scheduler::{MissingPathsSummary, SchedulerConfig};
use snix_eval::{EvalIO, EvalMode, Value};
use snix_glue::builtins::{
    FlakeCheckHooks, add_derivation_builtins, add_fetcher_builtins, add_flake_check_builtins,
    add_import_builtins,
};
use snix_glue::configure_nix_path;
use snix_glue::snix_io::SnixIO;
use snix_glue::snix_store_io::SnixStoreIO;
use snix_store::pathinfoservice::PathInfoService;
use snix_store::utils::{ServiceUrlsMemory, construct_services};
use url::Url;

use crate::daemon_client::{DaemonClient, DaemonPathInfoService};
use crate::diagnostics::{RnixError, VERIFY_CORRUPTED};

unsafe extern "C" {
    fn mi_collect(force: bool);
}

/// Common CLI evaluation / store options shared across classic and modern Nix commands.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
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
    pub keep_going: bool,
    pub print_build_logs: bool,
    pub override_inputs: BTreeMap<String, String>,
    pub update_inputs: Vec<String>,
    pub no_write_lock_file: bool,
    pub recreate_lock_file: bool,
    pub no_warn_dirty: bool,
    pub no_eval_cache: bool,
    pub refresh: bool,
    pub offline: bool,
}

impl CommonOpts {
    /// Merge `nix.conf`, env vars, `--store`, and `--option` flags into a [`FullNixConfig`].
    pub fn build_config(&self) -> io::Result<FullNixConfig> {
        let mut cfg = FullNixConfig::load_default();
        for (k, v) in &self.options {
            cfg.set_option(k, v)?;
        }
        if self.offline {
            cfg.substituters.clear();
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
        let mut root_opt: Option<&str> = None;
        let mut store_opt: Option<&str> = None;
        let mut state_opt: Option<&str> = None;
        let mut log_opt: Option<&str> = None;
        for pair in rest.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "root" => root_opt = Some(v),
                    "store" => store_opt = Some(v),
                    "state" => state_opt = Some(v),
                    "log" => log_opt = Some(v),
                    _ => {}
                }
            }
        }
        if let Some(s) = store_opt {
            cfg.logical_store_dir = nix_compat::store_path::normalize_store_dir(s);
        }
        if let Some(r_str) = root_opt {
            let r = PathBuf::from(r_str);
            // C++ Nix `local?root=<R>&store=<S>` keeps physical files under `<R>/nix/store`.
            cfg.store_dir = r.join("nix/store");
            cfg.state_dir = state_opt
                .map(PathBuf::from)
                .unwrap_or_else(|| r.join("nix/var/nix"));
            cfg.log_dir = log_opt
                .map(PathBuf::from)
                .unwrap_or_else(|| r.join("nix/var/log/nix"));
        } else {
            if store_opt.is_some() {
                cfg.store_dir = PathBuf::from(&cfg.logical_store_dir);
            }
            if let Some(st) = state_opt {
                cfg.state_dir = PathBuf::from(st);
            }
            if let Some(lg) = log_opt {
                cfg.log_dir = PathBuf::from(lg);
            }
        }
        return;
    }
    if let Some(path) = uri.strip_prefix("file://") {
        let r = PathBuf::from(path);
        cfg.store_dir = r.join(cfg.logical_store_dir.trim_start_matches('/'));
        cfg.state_dir = r.join("nix/var/nix");
        cfg.log_dir = r.join("nix/var/log/nix");
        return;
    }
    if uri.starts_with('/') || uri.starts_with('.') {
        let r = PathBuf::from(uri);
        cfg.store_dir = r.join(cfg.logical_store_dir.trim_start_matches('/'));
        cfg.state_dir = r.join("nix/var/nix");
        cfg.log_dir = r.join("nix/var/log/nix");
    }
}

/// Compute a safe parallel evaluation worker count from `/proc/meminfo` `MemAvailable`
/// (~2 GiB headroom per VM), CPU cores, hard cap 8, and `task_count`.
pub fn parallel_eval_worker_limit(task_count: usize) -> usize {
    if task_count <= 1 {
        return task_count.max(1);
    }
    let cpu_cap = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let mem_cap = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                let rest = line.strip_prefix("MemAvailable:")?.trim();
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                Some(((kb / 1024) / 2048).max(1) as usize)
            })
        })
        .unwrap_or(4);
    cpu_cap.min(mem_cap).clamp(1, 8).min(task_count)
}

fn build_store_io_with(
    local_store: &Arc<LocalNixStore>,
    path_info_service: &Arc<dyn PathInfoService>,
    build_service: &Arc<dyn BuildService>,
    daemon_client: Option<&Arc<DaemonClient>>,
    tokio_handle: &tokio::runtime::Handle,
    config: &FullNixConfig,
    print_build_logs: bool,
) -> Rc<SnixStoreIO> {
    let max_jobs = config.max_jobs.max(1);
    let mut store_io = SnixStoreIO::new_with_concurrency(
        Arc::clone(&local_store.blob_engine),
        Arc::clone(&local_store.directory_service),
        Arc::clone(path_info_service),
        Arc::clone(&local_store.nar_calculation_service),
        Arc::clone(build_service),
        tokio_handle.clone(),
        vec![],
        max_jobs,
        max_jobs.max(8),
    )
    .with_logical_store_dir(config.logical_store_dir.clone())
    .with_direct_store_dir(config.store_dir.clone());

    if let Some(daemon) = daemon_client {
        let d = Arc::clone(daemon);
        let h = tokio_handle.clone();
        store_io = store_io.with_path_validator(Arc::new(move |sp: &StorePath| {
            h.block_on(d.is_valid_path(sp)).unwrap_or(false)
        }));
    }
    let store_io = Rc::new(store_io);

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
        print_build_logs,
        fallback: config.fallback,
        allow_local_builds: config.max_jobs > 0,
        narinfo_cache_negative_ttl: config.narinfo_cache_negative_ttl,
        build_timeout: config.timeout,
        http_connections: config.http_connections,
    });
    store_io
}

/// Thread-safe factory allowing parallel evaluation workers to construct independent
/// single-threaded `Rc<SnixStoreIO>` handles sharing the underlying stores and Tokio runtime.
#[derive(Clone)]
pub struct EvalWorkerFactory {
    pub tokio_handle: tokio::runtime::Handle,
    pub config: FullNixConfig,
    pub local_store: Arc<LocalNixStore>,
    pub path_info_service: Arc<dyn PathInfoService>,
    pub daemon_client: Option<Arc<DaemonClient>>,
    pub build_service: Arc<dyn BuildService>,
    pub opts: CommonOpts,
}

impl EvalWorkerFactory {
    pub fn build_store_io(&self) -> Rc<SnixStoreIO> {
        build_store_io_with(
            &self.local_store,
            &self.path_info_service,
            &self.build_service,
            self.daemon_client.as_ref(),
            &self.tokio_handle,
            &self.config,
            self.opts.print_build_logs,
        )
    }

    pub fn evaluate_wrapped_with_store_io(
        &self,
        store_io: &Rc<SnixStoreIO>,
        wrapped_expr: &str,
        source_path: Option<PathBuf>,
        strict: bool,
        persist_drvs: bool,
        flake_check_hooks: Option<Rc<FlakeCheckHooks>>,
    ) -> io::Result<snix_eval::EvaluationResult> {
        evaluate_wrapped_on_store_io(
            store_io,
            &self.tokio_handle,
            &self.local_store,
            self.daemon_client.as_ref(),
            &self.opts,
            wrapped_expr,
            source_path,
            strict,
            persist_drvs,
            flake_check_hooks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_expression_with_options(
        &self,
        store_io: &Rc<SnixStoreIO>,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_path: Option<&str>,
        strict: bool,
        output_mode: EvalOutputMode,
        persist_drvs: bool,
        flake_check_hooks: Option<Rc<FlakeCheckHooks>>,
    ) -> io::Result<snix_eval::EvaluationResult> {
        let (effective_raw, effective_location) =
            resolve_effective_expr(raw_expr, source_path, &self.opts);
        let wrapped = wrap_with_autoargs_and_attr(
            &effective_raw,
            attr_path,
            &self.opts.args_expr,
            &self.opts.args_str,
            output_mode,
        );
        self.evaluate_wrapped_with_store_io(
            store_io,
            &wrapped,
            effective_location,
            strict,
            persist_drvs,
            flake_check_hooks,
        )
    }

    pub fn evaluate_multi_attr_drv_paths(
        &self,
        store_io: &Rc<SnixStoreIO>,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_paths: &[Option<&str>],
    ) -> io::Result<Vec<Vec<StorePath>>> {
        let (effective_raw, effective_location) =
            resolve_effective_expr(raw_expr, source_path, &self.opts);
        let wrapped = wrap_with_autoargs_and_multi_attr(
            &effective_raw,
            attr_paths,
            &self.opts.args_expr,
            &self.opts.args_str,
            EvalOutputMode::ExtractDrvPaths,
        );
        let res = self.evaluate_wrapped_with_store_io(
            store_io,
            &wrapped,
            effective_location,
            true,
            true,
            None,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let val = res.value.ok_or_else(|| io::Error::other("no drv produced"))?;
        let json_str = value_as_string(&val)?;
        let raw_groups: Vec<Vec<String>> = serde_json::from_str(&json_str)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        raw_groups
            .into_iter()
            .map(|group| {
                group
                    .into_iter()
                    .map(|p| {
                        StorePath::from_absolute_path(p.as_bytes())
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
                    })
                    .collect::<io::Result<Vec<StorePath>>>()
            })
            .collect()
    }

    pub fn evaluate_multi_attr_formatted(
        &self,
        store_io: &Rc<SnixStoreIO>,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_paths: &[Option<&str>],
        strict: bool,
        output_mode: EvalOutputMode,
    ) -> io::Result<Vec<String>> {
        let (effective_raw, effective_location) =
            resolve_effective_expr(raw_expr, source_path, &self.opts);
        let wrapped = wrap_with_autoargs_and_multi_attr(
            &effective_raw,
            attr_paths,
            &self.opts.args_expr,
            &self.opts.args_str,
            output_mode,
        );
        let res = self.evaluate_wrapped_with_store_io(
            store_io,
            &wrapped,
            effective_location,
            strict,
            true,
            None,
        )?;
        if !res.errors.is_empty() {
            return Err(format_eval_errors(&res));
        }
        let val = res.value.ok_or_else(|| io::Error::other("no value produced"))?;
        let json_str = value_as_string(&val)?;
        serde_json::from_str(&json_str)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// Live RNIX runtime owning the Tokio runtime, `LocalNixStore`, optional `DaemonClient`,
/// `LocalBwrapBuildService`, and `SnixStoreIO`.
pub struct RnixRuntime {
    pub tokio_rt: tokio::runtime::Runtime,
    pub config: FullNixConfig,
    pub local_store: Arc<LocalNixStore>,
    pub path_info_service: Arc<dyn PathInfoService>,
    pub daemon_client: Option<Arc<DaemonClient>>,
    pub build_service: Arc<dyn BuildService>,
    pub store_io: Rc<SnixStoreIO>,
}

impl RnixRuntime {
    pub fn new(opts: &CommonOpts) -> io::Result<Self> {
        Self::new_with_mode(opts, true)
    }

    /// Construct a runtime forced to local-store mode (used by `nix-daemon` itself so it
    /// never connects to its own socket).
    pub fn new_local(opts: &CommonOpts) -> io::Result<Self> {
        Self::new_with_mode(opts, false)
    }

    fn new_with_mode(opts: &CommonOpts, allow_daemon: bool) -> io::Result<Self> {
        let config = opts.build_config()?;
        nix_compat::store_path::set_global_store_dir(&config.logical_store_dir);

        let custom_unix_sock = config
            .store_uri
            .strip_prefix("unix://")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let default_sock = config.state_dir.join("daemon-socket/socket");
        let env_daemon = std::env::var("NIX_REMOTE").ok().as_deref() == Some("daemon");
        let is_root = unsafe { libc::geteuid() } == 0;
        let explicit_local = opts
            .store_override
            .as_deref()
            .is_some_and(|s| s != "daemon" && s != "auto" && !s.starts_with("unix://"));

        let use_daemon = allow_daemon
            && !explicit_local
            && (custom_unix_sock.is_some()
                || config.store_uri == "daemon"
                || env_daemon
                || (config.store_uri == "auto" && !is_root && default_sock.exists()));

        // CRITICAL: Remount read-only /nix/store read-write inside a private mount namespace
        // while single-threaded, BEFORE tokio::runtime::Runtime::new() spawns worker threads.
        if !use_daemon {
            let _ = rnix_local_store::ensure_store_writable_if_root(&config.store_dir)?;
        }

        let tokio_rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(8 * 1024 * 1024)
            .build()?;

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

        // When building directly against the local store, keep `build_workdir` on the same
        // mountpoint as `store_dir` so `commit_path_to_store` uses an O(1) atomic `rename(2)`
        // instead of failing with `EXDEV` across bind-mount boundaries (like `/nix/var` -> `/nix/store`).
        let ensure_writable_dir = |dir: &Path| -> bool {
            if std::fs::create_dir_all(dir).is_err() {
                return false;
            }
            let probe = dir.join(format!(".rnix-probe-{}", std::process::id()));
            if std::fs::create_dir(&probe).is_ok() {
                let _ = std::fs::remove_dir(&probe);
                true
            } else {
                false
            }
        };
        let same_mount_workdir = config.store_dir.join(".rnix-builds");
        let preferred_build_workdir = config.state_dir.join("rnix-builds");
        let build_workdir = if !use_daemon && ensure_writable_dir(&same_mount_workdir) {
            same_mount_workdir
        } else if ensure_writable_dir(&preferred_build_workdir) {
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
                    concurrent_builds: config.max_jobs.max(1),
                    mount_kvm: false,
                    allow_rocm_gpu: config.system_features.iter().any(|f| f == "rocm-gpu"),
                    sandbox_paths: config.sandbox_paths.clone(),
                    local_store_dir: Some(config.store_dir.clone()),
                    keep_failed: config.keep_failed,
                    direct_local_outputs: !use_daemon,
                },
            )
            .await?;
            Ok::<Arc<dyn BuildService>, io::Error>(Arc::new(svc))
        })?;

        let (daemon_client, path_info_service): (Option<Arc<DaemonClient>>, Arc<dyn PathInfoService>) =
            if use_daemon {
                let socket_path = custom_unix_sock.unwrap_or(default_sock);
                let daemon = Arc::new(tokio_rt.block_on(DaemonClient::connect(
                    &socket_path,
                    &config,
                    &opts.options,
                    opts.print_build_logs,
                ))?);
                let dpi = Arc::new(DaemonPathInfoService::new(
                    Arc::clone(&daemon),
                    Arc::clone(&local_store),
                    blob_engine.clone(),
                    directory_service.clone(),
                ));
                (Some(daemon), dpi)
            } else {
                (None, Arc::clone(&local_store) as Arc<dyn PathInfoService>)
            };

        let store_io = build_store_io_with(
            &local_store,
            &path_info_service,
            &build_service,
            daemon_client.as_ref(),
            tokio_rt.handle(),
            &config,
            opts.print_build_logs,
        );

        Ok(Self {
            tokio_rt,
            config,
            local_store,
            path_info_service,
            daemon_client,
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
        self.evaluate_expression_with_options(
            raw_expr,
            source_path,
            attr_path,
            opts,
            strict,
            output_mode,
            true,
            None,
        )
    }

    /// Build a cloneable factory for parallel worker evaluation threads sharing stores/runtime.
    pub fn eval_worker_factory(&self, opts: &CommonOpts) -> EvalWorkerFactory {
        EvalWorkerFactory {
            tokio_handle: self.tokio_rt.handle().clone(),
            config: self.config.clone(),
            local_store: Arc::clone(&self.local_store),
            path_info_service: Arc::clone(&self.path_info_service),
            daemon_client: self.daemon_client.clone(),
            build_service: Arc::clone(&self.build_service),
            opts: opts.clone(),
        }
    }

    /// Evaluate a Nix expression with explicit control over `.drv` store persistence and
    /// optional internal `nix flake check` hooks.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_expression_with_options(
        &self,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_path: Option<&str>,
        opts: &CommonOpts,
        strict: bool,
        output_mode: EvalOutputMode,
        persist_drvs: bool,
        flake_check_hooks: Option<Rc<FlakeCheckHooks>>,
    ) -> io::Result<snix_eval::EvaluationResult> {
        let (effective_raw, effective_location) =
            resolve_effective_expr(raw_expr, source_path, opts);

        let wrapped = wrap_with_autoargs_and_attr(
            &effective_raw,
            attr_path,
            &opts.args_expr,
            &opts.args_str,
            output_mode,
        );

        evaluate_wrapped_on_store_io(
            &self.store_io,
            self.tokio_rt.handle(),
            &self.local_store,
            self.daemon_client.as_ref(),
            opts,
            &wrapped,
            effective_location,
            strict,
            persist_drvs,
            flake_check_hooks,
        )
    }

    /// Evaluate multiple `-A` attribute paths on the same expression inside one shared VM.
    pub fn evaluate_multi_attr_drv_paths(
        &self,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_paths: &[Option<&str>],
        opts: &CommonOpts,
    ) -> io::Result<Vec<Vec<StorePath>>> {
        self.eval_worker_factory(opts).evaluate_multi_attr_drv_paths(
            &self.store_io,
            raw_expr,
            source_path,
            attr_paths,
        )
    }

    /// Evaluate multiple `-A` attribute paths in one shared VM, returning serialized outputs.
    pub fn evaluate_multi_attr_formatted(
        &self,
        raw_expr: &str,
        source_path: Option<PathBuf>,
        attr_paths: &[Option<&str>],
        opts: &CommonOpts,
        strict: bool,
        output_mode: EvalOutputMode,
    ) -> io::Result<Vec<String>> {
        self.eval_worker_factory(opts)
            .evaluate_multi_attr_formatted(
                &self.store_io,
                raw_expr,
                source_path,
                attr_paths,
                strict,
                output_mode,
            )
    }

    /// Release cached evaluation derivations and ask mimalloc to return unused heap pages.
    pub fn release_eval_memory(&self) {
        self.store_io.scheduler.known_paths.write().clear_derivations();
        snix_eval::release_eval_arenas();
        // Safety: mimalloc is linked as the global allocator in `main.rs`.
        unsafe { mi_collect(true); }
    }

    /// Persist every known derivation in `store_io.scheduler.known_paths` into `LocalNixStore`
    /// in dependency order so `.drv` files exist on disk and in `db.sqlite`.
    pub fn persist_known_derivations(&self) -> io::Result<()> {
        persist_known_derivations_for(
            self.tokio_rt.handle(),
            &self.local_store,
            self.daemon_client.as_ref(),
            &self.store_io,
        )
    }
}

fn resolve_effective_expr(
    raw_expr: &str,
    source_path: Option<PathBuf>,
    opts: &CommonOpts,
) -> (String, Option<PathBuf>) {
    if !opts.args_expr.is_empty()
        && let Some(ref sp) = source_path
        && sp.exists()
    {
        let canon = std::fs::canonicalize(sp).unwrap_or_else(|_| sp.clone());
        let import_expr = format!("import {}", canon.display());
        let cwd_loc = std::env::current_dir().ok();
        (import_expr, cwd_loc)
    } else {
        (raw_expr.to_string(), source_path)
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_wrapped_on_store_io(
    store_io: &Rc<SnixStoreIO>,
    tokio_handle: &tokio::runtime::Handle,
    local_store: &Arc<LocalNixStore>,
    daemon_client: Option<&Arc<DaemonClient>>,
    opts: &CommonOpts,
    wrapped: &str,
    effective_location: Option<PathBuf>,
    strict: bool,
    persist_drvs: bool,
    flake_check_hooks: Option<Rc<FlakeCheckHooks>>,
) -> io::Result<snix_eval::EvaluationResult> {
    let io = Rc::new(SnixIO::new(Rc::clone(store_io) as Rc<dyn EvalIO>)) as Rc<dyn EvalIO>;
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
    eval_builder = add_derivation_builtins(eval_builder, Rc::clone(store_io));
    eval_builder = add_fetcher_builtins(eval_builder, Rc::clone(store_io));
    eval_builder = add_import_builtins(eval_builder, Rc::clone(store_io));
    if let Some(hooks) = flake_check_hooks {
        eval_builder = add_flake_check_builtins(eval_builder, hooks);
    }

    let eval = eval_builder.build();
    let res = eval.evaluate(wrapped, effective_location);

    if persist_drvs {
        // Persist all instantiated derivations into LocalNixStore so `.drv` files exist on disk!
        persist_known_derivations_for(tokio_handle, local_store, daemon_client, store_io)?;
    }

    Ok(res)
}

/// Persist every known derivation in `store_io.scheduler.known_paths` into `LocalNixStore`
/// in dependency order so `.drv` files exist on disk and in `db.sqlite`.
pub fn persist_known_derivations_for(
    tokio_rt: &tokio::runtime::Handle,
    local_store: &Arc<LocalNixStore>,
    daemon_client: Option<&Arc<DaemonClient>>,
    store_io: &SnixStoreIO,
) -> io::Result<()> {
    let all_drvs: Vec<StorePath> = {
        let kp = store_io.scheduler.known_paths.read();
        kp.get_derivations()
            .map(|(sp, _)| sp.to_owned())
            .collect()
    };
    if all_drvs.is_empty() {
        return Ok(());
    }

    // Batch-check validity before building topological sort structures so repeated evaluations
    // with no missing `.drv` files return immediately in a single pass.
    let valid_set: HashSet<StorePath> = tokio_rt.block_on(async {
        if let Some(daemon) = daemon_client {
            let mut valid = HashSet::new();
            for chunk in all_drvs.chunks(1000) {
                if let Ok(resp) = daemon.query_valid_paths(chunk, false).await {
                    valid.extend(resp);
                }
            }
            Ok::<_, io::Error>(valid)
        } else {
            local_store.query_valid_paths_batch(&all_drvs)
        }
    })?;

    let missing_drvs: Vec<StorePath> = all_drvs
        .into_iter()
        .filter(|sp| !valid_set.contains(sp))
        .collect();
    if missing_drvs.is_empty() {
        return Ok(());
    }

    let ordered: Vec<StorePath> = {
        let kp = store_io.scheduler.known_paths.read();
        let missing_set: HashSet<StorePath> = missing_drvs.iter().cloned().collect();
        let mut visited: HashSet<StorePath> = HashSet::with_capacity(missing_drvs.len());
        let mut ordered = Vec::with_capacity(missing_drvs.len());
        fn visit(
            sp: &StorePath,
            kp: &snix_build_glue::known_paths::KnownPaths,
            missing_set: &HashSet<StorePath>,
            visited: &mut HashSet<StorePath>,
            ordered: &mut Vec<StorePath>,
        ) {
            if !visited.insert(sp.clone()) {
                return;
            }
            if let Some(drv) = kp.get_drv_by_drvpath(&sp.as_ref()) {
                for dep in drv.input_derivations().keys() {
                    if missing_set.contains(dep) {
                        visit(dep, kp, missing_set, visited, ordered);
                    }
                }
                ordered.push(sp.clone());
            }
        }
        for sp in &missing_drvs {
            visit(sp, &kp, &missing_set, &mut visited, &mut ordered);
        }
        ordered
    };

    tokio_rt.block_on(async {
        if let Some(daemon) = daemon_client {
            for sp in ordered {
                let encoded = {
                    let kp = store_io.scheduler.known_paths.read();
                    kp.get_drv_by_drvpath(&sp.as_ref()).map(|drv| {
                        let aterm = drv.as_unverified().to_aterm_bytes();
                        let mut refs: Vec<StorePath> =
                            drv.input_sources().iter().cloned().collect();
                        refs.extend(drv.input_derivations().keys().cloned());
                        refs.sort();
                        refs.dedup();
                        (aterm, refs)
                    })
                };
                if let Some((aterm, refs)) = encoded {
                    let name: &str = sp.name().as_ref();
                    daemon.add_text_to_store(name, &aterm, &refs).await?;
                }
            }
        } else {
            let mut batch = Vec::with_capacity(ordered.len());
            {
                let kp = store_io.scheduler.known_paths.read();
                for sp in ordered {
                    if let Some(drv) = kp.get_drv_by_drvpath(&sp.as_ref()) {
                        let aterm = drv.as_unverified().to_aterm_bytes();
                        let mut refs: Vec<StorePath> =
                            drv.input_sources().iter().cloned().collect();
                        refs.extend(drv.input_derivations().keys().cloned());
                        let outs: BTreeMap<String, StorePath> = drv
                            .outputs()
                            .iter()
                            .map(|(n, p)| (n.as_str().to_string(), p.clone()))
                            .collect();
                        batch.push((sp, aterm, refs, outs));
                    }
                }
            }
            if !batch.is_empty() {
                local_store.write_derivations_batch(&batch).await?;
            }
        }
        Ok::<_, io::Error>(())
    })
}

impl RnixRuntime {

    /// Realize multiple derivations concurrently (using CPM critical-path priorities in local
    /// mode or batched `BuildPathsWithResults` in daemon mode), returning results in input order.
    pub fn realize_drvs_batch(
        &self,
        targets: &[(StorePath, Option<Vec<OutputName>>)],
        check_mode: bool,
    ) -> Vec<io::Result<Vec<(OutputName, StorePath)>>> {
        if targets.is_empty() {
            return Vec::new();
        }
        if targets.len() == 1 {
            let (dp, req) = &targets[0];
            return vec![self.realize_drv(dp, req.as_deref(), check_mode)];
        }

        if let Some(ref daemon) = self.daemon_client {
            let mode = if check_mode {
                BuildMode::Check
            } else {
                BuildMode::Normal
            };
            let dps: Vec<DerivedPath> = targets
                .iter()
                .map(|(drv_path, requested_outputs)| {
                    let out_spec = match requested_outputs.as_deref() {
                        Some(names) if !names.is_empty() => {
                            OutputSpec::Named(names.iter().cloned().collect())
                        }
                        _ => OutputSpec::All,
                    };
                    DerivedPath::Built {
                        drv_path: drv_path.clone(),
                        outputs: out_spec,
                    }
                })
                .collect();
            return self.tokio_rt.block_on(async {
                let keyed = match daemon.build_paths_with_results(&dps, mode).await {
                    Ok(v) => v,
                    Err(e) => {
                        let wrapped = RnixError::from_build_error(None, &e);
                        let msg = wrapped.to_string();
                        return targets
                            .iter()
                            .map(|_| Err(io::Error::new(e.kind(), msg.clone())))
                            .collect();
                    }
                };
                let mut out_results = Vec::with_capacity(targets.len());
                for ((drv_path, requested_outputs), kr) in targets.iter().zip(keyed.into_iter()) {
                    use nix_compat::nix_daemon::types::BuildStatus;
                    match kr.result.status {
                        BuildStatus::Built
                        | BuildStatus::Substituted
                        | BuildStatus::AlreadyValid
                        | BuildStatus::ResolvesToAlreadyValid => {}
                        other => {
                            let msg = String::from_utf8_lossy(&kr.result.error_msg);
                            out_results.push(Err(RnixError::from_build_status(
                                &drv_path.to_absolute_path(),
                                other,
                                &msg,
                            )));
                            continue;
                        }
                    }
                    let res: io::Result<Vec<(OutputName, StorePath)>> = async {
                        let out_map: BTreeMap<OutputName, StorePath> =
                            match daemon.query_derivation_output_map(drv_path).await {
                                Ok(m) if !m.is_empty() => m
                                    .into_iter()
                                    .filter_map(|(n, opt)| opt.map(|p| (n, p)))
                                    .collect(),
                                _ => {
                                    let drv =
                                        self.store_io.scheduler.load_derivation(drv_path).await?;
                                    drv.outputs()
                                        .iter()
                                        .map(|(n, p)| (n.clone(), p.clone()))
                                        .collect()
                                }
                            };
                        let mut result = Vec::new();
                        match requested_outputs.as_deref() {
                            Some(names) if !names.is_empty() => {
                                for name in names {
                                    let sp = out_map.get(name).ok_or_else(|| {
                                        io::Error::new(
                                            io::ErrorKind::NotFound,
                                            format!(
                                                "derivation '{drv_path}' has no output '{name}'"
                                            ),
                                        )
                                    })?;
                                    result.push((name.clone(), sp.clone()));
                                }
                            }
                            _ => {
                                for (name, sp) in out_map {
                                    result.push((name, sp));
                                }
                            }
                        }
                        if result.is_empty() {
                            return Err(io::Error::new(
                                io::ErrorKind::NotFound,
                                format!("derivation '{drv_path}' produced no outputs"),
                            ));
                        }
                        for (_, sp) in &result {
                            if !daemon.is_valid_path(sp).await? {
                                return Err(io::Error::new(
                                    io::ErrorKind::NotFound,
                                    format!(
                                        "realized output '{}' is not valid in nix-daemon",
                                        sp.to_absolute_path()
                                    ),
                                ));
                            }
                        }
                        Ok(result)
                    }
                    .await;
                    out_results.push(res);
                }
                out_results
            });
        }

        let local_store_exists = self.local_store.store_dir().exists();
        self.tokio_rt.block_on(async {
            let sched_targets: Vec<(StorePath, Option<BTreeSet<OutputName>>)> = targets
                .iter()
                .map(|(drv_path, requested_outputs)| {
                    let req_set = requested_outputs
                        .as_deref()
                        .filter(|names| !names.is_empty())
                        .map(|names| names.iter().cloned().collect());
                    (drv_path.clone(), req_set)
                })
                .collect();

            let batch_res = self
                .store_io
                .scheduler
                .realize_derivations_batch(&sched_targets, check_mode)
                .await;

            let mut out_results = Vec::with_capacity(targets.len());
            for ((drv_path, requested_outputs), res) in targets.iter().zip(batch_res.into_iter()) {
                let mapped: io::Result<Vec<(OutputName, StorePath)>> = async {
                    let _built = res
                        .map_err(|e| RnixError::from_build_error(Some(&drv_path.to_absolute_path()), &e))?;
                    let drv = self.store_io.scheduler.load_derivation(drv_path).await?;
                    let mut result = Vec::new();
                    match requested_outputs.as_deref() {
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
                    if result.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("derivation '{drv_path}' produced no outputs"),
                        ));
                    }
                    if local_store_exists {
                        for (_, sp) in &result {
                            if self.local_store.real_path(sp).symlink_metadata().is_err() {
                                return Err(io::Error::new(
                                    io::ErrorKind::NotFound,
                                    format!(
                                        "realized output '{}' is missing on disk at '{}'",
                                        sp.to_absolute_path(),
                                        self.local_store.real_path(sp).display()
                                    ),
                                ));
                            }
                        }
                    }
                    Ok(result)
                }
                .await;
                out_results.push(mapped);
            }
            out_results
        })
    }

    /// Realize a derivation `.drv` path (building via `nix-daemon` or locally) and return its output paths in order.
    pub fn realize_drv(
        &self,
        drv_path: &StorePath,
        requested_outputs: Option<&[OutputName]>,
        check_mode: bool,
    ) -> io::Result<Vec<(OutputName, StorePath)>> {
        if let Some(ref daemon) = self.daemon_client {
            return self.tokio_rt.block_on(async {
                let out_spec = match requested_outputs {
                    Some(names) if !names.is_empty() => {
                        OutputSpec::Named(names.iter().cloned().collect())
                    }
                    _ => OutputSpec::All,
                };
                let dp = DerivedPath::Built {
                    drv_path: drv_path.clone(),
                    outputs: out_spec,
                };
                let mode = if check_mode {
                    BuildMode::Check
                } else {
                    BuildMode::Normal
                };
                let keyed = daemon
                    .build_paths_with_results(&[dp], mode)
                    .await
                    .map_err(|e| RnixError::from_build_error(Some(&drv_path.to_absolute_path()), &e))?;
                if let Some(kr) = keyed.into_iter().next() {
                    use nix_compat::nix_daemon::types::BuildStatus;
                    match kr.result.status {
                        BuildStatus::Built
                        | BuildStatus::Substituted
                        | BuildStatus::AlreadyValid
                        | BuildStatus::ResolvesToAlreadyValid => {}
                        other => {
                            let msg = String::from_utf8_lossy(&kr.result.error_msg);
                            return Err(RnixError::from_build_status(
                                &drv_path.to_absolute_path(),
                                other,
                                &msg,
                            ));
                        }
                    }
                }

                let out_map: BTreeMap<OutputName, StorePath> =
                    match daemon.query_derivation_output_map(drv_path).await {
                        Ok(m) if !m.is_empty() => m
                            .into_iter()
                            .filter_map(|(n, opt)| opt.map(|p| (n, p)))
                            .collect(),
                        _ => {
                            let drv = self.store_io.scheduler.load_derivation(drv_path).await?;
                            drv.outputs()
                                .iter()
                                .map(|(n, p)| (n.clone(), p.clone()))
                                .collect()
                        }
                    };

                let mut result = Vec::new();
                match requested_outputs {
                    Some(names) if !names.is_empty() => {
                        for name in names {
                            let sp = out_map.get(name).ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::NotFound,
                                    format!("derivation '{drv_path}' has no output '{name}'"),
                                )
                            })?;
                            result.push((name.clone(), sp.clone()));
                        }
                    }
                    _ => {
                        for (name, sp) in out_map {
                            result.push((name, sp));
                        }
                    }
                }
                if result.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("derivation '{drv_path}' produced no outputs"),
                    ));
                }
                for (_, sp) in &result {
                    if !daemon.is_valid_path(sp).await? {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "realized output '{}' is not valid in nix-daemon",
                                sp.to_absolute_path()
                            ),
                        ));
                    }
                }
                Ok(result)
            });
        }

        let local_store_exists = self.local_store.store_dir().exists();
        self.tokio_rt.block_on(async {
            let drv = self.store_io.scheduler.load_derivation(drv_path).await?;
            let req_set: Option<BTreeSet<OutputName>> = requested_outputs
                .filter(|names| !names.is_empty())
                .map(|names| names.iter().cloned().collect());
            let _built = self
                .store_io
                .scheduler
                .realize_derivation_outputs_metadata_for(drv_path, req_set.as_ref(), check_mode)
                .await
                .map_err(|e| RnixError::from_build_error(Some(&drv_path.to_absolute_path()), &e))?;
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
            if result.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("derivation '{drv_path}' produced no outputs"),
                ));
            }
            if local_store_exists {
                for (_, sp) in &result {
                    if self.local_store.real_path(sp).symlink_metadata().is_err() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "realized output '{}' is missing on disk at '{}'",
                                sp.to_absolute_path(),
                                self.local_store.real_path(sp).display()
                            ),
                        ));
                    }
                }
            }
            Ok(result)
        })
    }

    /// Ensure a concrete store path exists in the local store (via `nix-daemon` or substitution).
    pub fn realize_store_path(&self, store_path: &StorePath) -> io::Result<()> {
        if let Some(ref daemon) = self.daemon_client {
            return self.tokio_rt.block_on(daemon.ensure_path(store_path));
        }
        let got = self.tokio_rt.block_on(
            self.store_io
                .scheduler
                .realize_store_path_metadata(&store_path.as_ref()),
        )?;
        if got.is_none() && self.local_store.real_path(store_path).symlink_metadata().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("path '{}' is not valid and cannot be substituted", store_path.to_absolute_path()),
            ));
        }
        Ok(())
    }

    /// Query missing build/substitute paths for derivations (`nix-daemon` or local scheduler).
    pub fn query_missing_derivations(&self, drv_paths: &[StorePath]) -> io::Result<MissingPathsSummary> {
        let targets: Vec<(StorePath, Option<Vec<OutputName>>)> =
            drv_paths.iter().map(|d| (d.clone(), None)).collect();
        self.query_missing_derivations_with_outputs(&targets)
    }

    /// Output-scoped variant of [`Self::query_missing_derivations`].
    pub fn query_missing_derivations_with_outputs(
        &self,
        targets: &[(StorePath, Option<Vec<OutputName>>)],
    ) -> io::Result<MissingPathsSummary> {
        if let Some(ref daemon) = self.daemon_client {
            let dps: Vec<DerivedPath> = targets
                .iter()
                .map(|(d, outs)| DerivedPath::Built {
                    drv_path: d.clone(),
                    outputs: match outs {
                        Some(names) if !names.is_empty() => {
                            OutputSpec::Named(names.iter().cloned().collect())
                        }
                        _ => OutputSpec::All,
                    },
                })
                .collect();
            let res = self.tokio_rt.block_on(daemon.query_missing(&dps))?;
            return Ok(MissingPathsSummary {
                will_build: res.will_build,
                will_substitute: res.will_substitute,
                unknown: res.unknown,
                download_size: res.download_size,
                nar_size: res.nar_size,
            });
        }
        let sched_targets: Vec<(StorePath, Option<BTreeSet<OutputName>>)> = targets
            .iter()
            .map(|(d, outs)| {
                (
                    d.clone(),
                    outs.as_ref()
                        .filter(|n| !n.is_empty())
                        .map(|n| n.iter().cloned().collect()),
                )
            })
            .collect();
        self.tokio_rt.block_on(
            self.store_io
                .scheduler
                .query_missing_for_derivations_with_outputs(&sched_targets),
        )
    }

    /// Create an out-link symlink and register an indirect GC root (via `nix-daemon` if connected).
    pub fn add_perm_root(&self, sp: &StorePath, gc_root: &Path) -> io::Result<PathBuf> {
        let abs = if gc_root.is_absolute() {
            gc_root.to_path_buf()
        } else {
            std::env::current_dir()?.join(gc_root)
        };
        if let Some(ref daemon) = self.daemon_client {
            let target = self.local_store.real_path(sp);
            rnix_local_store::profiles::atomic_symlink(&target, &abs)?;
            self.tokio_rt.block_on(daemon.add_indirect_root(&abs))?;
            return Ok(abs);
        }
        self.local_store.add_perm_root(sp, &abs)
    }

    /// Run store garbage collection (via `nix-daemon` if connected).
    pub fn collect_garbage(
        &self,
        action: GcAction,
        paths_to_delete: &[StorePath],
        max_freed: u64,
    ) -> io::Result<rnix_local_store::gc::GcResult> {
        if let Some(ref daemon) = self.daemon_client {
            let action_code = match action {
                GcAction::ReturnLive => 0,
                GcAction::ReturnDead => 1,
                GcAction::DeleteDead => 2,
                GcAction::DeleteSpecific => 3,
            };
            let resp = self.tokio_rt.block_on(daemon.collect_garbage(
                action_code,
                paths_to_delete.to_vec(),
                max_freed,
            ))?;
            return Ok(rnix_local_store::gc::GcResult {
                paths: resp.paths_deleted,
                bytes_freed: resp.bytes_freed,
            });
        }
        self.local_store
            .collect_garbage(action, paths_to_delete, max_freed)
    }

    /// Hardlink-deduplicate store files (via `nix-daemon` if connected).
    pub fn optimise_store(&self) -> io::Result<Option<rnix_local_store::gc::OptimiseResult>> {
        if let Some(ref daemon) = self.daemon_client {
            self.tokio_rt.block_on(daemon.optimise_store())?;
            return Ok(None);
        }
        self.local_store.optimise_store().map(Some)
    }

    /// Verify store integrity (via `nix-daemon` if connected).
    pub fn verify_store(&self, check_contents: bool) -> io::Result<()> {
        if let Some(ref daemon) = self.daemon_client {
            let has_errors = self
                .tokio_rt
                .block_on(daemon.verify_store(check_contents, false))?;
            if has_errors {
                return Err(RnixError::store_verify(
                    VERIFY_CORRUPTED,
                    "store verification failed",
                ));
            }
            return Ok(());
        }
        let res = self
            .tokio_rt
            .block_on(self.local_store.verify_store(check_contents))?;
        for p in &res.missing_paths {
            eprintln!("path '{}' disappeared", p.to_absolute_path());
        }
        for p in &res.corrupted_paths {
            eprintln!("path '{}' was modified!", p.to_absolute_path());
        }
        if !res.missing_paths.is_empty() || !res.corrupted_paths.is_empty() {
            return Err(RnixError::store_verify(
                VERIFY_CORRUPTED,
                "store verification failed",
            ));
        }
        Ok(())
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

const EXTRACT_DRV_PATHS_HELPERS: &str = r#"  __rnix_isDrv = v: builtins.isAttrs v && (v ? drvPath);
  __rnix_collect_elem = v:
    if __rnix_isDrv v then
      [ (builtins.unsafeDiscardStringContext v.drvPath) ]
    else if builtins.isList v then
      builtins.concatLists (map __rnix_collect_elem v)
    else if builtins.isAttrs v && (v.recurseForDerivations or false) then
      builtins.concatLists (map (k: __rnix_collect_attr v.${k}) (builtins.attrNames v))
    else if builtins.isAttrs v then
      []
    else
      throw "expression does not evaluate to a derivation (or a set or list of those) (type: ${builtins.typeOf v})";
  __rnix_collect_attr = v:
    if __rnix_isDrv v then
      [ (builtins.unsafeDiscardStringContext v.drvPath) ]
    else if builtins.isList v then
      builtins.concatLists (map __rnix_collect_elem v)
    else if builtins.isAttrs v && (v.recurseForDerivations or false) then
      builtins.concatLists (map (k: __rnix_collect_attr v.${k}) (builtins.attrNames v))
    else
      [];
  __rnix_collect_top = v:
    if __rnix_isDrv v then
      [ (builtins.unsafeDiscardStringContext v.drvPath) ]
    else if builtins.isList v then
      builtins.concatLists (map __rnix_collect_elem v)
    else if builtins.isAttrs v then
      builtins.concatLists (map (k: __rnix_collect_attr v.${k}) (builtins.attrNames v))
    else
      throw "expression does not evaluate to a derivation (or a set or list of those) (type: ${builtins.typeOf v})";"#;

/// Wrap multiple Nix selector expressions in a shared `__rnix_collect_top` block
/// returning `builtins.toJSON [ [drv...] [drv...] ... ]`.
pub fn wrap_extract_drv_paths_list(selectors: &[String]) -> String {
    let mut items = String::new();
    for sel in selectors {
        items.push_str(&format!("  (__rnix_collect_top (\n{sel}\n  ))\n"));
    }
    format!(
        "let\n{EXTRACT_DRV_PATHS_HELPERS}\nin builtins.toJSON [\n{items}]"
    )
}

fn wrap_with_autoargs_and_multi_attr(
    raw_expr: &str,
    attr_paths: &[Option<&str>],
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
    let has_args = !args_expr.is_empty() || !args_str.is_empty();
    let mut selectors = Vec::with_capacity(attr_paths.len());
    for ap in attr_paths {
        let sel = match ap {
            Some(p) if !p.is_empty() => {
                let s = format_attr_selector("__rnix_root", p);
                if has_args {
                    format!("(__rnix_autoCall ({s}))")
                } else {
                    s
                }
            }
            _ => "__rnix_root".to_string(),
        };
        selectors.push(sel);
    }

    let body = match output_mode {
        EvalOutputMode::ExtractDrvPaths => wrap_extract_drv_paths_list(&selectors),
        EvalOutputMode::Json => {
            let elems: String = selectors
                .iter()
                .map(|s| format!("  (builtins.toJSON ({s}))\n"))
                .collect();
            format!("builtins.toJSON [\n{elems}]")
        }
        EvalOutputMode::Xml => {
            let elems: String = selectors
                .iter()
                .map(|s| format!("  (builtins.toXML ({s}))\n"))
                .collect();
            format!("builtins.toJSON [\n{elems}]")
        }
        EvalOutputMode::Raw => {
            let elems: String = selectors
                .iter()
                .map(|s| format!("  (builtins.toString ({s}))\n"))
                .collect();
            format!("builtins.toJSON [\n{elems}]")
        }
        EvalOutputMode::NixValue => {
            let elems: String = selectors.iter().map(|s| format!("  ({s})\n")).collect();
            format!("[\n{elems}]")
        }
    };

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
in
{body}"#
    )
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
            "let\n{EXTRACT_DRV_PATHS_HELPERS}\nin builtins.toJSON (__rnix_collect_top ({selected}))"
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

/// Print a C++ Nix–compatible summary of missing derivations and substitutable store paths.
pub fn print_missing_paths_summary(summary: &MissingPathsSummary) {
    if !summary.will_build.is_empty() {
        if summary.will_build.len() == 1 {
            eprintln!("this derivation will be built:");
        } else {
            eprintln!("these {} derivations will be built:", summary.will_build.len());
        }
        for d in &summary.will_build {
            eprintln!("  {}", d.to_absolute_path());
        }
    }
    if !summary.will_substitute.is_empty() {
        let dl_mib = summary.download_size as f64 / (1024.0 * 1024.0);
        let nar_mib = summary.nar_size as f64 / (1024.0 * 1024.0);
        if summary.will_substitute.len() == 1 {
            eprintln!(
                "this path will be fetched ({dl_mib:.2} MiB download, {nar_mib:.2} MiB unpacked):"
            );
        } else {
            eprintln!(
                "these {} paths will be fetched ({dl_mib:.2} MiB download, {nar_mib:.2} MiB unpacked):",
                summary.will_substitute.len()
            );
        }
        for sp in &summary.will_substitute {
            eprintln!("  {}", sp.to_absolute_path());
        }
    }
    if !summary.unknown.is_empty() {
        eprintln!("don't know how to build these paths:");
        for u in &summary.unknown {
            eprintln!("  {}", u.to_absolute_path());
        }
    }
}

/// Format all evaluation errors with C++ Nix codes and OS-language diagnostic guidance.
pub fn format_eval_errors(res: &snix_eval::EvaluationResult) -> io::Error {
    RnixError::from_eval_result(res)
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
        "--no-eval-cache" => {
            opts.no_eval_cache = true;
            *idx += 1;
            Ok(true)
        }
        "--refresh" => {
            opts.refresh = true;
            *idx += 1;
            Ok(true)
        }
        "--keep-going" => {
            opts.keep_going = true;
            *idx += 1;
            Ok(true)
        }
        "--no-warn-dirty" => {
            opts.no_warn_dirty = true;
            *idx += 1;
            Ok(true)
        }
        "--offline" | "--no-net" => {
            opts.offline = true;
            *idx += 1;
            Ok(true)
        }
        "--fallback" => {
            opts.options.push(("fallback".into(), "true".into()));
            *idx += 1;
            Ok(true)
        }
        "--recreate-lock-file" => {
            opts.recreate_lock_file = true;
            *idx += 1;
            Ok(true)
        }
        // Silently accept common cosmetic / compatibility flags so drop-in scripts never break
        "-v" | "--verbose" | "-Q" | "--quiet" | "--accept-flake-config" => {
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
