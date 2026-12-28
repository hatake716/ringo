use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    io,
    sync::Arc,
};

use futures::{
    StreamExt,
    future::{BoxFuture, FutureExt},
    stream,
};
use hashbrown::HashMap;
use nix_compat::{
    derivation::{OutputHash, OutputHashMode, OutputName, UnverifiedDerivation},
    narinfo::VerifyingKey,
    nixhash::{CAHash, HashAlgo, NixHash, NixHashDigester},
    store_path::{StorePath, StorePathNameBuf, StorePathRef, current_store_dir},
};
use parking_lot::RwLock;
use snix_build::buildservice::{BuildService, BuildUpdate};
use snix_castore::{
    Node, blob_engine::BlobEngine, directoryservice::DirectoryService, import::fs::ingest_path,
};
use snix_store::{
    nar::{DiskExtraHash, NarCalculationService, scan_and_hash_path},
    path_info::{DiskTransferMode, PathMetadata},
    pathinfoservice::PathInfoService,
};
use snix_store::path_info::PathInfo;
use tokio::{io::AsyncReadExt, sync::Semaphore};
use tracing::{Level, Span, debug, instrument, warn};
use tracing_indicatif::span_ext::IndicatifSpanExt;
use url::Url;

use crate::{
    builder::{self, attrs::BuilderConfig},
    builtin_builders::maybe_execute_builtin_builder,
    fetchers::{Fetch, Fetcher},
    known_paths::KnownPaths,
    singleflight::SingleFlight,
};

type DynamicFetcher = Fetcher<
    Arc<dyn BlobEngine>,
    Arc<dyn DirectoryService>,
    Arc<dyn PathInfoService>,
    Arc<dyn NarCalculationService>,
>;

type FetchSingleFlight = SingleFlight<StorePath, Result<PathMetadata, Arc<io::Error>>>;
type SubstituteSingleFlight =
    SingleFlight<StorePath, Result<Option<PathMetadata>, Arc<io::Error>>>;
type DerivationSingleFlight =
    SingleFlight<StorePath, Result<Arc<HashMap<StorePath, PathMetadata>>, Arc<io::Error>>>;

const MAX_DRV_CACHE_ENTRIES: usize = 65_536;

/// Runtime configuration for [`BuildScheduler`] (binary caches, signature verification, build cores).
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Binary cache substituter URLs (e.g. `https://cache.nixos.org`, `file:///tmp/cache`).
    pub substituters: Vec<Url>,
    /// Trusted Ed25519 verifying keys for binary cache narinfos.
    pub trusted_public_keys: Vec<VerifyingKey>,
    /// Require valid Ed25519 signature from `trusted_public_keys` when substituting (Nix default: true).
    pub require_sigs: bool,
    /// Optional `NIX_BUILD_CORES` override passed into sandbox builds.
    pub build_cores: Option<usize>,
    /// Whether to stream build stdout/stderr to host stderr.
    pub print_build_logs: bool,
    /// Fall back to local builds when a binary cache substitution fails (non-404 error).
    pub fallback: bool,
    /// Whether local derivation builds are permitted (`max-jobs > 0`).
    pub allow_local_builds: bool,
    /// Negative `.narinfo` cache TTL in seconds (`0` disables negative caching).
    pub narinfo_cache_negative_ttl: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            substituters: Vec::new(),
            trusted_public_keys: Vec::new(),
            require_sigs: false,
            build_cores: None,
            print_build_logs: false,
            fallback: true,
            allow_local_builds: true,
            narinfo_cache_negative_ttl: 3600,
        }
    }
}

/// Result of querying missing paths for a set of derivations / store paths (`QueryMissing` / `--dry-run`).
#[derive(Debug, Default, Clone)]
pub struct MissingPathsSummary {
    pub will_build: Vec<StorePath>,
    pub will_substitute: Vec<StorePath>,
    pub unknown: Vec<StorePath>,
    pub download_size: u64,
    pub nar_size: u64,
}

/// Handles store path realization, dependencies resolution, substitution,
/// builtin builders, FOD hash & outputChecks verification, and persisting results to [PathInfoService].
pub struct BuildScheduler {
    pub blob_engine: Arc<dyn BlobEngine>,
    pub directory_service: Arc<dyn DirectoryService>,
    pub path_info_service: Arc<dyn PathInfoService>,
    pub nar_calculation_service: Arc<dyn NarCalculationService>,
    pub build_service: Arc<dyn BuildService>,
    pub fetcher: DynamicFetcher,
    pub known_paths: Arc<RwLock<KnownPaths>>,
    config: RwLock<SchedulerConfig>,
    concurrent_builds: Arc<Semaphore>,
    concurrent_fetches: Arc<Semaphore>,
    in_flight_fetches: FetchSingleFlight,
    in_flight_substitutions: SubstituteSingleFlight,
    in_flight_derivations: DerivationSingleFlight,
    drv_cache: RwLock<HashMap<StorePath, Arc<UnverifiedDerivation>>>,
    max_concurrent_inputs: usize,
}

impl BuildScheduler {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        path_info_service: Arc<dyn PathInfoService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
        build_service: Arc<dyn BuildService>,
        hashed_mirrors: Vec<Url>,
        max_concurrent_jobs: usize,
        max_concurrent_fetches: usize,
    ) -> Self {
        let known_paths = Arc::new(RwLock::new(KnownPaths::default()));
        let fetcher = Fetcher::new(
            blob_engine.clone(),
            directory_service.clone(),
            path_info_service.clone(),
            nar_calculation_service.clone(),
            hashed_mirrors,
        );
        Self {
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            build_service,
            fetcher,
            known_paths,
            config: RwLock::new(SchedulerConfig::default()),
            concurrent_builds: Arc::new(Semaphore::new(max_concurrent_jobs.max(1))),
            concurrent_fetches: Arc::new(Semaphore::new(max_concurrent_fetches.max(1))),
            in_flight_fetches: SingleFlight::default(),
            in_flight_substitutions: SingleFlight::default(),
            in_flight_derivations: SingleFlight::default(),
            drv_cache: RwLock::new(HashMap::new()),
            max_concurrent_inputs: max_concurrent_jobs.max(16),
        }
    }

    /// Update scheduler configuration (substituters, trusted public keys, build cores, log printing).
    pub fn set_config(&self, config: SchedulerConfig) {
        self.fetcher
            .set_narinfo_negative_ttl(std::time::Duration::from_secs(
                config.narinfo_cache_negative_ttl,
            ));
        *self.config.write() = config;
    }

    /// Get a snapshot of the current [`SchedulerConfig`].
    pub fn config(&self) -> SchedulerConfig {
        self.config.read().clone()
    }

    async fn resolve_metadata_map_to_path_info(
        &self,
        map: HashMap<StorePath, PathMetadata>,
    ) -> io::Result<HashMap<StorePath, PathInfo>> {
        let mut out = HashMap::with_capacity(map.len());
        for (sp, _) in map {
            let pi = self
                .path_info_service
                .get(*sp.digest())
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other(format!("path info missing for '{sp}'")))?;
            out.insert(sp, pi);
        }
        Ok(out)
    }

    /// Deduplicate binary cache substitution per store path across concurrent DAG branches.
    async fn try_substitute_store_path_metadata_dedup(
        self: &Arc<Self>,
        store_path: &StorePath,
    ) -> io::Result<Option<PathMetadata>> {
        let cfg = self.config();
        if cfg.substituters.is_empty() {
            return Ok(None);
        }
        let this = Arc::clone(self);
        let sp = store_path.clone();
        self.in_flight_substitutions
            .execute(store_path, move || async move {
                if let Some(meta) = this
                    .path_info_service
                    .get_metadata(*sp.digest())
                    .await
                    .map_err(|e| Arc::new(io::Error::other(e)))?
                {
                    return Ok(Some(meta));
                }
                this.try_substitute_store_path_metadata(&sp)
                    .await
                    .map_err(Arc::new)
            })
            .await
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }

    /// Try to substitute a store path (and its transitive closure) from configured binary caches,
    /// returning lightweight [`PathMetadata`] without ingesting into castore memory.
    pub async fn try_substitute_store_path_metadata(
        &self,
        store_path: &StorePath,
    ) -> io::Result<Option<PathMetadata>> {
        let cfg = self.config();
        if cfg.substituters.is_empty() {
            return Ok(None);
        }

        match self
            .fetcher
            .fetch_closure_from_substituters_metadata(
                &cfg.substituters,
                store_path,
                &cfg.trusted_public_keys,
                cfg.require_sigs,
            )
            .await
        {
            Ok(meta) => {
                debug!(%store_path, "substituted store path from binary cache");
                Ok(Some(meta))
            }
            Err(e) if crate::fetchers::is_fetcher_not_found(&e) => {
                debug!(%store_path, error = %e, "substituter miss");
                Ok(None)
            }
            Err(e) => {
                warn!(%store_path, error = %e, "binary cache substitution failed");
                eprintln!(
                    "warning: substitution of '{}' failed: {}",
                    store_path.to_absolute_path(),
                    e
                );
                if !cfg.fallback {
                    Err(io::Error::other(format!(
                        "substitution of '{}' failed: {}",
                        store_path.to_absolute_path(),
                        e
                    )))
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Try to substitute a store path (and its transitive closure) from configured binary caches.
    pub async fn try_substitute_store_path(
        &self,
        store_path: &StorePath,
    ) -> io::Result<Option<PathInfo>> {
        let Some(meta) = self.try_substitute_store_path_metadata(store_path).await? else {
            return Ok(None);
        };
        self.path_info_service
            .get(*meta.store_path.digest())
            .await
            .map_err(io::Error::other)
    }

    /// Realizes a given [StorePath] by substituting, fetching, or building it, returning
    /// lightweight [`PathMetadata`] without ingesting local store contents into castore memory.
    #[instrument(skip_all, fields(%store_path), ret(level = Level::TRACE), err(level = Level::TRACE))]
    pub async fn realize_store_path_metadata(
        self: &Arc<Self>,
        store_path: &StorePathRef<'_>,
    ) -> io::Result<Option<PathMetadata>> {
        if let Some(meta) = self
            .path_info_service
            .get_metadata(*store_path.digest())
            .await
            .map_err(io::Error::other)?
        {
            return Ok(Some(meta));
        }

        // We must ensure we drop the borrow before any await points, hence the scope and a tuple.
        let fetch_or_drv = {
            let known_paths = self.known_paths.read();
            (
                known_paths.get_fetch_for_output_path(store_path),
                known_paths
                    .get_drv_path_for_output_path(store_path)
                    .cloned(),
            )
        };
        // We check for fetches first, as we might have both native
        // fetchers and FODs in KnownPaths, and prefer the former.
        match fetch_or_drv {
            (Some((name, fetch)), _) => self
                .realize_fetch(store_path.to_owned(), name, fetch)
                .await
                .map(Some),
            (_, Some(drv)) => self
                .realize_derivation_metadata(store_path, drv)
                .await
                .map(Some),
            (_, _) => {
                self.try_substitute_store_path_metadata_dedup(&store_path.to_owned())
                    .await
            }
        }
    }

    /// Realizes a given [StorePath] by substituting, fetching, or building it.
    ///
    /// If the path is already present in [PathInfoService], it returns immediately.
    /// If the path is in KnownPaths, a fetch or build is triggered, by calling realize_{fetch,derivation} respectively.
    /// If it is unknown to both [PathInfoService] and [KnownPaths], attempts binary cache substitution before returning Ok(None).
    #[instrument(skip_all, fields(%store_path), ret(level = Level::TRACE), err(level = Level::TRACE))]
    pub async fn realize_store_path(
        self: &Arc<Self>,
        store_path: &StorePathRef<'_>,
    ) -> io::Result<Option<PathInfo>> {
        let Some(meta) = self.realize_store_path_metadata(store_path).await? else {
            return Ok(None);
        };
        self.path_info_service
            .get(*meta.store_path.digest())
            .await
            .map_err(io::Error::other)
    }

    async fn realize_fetch(
        self: &Arc<Self>,
        store_path: StorePath,
        name: StorePathNameBuf,
        fetch: Fetch,
    ) -> io::Result<PathMetadata> {
        let this = Arc::clone(self);
        self.in_flight_fetches
            .execute(&store_path.clone(), move || async move {
                this.execute_fetch(&store_path, name, fetch)
                    .await
                    .map_err(Arc::new)
            })
            .await
            // It's unfortunate but io::Error isn't Clone, consider introducing a better error type
            // for builds instead of io::Error.
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }

    async fn execute_fetch(
        &self,
        store_path: &StorePath,
        name: StorePathNameBuf,
        fetch: Fetch,
    ) -> io::Result<PathMetadata> {
        // Check again if the fetch is already present and immediately return if so.
        if let Some(meta) = self
            .path_info_service
            .get_metadata(*store_path.digest())
            .await
            .map_err(io::Error::other)?
        {
            return Ok(meta);
        }

        let _permit = self
            .concurrent_fetches
            .acquire()
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;

        let (sp, meta) = self
            .fetcher
            .ingest_and_persist_metadata(&name, fetch)
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        debug_assert_eq!(
            sp,
            store_path.as_ref(),
            "store path returned from fetcher must match store path in known paths"
        );

        Ok(meta)
    }

    fn realize_derivation_metadata<'a>(
        self: &'a Arc<Self>,
        target_store_path: &'a StorePathRef<'_>,
        drv_path: StorePath,
    ) -> BoxFuture<'a, io::Result<PathMetadata>> {
        async move {
            let drv = self.load_derivation_arc(&drv_path).await?;
            let target_owned = target_store_path.to_owned();
            let req_outs: Option<BTreeSet<OutputName>> = drv
                .outputs()
                .iter()
                .find(|(_, sp)| *sp == &target_owned)
                .map(|(name, _)| BTreeSet::from([name.clone()]));
            let outputs_map = self
                .realize_drv_arc_outputs(&drv_path, drv, req_outs.as_ref(), false)
                .await?;

            outputs_map.get(target_store_path).cloned().ok_or_else(|| {
                io::Error::other("derivation execution did not produce requested store path")
            })
        }
        .boxed()
    }

    /// Realize only the specified `requested_outputs` (or all outputs when `None` or empty) of
    /// `drv_path`, returning [`PathMetadata`] without ingesting into castore memory.
    pub async fn realize_derivation_outputs_metadata_for(
        self: &Arc<Self>,
        drv_path: &StorePath,
        requested_outputs: Option<&BTreeSet<OutputName>>,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathMetadata>> {
        let drv = self.load_derivation_arc(drv_path).await?;
        self.realize_drv_arc_outputs(drv_path, drv, requested_outputs, check_mode)
            .await
    }

    /// Zero-RAM variant of [`Self::realize_derivation_outputs`] returning [`PathMetadata`].
    pub async fn realize_derivation_outputs_metadata(
        self: &Arc<Self>,
        drv_path: &StorePath,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathMetadata>> {
        self.realize_derivation_outputs_metadata_for(drv_path, None, check_mode)
            .await
    }

    /// Realize all (or selected) outputs of a derivation registered in `known_paths` (or stored as a `.drv` in `path_info_service`).
    pub async fn realize_derivation_outputs(
        self: &Arc<Self>,
        drv_path: &StorePath,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathInfo>> {
        let meta_map = self
            .realize_derivation_outputs_metadata(drv_path, check_mode)
            .await?;
        self.resolve_metadata_map_to_path_info(meta_map).await
    }

    /// Zero-RAM variant of [`Self::execute_unverified_derivation`] returning [`PathMetadata`].
    pub async fn execute_unverified_derivation_metadata(
        self: &Arc<Self>,
        drv_path: &StorePath,
        drv: UnverifiedDerivation,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathMetadata>> {
        self.realize_drv_arc_outputs(drv_path, Arc::new(drv), None, check_mode)
            .await
    }

    /// Execute an [`UnverifiedDerivation`] directly (used by daemon `BuildDerivation` and `nix-store -r`).
    pub async fn execute_unverified_derivation(
        self: &Arc<Self>,
        drv_path: &StorePath,
        drv: UnverifiedDerivation,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathInfo>> {
        let meta_map = self
            .execute_unverified_derivation_metadata(drv_path, drv, check_mode)
            .await?;
        self.resolve_metadata_map_to_path_info(meta_map).await
    }

    fn cache_derivation_arc(
        &self,
        drv_path: &StorePath,
        drv: UnverifiedDerivation,
    ) -> Arc<UnverifiedDerivation> {
        let arc = Arc::new(drv);
        let mut cache = self.drv_cache.write();
        if cache.len() >= MAX_DRV_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(drv_path.clone(), Arc::clone(&arc));
        arc
    }

    /// Load a cached `Arc<UnverifiedDerivation>` from memory, `known_paths`, disk, or castore.
    async fn load_derivation_arc(&self, drv_path: &StorePath) -> io::Result<Arc<UnverifiedDerivation>> {
        if let Some(cached) = self.drv_cache.read().get(drv_path).cloned() {
            return Ok(cached);
        }
        if let Some(drv) = self.known_paths.read().get_drv_by_drvpath(&drv_path.as_ref()) {
            return Ok(self.cache_derivation_arc(drv_path, drv.as_unverified().clone()));
        }
        if let Some(store_dir) = self.path_info_service.local_store_dir() {
            let disk_path = store_dir.join(drv_path.to_string());
            if let Ok(bytes) = tokio::fs::read(&disk_path).await {
                let drv = UnverifiedDerivation::from_aterm_bytes(&bytes).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("failed to parse derivation {drv_path}: {e:?}"),
                    )
                })?;
                return Ok(self.cache_derivation_arc(drv_path, drv));
            }
        }
        let pi = self
            .path_info_service
            .get(*drv_path.digest())
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other(format!("derivation {drv_path} not found in store")))?;
        let Node::File { digest, size, .. } = pi.node else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("derivation {drv_path} is not a regular file"),
            ));
        };
        let mut reader = self
            .blob_engine
            .open_read(&digest, Some(size))
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("blob {digest} for derivation {drv_path} not found"),
                )
            })?;
        let mut bytes = Vec::with_capacity(size as usize);
        reader.read_to_end(&mut bytes).await?;
        let drv = UnverifiedDerivation::from_aterm_bytes(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("failed to parse derivation {drv_path}: {e:?}"),
            )
        })?;
        Ok(self.cache_derivation_arc(drv_path, drv))
    }

    /// Load a derivation either from `drv_cache`, `known_paths`, directly from the local `/nix/store/<drv>` file,
    /// or by reading its ATerm `.drv` file from `path_info_service` + `blob_engine`.
    pub async fn load_derivation(&self, drv_path: &StorePath) -> io::Result<UnverifiedDerivation> {
        Ok((*self.load_derivation_arc(drv_path).await?).clone())
    }

    /// Collect missing derivations for `QueryMissing` / `--dry-run`, scoped to `requested_outputs` per target.
    ///
    /// Probes configured substituters concurrently for missing requested outputs (respecting
    /// `allowSubstitutes`), populates `will_substitute` / `download_size` / `nar_size`, and only
    /// recurses into `input_derivations` for paths that must be built locally.
    pub async fn query_missing_for_derivations_with_outputs(
        &self,
        targets: &[(StorePath, Option<BTreeSet<OutputName>>)],
    ) -> io::Result<MissingPathsSummary> {
        let cfg = self.config();
        let mut summary = MissingPathsSummary::default();
        // `None` means all outputs of that derivation were already checked; `Some(set)` tracks checked names.
        let mut checked_outputs: HashMap<StorePath, Option<BTreeSet<OutputName>>> = HashMap::new();
        let mut will_build_set: HashSet<StorePath> = HashSet::new();
        let mut will_sub_set: HashSet<StorePath> = HashSet::new();
        let mut unknown_set: HashSet<StorePath> = HashSet::new();
        let mut queue: VecDeque<(StorePath, Option<BTreeSet<OutputName>>)> =
            targets.iter().cloned().collect();

        struct WaveEntry {
            drv_path: StorePath,
            drv: Arc<UnverifiedDerivation>,
            missing_outputs: Vec<StorePath>,
            allow_substitutes: bool,
        }

        while !queue.is_empty() {
            let mut wave: Vec<WaveEntry> = Vec::with_capacity(16);
            while wave.len() < 16 {
                let Some((drv_path, req_outs)) = queue.pop_front() else {
                    break;
                };
                let need_all = req_outs.as_ref().is_none_or(BTreeSet::is_empty);
                let new_req_outs: Option<BTreeSet<OutputName>> =
                    match checked_outputs.get_mut(&drv_path) {
                        Some(None) => continue,
                        Some(Some(prev)) => {
                            if need_all {
                                checked_outputs.insert(drv_path.clone(), None);
                                None
                            } else {
                                let req = req_outs.unwrap();
                                let diff: BTreeSet<OutputName> =
                                    req.difference(prev).cloned().collect();
                                if diff.is_empty() {
                                    continue;
                                }
                                prev.extend(diff.iter().cloned());
                                Some(diff)
                            }
                        }
                        None => {
                            if need_all {
                                checked_outputs.insert(drv_path.clone(), None);
                                None
                            } else {
                                let req = req_outs.unwrap();
                                checked_outputs.insert(drv_path.clone(), Some(req.clone()));
                                Some(req)
                            }
                        }
                    };

                let Ok(drv) = self.load_derivation_arc(&drv_path).await else {
                    if unknown_set.insert(drv_path.clone()) {
                        summary.unknown.push(drv_path);
                    }
                    continue;
                };

                let outputs_to_check = select_output_paths(&drv, new_req_outs.as_ref())?;
                let mut missing_outputs = Vec::new();
                for (_, out_sp) in outputs_to_check {
                    if !self
                        .path_info_service
                        .has(*out_sp.digest())
                        .await
                        .map_err(io::Error::other)?
                    {
                        missing_outputs.push(out_sp);
                    }
                }
                if missing_outputs.is_empty() {
                    continue;
                }

                let allow_substitutes = !cfg.substituters.is_empty()
                    && drv
                        .environment()
                        .get("allowSubstitutes")
                        .map(|b| b.as_slice() != b"0" && b.as_slice() != b"false")
                        .unwrap_or(true);

                wave.push(WaveEntry {
                    drv_path,
                    drv,
                    missing_outputs,
                    allow_substitutes,
                });
            }

            if wave.is_empty() {
                continue;
            }

            let probe_targets: Vec<(usize, StorePath)> = wave
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.allow_substitutes)
                .flat_map(|(idx, entry)| {
                    entry
                        .missing_outputs
                        .iter()
                        .map(move |sp| (idx, sp.clone()))
                })
                .collect();

            let probe_results: Vec<(usize, Result<Vec<(StorePath, u64, u64)>, _>)> =
                stream::iter(probe_targets)
                    .map(|(idx, sp)| {
                        let cfg_ref = &cfg;
                        async move {
                            let res = self
                                .fetcher
                                .probe_substituter_closure(
                                    &cfg_ref.substituters,
                                    &sp,
                                    &cfg_ref.trusted_public_keys,
                                    cfg_ref.require_sigs,
                                )
                                .await;
                            (idx, res)
                        }
                    })
                    .buffer_unordered(16)
                    .collect()
                    .await;

            let mut per_entry_ok = vec![true; wave.len()];
            let mut per_entry_sub: Vec<Vec<(StorePath, u64, u64)>> =
                vec![Vec::new(); wave.len()];
            for (idx, res) in probe_results {
                match res {
                    Ok(closure_items) => per_entry_sub[idx].extend(closure_items),
                    Err(_) => per_entry_ok[idx] = false,
                }
            }

            for (idx, entry) in wave.into_iter().enumerate() {
                if entry.allow_substitutes && per_entry_ok[idx] {
                    for (sub_sp, dl_size, nar_size) in per_entry_sub[idx].drain(..) {
                        if will_sub_set.insert(sub_sp.clone()) {
                            summary.will_substitute.push(sub_sp);
                            summary.download_size = summary.download_size.saturating_add(dl_size);
                            summary.nar_size = summary.nar_size.saturating_add(nar_size);
                        }
                    }
                } else if will_build_set.insert(entry.drv_path.clone()) {
                    summary.will_build.push(entry.drv_path.clone());
                    for (input_drv, outs) in entry.drv.input_derivations() {
                        queue.push_back((input_drv.clone(), Some(outs.clone())));
                    }
                }
            }
        }
        Ok(summary)
    }

    /// Recursively collect missing derivations / store paths for `QueryMissing` and `--dry-run`.
    pub async fn query_missing_for_derivations(
        &self,
        drv_paths: &[StorePath],
    ) -> io::Result<MissingPathsSummary> {
        let targets: Vec<(StorePath, Option<BTreeSet<OutputName>>)> =
            drv_paths.iter().map(|d| (d.clone(), None)).collect();
        self.query_missing_for_derivations_with_outputs(&targets)
            .await
    }

    fn realize_drv_arc_outputs_boxed(
        self: Arc<Self>,
        drv_path: StorePath,
        drv: Arc<UnverifiedDerivation>,
        requested_outputs: Option<BTreeSet<OutputName>>,
        check_mode: bool,
    ) -> BoxFuture<'static, io::Result<HashMap<StorePath, PathMetadata>>> {
        async move {
            self.realize_drv_arc_outputs(&drv_path, drv, requested_outputs.as_ref(), check_mode)
                .await
        }
        .boxed()
    }

    /// Realize `requested_outputs` (or all outputs when `None`/empty) of `drv`, checking local
    /// availability and binary caches strictly for `requested_outputs` before falling back to
    /// a `SingleFlight`-deduplicated local build with concurrent input realization.
    async fn realize_drv_arc_outputs(
        self: &Arc<Self>,
        drv_path: &StorePath,
        drv: Arc<UnverifiedDerivation>,
        requested_outputs: Option<&BTreeSet<OutputName>>,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathMetadata>> {
        let target_outputs = select_output_paths(&drv, requested_outputs)?;

        // Fast path: check ONLY requested outputs before reading any input `.drv` files.
        let mut existing_targets = HashMap::with_capacity(target_outputs.len());
        for (_, output_path) in &target_outputs {
            if let Some(meta) = self
                .path_info_service
                .get_metadata(*output_path.digest())
                .await
                .map_err(io::Error::other)?
            {
                existing_targets.insert(output_path.clone(), meta);
            }
        }

        if !check_mode && !target_outputs.is_empty() && existing_targets.len() == target_outputs.len() {
            return Ok(existing_targets);
        }

        // Preserve native Fetch priority over FOD derivation execution when registered in KnownPaths.
        if !check_mode && target_outputs.len() == 1 {
            let only_sp = &target_outputs[0].1;
            let native_fetch = self
                .known_paths
                .read()
                .get_fetch_for_output_path(&only_sp.as_ref());
            if let Some((name, fetch)) = native_fetch {
                let meta = self.realize_fetch(only_sp.clone(), name, fetch).await?;
                return Ok(HashMap::from([(only_sp.clone(), meta)]));
            }
        }

        // Check `allowSubstitutes` and substitute ONLY missing requested outputs concurrently.
        let cfg = self.config();
        let allow_substitutes = drv
            .environment()
            .get("allowSubstitutes")
            .map(|b| b.as_slice() != b"0" && b.as_slice() != b"false")
            .unwrap_or(true);

        if !check_mode && allow_substitutes && !cfg.substituters.is_empty() {
            let missing_targets: Vec<StorePath> = target_outputs
                .iter()
                .filter_map(|(_, sp)| (!existing_targets.contains_key(sp)).then(|| sp.clone()))
                .collect();

            let mut substituted = existing_targets;
            let mut all_subbed = true;
            let mut sub_stream = stream::iter(missing_targets)
                .map(|sp| {
                    let this = Arc::clone(self);
                    async move {
                        let meta = this.try_substitute_store_path_metadata_dedup(&sp).await?;
                        Ok::<_, io::Error>((sp, meta))
                    }
                })
                .buffer_unordered(4);

            while let Some(res) = sub_stream.next().await {
                match res? {
                    (sp, Some(meta)) => {
                        substituted.insert(sp, meta);
                    }
                    (_, None) => {
                        all_subbed = false;
                        break;
                    }
                }
            }
            if all_subbed && substituted.len() == target_outputs.len() {
                return Ok(substituted);
            }
        }

        if check_mode {
            return self.execute_local_build(drv_path, drv, true).await;
        }

        let this = Arc::clone(self);
        let drv_owned = drv_path.clone();
        let built_arc = self
            .in_flight_derivations
            .execute(drv_path, move || async move {
                this.execute_local_build(&drv_owned, drv, false)
                    .await
                    .map(Arc::new)
                    .map_err(Arc::new)
            })
            .await
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))?;

        Ok((*built_arc).clone())
    }

    #[instrument(
        skip(self, drv),
        fields(%drv_path, indicatif.pb_show=tracing::field::Empty),
        ret(level = Level::TRACE),
        err(level = Level::TRACE)
    )]
    async fn execute_local_build(
        self: &Arc<Self>,
        drv_path: &StorePath,
        drv: Arc<UnverifiedDerivation>,
        check_mode: bool,
    ) -> io::Result<HashMap<StorePath, PathMetadata>> {
        // Check all outputs (needed for check_mode `--check` comparison and avoiding duplicate work).
        let mut existing_outputs = HashMap::new();
        for output_path in drv.outputs().store_paths() {
            if let Some(meta) = self
                .path_info_service
                .get_metadata(*output_path.digest())
                .await
                .map_err(io::Error::other)?
            {
                existing_outputs.insert(output_path.clone(), meta);
            }
        }
        if !check_mode && !existing_outputs.is_empty() && existing_outputs.len() == drv.outputs().len() {
            return Ok(existing_outputs);
        }

        let cfg = self.config();
        if !cfg.allow_local_builds {
            return Err(io::Error::other(format!(
                "unable to start any build for '{}'; max-jobs is 0 and the path could not be substituted",
                drv_path.to_absolute_path()
            )));
        }
        let builder_cfg = BuilderConfig {
            build_cores: cfg.build_cores,
        };

        let span = Span::current();
        span.pb_start();
        span.pb_set_style(&snix_tracing::PB_SPINNER_STYLE);
        span.pb_set_message(&format!("⏳Waiting for inputs {}", drv_path));

        enum DirectInputTask {
            Source(StorePath),
            DrvOutputs {
                input_drv: StorePath,
                outs: BTreeSet<OutputName>,
            },
        }

        let mut tasks = Vec::with_capacity(drv.input_sources().len() + drv.input_derivations().len());
        for sp in drv.input_sources() {
            tasks.push(DirectInputTask::Source(sp.clone()));
        }
        for (input_drv, outs) in drv.input_derivations() {
            tasks.push(DirectInputTask::DrvOutputs {
                input_drv: input_drv.clone(),
                outs: outs.clone(),
            });
        }

        // Realize all direct inputs concurrently, scoped cleanly to their requested output names
        // and deduplicated via SingleFlight, BEFORE acquiring a build semaphore slot.
        let mut direct_input_set: BTreeSet<StorePath> = BTreeSet::new();
        let mut inputs_stream = stream::iter(tasks)
            .map(|task| {
                let this = Arc::clone(self);
                let parent_drv = drv_path.clone();
                async move {
                    match task {
                        DirectInputTask::Source(sp) => {
                            let meta = Box::pin(this.realize_store_path_metadata(&sp.as_ref())).await?;
                            meta.ok_or_else(|| {
                                io::Error::other(format!(
                                    "failed to realize direct input {sp} for {parent_drv}"
                                ))
                            })?;
                            Ok::<Vec<StorePath>, io::Error>(vec![sp])
                        }
                        DirectInputTask::DrvOutputs { input_drv, outs } => {
                            let in_drv_ast = this.load_derivation_arc(&input_drv).await?;
                            let needed = select_output_paths(&in_drv_ast, Some(&outs))?;
                            Arc::clone(&this)
                                .realize_drv_arc_outputs_boxed(
                                    input_drv,
                                    in_drv_ast,
                                    Some(outs),
                                    false,
                                )
                                .await?;
                            Ok(needed.into_iter().map(|(_, sp)| sp).collect())
                        }
                    }
                }
            })
            .buffer_unordered(self.max_concurrent_inputs);

        while let Some(res) = inputs_stream.next().await {
            for sp in res? {
                direct_input_set.insert(sp);
            }
        }
        let direct_inputs: Vec<StorePath> = direct_input_set.into_iter().collect();

        let resolved_inputs = self.collect_input_closure_metadata(&direct_inputs).await?;

        // Dispatch native Nix builtin builders (`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`)
        if let Some(builtin_outputs) = maybe_execute_builtin_builder(
            drv_path,
            &drv,
            &resolved_inputs,
            &self.blob_engine,
            &self.directory_service,
            &self.path_info_service,
            &self.nar_calculation_service,
            &self.fetcher,
        )
        .await?
        {
            return Ok(builtin_outputs);
        }

        let fod_expected: Option<OutputHash> = drv.outputs().as_fixed_output_hash().cloned();
        let ca = drv
            .fod_digest()
            .map(|fod| CAHash::Nar(NixHash::Sha256(fod.into())));

        // Capture output name -> StorePath mapping in deterministic order
        let output_entries: Vec<(OutputName, StorePath)> = drv
            .outputs()
            .iter()
            .map(|(n, p)| (n.clone(), p.clone()))
            .collect();

        let use_local_inputs = self.build_service.local_store_dir().is_some()
            && self.path_info_service.local_store_dir().is_some();
        let input_nodes: Option<BTreeMap<StorePath, Node>> = if use_local_inputs {
            None
        } else {
            let mut nodes = BTreeMap::new();
            for sp in resolved_inputs.keys() {
                let pi = self
                    .path_info_service
                    .get(*sp.digest())
                    .await
                    .map_err(io::Error::other)?
                    .ok_or_else(|| {
                        io::Error::other(format!("path info missing in store for input {sp}"))
                    })?;
                nodes.insert(sp.clone(), pi.node);
            }
            Some(nodes)
        };

        let (build_request, drv_opts) = builder::derivation_into_build_request_from_metadata(
            (*drv).clone(),
            &resolved_inputs,
            input_nodes.as_ref(),
            &builder_cfg,
        )?;

        // Assemble a list of all outputs, as well as a mapping table from output path to
        // possible reference paths.
        // We need this to understand the response later.
        let store_prefix = format!("{}/", current_store_dir().trim_start_matches('/'));
        let output_paths: Vec<StorePath> = build_request
            .outputs
            .iter()
            .map(|o| {
                StorePath::from_bytes(
                    o.path
                        .strip_prefix(&store_prefix)
                        .expect("output doesn't have expected store_dir prefix")
                        .as_bytes(),
                )
                .expect("Snix bug: cannot parse output as StorePath")
            })
            .collect();
        let output_needles: Vec<Vec<String>> = build_request
            .outputs
            .iter()
            .map(|o| o.refscan_needles.clone())
            .collect();
        let refs_per_path: BTreeMap<&StorePath, Vec<&StorePath>> = output_paths
            .iter()
            .map(|o| {
                (
                    o,
                    output_paths.iter().chain(resolved_inputs.keys()).collect(),
                )
            })
            .collect();

        span.pb_set_message(&format!("🔨Building {}", drv_path));

        let _permit = self
            .concurrent_builds
            .acquire()
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;

        enum OutputPayload {
            Castore(Node),
            LocalDisk {
                host_path: std::path::PathBuf,
                extra_hash: Option<NixHash>,
                _sandbox_guard: Arc<dyn std::any::Any + Send + Sync>,
            },
        }

        // Create a build, await its completion and return a list of output data.
        struct ProducedOutput {
            output_name: OutputName,
            output_path: StorePath,
            payload: OutputPayload,
            references: Vec<StorePath>,
            nar_size: u64,
            nar_sha256: [u8; 32],
        }

        let extra_hash_req = match &fod_expected {
            Some(exp) => match exp.mode {
                OutputHashMode::Flat | OutputHashMode::Text => {
                    DiskExtraHash::FlatFod(exp.hash.algo())
                }
                OutputHashMode::Recursive => DiskExtraHash::Recursive(exp.hash.algo()),
                OutputHashMode::Git => DiskExtraHash::Git(exp.hash.algo()),
            },
            None => DiskExtraHash::None,
        };

        let mut produced_outputs: Vec<ProducedOutput> = Vec::with_capacity(output_paths.len());
        let mut build_updates = self.build_service.do_build(build_request);

        while let Some(build_update) = build_updates.next().await {
            match build_update {
                BuildUpdate::ProducedOutput {
                    node,
                    idx,
                    refscan_needles,
                } => {
                    let i = usize::try_from(idx)
                        .map_err(|_| io::Error::other("invalid idx"))?;
                    let output_path = output_paths
                        .get(i)
                        .ok_or_else(|| std::io::Error::other("invalid idx"))?;
                    let output_name = output_entries
                        .get(i)
                        .map(|(n, _)| n.clone())
                        .unwrap_or_else(OutputName::out);

                    // ensure we only receive each ProducedOutput once.
                    if produced_outputs
                        .iter()
                        .any(|e| e.output_path == *output_path)
                    {
                        return Err(io::Error::other("received output multiple times"));
                    }

                    let mut references = Vec::with_capacity(refscan_needles.len());
                    for needle_idx in refscan_needles {
                        let ref_sp = *refs_per_path
                            .get(output_path)
                            .ok_or(std::io::Error::other("invalid output"))?
                            .get(needle_idx as usize)
                            .ok_or(std::io::Error::other("invalid needle_idx"))?;
                        references.push(ref_sp.to_owned());
                    }
                    // Produce references sorted by name for consistency with nix narinfos
                    references.sort();
                    references.dedup();

                    let (nar_size, nar_sha256) = self
                        .nar_calculation_service
                        .calculate_nar(&node)
                        .await
                        .map_err(io::Error::other)?;

                    produced_outputs.push(ProducedOutput {
                        output_name,
                        output_path: output_path.clone(),
                        payload: OutputPayload::Castore(node),
                        references,
                        nar_size,
                        nar_sha256,
                    });
                }
                BuildUpdate::ProducedLocalOutput {
                    host_path,
                    idx,
                    _sandbox_guard,
                } => {
                    let i = usize::try_from(idx)
                        .map_err(|_| io::Error::other("invalid idx"))?;
                    let output_path = output_paths
                        .get(i)
                        .ok_or_else(|| std::io::Error::other("invalid idx"))?;
                    let output_name = output_entries
                        .get(i)
                        .map(|(n, _)| n.clone())
                        .unwrap_or_else(OutputName::out);

                    if produced_outputs
                        .iter()
                        .any(|e| e.output_path == *output_path)
                    {
                        return Err(io::Error::other("received output multiple times"));
                    }

                    let needles = output_needles.get(i).cloned().unwrap_or_default();
                    let scan =
                        scan_and_hash_path(host_path.clone(), needles, extra_hash_req).await?;

                    let mut references = Vec::with_capacity(scan.refscan_needles.len());
                    for needle_idx in scan.refscan_needles {
                        let ref_sp = *refs_per_path
                            .get(output_path)
                            .ok_or(std::io::Error::other("invalid output"))?
                            .get(needle_idx as usize)
                            .ok_or(std::io::Error::other("invalid needle_idx"))?;
                        references.push(ref_sp.to_owned());
                    }
                    references.sort();
                    references.dedup();

                    produced_outputs.push(ProducedOutput {
                        output_name,
                        output_path: output_path.clone(),
                        payload: OutputPayload::LocalDisk {
                            host_path,
                            extra_hash: scan.extra_hash,
                            _sandbox_guard,
                        },
                        references,
                        nar_size: scan.nar_size,
                        nar_sha256: scan.nar_sha256,
                    });
                }
                BuildUpdate::ProducedStdout(stdout) | BuildUpdate::ProducedStderr(stdout) => {
                    let text = String::from_utf8_lossy(&stdout);
                    if cfg.print_build_logs {
                        eprint!("{text}");
                    } else {
                        warn!(stdout=%text, "update");
                    }
                }
                BuildUpdate::BuildFailure(build_failure) => {
                    return Err(io::Error::other(build_failure));
                }
            }
        }

        // ensure all outputs have been produced.
        if produced_outputs.len() != output_paths.len() {
            return Err(io::Error::other("did not receive all outputs"));
        }

        // 1. Fixed-Output Derivation (FOD) hash verification (flat file vs recursive NAR)
        if let Some(expected) = &fod_expected {
            let out = &produced_outputs[0];
            match &out.payload {
                OutputPayload::Castore(node) => {
                    self.verify_fod_output(drv_path, expected, node, out.nar_sha256)
                        .await?;
                }
                OutputPayload::LocalDisk { extra_hash, .. } => {
                    let actual_hash = extra_hash.as_ref().ok_or_else(|| {
                        io::Error::other("missing computed FOD hash for local output")
                    })?;
                    if actual_hash != &expected.hash {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "hash mismatch in fixed-output derivation '{drv_path}':\n  specified: {}\n        got: {}",
                                expected.hash.to_sri_string(),
                                actual_hash.to_sri_string(),
                            ),
                        ));
                    }
                }
            }
            // FODs may not reference other store paths (only self-reference allowed in Nix).
            if let Some(bad_ref) = out.references.iter().find(|r| *r != &out.output_path) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "fixed-output derivation '{drv_path}' is not allowed to refer to other store paths (references '{bad_ref}')"
                    ),
                ));
            }
        }

        // 2. Enforce Nix outputChecks (allowedReferences, disallowedReferences,
        //    allowedRequisites, disallowedRequisites, maxSize, maxClosureSize)
        {
            let name_to_sp: BTreeMap<&str, &StorePath> = produced_outputs
                .iter()
                .map(|o| (o.output_name.as_str(), &o.output_path))
                .collect();
            let sibling_meta: BTreeMap<&StorePath, (u64, &[StorePath])> = produced_outputs
                .iter()
                .map(|o| (&o.output_path, (o.nar_size, o.references.as_slice())))
                .collect();

            for out in &produced_outputs {
                if let Some(check) = drv_opts.check_for_output(&out.output_name) {
                    validate_output_check(
                        drv_path,
                        &out.output_path,
                        out.nar_size,
                        &out.references,
                        check,
                        &name_to_sp,
                        &sibling_meta,
                        &resolved_inputs,
                    )?;
                }
            }
        }

        // 3. Check-mode determinism verification (`--check`)
        if check_mode {
            for out in &produced_outputs {
                if let Some(prev) = existing_outputs.get(&out.output_path)
                    && prev.nar_sha256 != out.nar_sha256
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "derivation '{}' may not be deterministic: output '{}' differs (expected {}, got {})",
                            drv_path,
                            out.output_path,
                            NixHash::Sha256(prev.nar_sha256).to_sri_string(),
                            NixHash::Sha256(out.nar_sha256).to_sri_string(),
                        ),
                    ));
                }
            }
        }

        // 4. Topological ordering & cross-output cycle check (self-references permitted, mutual sibling cycles rejected)
        let ordered_indices = topological_sort_outputs(
            drv_path,
            &produced_outputs
                .iter()
                .map(|o| (o.output_path.clone(), o.references.clone()))
                .collect::<Vec<_>>(),
        )?;

        let deriver_name = drv_path
            .name()
            .strip_suffix(".drv")
            .unwrap_or(drv_path.name());
        let deriver = StorePath::from_name_and_digest_fixed(deriver_name, *drv_path.digest());

        let mut outputs_map = HashMap::with_capacity(produced_outputs.len());
        let mut slots: Vec<Option<ProducedOutput>> =
            produced_outputs.into_iter().map(Some).collect();

        for idx in ordered_indices {
            let ProducedOutput {
                output_path,
                payload,
                references,
                nar_size,
                nar_sha256,
                ..
            } = slots[idx].take().expect("valid topo index");

            let meta = PathMetadata {
                store_path: output_path.clone(),
                references,
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: Some(deriver.clone()),
                ca: ca.clone(),
            };

            match payload {
                OutputPayload::LocalDisk {
                    host_path,
                    _sandbox_guard,
                    ..
                } => {
                    if let Some(registered) = self
                        .path_info_service
                        .put_from_disk(meta.clone(), host_path.clone(), DiskTransferMode::Move)
                        .await
                        .map_err(io::Error::other)?
                    {
                        outputs_map.insert(output_path, registered);
                    } else {
                        let node = ingest_path::<_, _, _, &[u8]>(
                            &self.blob_engine,
                            &self.directory_service,
                            &host_path,
                            None,
                        )
                        .await
                        .map_err(|e| io::Error::other(e.to_string()))?;
                        let path_info = snix_store::path_info::PathInfo {
                            store_path: meta.store_path,
                            node,
                            references: meta.references,
                            nar_size: meta.nar_size,
                            nar_sha256: meta.nar_sha256,
                            signatures: meta.signatures,
                            deriver: meta.deriver,
                            ca: meta.ca,
                        };
                        let pi = self
                            .path_info_service
                            .put(path_info)
                            .await
                            .map_err(io::Error::other)?;
                        outputs_map.insert(output_path, pi.into_metadata());
                    }
                }
                OutputPayload::Castore(node) => {
                    let path_info = snix_store::path_info::PathInfo {
                        store_path: meta.store_path,
                        node,
                        references: meta.references,
                        nar_size: meta.nar_size,
                        nar_sha256: meta.nar_sha256,
                        signatures: meta.signatures,
                        deriver: meta.deriver,
                        ca: meta.ca,
                    };
                    let pi = self
                        .path_info_service
                        .put(path_info)
                        .await
                        .map_err(io::Error::other)?;
                    outputs_map.insert(output_path, pi.into_metadata());
                }
            }
        }

        Ok(outputs_map)
    }

    /// Verify a Fixed-Output Derivation's produced output against its expected hash and mode.
    async fn verify_fod_output(
        &self,
        drv_path: &StorePath,
        expected: &OutputHash,
        node: &Node,
        nar_sha256: [u8; 32],
    ) -> io::Result<()> {
        let actual_hash = match expected.mode {
            OutputHashMode::Flat | OutputHashMode::Text => match node {
                Node::File {
                    digest,
                    size,
                    executable: false,
                } => {
                    let mut reader = self
                        .blob_engine
                        .open_read(digest, Some(*size))
                        .await
                        .map_err(io::Error::other)?
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                format!("FOD output blob {digest} missing"),
                            )
                        })?;
                    let mut digester = NixHashDigester::new(expected.hash.algo());
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        let n = reader.read(&mut buf).await?;
                        if n == 0 {
                            break;
                        }
                        digester.update(&buf[..n]);
                    }
                    digester.finalize()
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "fixed-output derivation '{drv_path}' with flat outputHashMode produced a non-regular or executable output"
                        ),
                    ));
                }
            },
            OutputHashMode::Recursive => {
                if expected.hash.algo() == HashAlgo::Sha256 {
                    NixHash::Sha256(nar_sha256)
                } else {
                    let mut nar_reader = snix_store::nar::Reader::new(
                        node,
                        self.blob_engine.clone(),
                        self.directory_service.clone(),
                    )
                    .await
                    .map_err(io::Error::other)?;
                    let mut digester = NixHashDigester::new(expected.hash.algo());
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        let n = nar_reader.read(&mut buf).await?;
                        if n == 0 {
                            break;
                        }
                        digester.update(&buf[..n]);
                    }
                    digester.finalize()
                }
            }
            OutputHashMode::Git => {
                let mut nar_reader = snix_store::nar::Reader::new(
                    node,
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                )
                .await
                .map_err(io::Error::other)?;
                let tmp = tempfile::tempdir()?;
                let out_path = tmp.path().join("out");
                snix_store::nar::extract_nar_to_disk_and_hash(&mut nar_reader, &out_path, &None)
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                let algo = expected.hash.algo();
                tokio::task::spawn_blocking(move || {
                    snix_store::nar::git_hash_path(&out_path, algo)
                })
                .await
                .map_err(io::Error::other)??
            }
        };

        if actual_hash != expected.hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "hash mismatch in fixed-output derivation '{drv_path}':\n  specified: {}\n        got: {}",
                    expected.hash.to_sri_string(),
                    actual_hash.to_sri_string(),
                ),
            ));
        }
        Ok(())
    }

    /// Get a transitive input closure using lightweight [`PathMetadata`] (no `ingest_path`).
    pub async fn collect_input_closure_metadata(
        &self,
        direct_inputs: &[StorePath],
    ) -> io::Result<BTreeMap<StorePath, PathMetadata>> {
        let mut resolved_inputs = BTreeMap::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();

        for sp in direct_inputs.iter().cloned() {
            if visited.insert(sp.clone()) {
                queue.push_back(sp);
            }
        }

        while let Some(sp) = queue.pop_front() {
            let meta = self
                .path_info_service
                .get_metadata(*sp.digest())
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::other(format!("path info missing in store for input {sp}"))
                })?;

            for reference in &meta.references {
                if visited.insert(reference.clone()) {
                    queue.push_back(reference.clone());
                }
            }

            resolved_inputs.insert(meta.store_path.clone(), meta);
        }

        Ok(resolved_inputs)
    }

    /// Get a transitive input closure for a derivation.
    /// It's used for input propagation into the build and refscanning of store path digests (nixbase32-encoded).
    #[cfg(test)]
    async fn collect_input_closure(
        &self,
        direct_inputs: &[StorePath],
    ) -> io::Result<BTreeMap<StorePath, PathInfo>> {
        let mut resolved_inputs = BTreeMap::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();

        for sp in direct_inputs.iter().cloned() {
            if visited.insert(sp.clone()) {
                queue.push_back(sp);
            }
        }

        while let Some(sp) = queue.pop_front() {
            let info = self
                .path_info_service
                .get(*sp.digest())
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::other(format!("path info missing in store for input {sp}"))
                })?;

            for reference in &info.references {
                if visited.insert(reference.clone()) {
                    queue.push_back(reference.clone());
                }
            }

            resolved_inputs.insert(info.store_path.clone(), info);
        }

        Ok(resolved_inputs)
    }
}

/// Select `(OutputName, StorePath)` pairs requested from `drv` (`None` or empty means all outputs).
fn select_output_paths(
    drv: &UnverifiedDerivation,
    requested_outputs: Option<&BTreeSet<OutputName>>,
) -> io::Result<Vec<(OutputName, StorePath)>> {
    match requested_outputs {
        Some(names) if !names.is_empty() => {
            let mut out = Vec::with_capacity(names.len());
            for name in names {
                let sp = drv.outputs().get(name).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("derivation has no output '{name}'"),
                    )
                })?;
                out.push((name.clone(), sp.clone()));
            }
            Ok(out)
        }
        _ => Ok(drv
            .outputs()
            .iter()
            .map(|(n, p)| (n.clone(), p.clone()))
            .collect()),
    }
}

/// Resolve a check token (either an output name like `"out"`/`"dev"`, an absolute `/nix/store/...` path,
/// or a bare store path basename) into a [`StorePath`].
fn resolve_check_token(
    token: &str,
    name_to_sp: &BTreeMap<&str, &StorePath>,
) -> Option<StorePath> {
    if let Some(sp) = name_to_sp.get(token) {
        return Some((*sp).clone());
    }
    if let Ok((sp, _)) = StorePath::from_absolute_path_full(token) {
        return Some(sp);
    }
    StorePath::from_bytes(token.as_bytes()).ok()
}

/// Enforce Nix's `allowedReferences`, `disallowedReferences`, `allowedRequisites`,
/// `disallowedRequisites`, `maxSize`, and `maxClosureSize` checks on a single output.
#[allow(clippy::too_many_arguments)]
fn validate_output_check(
    drv_path: &StorePath,
    output_path: &StorePath,
    nar_size: u64,
    references: &[StorePath],
    check: &builder::opts::OutputCheck,
    name_to_sp: &BTreeMap<&str, &StorePath>,
    sibling_meta: &BTreeMap<&StorePath, (u64, &[StorePath])>,
    resolved_inputs: &BTreeMap<StorePath, PathMetadata>,
) -> io::Result<()> {
    if let Some(max_size) = check.max_size
        && nar_size > max_size
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "path '{output_path}' from '{drv_path}' is too large: {nar_size} bytes > maxSize {max_size}"
            ),
        ));
    }

    if let Some(allowed) = &check.allowed_references {
        let allowed_set: BTreeSet<StorePath> = allowed
            .iter()
            .filter_map(|t| resolve_check_token(t, name_to_sp))
            .collect();
        for r in references {
            if !allowed_set.contains(r) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "output '{output_path}' is not allowed to refer to '{r}' (violates allowedReferences)"
                    ),
                ));
            }
        }
    }

    if !check.disallowed_references.is_empty() {
        let disallowed_set: BTreeSet<StorePath> = check
            .disallowed_references
            .iter()
            .filter_map(|t| resolve_check_token(t, name_to_sp))
            .collect();
        for r in references {
            if disallowed_set.contains(r) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "output '{output_path}' is not allowed to refer to '{r}' (violates disallowedReferences)"
                    ),
                ));
            }
        }
    }

    let need_closure = check.allowed_requisites.is_some()
        || !check.disallowed_requisites.is_empty()
        || check.max_closure_size.is_some();

    if need_closure {
        let mut closure: BTreeMap<StorePath, u64> = BTreeMap::new();
        let mut queue: VecDeque<StorePath> = VecDeque::new();
        closure.insert(output_path.clone(), nar_size);
        queue.push_back(output_path.clone());

        while let Some(cur) = queue.pop_front() {
            let refs: &[StorePath] = if let Some((_, sib_refs)) = sibling_meta.get(&cur) {
                sib_refs
            } else if let Some(pi) = resolved_inputs.get(&cur) {
                pi.references.as_slice()
            } else {
                &[]
            };
            for r in refs {
                if !closure.contains_key(r) {
                    let r_size = if let Some((sz, _)) = sibling_meta.get(r) {
                        *sz
                    } else if let Some(pi) = resolved_inputs.get(r) {
                        pi.nar_size
                    } else {
                        0
                    };
                    closure.insert(r.clone(), r_size);
                    queue.push_back(r.clone());
                }
            }
        }

        if let Some(allowed) = &check.allowed_requisites {
            let allowed_set: BTreeSet<StorePath> = allowed
                .iter()
                .filter_map(|t| resolve_check_token(t, name_to_sp))
                .collect();
            for req in closure.keys() {
                if !allowed_set.contains(req) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "output '{output_path}' is not allowed to depend on '{req}' (violates allowedRequisites)"
                        ),
                    ));
                }
            }
        }

        if !check.disallowed_requisites.is_empty() {
            let disallowed_set: BTreeSet<StorePath> = check
                .disallowed_requisites
                .iter()
                .filter_map(|t| resolve_check_token(t, name_to_sp))
                .collect();
            for req in closure.keys() {
                if disallowed_set.contains(req) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "output '{output_path}' is not allowed to depend on '{req}' (violates disallowedRequisites)"
                        ),
                    ));
                }
            }
        }

        if let Some(max_closure) = check.max_closure_size {
            let total: u64 = closure.values().sum();
            if total > max_closure {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "closure of '{output_path}' is too large: {total} bytes > maxClosureSize {max_closure}"
                    ),
                ));
            }
        }
    }

    Ok(())
}

/// Topologically order sibling outputs so referenced outputs are registered before referencing outputs,
/// rejecting cycles between distinct sibling outputs (while permitting self-references).
fn topological_sort_outputs(
    drv_path: &StorePath,
    outputs: &[(StorePath, Vec<StorePath>)],
) -> io::Result<Vec<usize>> {
    let n = outputs.len();
    let sp_to_idx: BTreeMap<&StorePath, usize> = outputs
        .iter()
        .enumerate()
        .map(|(i, (sp, _))| (sp, i))
        .collect();

    // state: 0 = unvisited, 1 = visiting, 2 = visited
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);

    fn dfs(
        u: usize,
        drv_path: &StorePath,
        outputs: &[(StorePath, Vec<StorePath>)],
        sp_to_idx: &BTreeMap<&StorePath, usize>,
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> io::Result<()> {
        state[u] = 1;
        for r in &outputs[u].1 {
            if let Some(&v) = sp_to_idx.get(r)
                && v != u
            {
                match state[v] {
                    1 => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "cycle detected in references between outputs '{}' and '{}' of '{}'",
                                outputs[u].0, outputs[v].0, drv_path
                            ),
                        ));
                    }
                    0 => dfs(v, drv_path, outputs, sp_to_idx, state, order)?,
                    _ => {}
                }
            }
        }
        state[u] = 2;
        order.push(u);
        Ok(())
    }

    for i in 0..n {
        if state[i] == 0 {
            dfs(i, drv_path, outputs, &sp_to_idx, &mut state, &mut order)?;
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::stream::BoxStream;
    use nix_compat::derivation::UnverifiedDerivation;
    use nix_compat::store_path::{StorePath, StorePathName};
    use snix_build::buildservice::{BuildRequest, BuildService, BuildUpdate};
    use snix_castore::{Directory, Node};
    use tokio::sync::Notify;

    static BAR_DRV: LazyLock<UnverifiedDerivation> = LazyLock::new(|| {
        UnverifiedDerivation::from_aterm_bytes(include_bytes!(
            "../test-data/ss2p4wmxijn652haqyd7dckxwl4c7hxx-bar.drv"
        ))
        .expect("must parse")
    });

    static FOO_DRV: LazyLock<UnverifiedDerivation> = LazyLock::new(|| {
        UnverifiedDerivation::from_aterm_bytes(include_bytes!(
            "../test-data/ch49594n9avinrf8ip0aslidkc4lxkqv-foo.drv"
        ))
        .expect("must parse")
    });

    static BAR_OUT_PATH: LazyLock<StorePath> = LazyLock::new(|| {
        StorePath::from_bytes(b"mp57d33657rf34lzvlbpfa1gjfv5gmpg-bar").expect("must parse")
    });

    static FOO_OUT_PATH: LazyLock<StorePath> = LazyLock::new(|| {
        StorePath::from_bytes(b"fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo").expect("must parse")
    });

    struct MockBuildService {
        pub build_count: Arc<AtomicUsize>,
        pub on_build_started: Option<Arc<Notify>>,
        pub release_build: Option<Arc<Notify>>,
    }

    impl MockBuildService {
        fn new() -> Self {
            Self {
                build_count: Arc::default(),
                on_build_started: None,
                release_build: None,
            }
        }

        fn with_synchronization(on_build_started: Arc<Notify>, release_build: Arc<Notify>) -> Self {
            Self {
                build_count: Arc::default(),
                on_build_started: Some(on_build_started),
                release_build: Some(release_build),
            }
        }
    }

    impl BuildService for MockBuildService {
        fn do_build(&self, request: BuildRequest) -> BoxStream<'_, BuildUpdate> {
            self.build_count.fetch_add(1, Ordering::SeqCst);
            let on_build_started = self.on_build_started.clone();
            let release_build = self.release_build.clone();
            let num_outputs = request.outputs.len();
            futures::stream::once(async move {
                if let Some(on_started) = on_build_started {
                    on_started.notify_one();
                }
                if let Some(release) = release_build {
                    release.notified().await;
                }
            })
            .flat_map(move |_| {
                let outputs: Vec<BuildUpdate> = (0..num_outputs)
                    .map(|idx| BuildUpdate::ProducedOutput {
                        node: Node::Directory {
                            digest: Directory::default().digest(),
                            size: 0,
                        },
                        idx: idx as u64,
                        refscan_needles: BTreeSet::new(),
                    })
                    .collect();
                futures::stream::iter(outputs)
            })
            .boxed()
        }
    }

    async fn setup_scheduler(
        build_service: Arc<dyn BuildService>,
    ) -> (Arc<BuildScheduler>, Arc<RwLock<KnownPaths>>) {
        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let directory_service = Arc::new(snix_castore::utils::gen_test_directory_service());
        let path_info_service = Arc::new(snix_store::utils::gen_test_pathinfo_service());
        let nar_calculation_service: Arc<dyn NarCalculationService> = Arc::new(
            snix_store::nar::Renderer::new(blob_engine.clone(), directory_service.clone()),
        );

        let scheduler = Arc::new(BuildScheduler::new(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            build_service,
            vec![],
            4,
            4,
        ));

        scheduler
            .directory_service
            .put(Directory::default())
            .await
            .unwrap();

        (scheduler.clone(), scheduler.known_paths.clone())
    }

    #[tokio::test]
    async fn test_realize_derivation_chain() {
        let mock_build = MockBuildService::new();
        let build_count = mock_build.build_count.clone();

        let (scheduler, known_paths) = setup_scheduler(Arc::new(mock_build)).await;

        let (bar_out, foo_out) = {
            let mut kp = known_paths.write();
            let mut bar_builder = nix_compat::derivation::DerivationBuilder::default();
            bar_builder.command = ":".into();
            bar_builder.system = ":".into();
            bar_builder.environment.insert("name".into(), "bar".into());
            bar_builder.environment.insert("builder".into(), ":".into());
            bar_builder.environment.insert("system".into(), ":".into());
            let bar_drv = kp
                .add_derivation(
                    StorePathName::from_str("bar").expect("valid drv_name"),
                    bar_builder,
                )
                .unwrap()
                .clone();

            let mut foo_builder = nix_compat::derivation::DerivationBuilder::default();
            foo_builder.command = ":".into();
            foo_builder.system = ":".into();
            foo_builder.input_derivations.insert(
                bar_drv.drv_path().to_owned(),
                BTreeSet::from([OutputName::out()]),
            );
            foo_builder.environment.insert("name".into(), "foo".into());
            foo_builder.environment.insert("builder".into(), ":".into());
            foo_builder.environment.insert("system".into(), ":".into());
            let foo_drv = kp
                .add_derivation(
                    StorePathName::from_str("foo").expect("valid drv_name"),
                    foo_builder,
                )
                .unwrap()
                .clone();

            (
                bar_drv.outputs().get(&OutputName::out()).unwrap().clone(),
                foo_drv.outputs().get(&OutputName::out()).unwrap().clone(),
            )
        };

        let res = scheduler
            .realize_store_path(&foo_out.as_ref())
            .await
            .expect("realize must succeed");

        let info = res.expect("expected build to succeed");
        assert_eq!(info.store_path, foo_out);

        // Both BAR and FOO must have been built
        assert_eq!(build_count.load(Ordering::SeqCst), 2);

        assert!(
            scheduler
                .path_info_service
                .get(*bar_out.digest())
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            scheduler
                .path_info_service
                .get(*foo_out.digest())
                .await
                .unwrap()
                .is_some()
        );

        // Realizing again should be a cache hit in PathInfoService without triggering any new build
        let res2 = scheduler
            .realize_store_path(&foo_out.as_ref())
            .await
            .expect("realize must succeed");
        assert_eq!(res2.unwrap().store_path, foo_out);
        assert_eq!(build_count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_in_flight_deduplication() {
        let on_build_started = Arc::new(Notify::new());
        let release_build = Arc::new(Notify::new());
        let mock_build =
            MockBuildService::with_synchronization(on_build_started.clone(), release_build.clone());
        let build_count = mock_build.build_count.clone();
        let (scheduler, known_paths) = setup_scheduler(Arc::new(mock_build)).await;

        scheduler
            .path_info_service
            .put(PathInfo {
                store_path: BAR_OUT_PATH.clone(),
                node: Node::Directory {
                    digest: Directory::default().digest(),
                    size: 0,
                },
                references: vec![],
                nar_size: 0,
                nar_sha256: [0; 32],
                signatures: vec![],
                deriver: None,
                ca: None,
            })
            .await
            .unwrap();

        let foo_drv_path = {
            let mut kp = known_paths.write();
            kp.add_derivation(
                StorePathName::from_str("bar").expect("valid drv_name"),
                BAR_DRV.clone().into_parts().0,
            )
            .unwrap();
            kp.add_derivation(
                StorePathName::from_str("foo").expect("valid drv_name"),
                FOO_DRV.clone().into_parts().0,
            )
            .unwrap()
            .drv_path()
            .to_owned()
        };

        let s1 = scheduler.clone();
        let h1 = tokio::spawn(async move { s1.realize_store_path(&FOO_OUT_PATH.as_ref()).await });

        // Wait until task 1 starts building FOO.
        on_build_started.notified().await;

        let s2 = scheduler.clone();
        let h2 = tokio::spawn(async move { s2.realize_store_path(&FOO_OUT_PATH.as_ref()).await });

        // Wait until task 2 has subscribed as a follower in SingleFlight.
        while scheduler
            .in_flight_derivations
            .follower_count(&foo_drv_path)
            == 0
        {
            tokio::task::yield_now().await;
        }

        // Complete build 1.
        release_build.notify_one();

        let (r1, r2) = tokio::try_join!(h1, h2).unwrap();
        let p1 = r1
            .expect("h1 task failed")
            .expect("h1 did not produce a path info");
        let p2 = r2
            .expect("h2 task failed")
            .expect("h2 did not produce a path info");
        assert_eq!(p1.store_path, *FOO_OUT_PATH);
        assert_eq!(p2.store_path, *FOO_OUT_PATH);

        assert_eq!(build_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_collect_input_closure_transitive() {
        let (scheduler, _known_paths) = setup_scheduler(Arc::new(MockBuildService::new())).await;

        let path_c = StorePath::from_bytes(b"00000000000000000000000000000000-c").unwrap();
        let path_b = StorePath::from_bytes(b"11111111111111111111111111111111-b").unwrap();
        let path_a = StorePath::from_bytes(b"22222222222222222222222222222222-a").unwrap();

        // C has no references
        let info_c = PathInfo {
            store_path: path_c.clone(),
            node: Node::Directory {
                digest: Directory::default().digest(),
                size: 0,
            },
            references: vec![],
            nar_size: 0,
            nar_sha256: [0; 32],
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        // B references C
        let info_b = PathInfo {
            store_path: path_b.clone(),
            node: Node::Directory {
                digest: Directory::default().digest(),
                size: 0,
            },
            references: vec![path_c.clone()],
            nar_size: 0,
            nar_sha256: [0; 32],
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        // A references B
        let info_a = PathInfo {
            store_path: path_a.clone(),
            node: Node::Directory {
                digest: Directory::default().digest(),
                size: 0,
            },
            references: vec![path_b.clone()],
            nar_size: 0,
            nar_sha256: [0; 32],
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        scheduler
            .path_info_service
            .put(info_c.clone())
            .await
            .unwrap();
        scheduler
            .path_info_service
            .put(info_b.clone())
            .await
            .unwrap();
        scheduler
            .path_info_service
            .put(info_a.clone())
            .await
            .unwrap();

        // Collect closure starting from direct input A
        let closure = scheduler
            .collect_input_closure(std::slice::from_ref(&path_a))
            .await
            .unwrap();

        assert_eq!(closure.len(), 3);
        assert!(closure.contains_key(&path_a));
        assert!(closure.contains_key(&path_b));
        assert!(closure.contains_key(&path_c));
    }

    #[tokio::test]
    async fn query_missing_for_derivations_uses_has_and_direct_drv_without_get() {
        use nix_compat::derivation::DerivationBuilder;
        use nix_compat::store_path::StorePathName;
        use snix_store::pathinfoservice::MockPathInfoService;

        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("nix/store");
        std::fs::create_dir_all(&store_dir).unwrap();

        let make_drv = |name: &str| {
            let mut kp = KnownPaths::default();
            let mut b = DerivationBuilder::default();
            b.command = ":".into();
            b.system = "x86_64-linux".into();
            b.environment.insert("name".into(), name.into());
            b.environment.insert("builder".into(), ":".into());
            b.environment.insert("system".into(), "x86_64-linux".into());
            kp.add_derivation(StorePathName::from_str(name).unwrap(), b)
                .unwrap()
                .clone()
        };

        let present_drv = make_drv("present-pkg");
        let missing_drv = make_drv("missing-pkg");

        // Write `.drv` ATerm directly to store_dir without populating `known_paths`.
        std::fs::write(
            store_dir.join(present_drv.drv_path().to_string()),
            present_drv.as_unverified().to_aterm_bytes(),
        )
        .unwrap();
        std::fs::write(
            store_dir.join(missing_drv.drv_path().to_string()),
            missing_drv.as_unverified().to_aterm_bytes(),
        )
        .unwrap();

        let present_out_digest = *present_drv
            .outputs()
            .get(&OutputName::out())
            .unwrap()
            .digest();
        let missing_out_digest = *missing_drv
            .outputs()
            .get(&OutputName::out())
            .unwrap()
            .digest();

        let mut mock_pi = MockPathInfoService::new();
        // Calling `get()` anywhere during `query_missing_for_derivations` must fail the test.
        mock_pi.expect_get().times(0);
        let dir_clone = store_dir.clone();
        mock_pi
            .expect_local_store_dir()
            .returning(move || Some(dir_clone.clone()));
        mock_pi
            .expect_has()
            .withf(move |d| *d == present_out_digest || *d == missing_out_digest)
            .returning(move |d| Ok(d == present_out_digest));

        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let directory_service = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calculation_service: Arc<dyn NarCalculationService> = Arc::new(
            snix_store::nar::Renderer::new(blob_engine.clone(), directory_service.clone()),
        );
        let scheduler = BuildScheduler::new(
            blob_engine,
            directory_service,
            Arc::new(mock_pi) as Arc<dyn PathInfoService>,
            nar_calculation_service,
            Arc::new(MockBuildService::new()),
            vec![],
            2,
            2,
        );

        let summary = scheduler
            .query_missing_for_derivations(&[
                present_drv.drv_path().to_owned(),
                missing_drv.drv_path().to_owned(),
            ])
            .await
            .unwrap();

        assert_eq!(
            summary.will_build,
            vec![missing_drv.drv_path().to_owned()]
        );
    }

    #[tokio::test]
    async fn requested_outputs_ignores_missing_unrequested_output() {
        use nix_compat::derivation::{DerivationBuilder, OutputsBuilder};
        use snix_store::path_info::PathInfo;
        use snix_store::pathinfoservice::MockPathInfoService;

        let debug_name = OutputName::try_from("debug".to_string()).unwrap();
        let mut kp = KnownPaths::default();
        let mut b = DerivationBuilder::default();
        b.command = ":".into();
        b.system = "x86_64-linux".into();
        b.outputs = OutputsBuilder::InputAddressed(BTreeSet::from([
            OutputName::out(),
            debug_name.clone(),
        ]));
        b.environment.insert("name".into(), "multi-out".into());
        b.environment.insert("builder".into(), ":".into());
        b.environment.insert("system".into(), "x86_64-linux".into());
        b.environment.insert("outputs".into(), "out debug".into());
        let drv = kp
            .add_derivation(StorePathName::from_str("multi-out").unwrap(), b)
            .unwrap()
            .clone();

        let out_sp = drv.outputs().get(&OutputName::out()).unwrap().clone();
        let debug_sp = drv.outputs().get(&debug_name).unwrap().clone();

        let mock_build = MockBuildService::new();
        let build_count = mock_build.build_count.clone();
        let (scheduler, _) = setup_scheduler(Arc::new(mock_build)).await;

        // Register `.drv` in path_info_service? Put into drv_cache / disk or Mock: here we seed `known_paths` OR write `out` only.
        *scheduler.known_paths.write() = kp;
        scheduler
            .path_info_service
            .put(PathInfo {
                store_path: out_sp.clone(),
                node: Node::Directory {
                    digest: Directory::default().digest(),
                    size: 0,
                },
                references: vec![],
                nar_size: 0,
                nar_sha256: [0; 32],
                signatures: vec![],
                deriver: None,
                ca: None,
            })
            .await
            .unwrap();
        // `debug_sp` intentionally absent!

        let only_out = BTreeSet::from([OutputName::out()]);
        let meta = scheduler
            .realize_derivation_outputs_metadata_for(drv.drv_path(), Some(&only_out), false)
            .await
            .unwrap();
        assert_eq!(meta.len(), 1);
        assert!(meta.contains_key(&out_sp));
        assert!(!meta.contains_key(&debug_sp));
        assert_eq!(build_count.load(Ordering::SeqCst), 0);

        // Similarly `query_missing_for_derivations_with_outputs` ignores missing `debug` when only `out` is asked.
        let mut mock_pi = MockPathInfoService::new();
        mock_pi.expect_local_store_dir().returning(|| None);
        let out_digest = *out_sp.digest();
        mock_pi
            .expect_has()
            .returning(move |d| Ok(d == out_digest));
        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let directory_service = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: Arc<dyn NarCalculationService> = Arc::new(
            snix_store::nar::Renderer::new(blob_engine.clone(), directory_service.clone()),
        );
        let qsched = BuildScheduler::new(
            blob_engine,
            directory_service,
            Arc::new(mock_pi) as Arc<dyn PathInfoService>,
            nar_calc,
            Arc::new(MockBuildService::new()),
            vec![],
            2,
            2,
        );
        *qsched.known_paths.write() = KnownPaths::default();
        let q_res = qsched
            .query_missing_for_derivations_with_outputs(&[])
            .await
            .unwrap();
        assert!(q_res.will_build.is_empty());

        let summary = scheduler
            .query_missing_for_derivations_with_outputs(&[(
                drv.drv_path().to_owned(),
                Some(only_out),
            )])
            .await
            .unwrap();
        assert!(summary.will_build.is_empty());

        // Asking for all outputs SHOULD report `will_build` because `debug` is missing.
        let summary_all = scheduler
            .query_missing_for_derivations(&[drv.drv_path().to_owned()])
            .await
            .unwrap();
        assert_eq!(summary_all.will_build, vec![drv.drv_path().to_owned()]);
    }

    #[tokio::test]
    async fn cleared_known_paths_diamond_dedup_and_requested_outputs() {
        use nix_compat::derivation::{DerivationBuilder, OutputsBuilder};
        use snix_store::path_info::{DiskTransferMode, PathInfo};
        use snix_store::pathinfoservice::MockPathInfoService;
        use std::sync::Mutex;

        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("nix/store");
        std::fs::create_dir_all(&store_dir).unwrap();

        let mut kp = KnownPaths::default();
        let mut shared_b = DerivationBuilder::default();
        shared_b.command = ":".into();
        shared_b.system = "x86_64-linux".into();
        shared_b.outputs = OutputsBuilder::InputAddressed(BTreeSet::from([
            OutputName::out(),
            OutputName::try_from("debug".to_string()).unwrap(),
        ]));
        shared_b.environment.insert("name".into(), "shared".into());
        shared_b.environment.insert("builder".into(), ":".into());
        shared_b.environment.insert("system".into(), "x86_64-linux".into());
        shared_b.environment.insert("outputs".into(), "out debug".into());
        let shared_drv = kp
            .add_derivation(StorePathName::from_str("shared").unwrap(), shared_b)
            .unwrap()
            .clone();

        let mut make_branch = |name: &str| {
            let mut b = DerivationBuilder::default();
            b.command = ":".into();
            b.system = "x86_64-linux".into();
            b.input_derivations.insert(
                shared_drv.drv_path().to_owned(),
                BTreeSet::from([OutputName::out()]),
            );
            b.environment.insert("name".into(), name.into());
            b.environment.insert("builder".into(), ":".into());
            b.environment.insert("system".into(), "x86_64-linux".into());
            kp.add_derivation(StorePathName::from_str(name).unwrap(), b)
                .unwrap()
                .clone()
        };
        let left_drv = make_branch("left");
        let right_drv = make_branch("right");

        let mut top_b = DerivationBuilder::default();
        top_b.command = ":".into();
        top_b.system = "x86_64-linux".into();
        top_b.input_derivations.insert(
            left_drv.drv_path().to_owned(),
            BTreeSet::from([OutputName::out()]),
        );
        top_b.input_derivations.insert(
            right_drv.drv_path().to_owned(),
            BTreeSet::from([OutputName::out()]),
        );
        top_b.environment.insert("name".into(), "top".into());
        top_b.environment.insert("builder".into(), ":".into());
        top_b.environment.insert("system".into(), "x86_64-linux".into());
        let top_drv = kp
            .add_derivation(StorePathName::from_str("top").unwrap(), top_b)
            .unwrap()
            .clone();

        for d in [&shared_drv, &left_drv, &right_drv, &top_drv] {
            std::fs::write(
                store_dir.join(d.drv_path().to_string()),
                d.as_unverified().to_aterm_bytes(),
            )
            .unwrap();
        }

        let store_map: Arc<Mutex<HashMap<[u8; 20], PathInfo>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mut mock_pi = MockPathInfoService::new();
        {
            let dir_c = store_dir.clone();
            mock_pi
                .expect_local_store_dir()
                .returning(move || Some(dir_c.clone()));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_get_metadata()
                .returning(move |d| Ok(m.lock().unwrap().get(&d).map(PathInfo::metadata)));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_get()
                .returning(move |d| Ok(m.lock().unwrap().get(&d).cloned()));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_has()
                .returning(move |d| Ok(m.lock().unwrap().contains_key(&d)));
        }
        {
            let m = store_map.clone();
            mock_pi.expect_put().returning(move |pi| {
                m.lock().unwrap().insert(*pi.store_path.digest(), pi.clone());
                Ok(pi)
            });
        }
        {
            let m = store_map.clone();
            let dir_svc_dummy = Arc::new(snix_castore::utils::gen_test_directory_service());
            let _ = dir_svc_dummy;
            mock_pi
                .expect_put_from_disk()
                .returning(move |meta, src_path, mode| {
                    let _ = (src_path, mode);
                    let pi = PathInfo {
                        store_path: meta.store_path.clone(),
                        node: Node::Directory {
                            digest: Directory::default().digest(),
                            size: 0,
                        },
                        references: meta.references.clone(),
                        nar_size: meta.nar_size,
                        nar_sha256: meta.nar_sha256,
                        signatures: meta.signatures.clone(),
                        deriver: meta.deriver.clone(),
                        ca: meta.ca.clone(),
                    };
                    m.lock().unwrap().insert(*meta.store_path.digest(), pi);
                    Ok(Some(meta))
                });
        }

        let mock_build = MockBuildService::new();
        let build_count = mock_build.build_count.clone();
        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let directory_service = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: Arc<dyn NarCalculationService> = Arc::new(
            snix_store::nar::Renderer::new(blob_engine.clone(), directory_service.clone()),
        );
        let scheduler = Arc::new(BuildScheduler::new(
            blob_engine,
            directory_service.clone(),
            Arc::new(mock_pi) as Arc<dyn PathInfoService>,
            nar_calc,
            Arc::new(mock_build),
            vec![],
            4,
            4,
        ));
        scheduler
            .directory_service
            .put(Directory::default())
            .await
            .unwrap();
        let _ = DiskTransferMode::Move;
        // KnownPaths is empty (simulating `release_eval_memory()` before realization).
        let res = scheduler
            .realize_derivation_outputs_metadata_for(
                &top_drv.drv_path().to_owned(),
                Some(&BTreeSet::from([OutputName::out()])),
                false,
            )
            .await
            .unwrap();
        assert!(res.contains_key(top_drv.outputs().get(&OutputName::out()).unwrap()));
        // Exactly 4 builds: shared once, left, right, top (no duplicate build of `shared`).
        assert_eq!(build_count.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn multiframe_zstd_substitution_query_missing_max_jobs_zero_and_fallback_false() {
        use nix_compat::derivation::DerivationBuilder;
        use nix_compat::nixbase32;
        use nix_compat::nixhash::Sha256Digester;
        use snix_store::decompression::copy_zstd_compressed;
        use snix_store::path_info::PathInfo;
        use snix_store::pathinfoservice::MockPathInfoService;
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let store_dir = tmp.path().join("nix/store");
        std::fs::create_dir_all(cache.join("nar")).unwrap();
        std::fs::create_dir_all(&store_dir).unwrap();

        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: Arc<dyn NarCalculationService> = Arc::new(
            snix_store::nar::Renderer::new(blob_engine.clone(), dir_svc.clone()),
        );

        let mut kp = KnownPaths::default();
        let make_drv = |kp: &mut KnownPaths, name: &str| {
            let mut b = DerivationBuilder::default();
            b.command = ":".into();
            b.system = "x86_64-linux".into();
            b.environment.insert("name".into(), name.into());
            b.environment.insert("builder".into(), ":".into());
            b.environment.insert("system".into(), "x86_64-linux".into());
            kp.add_derivation(StorePathName::from_str(name).unwrap(), b)
                .unwrap()
                .clone()
        };
        let cached_drv = make_drv(&mut kp, "cached-zstd");
        let broken_drv = make_drv(&mut kp, "broken-nar");
        let uncached_drv = make_drv(&mut kp, "uncached-pkg");

        for d in [&cached_drv, &broken_drv, &uncached_drv] {
            std::fs::write(
                store_dir.join(d.drv_path().to_string()),
                d.as_unverified().to_aterm_bytes(),
            )
            .unwrap();
        }

        // Write a valid multi-frame Zstd NAR for cached_drv's output.
        let cached_out = cached_drv.outputs().get(&OutputName::out()).unwrap().clone();
        let payload = b"multi-frame-zstd-nar-payload-".repeat(32);
        let digest = {
            let mut bw = blob_engine.open_write().await;
            bw.write_all(&payload).await.unwrap();
            bw.close().await.unwrap()
        };
        let node = Node::File {
            digest,
            size: payload.len() as u64,
            executable: false,
        };
        let (nar_size, nar_sha256) = nar_calc.calculate_nar(&node).await.unwrap();
        let mut reader = snix_store::nar::Reader::new(&node, blob_engine.clone(), dir_svc.clone())
            .await
            .unwrap();
        let mut nar_bytes = Vec::new();
        reader.read_to_end(&mut nar_bytes).await.unwrap();
        let mid = nar_bytes.len() / 2;
        let mut multi_zst = Vec::new();
        for chunk in [&nar_bytes[..mid], &nar_bytes[mid..]] {
            copy_zstd_compressed(chunk, &mut multi_zst).await.unwrap();
        }
        let nar_rel = "nar/multiframe.nar.zst";
        std::fs::write(cache.join(nar_rel), &multi_zst).unwrap();
        let file_sha256: [u8; 32] = {
            let mut d = Sha256Digester::new();
            d.update(&multi_zst);
            d.finalize().into()
        };
        let cached_narinfo = format!(
            "StorePath: {}\nURL: {}\nCompression: zstd\nFileHash: sha256:{}\nFileSize: {}\nNarHash: sha256:{}\nNarSize: {}\n",
            cached_out.to_absolute_path(),
            nar_rel,
            nixbase32::encode(&file_sha256),
            multi_zst.len(),
            nixbase32::encode(&nar_sha256),
            nar_size,
        );
        std::fs::write(
            cache.join(format!("{}.narinfo", nixbase32::encode(cached_out.digest()))),
            cached_narinfo,
        )
        .unwrap();

        // Write a corrupt NAR entry for broken_drv to exercise fallback = false vs true.
        let broken_out = broken_drv.outputs().get(&OutputName::out()).unwrap().clone();
        std::fs::write(cache.join("nar/broken.nar.zst"), b"\x28\xb5\x2f\xfdcorrupt-zstd")
            .unwrap();
        let broken_narinfo = format!(
            "StorePath: {}\nURL: nar/broken.nar.zst\nCompression: zstd\nFileHash: sha256:{}\nFileSize: 16\nNarHash: sha256:{}\nNarSize: 100\n",
            broken_out.to_absolute_path(),
            nixbase32::encode(&[0u8; 32]),
            nixbase32::encode(&[0u8; 32]),
        );
        std::fs::write(
            cache.join(format!("{}.narinfo", nixbase32::encode(broken_out.digest()))),
            broken_narinfo,
        )
        .unwrap();

        let store_map: Arc<Mutex<HashMap<[u8; 20], PathInfo>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mut mock_pi = MockPathInfoService::new();
        {
            let dir_c = store_dir.clone();
            mock_pi
                .expect_local_store_dir()
                .returning(move || Some(dir_c.clone()));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_get_metadata()
                .returning(move |d| Ok(m.lock().unwrap().get(&d).map(PathInfo::metadata)));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_get()
                .returning(move |d| Ok(m.lock().unwrap().get(&d).cloned()));
        }
        {
            let m = store_map.clone();
            mock_pi
                .expect_has()
                .returning(move |d| Ok(m.lock().unwrap().contains_key(&d)));
        }
        {
            let m = store_map.clone();
            let dir_c = store_dir.clone();
            mock_pi
                .expect_put_from_disk()
                .returning(move |meta, src_path, _mode| {
                    let dest = dir_c.join(meta.store_path.to_string());
                    if !dest.exists() {
                        std::fs::rename(&src_path, &dest)
                            .map_err(|e| Box::new(e) as snix_store::pathinfoservice::Error)?;
                    }
                    let pi = PathInfo {
                        store_path: meta.store_path.clone(),
                        node: Node::Directory {
                            digest: Directory::default().digest(),
                            size: 0,
                        },
                        references: meta.references.clone(),
                        nar_size: meta.nar_size,
                        nar_sha256: meta.nar_sha256,
                        signatures: meta.signatures.clone(),
                        deriver: meta.deriver.clone(),
                        ca: meta.ca.clone(),
                    };
                    m.lock().unwrap().insert(*meta.store_path.digest(), pi);
                    Ok(Some(meta))
                });
        }

        let mock_build = MockBuildService::new();
        let build_count = mock_build.build_count.clone();
        let scheduler = Arc::new(BuildScheduler::new(
            blob_engine,
            dir_svc,
            Arc::new(mock_pi) as Arc<dyn PathInfoService>,
            nar_calc,
            Arc::new(mock_build),
            vec![],
            2,
            2,
        ));
        scheduler.set_config(SchedulerConfig {
            substituters: vec![Url::from_directory_path(&cache).unwrap()],
            trusted_public_keys: vec![],
            require_sigs: false,
            fallback: false,
            allow_local_builds: false,
            narinfo_cache_negative_ttl: 0,
            ..Default::default()
        });

        // 1. query_missing classifies cached_drv -> will_substitute (0 will_build) and uncached_drv -> will_build.
        let q = scheduler
            .query_missing_for_derivations(&[
                cached_drv.drv_path().to_owned(),
                uncached_drv.drv_path().to_owned(),
            ])
            .await
            .unwrap();
        assert_eq!(q.will_substitute, vec![cached_out.clone()]);
        assert_eq!(q.will_build, vec![uncached_drv.drv_path().to_owned()]);
        assert_eq!(q.download_size, multi_zst.len() as u64);
        assert_eq!(q.nar_size, nar_size);

        // 2. Realizing cached_drv substitutes cleanly even with allow_local_builds = false & multi-frame Zstd!
        let realized = scheduler
            .realize_derivation_outputs_metadata_for(&cached_drv.drv_path().to_owned(), None, false)
            .await
            .unwrap();
        assert!(realized.contains_key(&cached_out));
        assert_eq!(std::fs::read(store_dir.join(cached_out.to_string())).unwrap(), payload);
        assert_eq!(build_count.load(Ordering::SeqCst), 0);

        // 3. Uncached derivation with max-jobs = 0 (allow_local_builds = false) fails cleanly instead of building.
        let uncached_err = scheduler
            .realize_derivation_outputs_metadata_for(&uncached_drv.drv_path().to_owned(), None, false)
            .await
            .unwrap_err();
        assert!(uncached_err.to_string().contains("max-jobs is 0"));

        // 4. Corrupt NAR with fallback = false returns an explicit error instead of building locally.
        let broken_err = scheduler
            .realize_derivation_outputs_metadata_for(&broken_drv.drv_path().to_owned(), None, false)
            .await
            .unwrap_err();
        assert!(broken_err.to_string().contains("substitution of"));
    }
}
