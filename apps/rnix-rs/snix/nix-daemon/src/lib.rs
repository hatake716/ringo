#![cfg_attr(docsrs, feature(doc_cfg))]

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures::TryStreamExt;
use nix_compat::{
    derivation::{OutputName, UnverifiedDerivation},
    derived_path::{DerivedPath, OutputSpec},
    narinfo::Signature,
    nix_daemon::{
        NixDaemonIO,
        types::{
            BuildMode, BuildResult, BuildStatus, CollectGarbageRequest, CollectGarbageResponse,
            IgnoredZero, KeyedBuildResult, NarHash, QueryMissingResult, UnkeyedValidPathInfo,
            ValidPathInfo,
        },
    },
    nixbase32,
    nixhash::{CAHash, CAHashMode, NixHash},
    realisation::{DrvOutput, Realisation},
    store_path::{
        StorePath, StorePathName, build_ca_path, build_text_path,
        build_text_path_from_content_digest,
    },
};
use parking_lot::RwLock;
use rnix_local_store::{LocalNixStore, db::DbRealisation, gc::GcAction};
use sha2::{Digest, Sha256};
use snix_build::buildservice::BuildService;
use snix_build_glue::scheduler::{BuildScheduler, SchedulerConfig};
use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::{
    nar::{
        DiskExtraHash, NarCalculationService, NarIngestionError, extract_nar_to_disk_and_hash,
        ingest_nar_and_hash, scan_and_hash_path, stream_disk_path_as_nar,
    },
    path_info::{DiskTransferMode, PathInfo, PathMetadata},
    pathinfoservice::PathInfoService,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, instrument, warn};
use url::Url;

pub struct SnixDaemon {
    pub build_scheduler: Arc<BuildScheduler>,
    local_store: Option<Arc<LocalNixStore>>,
    failed_paths: RwLock<BTreeSet<StorePath>>,
    fallback_temp_roots: RwLock<BTreeSet<StorePath>>,
    build_logs: RwLock<BTreeMap<StorePath, Vec<u8>>>,
}

impl SnixDaemon {
    pub fn new(
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        path_info_service: Arc<dyn PathInfoService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
        build_service: Arc<dyn BuildService>,
        hashed_mirrors: Vec<Url>,
    ) -> Self {
        let max_concurrent_jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let max_concurrent_fetches = max_concurrent_jobs;
        let build_scheduler = Arc::new(BuildScheduler::new(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            build_service,
            hashed_mirrors,
            max_concurrent_jobs,
            max_concurrent_fetches,
        ));
        Self {
            build_scheduler,
            local_store: None,
            failed_paths: RwLock::new(BTreeSet::new()),
            fallback_temp_roots: RwLock::new(BTreeSet::new()),
            build_logs: RwLock::new(BTreeMap::new()),
        }
    }

    /// Construct a full-featured daemon backed by a [`LocalNixStore`] (real `/nix/store`,
    /// SQLite v10 DB, GC roots, `--optimise`, `--verify`, realisations, and sandbox builds).
    pub fn with_local_store(
        local_store: Arc<LocalNixStore>,
        build_service: Arc<dyn BuildService>,
        hashed_mirrors: Vec<Url>,
        scheduler_config: SchedulerConfig,
    ) -> Self {
        let max_concurrent_jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::with_local_store_concurrency(
            local_store,
            build_service,
            hashed_mirrors,
            scheduler_config,
            max_concurrent_jobs,
        )
    }

    /// Variant of [`Self::with_local_store`] allowing explicit concurrency limit from `nix.conf` (`max-jobs`).
    pub fn with_local_store_concurrency(
        local_store: Arc<LocalNixStore>,
        build_service: Arc<dyn BuildService>,
        hashed_mirrors: Vec<Url>,
        scheduler_config: SchedulerConfig,
        max_concurrent_jobs: usize,
    ) -> Self {
        let max_jobs = max_concurrent_jobs.max(1);
        let build_scheduler = Arc::new(BuildScheduler::new(
            local_store.blob_engine.clone(),
            local_store.directory_service.clone(),
            local_store.clone() as Arc<dyn PathInfoService>,
            local_store.nar_calculation_service.clone(),
            build_service,
            hashed_mirrors,
            max_jobs,
            max_jobs.max(8),
        ));
        build_scheduler.set_config(scheduler_config);
        Self {
            build_scheduler,
            local_store: Some(local_store),
            failed_paths: RwLock::new(BTreeSet::new()),
            fallback_temp_roots: RwLock::new(BTreeSet::new()),
            build_logs: RwLock::new(BTreeMap::new()),
        }
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn ok_build_result(status: BuildStatus, start_time: u64, times_built: u32) -> BuildResult {
        Self::ok_build_result_with_outputs(status, start_time, times_built, BTreeMap::new())
    }

    fn ok_build_result_with_outputs(
        status: BuildStatus,
        start_time: u64,
        times_built: u32,
        built_outputs: BTreeMap<DrvOutput, Realisation>,
    ) -> BuildResult {
        BuildResult {
            status,
            error_msg: Bytes::new(),
            times_built,
            is_non_deterministic: false,
            start_time,
            stop_time: Self::now_secs(),
            cpu_user: None,
            cpu_system: None,
            built_outputs,
        }
    }

    /// Build `BuildResult.built_outputs` entries for `drv`'s requested outputs so C++ Nix clients
    /// (which rely on `KeyedBuildResult.result.built_outputs`) receive realized output store paths.
    fn built_outputs_for_drv(
        drv: &UnverifiedDerivation,
        outputs_spec: Option<&OutputSpec>,
    ) -> BTreeMap<DrvOutput, Realisation> {
        let mut built_outputs = BTreeMap::new();
        for name in drv.outputs().names() {
            if let Some(OutputSpec::Named(wanted)) = outputs_spec
                && !wanted.contains(name)
            {
                continue;
            }
            if let Some(sp) = drv.outputs().get(name) {
                let id = DrvOutput {
                    drv_hash: NixHash::Sha256([0u8; 32]),
                    output_name: name.clone(),
                };
                built_outputs.insert(
                    id.clone(),
                    Realisation {
                        id,
                        out_path: sp.clone(),
                        signatures: HashSet::new(),
                        dependent_realisations: BTreeMap::new(),
                    },
                );
            }
        }
        built_outputs
    }

    fn err_build_result(status: BuildStatus, msg: String, start_time: u64) -> BuildResult {
        BuildResult {
            status,
            error_msg: Bytes::from(msg),
            times_built: 0,
            is_non_deterministic: status == BuildStatus::NotDeterministic,
            start_time,
            stop_time: Self::now_secs(),
            cpu_user: None,
            cpu_system: None,
            built_outputs: BTreeMap::new(),
        }
    }

    fn register_drv_outputs_if_drv(&self, name: &str, store_path: &StorePath, raw: &[u8]) {
        if name.ends_with(".drv")
            && let Some(ref local) = self.local_store
            && let Ok(drv) = UnverifiedDerivation::from_aterm_bytes(raw)
        {
            let outs: BTreeMap<String, StorePath> = drv
                .outputs()
                .iter()
                .map(|(n, p)| (n.as_str().to_string(), p.clone()))
                .collect();
            let _ = local.db.register_derivation_outputs(store_path, &outs);
        }
    }
}

struct DaemonStagingDir {
    path: PathBuf,
}

impl DaemonStagingDir {
    fn new(preferred_parent: &Path) -> Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = preferred_parent.join(format!(".rnix-daemon-stage-{pid}-{nanos}-{seq}"));
        if std::fs::create_dir_all(&candidate).is_ok() {
            return Ok(Self { path: candidate });
        }
        let fallback =
            std::env::temp_dir().join(format!(".rnix-daemon-stage-{pid}-{nanos}-{seq}"));
        std::fs::create_dir_all(&fallback)?;
        Ok(Self { path: fallback })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DaemonStagingDir {
    fn drop(&mut self) {
        remove_staging_recursive(&self.path);
    }
}

fn remove_staging_recursive(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                remove_staging_recursive(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

async fn read_prefix_up_to<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut [u8],
) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

async fn sha256_regular_file(path: &Path) -> Result<[u8; 32]> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

async fn stream_to_file_and_sha256<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    out_path: &Path,
) -> Result<[u8; 32]> {
    let mut f = tokio::fs::File::create(out_path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        f.write_all(&buf[..n]).await?;
    }
    f.flush().await?;
    Ok(hasher.finalize().into())
}

async fn read_regular_node_bytes(
    blob_engine: &Arc<dyn BlobEngine>,
    node: &Node,
    mode_label: &str,
) -> Result<Vec<u8>> {
    let Node::File { digest, size, .. } = node else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("AddToStore {mode_label} mode requires a regular file"),
        ));
    };
    let mut r = blob_engine
        .open_read(digest, Some(*size))
        .await
        .map_err(Error::other)?
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "ingested blob missing"))?;
    let mut buf = Vec::with_capacity(*size as usize);
    tokio::io::AsyncReadExt::read_to_end(&mut r, &mut buf).await?;
    Ok(buf)
}

/// Implements [NixDaemonIO] backed by RNIX / Snix store and build services.
impl NixDaemonIO for SnixDaemon {
    #[instrument(skip_all, fields(path), level = "debug", ret(Debug))]
    async fn query_path_info(&self, path: &StorePath) -> Result<Option<UnkeyedValidPathInfo>> {
        if let Some(ref local) = self.local_store {
            if let Some(rec) = local.db.query_path_info(path)?
                && local.real_path(&rec.store_path).symlink_metadata().is_ok()
            {
                return Ok(Some(UnkeyedValidPathInfo {
                    deriver: rec.deriver,
                    nar_hash: NarHash::from_digest(rec.nar_sha256),
                    references: rec.references,
                    registration_time: rec.registration_time,
                    nar_size: rec.nar_size,
                    ultimate: rec.ultimate,
                    signatures: rec.signatures,
                    ca: rec.ca,
                }));
            }
            return Ok(None);
        }

        let path_info_service = self.build_scheduler.path_info_service.clone();
        if let Some(meta) = path_info_service
            .get_metadata(*path.digest())
            .await
            .map_err(std::io::Error::other)?
            && meta.store_path.name() == path.name()
        {
            return Ok(Some(UnkeyedValidPathInfo {
                deriver: meta.deriver,
                nar_hash: NarHash::from_digest(meta.nar_sha256),
                references: meta.references,
                registration_time: 0,
                nar_size: meta.nar_size,
                ultimate: false,
                signatures: meta.signatures,
                ca: meta.ca,
            }));
        }
        Ok(None)
    }

    #[instrument(skip_all, fields(hash=nix_compat::nixbase32::encode(hash)), level = "debug", ret(Debug))]
    async fn query_path_from_hash_part(&self, hash: &[u8]) -> Result<Option<StorePath>> {
        let digest: [u8; 20] = hash
            .try_into()
            .map_err(|_| Error::other("invalid digest length"))?;
        if let Some(ref local) = self.local_store {
            return Ok(local
                .db
                .query_path_from_hash_part(&digest)?
                .filter(|rec| local.real_path(&rec.store_path).symlink_metadata().is_ok())
                .map(|rec| rec.store_path));
        }
        Ok(self
            .build_scheduler
            .path_info_service
            .get_metadata(digest)
            .await
            .map_err(std::io::Error::other)?
            .map(|meta| meta.store_path))
    }

    async fn query_all_valid_paths(&self) -> Result<Vec<StorePath>> {
        if let Some(ref local) = self.local_store {
            return local.db.query_all_valid_paths();
        }
        let mut paths = Vec::new();
        let mut stream = self.build_scheduler.path_info_service.list();
        while let Some(pi) = stream.try_next().await.map_err(Error::other)? {
            paths.push(pi.store_path);
        }
        paths.sort();
        Ok(paths)
    }

    async fn query_referrers(&self, path: &StorePath) -> Result<Vec<StorePath>> {
        if let Some(ref local) = self.local_store {
            return local.db.query_referrers(path);
        }
        let mut referrers = Vec::new();
        let mut stream = self.build_scheduler.path_info_service.list();
        while let Some(pi) = stream.try_next().await.map_err(Error::other)? {
            if pi.references.contains(path) {
                referrers.push(pi.store_path);
            }
        }
        referrers.sort();
        Ok(referrers)
    }

    async fn query_valid_derivers(&self, path: &StorePath) -> Result<Vec<StorePath>> {
        if let Some(ref local) = self.local_store {
            let derivers = local.db.query_valid_derivers(path)?;
            if !derivers.is_empty() {
                return Ok(derivers);
            }
        }
        let info = self.query_path_info(path).await?;
        Ok(info.into_iter().filter_map(|i| i.deriver).collect())
    }

    #[instrument(skip_all, fields(request), level = "debug", ret(Debug))]
    async fn add_to_store_nar<R>(
        &self,
        info: ValidPathInfo,
        reader: &mut R,
        _repair: bool,
        _dont_check_sigs: bool,
    ) -> Result<()>
    where
        R: tokio::io::AsyncRead + Send + Unpin,
    {
        if let Some(ref local) = self.local_store {
            let staging = DaemonStagingDir::new(local.store_dir())?;
            let out_path = staging.path().join("out");
            let (nar_sha256, nar_size) =
                extract_nar_to_disk_and_hash(reader, &out_path, &info.info.ca)
                    .await
                    .map_err(|e| match e {
                        NarIngestionError::Io(io_err) => io_err,
                        other => Error::other(other.to_string()),
                    })?;

            if nar_size != info.info.nar_size || nar_sha256 != *info.info.nar_hash {
                warn!(
                    nar_hash.expected = nixbase32::encode(&*info.info.nar_hash),
                    nar_hash.actual = nixbase32::encode(&nar_sha256),
                    "nar hash mismatch"
                );
                return Err(Error::other(
                    "ingested nar ended up different from what was specified in the request",
                ));
            }

            if let Some(cahash) = &info.info.ca {
                let actual_path = build_ca_path(
                    info.path.name(),
                    cahash.mode() == CAHashMode::Nar,
                    &cahash.hash(),
                    info.info.references.iter().map(|p| p.as_ref()),
                    false,
                );
                if actual_path != info.path.as_ref() {
                    return Err(Error::other("path mismatch"));
                }
            }

            let meta = PathMetadata {
                store_path: info.path.clone(),
                references: info.info.references,
                nar_size,
                nar_sha256,
                signatures: info.info.signatures,
                deriver: info.info.deriver,
                ca: info.info.ca,
            };
            let _ = local
                .put_from_disk(meta, out_path, DiskTransferMode::Move)
                .await
                .map_err(Error::other)?;
            if info.path.name().is_drv()
                && let Ok(raw) = tokio::fs::read(local.real_path(&info.path)).await
            {
                self.register_drv_outputs_if_drv(info.path.name().as_ref(), &info.path, &raw);
            }
            return Ok(());
        }

        let (root_node, nar_sha256, nar_size) = ingest_nar_and_hash(
            self.build_scheduler.blob_engine.clone(),
            &self.build_scheduler.directory_service,
            reader,
            &info.info.ca,
        )
        .await
        .map_err(|e| Error::other(e.to_string()))?;

        if nar_size != info.info.nar_size || nar_sha256 != *info.info.nar_hash {
            warn!(
                nar_hash.expected = nixbase32::encode(&*info.info.nar_hash),
                nar_hash.actual = nixbase32::encode(&nar_sha256),
                "nar hash mismatch"
            );
            return Err(Error::other(
                "ingested nar ended up different from what was specified in the request",
            ));
        }

        if let Some(cahash) = &info.info.ca {
            let actual_path = build_ca_path(
                info.path.name(),
                cahash.mode() == CAHashMode::Nar,
                &cahash.hash(),
                info.info.references.iter().map(|p| p.as_ref()),
                false,
            );

            if actual_path != info.path.as_ref() {
                return Err(Error::other("path mismatch"));
            }
        }

        let path_info = PathInfo {
            store_path: info.path,
            node: root_node,
            references: info.info.references,
            nar_size,
            nar_sha256,
            signatures: info.info.signatures,
            deriver: info.info.deriver,
            ca: info.info.ca,
        };
        self.build_scheduler
            .path_info_service
            .put(path_info)
            .await
            .map_err(|e| Error::other(e.to_string()))?;
        Ok(())
    }

    async fn add_to_store<R>(
        &self,
        name: &str,
        cam_str: &str,
        refs: Vec<StorePath>,
        _repair: bool,
        reader: &mut R,
    ) -> Result<ValidPathInfo>
    where
        R: tokio::io::AsyncRead + Send + Unpin,
    {
        const NAR_MAGIC: &[u8; 24] = b"\x0d\0\0\0\0\0\0\0nix-archive-1\0\0\0";

        let sp_name = StorePathName::from_str(name)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("invalid store path name '{name}': {e}")))?;

        let is_text = cam_str.starts_with("text:");
        let is_flat = cam_str.starts_with("fixed:") && !cam_str.starts_with("fixed:r:");

        if let Some(ref local) = self.local_store {
            let staging = DaemonStagingDir::new(local.store_dir())?;
            let out_path = staging.path().join("out");

            let (nar_sha256, nar_size, store_path, ca) = if is_text || is_flat {
                let mut prefix = [0u8; 24];
                let n = read_prefix_up_to(reader, &mut prefix).await?;
                let mut chained = std::io::Cursor::new(prefix[..n].to_vec()).chain(reader);

                let (nar_sha256, nar_size, flat_sha) = if n == 24 && &prefix == NAR_MAGIC {
                    let (nar_sha256, nar_size) =
                        extract_nar_to_disk_and_hash(&mut chained, &out_path, &None)
                            .await
                            .map_err(|e| match e {
                                NarIngestionError::Io(io_err) => io_err,
                                other => Error::other(other.to_string()),
                            })?;
                    let meta = tokio::fs::symlink_metadata(&out_path).await?;
                    if !meta.is_file() {
                        let mode_label = if is_text { "text" } else { "flat" };
                        return Err(Error::new(
                            ErrorKind::InvalidInput,
                            format!("AddToStore {mode_label} mode requires a regular file"),
                        ));
                    }
                    let flat_sha = sha256_regular_file(&out_path).await?;
                    (nar_sha256, nar_size, flat_sha)
                } else {
                    let flat_sha = stream_to_file_and_sha256(&mut chained, &out_path).await?;
                    let scan =
                        scan_and_hash_path(out_path.clone(), vec![], DiskExtraHash::None).await?;
                    (scan.nar_sha256, scan.nar_size, flat_sha)
                };

                let (store_path, ca) = if is_text {
                    let sp = build_text_path_from_content_digest(
                        sp_name,
                        flat_sha,
                        refs.iter().map(|r| r.as_ref()),
                    )
                    .to_owned();
                    (sp, CAHash::Text(flat_sha))
                } else {
                    let h = NixHash::Sha256(flat_sha);
                    let sp = build_ca_path(
                        sp_name,
                        false,
                        &h,
                        refs.iter().map(|r| r.as_ref()),
                        false,
                    )
                    .to_owned();
                    (sp, CAHash::Flat(h))
                };
                (nar_sha256, nar_size, store_path, ca)
            } else {
                let (nar_sha256, nar_size) = extract_nar_to_disk_and_hash(reader, &out_path, &None)
                    .await
                    .map_err(|e| match e {
                        NarIngestionError::Io(io_err) => io_err,
                        other => Error::other(other.to_string()),
                    })?;
                let h = NixHash::Sha256(nar_sha256);
                let sp = build_ca_path(
                    sp_name,
                    true,
                    &h,
                    refs.iter().map(|r| r.as_ref()),
                    false,
                )
                .to_owned();
                (nar_sha256, nar_size, sp, CAHash::Nar(h))
            };

            let mut references = refs;
            references.sort();
            references.dedup();

            let meta = PathMetadata {
                store_path: store_path.clone(),
                references: references.clone(),
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(ca.clone()),
            };
            let _ = local
                .put_from_disk(meta, out_path, DiskTransferMode::Move)
                .await
                .map_err(Error::other)?;

            if is_text
                && name.ends_with(".drv")
                && let Ok(raw) = tokio::fs::read(local.real_path(&store_path)).await
            {
                self.register_drv_outputs_if_drv(name, &store_path, &raw);
            }

            return Ok(ValidPathInfo {
                path: store_path,
                info: UnkeyedValidPathInfo {
                    deriver: None,
                    nar_hash: NarHash::from_digest(nar_sha256),
                    references,
                    registration_time: Self::now_secs(),
                    nar_size,
                    ultimate: true,
                    signatures: vec![],
                    ca: Some(ca),
                },
            });
        }

        let (root_node, nar_sha256, nar_size, raw_file_bytes) = if is_text || is_flat {
            let mut payload = Vec::new();
            tokio::io::AsyncReadExt::read_to_end(reader, &mut payload).await?;
            if payload.starts_with(NAR_MAGIC) {
                let mut cursor = std::io::Cursor::new(&payload);
                let (node, nar_sha256, nar_size) = ingest_nar_and_hash(
                    self.build_scheduler.blob_engine.clone(),
                    &self.build_scheduler.directory_service,
                    &mut cursor,
                    &None,
                )
                .await
                .map_err(|e| Error::other(e.to_string()))?;
                let raw = read_regular_node_bytes(
                    &self.build_scheduler.blob_engine,
                    &node,
                    if is_text { "text" } else { "flat" },
                )
                .await?;
                (node, nar_sha256, nar_size, Some(raw))
            } else {
                // C++ Nix sends raw un-NAR'd bytes when ingestion method is flat/text.
                let mut bw = self.build_scheduler.blob_engine.open_write().await;
                tokio::io::AsyncWriteExt::write_all(&mut bw, &payload).await?;
                let digest = bw.close().await.map_err(Error::other)?;
                let node = Node::File {
                    digest,
                    size: payload.len() as u64,
                    executable: false,
                };
                let (nar_size, nar_sha256) = self
                    .build_scheduler
                    .nar_calculation_service
                    .calculate_nar(&node)
                    .await
                    .map_err(Error::other)?;
                (node, nar_sha256, nar_size, Some(payload))
            }
        } else {
            let (node, nar_sha256, nar_size) = ingest_nar_and_hash(
                self.build_scheduler.blob_engine.clone(),
                &self.build_scheduler.directory_service,
                reader,
                &None,
            )
            .await
            .map_err(|e| Error::other(e.to_string()))?;
            (node, nar_sha256, nar_size, None)
        };

        let (store_path, ca) = if is_text {
            let raw = raw_file_bytes.as_deref().unwrap_or(&[]);
            let sha: [u8; 32] = Sha256::digest(raw).into();
            let sp = build_text_path_from_content_digest(
                sp_name,
                sha,
                refs.iter().map(|r| r.as_ref()),
            )
            .to_owned();
            (sp, CAHash::Text(sha))
        } else if is_flat {
            let raw = raw_file_bytes.as_deref().unwrap_or(&[]);
            let sha: [u8; 32] = Sha256::digest(raw).into();
            let h = NixHash::Sha256(sha);
            let sp = build_ca_path(sp_name, false, &h, refs.iter().map(|r| r.as_ref()), false).to_owned();
            (sp, CAHash::Flat(h))
        } else {
            let h = NixHash::Sha256(nar_sha256);
            let sp = build_ca_path(sp_name, true, &h, refs.iter().map(|r| r.as_ref()), false).to_owned();
            (sp, CAHash::Nar(h))
        };

        let mut references = refs;
        references.sort();
        references.dedup();

        let path_info = PathInfo {
            store_path: store_path.clone(),
            node: root_node,
            references: references.clone(),
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca.clone()),
        };

        self.build_scheduler
            .path_info_service
            .put(path_info)
            .await
            .map_err(Error::other)?;

        if is_text && let Some(ref raw) = raw_file_bytes {
            self.register_drv_outputs_if_drv(name, &store_path, raw);
        }

        Ok(ValidPathInfo {
            path: store_path,
            info: UnkeyedValidPathInfo {
                deriver: None,
                nar_hash: NarHash::from_digest(nar_sha256),
                references,
                registration_time: Self::now_secs(),
                nar_size,
                ultimate: true,
                signatures: vec![],
                ca: Some(ca),
            },
        })
    }

    async fn add_text_to_store(
        &self,
        suffix: &str,
        text: &[u8],
        refs: Vec<StorePath>,
        _repair: bool,
    ) -> Result<StorePath> {
        let sp_name = StorePathName::from_str(suffix)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("invalid suffix '{suffix}': {e}")))?;

        let sha: [u8; 32] = Sha256::digest(text).into();
        let store_path = build_text_path(sp_name, text, refs.iter().map(|r| r.as_ref())).to_owned();

        let mut references = refs;
        references.sort();
        references.dedup();

        if let Some(ref local) = self.local_store {
            let staging = DaemonStagingDir::new(local.store_dir())?;
            let out_path = staging.path().join("out");
            tokio::fs::write(&out_path, text).await?;
            let scan = scan_and_hash_path(out_path.clone(), vec![], DiskExtraHash::None).await?;
            let meta = PathMetadata {
                store_path: store_path.clone(),
                references,
                nar_size: scan.nar_size,
                nar_sha256: scan.nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(CAHash::Text(sha)),
            };
            let _ = local
                .put_from_disk(meta, out_path, DiskTransferMode::Move)
                .await
                .map_err(Error::other)?;
            self.register_drv_outputs_if_drv(suffix, &store_path, text);
            return Ok(store_path);
        }

        let mut bw = self.build_scheduler.blob_engine.open_write().await;
        tokio::io::AsyncWriteExt::write_all(&mut bw, text).await?;
        let digest = bw.close().await.map_err(Error::other)?;

        let node = Node::File {
            digest,
            size: text.len() as u64,
            executable: false,
        };
        let (nar_size, nar_sha256) = self
            .build_scheduler
            .nar_calculation_service
            .calculate_nar(&node)
            .await
            .map_err(Error::other)?;

        self.build_scheduler
            .path_info_service
            .put(PathInfo {
                store_path: store_path.clone(),
                node,
                references,
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(CAHash::Text(sha)),
            })
            .await
            .map_err(Error::other)?;

        self.register_drv_outputs_if_drv(suffix, &store_path, text);

        Ok(store_path)
    }

    async fn add_signatures(&self, path: &StorePath, sigs: Vec<String>) -> Result<()> {
        let parsed: Vec<Signature<String>> = sigs
            .iter()
            .map(|s| {
                Signature::<String>::parse(s).map_err(|e| {
                    Error::new(
                        ErrorKind::InvalidInput,
                        format!("invalid signature '{s}': {e}"),
                    )
                })
            })
            .collect::<Result<_>>()?;

        if let Some(ref local) = self.local_store {
            return local.db.add_signatures(path, &parsed);
        }
        if let Some(mut pi) = self
            .build_scheduler
            .path_info_service
            .get(*path.digest())
            .await
            .map_err(Error::other)?
        {
            for sig in parsed {
                if !pi.signatures.contains(&sig) {
                    pi.signatures.push(sig);
                }
            }
            self.build_scheduler
                .path_info_service
                .put(pi)
                .await
                .map_err(Error::other)?;
        }
        Ok(())
    }

    async fn nar_from_path(
        &self,
        path: &StorePath,
    ) -> std::io::Result<Box<dyn tokio::io::AsyncBufRead + Unpin + Send>> {
        if let Some(ref local) = self.local_store {
            if local.db.query_path_info(path)?.is_none() {
                return Err(Error::new(ErrorKind::NotFound, "unknown store path"));
            }
            let disk_path = local.real_path(path);
            if disk_path.symlink_metadata().is_err() {
                return Err(Error::new(ErrorKind::NotFound, "store path missing on disk"));
            }
            return stream_disk_path_as_nar(disk_path);
        }

        let path_info = self
            .build_scheduler
            .path_info_service
            .get(*path.digest())
            .await
            .map_err(std::io::Error::other)?
            .ok_or_else(|| std::io::Error::other("unknown store path"))?;

        let blob_engine = self.build_scheduler.blob_engine.clone();
        let directory_service = self.build_scheduler.directory_service.clone();

        Ok(Box::new(
            snix_store::nar::Reader::new(&path_info.node, blob_engine, directory_service)
                .await
                .map_err(std::io::Error::other)?,
        ))
    }

    async fn build_paths(&self, derived_paths: Vec<DerivedPath>, mode: BuildMode) -> Result<()> {
        let results = self.build_paths_with_results(derived_paths, mode).await?;
        for kr in results {
            match kr.result.status {
                BuildStatus::Built
                | BuildStatus::Substituted
                | BuildStatus::AlreadyValid
                | BuildStatus::ResolvesToAlreadyValid => {}
                other => {
                    let msg = String::from_utf8_lossy(&kr.result.error_msg);
                    return Err(Error::other(format!(
                        "build of '{}' failed ({other:?}): {msg}",
                        kr.path
                    )));
                }
            }
        }
        Ok(())
    }

    async fn build_paths_with_results(
        &self,
        derived_paths: Vec<DerivedPath>,
        mode: BuildMode,
    ) -> Result<Vec<KeyedBuildResult>> {
        let check_mode = mode == BuildMode::Check;
        let mut results = Vec::with_capacity(derived_paths.len());

        for dp in derived_paths {
            let start = Self::now_secs();
            let build_res = match &dp {
                DerivedPath::Opaque(sp) => {
                    if self.is_valid_path(sp).await? {
                        Self::ok_build_result(BuildStatus::AlreadyValid, start, 0)
                    } else {
                        match self
                            .build_scheduler
                            .realize_store_path_metadata(&sp.as_ref())
                            .await
                        {
                            Ok(Some(_)) => Self::ok_build_result(BuildStatus::Substituted, start, 0),
                            Ok(None) => Self::err_build_result(
                                BuildStatus::PermanentFailure,
                                format!("path '{sp}' is not valid and has no substituter or deriver"),
                                start,
                            ),
                            Err(e) => {
                                self.failed_paths.write().insert(sp.clone());
                                Self::err_build_result(
                                    BuildStatus::PermanentFailure,
                                    e.to_string(),
                                    start,
                                )
                            }
                        }
                    }
                }
                DerivedPath::Built { drv_path, outputs } => {
                    let mut loaded_drv = self.build_scheduler.load_derivation(drv_path).await.ok();
                    let target_sps: Option<Vec<StorePath>> = loaded_drv.as_ref().map(|drv| match outputs {
                        OutputSpec::All => drv.outputs().store_paths().cloned().collect(),
                        OutputSpec::Named(names) => names
                            .iter()
                            .filter_map(|n| drv.outputs().get(n).cloned())
                            .collect(),
                    });

                    // Check if all requested outputs are already valid when not in check mode
                    let already_valid = if !check_mode
                        && let Some(ref sps) = target_sps
                        && !sps.is_empty()
                    {
                        let mut all_ok = true;
                        for sp in sps {
                            if !self.is_valid_path(sp).await? {
                                all_ok = false;
                                break;
                            }
                        }
                        all_ok
                    } else {
                        false
                    };

                    if already_valid {
                        let built_outputs = loaded_drv
                            .as_ref()
                            .map(|drv| Self::built_outputs_for_drv(drv, Some(outputs)))
                            .unwrap_or_default();
                        Self::ok_build_result_with_outputs(
                            BuildStatus::AlreadyValid,
                            start,
                            0,
                            built_outputs,
                        )
                    } else {
                        let req_outputs: Option<BTreeSet<OutputName>> = match outputs {
                            OutputSpec::All => None,
                            OutputSpec::Named(names) => Some(names.clone()),
                        };
                        match self
                            .build_scheduler
                            .realize_derivation_outputs_metadata_for(
                                drv_path,
                                req_outputs.as_ref(),
                                check_mode,
                            )
                            .await
                        {
                            Ok(built_map) => {
                                let verify_list: Vec<StorePath> = target_sps
                                    .unwrap_or_else(|| built_map.keys().cloned().collect());
                                let mut missing: Option<StorePath> = None;
                                if verify_list.is_empty() {
                                    missing = Some(drv_path.clone());
                                } else {
                                    for sp in &verify_list {
                                        if !self.is_valid_path(sp).await? {
                                            missing = Some(sp.clone());
                                            break;
                                        }
                                    }
                                }
                                if let Some(missing_sp) = missing {
                                    self.failed_paths.write().insert(drv_path.clone());
                                    Self::err_build_result(
                                        BuildStatus::PermanentFailure,
                                        format!(
                                            "derivation '{drv_path}' finished without producing valid output '{missing_sp}'"
                                        ),
                                        start,
                                    )
                                } else {
                                    if loaded_drv.is_none() {
                                        loaded_drv = self.build_scheduler.load_derivation(drv_path).await.ok();
                                    }
                                    let built_outputs = loaded_drv
                                        .as_ref()
                                        .map(|drv| Self::built_outputs_for_drv(drv, Some(outputs)))
                                        .unwrap_or_default();
                                    Self::ok_build_result_with_outputs(
                                        BuildStatus::Built,
                                        start,
                                        1,
                                        built_outputs,
                                    )
                                }
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                let status = if msg.contains("may not be deterministic") {
                                    BuildStatus::NotDeterministic
                                } else {
                                    self.failed_paths.write().insert(drv_path.clone());
                                    BuildStatus::PermanentFailure
                                };
                                Self::err_build_result(status, msg, start)
                            }
                        }
                    }
                }
            };

            results.push(KeyedBuildResult {
                path: dp,
                result: build_res,
            });
        }

        Ok(results)
    }

    async fn build_derivation(
        &self,
        drv_path: StorePath,
        derivation: UnverifiedDerivation,
        mode: BuildMode,
    ) -> std::io::Result<BuildResult> {
        let start = Self::now_secs();
        let check_mode = mode == BuildMode::Check;
        let built_outputs = Self::built_outputs_for_drv(&derivation, None);

        if !check_mode {
            let mut all_valid = derivation.outputs().len() > 0;
            for sp in derivation.outputs().store_paths() {
                if !self.is_valid_path(sp).await? {
                    all_valid = false;
                    break;
                }
            }
            if all_valid {
                return Ok(Self::ok_build_result_with_outputs(
                    BuildStatus::AlreadyValid,
                    start,
                    0,
                    built_outputs,
                ));
            }
        }

        let expected_outputs: Vec<StorePath> =
            derivation.outputs().store_paths().cloned().collect();
        match self
            .build_scheduler
            .execute_unverified_derivation_metadata(&drv_path, derivation, check_mode)
            .await
        {
            Ok(_) => {
                for sp in &expected_outputs {
                    if !self.is_valid_path(sp).await? {
                        self.failed_paths.write().insert(drv_path.clone());
                        return Ok(Self::err_build_result(
                            BuildStatus::PermanentFailure,
                            format!(
                                "derivation '{drv_path}' finished without producing valid output '{sp}'"
                            ),
                            start,
                        ));
                    }
                }
                Ok(Self::ok_build_result_with_outputs(
                    BuildStatus::Built,
                    start,
                    1,
                    built_outputs,
                ))
            }
            Err(e) => {
                let msg = e.to_string();
                let status = if msg.contains("may not be deterministic") {
                    BuildStatus::NotDeterministic
                } else {
                    self.failed_paths.write().insert(drv_path);
                    BuildStatus::PermanentFailure
                };
                Ok(Self::err_build_result(status, msg, start))
            }
        }
    }

    async fn query_missing(&self, derived_paths: Vec<DerivedPath>) -> Result<QueryMissingResult> {
        let mut drv_targets = Vec::new();
        let mut unknown = Vec::new();

        for dp in derived_paths {
            match dp {
                DerivedPath::Opaque(sp) => {
                    if !self.is_valid_path(&sp).await? {
                        unknown.push(sp);
                    }
                }
                DerivedPath::Built { drv_path, outputs } => {
                    let req = match outputs {
                        OutputSpec::All => None,
                        OutputSpec::Named(names) => Some(names),
                    };
                    drv_targets.push((drv_path, req));
                }
            }
        }

        let summary = self
            .build_scheduler
            .query_missing_for_derivations_with_outputs(&drv_targets)
            .await?;

        unknown.extend(summary.unknown);

        Ok(QueryMissingResult {
            will_build: summary.will_build,
            will_substitute: summary.will_substitute,
            unknown,
            download_size: summary.download_size,
            nar_size: summary.nar_size,
        })
    }

    async fn query_derivation_output_map(
        &self,
        drv_path: &StorePath,
    ) -> Result<BTreeMap<OutputName, Option<StorePath>>> {
        if let Ok(drv) = self.build_scheduler.load_derivation(drv_path).await {
            return Ok(drv
                .outputs()
                .iter()
                .map(|(n, p)| (n.clone(), Some(p.clone())))
                .collect());
        }
        if let Some(ref local) = self.local_store {
            let db_map = local.db.query_derivation_output_map(drv_path)?;
            if !db_map.is_empty() {
                let mut out = BTreeMap::new();
                for (k, v) in db_map {
                    if let Ok(name) = k.parse::<OutputName>() {
                        out.insert(name, Some(v));
                    }
                }
                return Ok(out);
            }
        }
        Err(Error::new(
            ErrorKind::NotFound,
            format!("derivation '{drv_path}' not found"),
        ))
    }

    async fn add_temp_root(&self, path: &StorePath) -> std::io::Result<()> {
        if let Some(ref local) = self.local_store {
            local.add_temp_root(path);
        } else {
            self.fallback_temp_roots.write().insert(path.clone());
        }
        Ok(())
    }

    async fn add_indirect_root(&self, path: &str) -> std::io::Result<()> {
        if let Some(ref local) = self.local_store {
            local.add_indirect_root(Path::new(path))?;
        } else {
            debug!(path, "add_indirect_root ignored (no LocalNixStore attached)");
        }
        Ok(())
    }

    async fn add_perm_root(&self, path: &StorePath, gc_root: &str) -> Result<String> {
        if let Some(ref local) = self.local_store {
            let p = local.add_perm_root(path, Path::new(gc_root))?;
            Ok(p.to_string_lossy().into_owned())
        } else {
            Ok(gc_root.to_string())
        }
    }

    async fn find_roots(&self) -> Result<BTreeMap<String, StorePath>> {
        if let Some(ref local) = self.local_store {
            let roots = local.find_roots()?;
            return Ok(roots
                .into_iter()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v))
                .collect());
        }
        Ok(self
            .fallback_temp_roots
            .read()
            .iter()
            .enumerate()
            .map(|(i, sp)| (format!("{{temp:{i}}}"), sp.clone()))
            .collect())
    }

    async fn sync_with_gc(&self) -> Result<()> {
        Ok(())
    }

    async fn collect_garbage(&self, req: CollectGarbageRequest) -> Result<CollectGarbageResponse> {
        let Some(ref local) = self.local_store else {
            return Ok(CollectGarbageResponse {
                paths_deleted: vec![],
                bytes_freed: 0,
                reserved: IgnoredZero,
            });
        };
        let action = match req.action {
            0 => GcAction::ReturnLive,
            1 => GcAction::ReturnDead,
            2 => GcAction::DeleteDead,
            3 => GcAction::DeleteSpecific,
            other => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("unknown GC action {other}"),
                ));
            }
        };
        let gc = local.collect_garbage(action, &req.paths_to_delete, req.max_freed)?;
        Ok(CollectGarbageResponse {
            paths_deleted: gc.paths,
            bytes_freed: gc.bytes_freed,
            reserved: IgnoredZero,
        })
    }

    async fn optimise_store(&self) -> Result<()> {
        if let Some(ref local) = self.local_store {
            let _ = local.optimise_store()?;
        }
        Ok(())
    }

    async fn verify_store(&self, check_contents: bool, _repair: bool) -> Result<bool> {
        if let Some(ref local) = self.local_store {
            let res = local.verify_store(check_contents).await?;
            return Ok(!res.missing_paths.is_empty() || !res.corrupted_paths.is_empty());
        }
        Ok(false)
    }

    async fn register_drv_output(&self, realisation_json: &str) -> Result<()> {
        let Some(ref local) = self.local_store else {
            return Ok(());
        };
        let val: serde_json::Value = serde_json::from_str(realisation_json)
            .map_err(|e| Error::new(ErrorKind::InvalidData, format!("invalid realisation JSON: {e}")))?;
        let id = val
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "missing id in realisation"))?;
        let (drv_hash_str, output_name) = id
            .split_once('!')
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid realisation id"))?;
        let out_path_s = val
            .get("outPath")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "missing outPath"))?;
        let out_path = StorePath::from_bytes(out_path_s.as_bytes())
            .or_else(|_| StorePath::from_absolute_path(out_path_s.as_bytes()))
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        let signatures: Vec<String> = val
            .get("signatures")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        local.db.register_realisation(&DbRealisation {
            drv_hash_str: drv_hash_str.to_string(),
            output_name: output_name.to_string(),
            out_path,
            signatures,
        })
    }

    async fn query_realisation(&self, drv_output: &str) -> Result<Vec<String>> {
        let Some(ref local) = self.local_store else {
            return Ok(vec![]);
        };
        let Some((drv_hash, out_name)) = drv_output.split_once('!') else {
            return Ok(vec![]);
        };
        let Some(real) = local.db.query_realisation(drv_hash, out_name)? else {
            return Ok(vec![]);
        };
        let json = serde_json::json!({
            "id": format!("{}!{}", real.drv_hash_str, real.output_name),
            "outPath": real.out_path.to_string(),
            "signatures": real.signatures,
            "dependentRealisations": {},
        });
        Ok(vec![json.to_string()])
    }

    async fn add_build_log(&self, drv_path: &StorePath, log_bytes: Vec<u8>) -> Result<()> {
        let mut logs = self.build_logs.write();
        if logs.len() >= 64 {
            logs.clear();
        }
        logs.insert(drv_path.clone(), log_bytes);
        Ok(())
    }

    async fn query_failed_paths(&self) -> Result<Vec<StorePath>> {
        Ok(self.failed_paths.read().iter().cloned().collect())
    }

    async fn clear_failed_paths(&self, paths: Vec<StorePath>) -> Result<()> {
        let mut failed = self.failed_paths.write();
        if paths.is_empty() {
            failed.clear();
        } else {
            for p in paths {
                failed.remove(&p);
            }
        }
        Ok(())
    }
}
