use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet, VecDeque},
    io,
    num::NonZeroUsize,
    sync::Arc,
};

use futures::{
    StreamExt,
    future::{BoxFuture, FutureExt},
    stream::{self, FuturesUnordered},
};
use hashbrown::HashMap;
use lru::LruCache;
use nix_compat::{
    derivation::{OutputHash, OutputHashMode, OutputName, UnverifiedDerivation},
    narinfo::VerifyingKey,
    nixhash::{CAHash, HashAlgo, NixHash, NixHashDigester},
    store_path::{StorePath, StorePathNameBuf, StorePathRef, current_store_dir},
};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use snix_build::buildservice::{BuildFailure, BuildService, BuildUpdate};
use snix_castore::{
    Node,
    blob_engine::BlobEngine,
    directoryservice::DirectoryService,
    import::fs::ingest_path,
    refscan::ReferencePattern,
};
use snix_store::{
    nar::{DiskExtraHash, NarCalculationService, scan_and_hash_path_with_pattern},
    path_info::{DiskTransferMode, PathMetadata},
    pathinfoservice::PathInfoService,
};
use snix_store::path_info::PathInfo;
use tokio::{
    io::AsyncReadExt,
    sync::{Semaphore, oneshot},
};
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
const MAX_CLOSURE_CACHE_NODES: usize = 16_384;
const QUERY_MISSING_CONCURRENCY: usize = 64;

/// Cancel-safe priority semaphore ordered by `(priority desc, arrival order asc)` for CPM scheduling.
struct PriorityWaiter {
    priority: i64,
    seq: Reverse<u64>,
    tx: oneshot::Sender<()>,
}

impl PartialEq for PriorityWaiter {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for PriorityWaiter {}

impl PartialOrd for PriorityWaiter {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PriorityWaiter {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct PrioritySemaphoreState {
    available: usize,
    next_seq: u64,
    waiters: BinaryHeap<PriorityWaiter>,
}

struct PrioritySemaphore {
    total_permits: usize,
    state: Mutex<PrioritySemaphoreState>,
}

impl PrioritySemaphore {
    fn new(permits: usize) -> Self {
        let total = permits.max(1);
        Self {
            total_permits: total,
            state: Mutex::new(PrioritySemaphoreState {
                available: total,
                next_seq: 0,
                waiters: BinaryHeap::new(),
            }),
        }
    }

    fn total_permits(&self) -> usize {
        self.total_permits
    }

    fn active_and_queued(&self) -> (usize, usize) {
        let st = self.state.lock();
        let active = self.total_permits.saturating_sub(st.available);
        (active, st.waiters.len())
    }

    fn release(&self) {
        let mut st = self.state.lock();
        while let Some(waiter) = st.waiters.pop() {
            if waiter.tx.send(()).is_ok() {
                return;
            }
        }
        st.available += 1;
    }

    async fn acquire(self: &Arc<Self>, priority: i64) -> PriorityPermit {
        let rx = {
            let mut st = self.state.lock();
            if st.available > 0 {
                st.available -= 1;
                return PriorityPermit {
                    sem: Arc::clone(self),
                };
            }
            let seq = st.next_seq;
            st.next_seq = st.next_seq.wrapping_add(1);
            let (tx, rx) = oneshot::channel();
            st.waiters.push(PriorityWaiter {
                priority,
                seq: Reverse(seq),
                tx,
            });
            rx
        };

        struct CancelGuard {
            sem: Arc<PrioritySemaphore>,
            rx: Option<oneshot::Receiver<()>>,
            granted: bool,
        }
        impl Drop for CancelGuard {
            fn drop(&mut self) {
                if !self.granted
                    && let Some(mut rx) = self.rx.take()
                    && rx.try_recv().is_ok()
                {
                    self.sem.release();
                }
            }
        }

        let mut guard = CancelGuard {
            sem: Arc::clone(self),
            rx: Some(rx),
            granted: false,
        };
        if let Some(rx) = guard.rx.as_mut() {
            let _ = rx.await;
            guard.granted = true;
        }
        PriorityPermit {
            sem: Arc::clone(self),
        }
    }
}

struct PriorityPermit {
    sem: Arc<PrioritySemaphore>,
}

impl Drop for PriorityPermit {
    fn drop(&mut self) {
        self.sem.release();
    }
}

/// Sparse bitset representation (`Vec<(word_idx, bits)>`, sorted by `word_idx`) for compact
/// transitive closure caching without dense O(N^2) memory blowup.
#[derive(Default)]
struct ClosureCache {
    generation: u64,
    nodes: Vec<PathMetadata>,
    index: FxHashMap<StorePath, u32>,
    closures: Vec<Option<Vec<(u32, u64)>>>,
}

impl ClosureCache {
    fn get_or_insert_node(&mut self, meta: PathMetadata) -> u32 {
        if let Some(&id) = self.index.get(&meta.store_path) {
            return id;
        }
        if self.nodes.len() >= MAX_CLOSURE_CACHE_NODES {
            self.nodes.clear();
            self.index.clear();
            self.closures.clear();
            self.generation = self.generation.wrapping_add(1);
        }
        let id = self.nodes.len() as u32;
        self.index.insert(meta.store_path.clone(), id);
        self.nodes.push(meta);
        self.closures.push(None);
        id
    }

    fn sparse_union(dst: &mut Vec<(u32, u64)>, src: &[(u32, u64)]) {
        if src.is_empty() {
            return;
        }
        let mut out = Vec::with_capacity(dst.len() + src.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < dst.len() && j < src.len() {
            match dst[i].0.cmp(&src[j].0) {
                std::cmp::Ordering::Less => {
                    out.push(dst[i]);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    out.push(src[j]);
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    out.push((dst[i].0, dst[i].1 | src[j].1));
                    i += 1;
                    j += 1;
                }
            }
        }
        out.extend_from_slice(&dst[i..]);
        out.extend_from_slice(&src[j..]);
        *dst = out;
    }

    fn sparse_insert(dst: &mut Vec<(u32, u64)>, id: u32) {
        let word = id / 64;
        let bit = 1u64 << (id % 64);
        match dst.binary_search_by_key(&word, |&(w, _)| w) {
            Ok(idx) => dst[idx].1 |= bit,
            Err(idx) => dst.insert(idx, (word, bit)),
        }
    }

    fn sparse_for_each(bits: &[(u32, u64)], mut f: impl FnMut(u32)) {
        for &(word, mut mask) in bits {
            while mask != 0 {
                let tz = mask.trailing_zeros();
                f(word * 64 + tz);
                mask &= mask - 1;
            }
        }
    }
}

/// Compute per-build `NIX_BUILD_CORES` dynamically from the total core budget
/// (`base_cores * total_permits`, capped by `avail_cpus`) divided across currently
/// active + queued jobs, clamped to `[base_cores, budget]`.
pub fn compute_dynamic_build_cores(
    base_cores: usize,
    total_permits: usize,
    avail_cpus: usize,
    active_jobs: usize,
    queued_jobs: usize,
) -> usize {
    if total_permits <= 1 || base_cores == 0 {
        return base_cores;
    }
    let cap = avail_cpus.max(1);
    let budget = base_cores
        .saturating_mul(total_permits)
        .min(cap)
        .max(base_cores);
    let demand = active_jobs
        .saturating_add(queued_jobs)
        .clamp(1, total_permits);
    (budget / demand).max(base_cores)
}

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
    /// Per-derivation build timeout in seconds (`0` disables build timeout).
    pub build_timeout: u64,
    /// Maximum concurrent HTTP connections per substituter host.
    pub http_connections: usize,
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
            build_timeout: 0,
            http_connections: 25,
        }
    }
}

pub(crate) fn derivation_allows_substitutes(drv: &UnverifiedDerivation) -> bool {
    if let Some(json_bytes) = drv.environment().get("__json") {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_slice::<serde_json::Value>(json_bytes)
        {
            return map
                .get("allowSubstitutes")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
        }
        return true;
    }
    match drv.environment().get("allowSubstitutes") {
        None => true,
        Some(v) => v.as_slice() == b"1" || v.as_slice() == b"true",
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
    concurrent_builds: Arc<PrioritySemaphore>,
    concurrent_fetches: Arc<Semaphore>,
    in_flight_fetches: FetchSingleFlight,
    in_flight_substitutions: SubstituteSingleFlight,
    in_flight_derivations: DerivationSingleFlight,
    drv_cache: Mutex<LruCache<StorePath, Arc<UnverifiedDerivation>>>,
    closure_cache: Mutex<ClosureCache>,
    drv_priorities: RwLock<FxHashMap<StorePath, i64>>,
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
            concurrent_builds: Arc::new(PrioritySemaphore::new(max_concurrent_jobs.max(1))),
            concurrent_fetches: Arc::new(Semaphore::new(max_concurrent_fetches.max(1))),
            in_flight_fetches: SingleFlight::default(),
            in_flight_substitutions: SingleFlight::default(),
            in_flight_derivations: SingleFlight::default(),
            drv_cache: Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_DRV_CACHE_ENTRIES).unwrap(),
            )),
            closure_cache: Mutex::new(ClosureCache::default()),
            drv_priorities: RwLock::new(FxHashMap::default()),
            max_concurrent_inputs: max_concurrent_jobs.max(16),
        }
    }

    /// Update scheduler configuration (substituters, trusted public keys, build cores, log printing).
    pub fn set_config(&self, config: SchedulerConfig) {
        self.fetcher
            .set_narinfo_negative_ttl(std::time::Duration::from_secs(
                config.narinfo_cache_negative_ttl,
            ));
        self.fetcher.set_http_connections(config.http_connections);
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

    /// Look up a [StorePath] in `PathInfoService` or `KnownPaths` (fetch/build) without
    /// falling back to blind binary-cache substitution for unknown paths.
    ///
    /// Matches C++ Nix evaluation I/O semantics, where probing/reading a store path during
    /// evaluation does not trigger downloading unrelated store paths from substituters.
    #[instrument(skip_all, fields(%store_path), ret(level = Level::TRACE), err(level = Level::TRACE))]
    pub async fn realize_known_store_path_metadata(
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

        let fetch_or_drv = {
            let known_paths = self.known_paths.read();
            (
                known_paths.get_fetch_for_output_path(store_path),
                known_paths
                    .get_drv_path_for_output_path(store_path)
                    .cloned(),
            )
        };
        match fetch_or_drv {
            (Some((name, fetch)), _) => self
                .realize_fetch(store_path.to_owned(), name, fetch)
                .await
                .map(Some),
            (_, Some(drv)) => self
                .realize_derivation_metadata(store_path, drv)
                .await
                .map(Some),
            (_, _) => Ok(None),
        }
    }

    /// Look up a [StorePath] in `PathInfoService` or `KnownPaths` without invoking substituters,
    /// returning the full [`PathInfo`] if known.
    #[instrument(skip_all, fields(%store_path), ret(level = Level::TRACE), err(level = Level::TRACE))]
    pub async fn realize_known_store_path(
        self: &Arc<Self>,
        store_path: &StorePathRef<'_>,
    ) -> io::Result<Option<PathInfo>> {
        let Some(meta) = self.realize_known_store_path_metadata(store_path).await? else {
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

    /// Precompute bottom-level CPM priorities (`1 + max(child)`) across the union DAG of
    /// `drv_paths` and store them in `drv_priorities` without executing any builds.
    pub async fn precompute_cpm_priorities(&self, drv_paths: &[StorePath]) {
        if drv_paths.len() <= 1 {
            return;
        }
        let mut heights: FxHashMap<StorePath, i64> = FxHashMap::default();
        let mut stack: Vec<(StorePath, bool)> =
            drv_paths.iter().map(|d| (d.clone(), false)).collect();
        let mut visited: HashSet<StorePath> = HashSet::new();
        let mut loaded_deps: FxHashMap<StorePath, Vec<StorePath>> = FxHashMap::default();
        while let Some((sp, post)) = stack.pop() {
            if post {
                let mut h = 1i64;
                if let Some(deps) = loaded_deps.get(&sp) {
                    for dep in deps {
                        if let Some(&dh) = heights.get(dep) {
                            h = h.max(dh + 1);
                        }
                    }
                }
                heights.insert(sp, h);
                continue;
            }
            if heights.contains_key(&sp) || !visited.insert(sp.clone()) {
                continue;
            }
            if let Ok(drv) = self.load_derivation_arc(&sp).await {
                let deps: Vec<StorePath> = drv.input_derivations().keys().cloned().collect();
                stack.push((sp.clone(), true));
                for dep in &deps {
                    if !visited.contains(dep) {
                        stack.push((dep.clone(), false));
                    }
                }
                loaded_deps.insert(sp, deps);
            }
        }
        if !heights.is_empty() {
            let mut prio_map = self.drv_priorities.write();
            for (k, v) in heights {
                prio_map
                    .entry(k)
                    .and_modify(|e| *e = (*e).max(v))
                    .or_insert(v);
            }
        }
    }

    /// Compute bottom-level CPM priorities (`1 + max(child)`) across the union DAG of `targets`
    /// and realize all targets concurrently while returning results in input order.
    pub async fn realize_derivations_batch(
        self: &Arc<Self>,
        targets: &[(StorePath, Option<BTreeSet<OutputName>>)],
        check_mode: bool,
    ) -> Vec<io::Result<HashMap<StorePath, PathMetadata>>> {
        if targets.is_empty() {
            return Vec::new();
        }
        if targets.len() > 1 {
            let drv_paths: Vec<StorePath> = targets.iter().map(|(d, _)| d.clone()).collect();
            self.precompute_cpm_priorities(&drv_paths).await;
        }

        let futs = targets.iter().map(|(drv_path, req_outs)| {
            let this = Arc::clone(self);
            let dp = drv_path.clone();
            let req = req_outs.clone();
            async move {
                this.realize_derivation_outputs_metadata_for(&dp, req.as_ref(), check_mode)
                    .await
            }
        });
        futures::future::join_all(futs).await
    }

    fn cache_derivation_arc(
        &self,
        drv_path: &StorePath,
        drv: UnverifiedDerivation,
    ) -> Arc<UnverifiedDerivation> {
        let arc = Arc::new(drv);
        self.drv_cache.lock().put(drv_path.clone(), Arc::clone(&arc));
        arc
    }

    /// Load a cached `Arc<UnverifiedDerivation>` from memory, `known_paths`, disk, or castore.
    async fn load_derivation_arc(&self, drv_path: &StorePath) -> io::Result<Arc<UnverifiedDerivation>> {
        if let Some(cached) = self.drv_cache.lock().get(drv_path).cloned() {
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

        struct ProbeItem {
            drv_path: StorePath,
            drv: Arc<UnverifiedDerivation>,
            allow_substitutes: bool,
            remaining_probes: usize,
            sub_ok: bool,
            sub_items: Vec<(StorePath, u64, u64)>,
        }

        let mut in_flight_probes = FuturesUnordered::new();
        let mut next_entry_id = 0usize;
        let mut entries: HashMap<usize, ProbeItem> = HashMap::new();

        loop {
            while in_flight_probes.len() < QUERY_MISSING_CONCURRENCY {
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

                let allow_substitutes =
                    !cfg.substituters.is_empty() && derivation_allows_substitutes(&drv);

                if !allow_substitutes {
                    if will_build_set.insert(drv_path.clone()) {
                        summary.will_build.push(drv_path);
                        for (input_drv, outs) in drv.input_derivations() {
                            queue.push_back((input_drv.clone(), Some(outs.clone())));
                        }
                    }
                    continue;
                }

                let entry_id = next_entry_id;
                next_entry_id += 1;
                let probe_count = missing_outputs.len();
                entries.insert(
                    entry_id,
                    ProbeItem {
                        drv_path,
                        drv,
                        allow_substitutes: true,
                        remaining_probes: probe_count,
                        sub_ok: true,
                        sub_items: Vec::new(),
                    },
                );
                for sp in missing_outputs {
                    let cfg_ref = &cfg;
                    in_flight_probes.push(async move {
                        let res = self
                            .fetcher
                            .probe_substituter_closure(
                                &cfg_ref.substituters,
                                &sp,
                                &cfg_ref.trusted_public_keys,
                                cfg_ref.require_sigs,
                            )
                            .await;
                        (entry_id, res)
                    });
                }
            }

            let Some((entry_id, res)) = in_flight_probes.next().await else {
                if queue.is_empty() {
                    break;
                }
                continue;
            };

            let done = {
                let item = entries.get_mut(&entry_id).expect("active probe entry");
                match res {
                    Ok(closure_items) => item.sub_items.extend(closure_items),
                    Err(e) => {
                        if !crate::fetchers::is_fetcher_not_found(&e) {
                            warn!(
                                drv = %item.drv_path,
                                error = %e,
                                "substituter probe failed during query-missing"
                            );
                        }
                        item.sub_ok = false;
                    }
                }
                item.remaining_probes = item.remaining_probes.saturating_sub(1);
                item.remaining_probes == 0
            };
            if done {
                let entry = entries.remove(&entry_id).expect("active probe entry");
                if entry.allow_substitutes && entry.sub_ok {
                    for (sub_sp, dl_size, nar_size) in entry.sub_items {
                        if will_sub_set.insert(sub_sp.clone()) {
                            summary.will_substitute.push(sub_sp);
                            summary.download_size = summary.download_size.saturating_add(dl_size);
                            summary.nar_size = summary.nar_size.saturating_add(nar_size);
                        }
                    }
                } else if will_build_set.insert(entry.drv_path.clone()) {
                    summary.will_build.push(entry.drv_path);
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
        let allow_substitutes = derivation_allows_substitutes(&drv);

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

        // Sort input derivation tasks descending by CPM priority so critical-path deps start first.
        {
            let prio_map = self.drv_priorities.read();
            tasks.sort_by_key(|t| match t {
                DirectInputTask::DrvOutputs { input_drv, .. } => {
                    Reverse(prio_map.get(input_drv).copied().unwrap_or(0))
                }
                DirectInputTask::Source(_) => Reverse(i64::MIN / 2),
            });
        }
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

        let drv_priority = self.drv_priorities.read().get(drv_path).copied().unwrap_or(0);
        let _permit = self.concurrent_builds.acquire(drv_priority).await;
        let (active_jobs, queued_jobs) = self.concurrent_builds.active_and_queued();
        let avail_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let effective_build_cores = cfg.build_cores.map(|base| {
            compute_dynamic_build_cores(
                base,
                self.concurrent_builds.total_permits(),
                avail_cpus,
                active_jobs,
                queued_jobs,
            )
        });
        let builder_cfg = BuilderConfig {
            build_cores: effective_build_cores,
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
        let mut pending_local_outputs: Vec<(usize, std::path::PathBuf, Arc<dyn std::any::Any + Send + Sync>)> =
            Vec::new();
        let mut build_updates = self.build_service.do_build(build_request);
        let mut tail_lines: VecDeque<String> = VecDeque::with_capacity(10);
        let mut partial_line = String::new();

        let timeout_duration = (cfg.build_timeout > 0)
            .then(|| std::time::Duration::from_secs(cfg.build_timeout));
        let drain_fut = async {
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
                        if produced_outputs
                            .iter()
                            .any(|e| e.output_path == *output_path)
                            || pending_local_outputs.iter().any(|(prev_i, _, _)| *prev_i == i)
                        {
                            return Err(io::Error::other("received output multiple times"));
                        }
                        pending_local_outputs.push((i, host_path, _sandbox_guard));
                    }
                    BuildUpdate::ProducedStdout(stdout) | BuildUpdate::ProducedStderr(stdout) => {
                        let text = String::from_utf8_lossy(&stdout);
                        record_build_log_tail(&mut tail_lines, &mut partial_line, &text);
                        if cfg.print_build_logs {
                            eprint!("{text}");
                        } else {
                            warn!(stdout=%text, "update");
                        }
                    }
                    BuildUpdate::BuildFailure(build_failure) => {
                        flush_build_log_tail(&mut tail_lines, &mut partial_line);
                        return Err(format_build_failure(
                            drv_path,
                            build_failure,
                            &tail_lines,
                            cfg.print_build_logs,
                        ));
                    }
                }
            }
            Ok::<(), io::Error>(())
        };

        if let Some(limit) = timeout_duration {
            match tokio::time::timeout(limit, drain_fut).await {
                Ok(res) => res?,
                Err(_elapsed) => {
                    drop(build_updates);
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "build of '{drv_path}' timed out after {} seconds",
                            cfg.build_timeout
                        ),
                    ));
                }
            }
        } else {
            drain_fut.await?;
        }

        // Scan and hash all local outputs concurrently, sharing the compiled ReferencePattern
        // across outputs when their candidate lists match.
        if !pending_local_outputs.is_empty() {
            let shared_pattern: Option<ReferencePattern<String>> = output_needles
                .first()
                .filter(|n| !n.is_empty())
                .map(|n| ReferencePattern::new(n.clone()));
            let canonicalize_in_place = self.path_info_service.local_store_dir().is_some();

            let scan_futs = pending_local_outputs.into_iter().map(|(i, host_path, _sandbox_guard)| {
                let pat = if let Some(needles) = output_needles.get(i) {
                    if needles.is_empty() {
                        None
                    } else if output_needles.first().is_some_and(|first| first == needles) {
                        shared_pattern.clone()
                    } else {
                        Some(ReferencePattern::new(needles.clone()))
                    }
                } else {
                    None
                };
                let hp = host_path.clone();
                async move {
                    let scan = scan_and_hash_path_with_pattern(
                        hp,
                        pat,
                        extra_hash_req,
                        canonicalize_in_place,
                    )
                    .await?;
                    Ok::<_, io::Error>((i, host_path, _sandbox_guard, scan))
                }
            });

            for res in futures::future::join_all(scan_futs).await {
                let (i, host_path, _sandbox_guard, scan) = res?;
                let output_path = output_paths
                    .get(i)
                    .ok_or_else(|| std::io::Error::other("invalid idx"))?;
                let output_name = output_entries
                    .get(i)
                    .map(|(n, _)| n.clone())
                    .unwrap_or_else(OutputName::out);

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
                        .put_from_disk(
                            meta.clone(),
                            host_path.clone(),
                            DiskTransferMode::MovePreCanonicalized,
                        )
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

    async fn collect_input_closure_metadata_uncached(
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

    /// Get a transitive input closure using lightweight [`PathMetadata`] (no `ingest_path`),
    /// backed by a bounded sparse-bitset [`ClosureCache`].
    pub async fn collect_input_closure_metadata(
        &self,
        direct_inputs: &[StorePath],
    ) -> io::Result<BTreeMap<StorePath, PathMetadata>> {
        if direct_inputs.is_empty() {
            return Ok(BTreeMap::new());
        }

        let start_gen = self.closure_cache.lock().generation;

        // First ensure every reachable node's PathMetadata is loaded and cached.
        let mut to_visit: VecDeque<StorePath> = VecDeque::new();
        let mut seen: HashSet<StorePath> = HashSet::new();
        for sp in direct_inputs {
            if seen.insert(sp.clone()) {
                to_visit.push_back(sp.clone());
            }
        }

        let mut need_compute: Vec<StorePath> = Vec::new();
        let mut resolved_inputs = BTreeMap::new();
        let mut combined_bits: Vec<(u32, u64)> = Vec::new();

        while let Some(sp) = to_visit.pop_front() {
            enum LookupState {
                GenMismatch,
                CachedBits(Vec<(u32, u64)>),
                NeedRefs(u32, Vec<StorePath>),
                Missing,
            }
            let cached = {
                let cc = self.closure_cache.lock();
                if cc.generation != start_gen {
                    LookupState::GenMismatch
                } else if let Some(&id) = cc.index.get(&sp) {
                    if let Some(ref bits) = cc.closures[id as usize] {
                        LookupState::CachedBits(bits.clone())
                    } else {
                        LookupState::NeedRefs(id, cc.nodes[id as usize].references.clone())
                    }
                } else {
                    LookupState::Missing
                }
            };
            match cached {
                LookupState::GenMismatch => {
                    return self
                        .collect_input_closure_metadata_uncached(direct_inputs)
                        .await;
                }
                LookupState::CachedBits(bits) => {
                    ClosureCache::sparse_union(&mut combined_bits, &bits);
                }
                LookupState::NeedRefs(id, refs) => {
                    ClosureCache::sparse_insert(&mut combined_bits, id);
                    need_compute.push(sp);
                    for r in refs {
                        if seen.insert(r.clone()) {
                            to_visit.push_back(r);
                        }
                    }
                }
                LookupState::Missing => {
                    let meta = self
                        .path_info_service
                        .get_metadata(*sp.digest())
                        .await
                        .map_err(io::Error::other)?
                        .ok_or_else(|| {
                            io::Error::other(format!("path info missing in store for input {sp}"))
                        })?;
                    let refs = meta.references.clone();
                    let inserted_id = {
                        let mut cc = self.closure_cache.lock();
                        if cc.generation != start_gen {
                            None
                        } else {
                            let id = cc.get_or_insert_node(meta);
                            if cc.generation != start_gen {
                                None
                            } else {
                                Some(id)
                            }
                        }
                    };
                    let Some(id) = inserted_id else {
                        return self
                            .collect_input_closure_metadata_uncached(direct_inputs)
                            .await;
                    };
                    ClosureCache::sparse_insert(&mut combined_bits, id);
                    need_compute.push(sp);
                    for r in refs {
                        if seen.insert(r.clone()) {
                            to_visit.push_back(r);
                        }
                    }
                }
            }
        }

        // Materialize results from sparse bitsets + newly computed nodes.
        let gen_ok = {
            let mut cc = self.closure_cache.lock();
            if cc.generation != start_gen {
                false
            } else {
                let mut all_ok = true;
                for sp in &need_compute {
                    let Some(&id) = cc.index.get(sp) else {
                        all_ok = false;
                        break;
                    };
                    if let Some(ref pre) = cc.closures[id as usize] {
                        ClosureCache::sparse_union(&mut combined_bits, pre);
                        continue;
                    }
                    // Compute transitive closure via iterative BFS over cached nodes only.
                    let mut local_bits: Vec<(u32, u64)> = Vec::new();
                    let mut q: VecDeque<u32> = VecDeque::new();
                    let mut vis: HashSet<u32> = HashSet::new();
                    vis.insert(id);
                    q.push_back(id);
                    ClosureCache::sparse_insert(&mut local_bits, id);
                    let mut complete = true;
                    while let Some(cur) = q.pop_front() {
                        if cur != id
                            && let Some(ref pre) = cc.closures[cur as usize]
                        {
                            ClosureCache::sparse_union(&mut local_bits, pre);
                            continue;
                        }
                        let refs = cc.nodes[cur as usize].references.clone();
                        for r in refs {
                            if let Some(&rid) = cc.index.get(&r) {
                                if vis.insert(rid) {
                                    ClosureCache::sparse_insert(&mut local_bits, rid);
                                    q.push_back(rid);
                                }
                            } else {
                                complete = false;
                                break;
                            }
                        }
                        if !complete {
                            break;
                        }
                    }
                    if !complete {
                        all_ok = false;
                        break;
                    }
                    ClosureCache::sparse_union(&mut combined_bits, &local_bits);
                    cc.closures[id as usize] = Some(local_bits);
                }

                if all_ok {
                    ClosureCache::sparse_for_each(&combined_bits, |id| {
                        if let Some(meta) = cc.nodes.get(id as usize) {
                            resolved_inputs.insert(meta.store_path.clone(), meta.clone());
                        }
                    });
                }
                all_ok
            }
        };
        if !gen_ok {
            return self
                .collect_input_closure_metadata_uncached(direct_inputs)
                .await;
        }

        if !direct_inputs
            .iter()
            .all(|sp| resolved_inputs.contains_key(sp))
        {
            return self
                .collect_input_closure_metadata_uncached(direct_inputs)
                .await;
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

const MAX_BUILD_LOG_TAIL_LINES: usize = 10;

fn push_tail_line(tail: &mut VecDeque<String>, line: &str) {
    let trimmed = line.trim_end_matches('\r');
    if trimmed.is_empty() {
        return;
    }
    if tail.len() == MAX_BUILD_LOG_TAIL_LINES {
        tail.pop_front();
    }
    tail.push_back(trimmed.to_string());
}

fn record_build_log_tail(tail: &mut VecDeque<String>, partial: &mut String, chunk: &str) {
    for part in chunk.split_inclusive('\n') {
        if let Some(line) = part.strip_suffix('\n') {
            if partial.is_empty() {
                push_tail_line(tail, line);
            } else {
                partial.push_str(line);
                push_tail_line(tail, partial);
                partial.clear();
            }
        } else {
            partial.push_str(part);
        }
    }
}

fn flush_build_log_tail(tail: &mut VecDeque<String>, partial: &mut String) {
    if !partial.is_empty() {
        push_tail_line(tail, partial);
        partial.clear();
    }
}

fn format_build_failure(
    drv_path: &StorePath,
    failure: BuildFailure,
    tail_lines: &VecDeque<String>,
    logs_already_printed: bool,
) -> io::Error {
    match failure {
        BuildFailure::NonzeroExitCode { exit_code } => {
            let mut msg = format!("builder for '{drv_path}' failed with exit code {exit_code};");
            if !logs_already_printed && !tail_lines.is_empty() {
                msg.push_str(&format!("\n       last {} log lines:", tail_lines.len()));
                for line in tail_lines {
                    msg.push_str("\n       > ");
                    msg.push_str(line);
                }
            }
            io::Error::other(msg)
        }
        BuildFailure::TimedOut { timeout_secs } => io::Error::new(
            io::ErrorKind::TimedOut,
            format!("build of '{drv_path}' timed out after {timeout_secs} seconds"),
        ),
        BuildFailure::MissingOutput { output } => io::Error::other(format!(
            "builder for '{drv_path}' failed to produce output path '{output}'"
        )),
        BuildFailure::Other { message } => {
            io::Error::other(format!("build of '{drv_path}' failed: {message}"))
        }
    }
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
    async fn test_collect_input_closure_metadata_need_refs_unions_concurrent_closure() {
        let (scheduler, _known_paths) = setup_scheduler(Arc::new(MockBuildService::new())).await;

        let path_c = StorePath::from_bytes(b"00000000000000000000000000000000-c").unwrap();
        let path_b = StorePath::from_bytes(b"11111111111111111111111111111111-b").unwrap();
        let path_a = StorePath::from_bytes(b"22222222222222222222222222222222-a").unwrap();
        let dir_digest = Directory::default().digest();

        let make_info = |sp: &StorePath, refs: Vec<StorePath>| PathInfo {
            store_path: sp.clone(),
            node: Node::Directory {
                digest: dir_digest.clone(),
                size: 0,
            },
            references: refs,
            nar_size: 0,
            nar_sha256: [0; 32],
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        let info_c = make_info(&path_c, vec![]);
        let info_b = make_info(&path_b, vec![path_c.clone()]);
        let info_a = make_info(&path_a, vec![path_b.clone()]);
        scheduler.path_info_service.put(info_c.clone()).await.unwrap();
        scheduler.path_info_service.put(info_b.clone()).await.unwrap();
        scheduler.path_info_service.put(info_a.clone()).await.unwrap();

        // Scenario 1: Node A is indexed without a finalized closure while B already has its closure,
        // and B's transitive dep C was previously computed into B's cached bitset.
        {
            let mut cc = scheduler.closure_cache.lock();
            let id_c = cc.get_or_insert_node(info_c.metadata());
            let id_b = cc.get_or_insert_node(info_b.metadata());
            let _id_a = cc.get_or_insert_node(info_a.metadata());
            let mut bits_c = Vec::new();
            ClosureCache::sparse_insert(&mut bits_c, id_c);
            cc.closures[id_c as usize] = Some(bits_c);
            let mut bits_b = Vec::new();
            ClosureCache::sparse_insert(&mut bits_b, id_b);
            ClosureCache::sparse_insert(&mut bits_b, id_c);
            cc.closures[id_b as usize] = Some(bits_b);
            // Leave A with closures[id_a] == None -> NeedRefs!
        }

        let closure = scheduler
            .collect_input_closure_metadata(std::slice::from_ref(&path_a))
            .await
            .unwrap();
        assert_eq!(closure.len(), 3);
        assert!(closure.contains_key(&path_a));
        assert!(closure.contains_key(&path_b));
        assert!(closure.contains_key(&path_c));

        // Scenario 2: Stress 16 concurrent overlapping DAG closure resolutions.
        let (stress_sched, _) = setup_scheduler(Arc::new(MockBuildService::new())).await;
        let mut chain: Vec<StorePath> = Vec::new();
        for i in 0..24u8 {
            let tag = format!("{:032}-node-{i}", i + 10);
            let sp = StorePath::from_bytes(tag.as_bytes()).unwrap();
            let refs = if i == 0 {
                vec![]
            } else if i < 3 {
                vec![chain[(i - 1) as usize].clone()]
            } else {
                vec![
                    chain[(i - 1) as usize].clone(),
                    chain[(i - 3) as usize].clone(),
                ]
            };
            stress_sched
                .path_info_service
                .put(make_info(&sp, refs))
                .await
                .unwrap();
            chain.push(sp);
        }

        let mut handles = Vec::new();
        for task_idx in 0..16usize {
            let s = Arc::clone(&stress_sched);
            let expected_chain = chain.clone();
            let inputs: Vec<StorePath> = expected_chain
                .iter()
                .rev()
                .take(1 + (task_idx % 6))
                .cloned()
                .collect();
            handles.push(tokio::spawn(async move {
                let res = s.collect_input_closure_metadata(&inputs).await.unwrap();
                assert_eq!(
                    res.len(),
                    expected_chain.len(),
                    "concurrent closure task {task_idx} dropped paths"
                );
                for sp in &expected_chain {
                    assert!(res.contains_key(sp));
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
    }

    #[tokio::test]
    async fn test_collect_input_closure_metadata_incomplete_index_does_not_poison_cache() {
        let (scheduler, _known_paths) = setup_scheduler(Arc::new(MockBuildService::new())).await;

        let path_b = StorePath::from_bytes(b"11111111111111111111111111111111-b").unwrap();
        let path_a = StorePath::from_bytes(b"22222222222222222222222222222222-a").unwrap();
        let path_x = StorePath::from_bytes(b"33333333333333333333333333333333-x").unwrap();
        let dir_digest = Directory::default().digest();

        let make_info = |sp: &StorePath, refs: Vec<StorePath>| PathInfo {
            store_path: sp.clone(),
            node: Node::Directory {
                digest: dir_digest.clone(),
                size: 0,
            },
            references: refs,
            nar_size: 0,
            nar_sha256: [0; 32],
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        let info_b = make_info(&path_b, vec![]);
        let info_a = make_info(&path_a, vec![path_b.clone()]);
        let info_x = make_info(&path_x, vec![]);
        scheduler.path_info_service.put(info_b.clone()).await.unwrap();
        scheduler.path_info_service.put(info_a.clone()).await.unwrap();
        scheduler.path_info_service.put(info_x.clone()).await.unwrap();

        // Simulate a partial cache state where A is indexed without B in `cc.index`.
        {
            let mut cc = scheduler.closure_cache.lock();
            cc.get_or_insert_node(info_a.metadata());
        }

        // First call resolves A -> B (and inserts B via BFS queue).
        let res1 = scheduler
            .collect_input_closure_metadata(std::slice::from_ref(&path_a))
            .await
            .unwrap();
        assert_eq!(res1.len(), 2);
        assert!(res1.contains_key(&path_a));
        assert!(res1.contains_key(&path_b));

        // Now force an un-indexed reference via an inconsistent cache node and verify
        // a truncated closure is NOT written into `cc.closures`:
        {
            let mut cc = scheduler.closure_cache.lock();
            cc.nodes.clear();
            cc.index.clear();
            cc.closures.clear();
            let mut broken_x_meta = info_x.metadata();
            broken_x_meta.references = vec![path_b.clone()];
            let id_x = cc.get_or_insert_node(broken_x_meta);
            assert_eq!(cc.closures[id_x as usize], None);
        }
        let res2 = scheduler
            .collect_input_closure_metadata(std::slice::from_ref(&path_x))
            .await
            .unwrap();
        assert!(res2.contains_key(&path_x));
        assert!(res2.contains_key(&path_b));
        {
            let cc = scheduler.closure_cache.lock();
            let id_x = cc.index[&path_x];
            let cached_len = cc.closures[id_x as usize]
                .as_ref()
                .map(|bits| {
                    let mut count = 0usize;
                    ClosureCache::sparse_for_each(bits, |_| count += 1);
                    count
                });
            assert_eq!(cached_len, Some(2));
        }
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

    #[test]
    fn compute_dynamic_build_cores_scales_with_active_and_queued_jobs() {
        // Single-job mode (e.g., 8 GB profile 1x4 or explicit --max-jobs 1) stays at base_cores.
        assert_eq!(compute_dynamic_build_cores(4, 1, 16, 1, 0), 4);
        assert_eq!(compute_dynamic_build_cores(2, 1, 16, 1, 3), 2);
        assert_eq!(compute_dynamic_build_cores(0, 4, 16, 1, 0), 0);

        // SP workstation (4x4 budget = 16 on 16-CPU host):
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 1, 0), 16);
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 2, 0), 8);
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 1, 1), 8);
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 2, 1), 5);
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 4, 0), 4);
        assert_eq!(compute_dynamic_build_cores(4, 4, 16, 4, 12), 4);

        // Capped by host CPU count.
        assert_eq!(compute_dynamic_build_cores(4, 4, 8, 1, 0), 8);
        assert_eq!(compute_dynamic_build_cores(4, 4, 8, 2, 0), 4);
    }

    #[tokio::test]
    async fn priority_semaphore_tracks_active_and_queued_counts() {
        let sem = Arc::new(PrioritySemaphore::new(2));
        assert_eq!(sem.total_permits(), 2);
        assert_eq!(sem.active_and_queued(), (0, 0));

        let p1 = sem.acquire(10).await;
        assert_eq!(sem.active_and_queued(), (1, 0));
        let p2 = sem.acquire(5).await;
        assert_eq!(sem.active_and_queued(), (2, 0));

        let sem_clone = Arc::clone(&sem);
        let waiter = tokio::spawn(async move {
            let _p3 = sem_clone.acquire(20).await;
        });
        while sem.active_and_queued().1 == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(sem.active_and_queued(), (2, 1));

        drop(p1);
        waiter.await.unwrap();
        drop(p2);
        assert_eq!(sem.active_and_queued(), (0, 0));
    }

    #[test]
    fn derivation_allows_substitutes_matches_nix_bool_semantics() {
        let mut kp = KnownPaths::default();
        let mut mk_drv = |name: &str, envs: &[(&str, &str)]| {
            let mut b = nix_compat::derivation::DerivationBuilder::default();
            b.command = "/bin/sh".into();
            b.system = "x86_64-linux".into();
            b.environment.insert("name".into(), name.into());
            b.environment.insert("builder".into(), "/bin/sh".into());
            b.environment.insert("system".into(), "x86_64-linux".into());
            for (k, v) in envs {
                b.environment.insert((*k).into(), (*v).into());
            }
            kp.add_derivation(StorePathName::from_str(name).unwrap(), b)
                .unwrap()
                .as_unverified()
                .clone()
        };

        // Absent -> true (default)
        assert!(derivation_allows_substitutes(&mk_drv("sub-default", &[])));
        // Empty string (how Nix writes `allowSubstitutes = false;`) -> false
        assert!(!derivation_allows_substitutes(&mk_drv(
            "sub-empty",
            &[("allowSubstitutes", "")]
        )));
        assert!(!derivation_allows_substitutes(&mk_drv(
            "sub-zero",
            &[("allowSubstitutes", "0")]
        )));
        assert!(!derivation_allows_substitutes(&mk_drv(
            "sub-false",
            &[("allowSubstitutes", "false")]
        )));
        // Explicit truthy values -> true
        assert!(derivation_allows_substitutes(&mk_drv(
            "sub-one",
            &[("allowSubstitutes", "1")]
        )));
        assert!(derivation_allows_substitutes(&mk_drv(
            "sub-true",
            &[("allowSubstitutes", "true")]
        )));

        // __structuredAttrs JSON boolean takes precedence
        assert!(!derivation_allows_substitutes(&mk_drv(
            "sub-json-false",
            &[("__json", r#"{"allowSubstitutes":false,"name":"x"}"#)]
        )));
        assert!(derivation_allows_substitutes(&mk_drv(
            "sub-json-true",
            &[("__json", r#"{"allowSubstitutes":true,"name":"x"}"#)]
        )));
        assert!(derivation_allows_substitutes(&mk_drv(
            "sub-json-absent",
            &[("__json", r#"{"name":"x"}"#)]
        )));
    }
}
