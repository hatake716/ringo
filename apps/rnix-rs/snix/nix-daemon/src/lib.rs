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
    nixhash::{CAHash, HashAlgo, NixHash, NixHashDigester},
    realisation::{DrvOutput, Realisation},
    store_path::{
        StorePath, StorePathName, build_ca_path, build_git_ca_path, build_text_path,
        build_text_path_from_content_digest, current_store_dir, verify_ca_path_in,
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
        DiskExtraHash, FsHashMode, NarCalculationService, NarIngestionError, compute_fs_hash,
        extract_nar_to_disk_and_hash, git_hash_path, ingest_nar, ingest_nar_and_hash,
        scan_and_hash_path, stream_disk_path_as_nar,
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

fn classify_build_error_status(msg: &str) -> BuildStatus {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("may not be deterministic") {
        BuildStatus::NotDeterministic
    } else if lower.contains("timed out") {
        BuildStatus::TimedOut
    } else if lower.contains("hash mismatch")
        || lower.contains("violates disallowed")
        || lower.contains("violates allowed")
        || lower.contains("is not allowed to")
        || lower.contains("is too large")
    {
        BuildStatus::OutputRejected
    } else if lower.contains("has no substituter")
        || lower.contains("no substituters")
        || lower.contains("max-jobs = 0")
        || lower.contains("local builds are disabled")
    {
        BuildStatus::NoSubstituters
    } else {
        BuildStatus::PermanentFailure
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CamMode {
    Text,
    Flat,
    Recursive,
    Git,
}

fn parse_cam_str(cam_str: &str) -> Result<(CamMode, HashAlgo)> {
    if cam_str == "text:sha256" {
        return Ok((CamMode::Text, HashAlgo::Sha256));
    }
    if let Some(rest) = cam_str.strip_prefix("fixed:r:") {
        let algo = rest.parse::<HashAlgo>().map_err(|e| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("invalid cam_str '{cam_str}': {e}"),
            )
        })?;
        return Ok((CamMode::Recursive, algo));
    }
    if let Some(rest) = cam_str.strip_prefix("fixed:git:") {
        let algo = rest.parse::<HashAlgo>().map_err(|e| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("invalid cam_str '{cam_str}': {e}"),
            )
        })?;
        return Ok((CamMode::Git, algo));
    }
    if let Some(rest) = cam_str.strip_prefix("fixed:") {
        let algo = rest.parse::<HashAlgo>().map_err(|e| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("invalid cam_str '{cam_str}': {e}"),
            )
        })?;
        return Ok((CamMode::Flat, algo));
    }
    Err(Error::new(
        ErrorKind::InvalidInput,
        format!("unsupported content-address method '{cam_str}'"),
    ))
}

async fn hash_regular_file(path: &Path, algo: HashAlgo) -> Result<NixHash> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut digester = NixHashDigester::new(algo);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        digester.update(&buf[..n]);
    }
    Ok(digester.finalize())
}

async fn stream_to_file_and_hash<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    out_path: &Path,
    algo: HashAlgo,
) -> Result<NixHash> {
    let mut f = tokio::fs::File::create(out_path).await?;
    let mut digester = NixHashDigester::new(algo);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        digester.update(&buf[..n]);
        f.write_all(&buf[..n]).await?;
    }
    f.flush().await?;
    Ok(digester.finalize())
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

            let mut references = info.info.references;
            references.sort();
            references.dedup();

            if let Some(cahash) = &info.info.ca {
                let store_dir = current_store_dir();
                if !verify_ca_path_in(&store_dir, info.path.as_ref(), cahash, &references) {
                    return Err(Error::other("path mismatch"));
                }
            }

            let meta = PathMetadata {
                store_path: info.path.clone(),
                references,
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

        let mut references = info.info.references;
        references.sort();
        references.dedup();

        if let Some(cahash) = &info.info.ca {
            let store_dir = current_store_dir();
            if !verify_ca_path_in(&store_dir, info.path.as_ref(), cahash, &references) {
                return Err(Error::other("path mismatch"));
            }
        }

        let path_info = PathInfo {
            store_path: info.path,
            node: root_node,
            references,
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

        let (cam_mode, algo) = parse_cam_str(cam_str)?;
        let mut references = refs;
        references.sort();
        references.dedup();
        let is_text = cam_mode == CamMode::Text;

        if let Some(ref local) = self.local_store {
            let staging = DaemonStagingDir::new(local.store_dir())?;
            let out_path = staging.path().join("out");

            let (nar_sha256, nar_size, store_path, ca) = match cam_mode {
                CamMode::Text | CamMode::Flat => {
                    let mut prefix = [0u8; 24];
                    let n = read_prefix_up_to(reader, &mut prefix).await?;
                    let mut chained = std::io::Cursor::new(prefix[..n].to_vec()).chain(reader);

                    let (nar_sha256, nar_size, flat_hash) = if n == 24 && &prefix == NAR_MAGIC {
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
                        let flat_hash = hash_regular_file(&out_path, algo).await?;
                        (nar_sha256, nar_size, flat_hash)
                    } else {
                        let flat_hash =
                            stream_to_file_and_hash(&mut chained, &out_path, algo).await?;
                        let scan =
                            scan_and_hash_path(out_path.clone(), vec![], DiskExtraHash::None)
                                .await?;
                        (scan.nar_sha256, scan.nar_size, flat_hash)
                    };

                    let (store_path, ca) = if is_text {
                        let NixHash::Sha256(flat_sha) = flat_hash else {
                            return Err(Error::new(
                                ErrorKind::InvalidInput,
                                "text hashing only supports sha256",
                            ));
                        };
                        let sp = build_text_path_from_content_digest(
                            sp_name,
                            flat_sha,
                            references.iter().map(|r| r.as_ref()),
                        )
                        .to_owned();
                        (sp, CAHash::Text(flat_sha))
                    } else {
                        let sp = build_ca_path(
                            sp_name,
                            false,
                            &flat_hash,
                            references.iter().map(|r| r.as_ref()),
                            false,
                        )
                        .to_owned();
                        (sp, CAHash::Flat(flat_hash))
                    };
                    (nar_sha256, nar_size, store_path, ca)
                }
                CamMode::Recursive => {
                    let (nar_sha256, nar_size) =
                        extract_nar_to_disk_and_hash(reader, &out_path, &None)
                            .await
                            .map_err(|e| match e {
                                NarIngestionError::Io(io_err) => io_err,
                                other => Error::other(other.to_string()),
                            })?;
                    let h = if algo == HashAlgo::Sha256 {
                        NixHash::Sha256(nar_sha256)
                    } else {
                        let p_clone = out_path.clone();
                        tokio::task::spawn_blocking(move || {
                            compute_fs_hash(&p_clone, FsHashMode::Recursive, algo)
                        })
                        .await
                        .map_err(Error::other)??
                    };
                    let sp = build_ca_path(
                        sp_name,
                        true,
                        &h,
                        references.iter().map(|r| r.as_ref()),
                        false,
                    )
                    .to_owned();
                    (nar_sha256, nar_size, sp, CAHash::Nar(h))
                }
                CamMode::Git => {
                    let (nar_sha256, nar_size) =
                        extract_nar_to_disk_and_hash(reader, &out_path, &None)
                            .await
                            .map_err(|e| match e {
                                NarIngestionError::Io(io_err) => io_err,
                                other => Error::other(other.to_string()),
                            })?;
                    let p_clone = out_path.clone();
                    let h = tokio::task::spawn_blocking(move || git_hash_path(&p_clone, algo))
                        .await
                        .map_err(Error::other)??;
                    let sp = build_git_ca_path(sp_name, &h).to_owned();
                    (nar_sha256, nar_size, sp, CAHash::Git(h))
                }
            };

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

        let (root_node, nar_sha256, nar_size, raw_file_bytes, git_hash) = match cam_mode {
            CamMode::Text | CamMode::Flat => {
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
                    (node, nar_sha256, nar_size, Some(raw), None)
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
                    (node, nar_sha256, nar_size, Some(payload), None)
                }
            }
            CamMode::Recursive => {
                let (node, nar_sha256, nar_size) = ingest_nar_and_hash(
                    self.build_scheduler.blob_engine.clone(),
                    &self.build_scheduler.directory_service,
                    reader,
                    &None,
                )
                .await
                .map_err(|e| Error::other(e.to_string()))?;
                (node, nar_sha256, nar_size, None, None)
            }
            CamMode::Git => {
                let staging = DaemonStagingDir::new(&std::env::temp_dir())?;
                let out_path = staging.path().join("out");
                let (nar_sha256, nar_size) =
                    extract_nar_to_disk_and_hash(reader, &out_path, &None)
                        .await
                        .map_err(|e| match e {
                            NarIngestionError::Io(io_err) => io_err,
                            other => Error::other(other.to_string()),
                        })?;
                let p_clone = out_path.clone();
                let gh = tokio::task::spawn_blocking(move || git_hash_path(&p_clone, algo))
                    .await
                    .map_err(Error::other)??;
                let mut nar_reader = tokio::io::BufReader::new(stream_disk_path_as_nar(out_path)?);
                let node = ingest_nar(
                    self.build_scheduler.blob_engine.clone(),
                    &self.build_scheduler.directory_service,
                    &mut nar_reader,
                )
                .await
                .map_err(|e| Error::other(e.to_string()))?;
                (node, nar_sha256, nar_size, None, Some(gh))
            }
        };

        let (store_path, ca) = match cam_mode {
            CamMode::Text => {
                let raw = raw_file_bytes.as_deref().unwrap_or(&[]);
                let sha: [u8; 32] = Sha256::digest(raw).into();
                let sp = build_text_path_from_content_digest(
                    sp_name,
                    sha,
                    references.iter().map(|r| r.as_ref()),
                )
                .to_owned();
                (sp, CAHash::Text(sha))
            }
            CamMode::Flat => {
                let raw = raw_file_bytes.as_deref().unwrap_or(&[]);
                let h = algo.digest_bytes(raw);
                let sp = build_ca_path(
                    sp_name,
                    false,
                    &h,
                    references.iter().map(|r| r.as_ref()),
                    false,
                )
                .to_owned();
                (sp, CAHash::Flat(h))
            }
            CamMode::Recursive => {
                let h = if algo == HashAlgo::Sha256 {
                    NixHash::Sha256(nar_sha256)
                } else {
                    let mut digester = NixHashDigester::new(algo);
                    let mut nar_reader = snix_store::nar::Reader::new(
                        &root_node,
                        self.build_scheduler.blob_engine.clone(),
                        self.build_scheduler.directory_service.clone(),
                    )
                    .await
                    .map_err(|e| Error::other(e.to_string()))?;
                    let mut buf = vec![0u8; 64 * 1024];
                    loop {
                        let n = AsyncReadExt::read(&mut nar_reader, &mut buf).await?;
                        if n == 0 {
                            break;
                        }
                        digester.update(&buf[..n]);
                    }
                    digester.finalize()
                };
                let sp = build_ca_path(
                    sp_name,
                    true,
                    &h,
                    references.iter().map(|r| r.as_ref()),
                    false,
                )
                .to_owned();
                (sp, CAHash::Nar(h))
            }
            CamMode::Git => {
                let h = git_hash.ok_or_else(|| Error::other("missing git hash"))?;
                let sp = build_git_ca_path(sp_name, &h).to_owned();
                (sp, CAHash::Git(h))
            }
        };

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

        let mut references = refs;
        references.sort();
        references.dedup();

        let sha: [u8; 32] = Sha256::digest(text).into();
        let store_path =
            build_text_path(sp_name, text, references.iter().map(|r| r.as_ref())).to_owned();

        if let Some(ref local) = self.local_store {
            struct NarSliceHasher {
                digester: nix_compat::nixhash::Sha256Digester,
                len: u64,
            }
            impl std::io::Write for NarSliceHasher {
                fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                    self.len += buf.len() as u64;
                    self.digester.update(buf);
                    Ok(buf.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let mut nar_hasher = NarSliceHasher {
                digester: nix_compat::nixhash::Sha256Digester::new(),
                len: 0,
            };
            {
                let nar_node = nix_compat::nar::writer::open(&mut nar_hasher)?;
                let mut cursor = std::io::BufReader::new(text);
                nar_node.file(false, text.len() as u64, &mut cursor)?;
            }
            let nar_sha256: [u8; 32] = nar_hasher.digester.finalize().into();
            let nar_size = nar_hasher.len;

            let staging = DaemonStagingDir::new(local.store_dir())?;
            let out_path = staging.path().join("out");
            tokio::fs::write(&out_path, text).await?;
            let meta = PathMetadata {
                store_path: store_path.clone(),
                references,
                nar_size,
                nar_sha256,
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
                    let formatted = if msg.starts_with("builder for ")
                        || msg.starts_with("hash mismatch")
                        || msg.starts_with("derivation '")
                        || msg.starts_with("build of '")
                    {
                        msg.into_owned()
                    } else {
                        format!("build of '{}' failed ({other:?}): {msg}", kr.path)
                    };
                    return Err(Error::other(formatted));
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

        // Precompute CPM priorities across all Built targets in the batch, then execute
        // concurrently while preserving the exact input order in the returned Vec.
        let built_drv_paths: Vec<StorePath> = derived_paths
            .iter()
            .filter_map(|dp| match dp {
                DerivedPath::Built { drv_path, .. } => Some(drv_path.clone()),
                DerivedPath::Opaque(_) => None,
            })
            .collect();
        if built_drv_paths.len() > 1 {
            self.build_scheduler
                .precompute_cpm_priorities(&built_drv_paths)
                .await;
        }

        let futs = derived_paths.into_iter().map(|dp| async move {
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
                                let status = classify_build_error_status(&msg);
                                if status == BuildStatus::PermanentFailure {
                                    self.failed_paths.write().insert(drv_path.clone());
                                }
                                Self::err_build_result(status, msg, start)
                            }
                        }
                    }
                }
            };

            Ok::<KeyedBuildResult, Error>(KeyedBuildResult {
                path: dp,
                result: build_res,
            })
        });

        let mut results = Vec::with_capacity(futs.len());
        for res in futures::future::join_all(futs).await {
            results.push(res?);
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
                let status = classify_build_error_status(&msg);
                if status == BuildStatus::PermanentFailure {
                    self.failed_paths.write().insert(drv_path);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use nix_compat::nix_daemon::NixDaemonIO;
    use nix_compat::nixhash::HashAlgo;
    use nix_compat::store_path::current_store_dir;
    use snix_build::buildservice::{LocalBwrapBuildService, LocalBwrapConfig};
    use snix_castore::utils::{gen_test_blob_engine, gen_test_directory_service};
    use snix_store::nar::Renderer;

    async fn make_local_and_castore_daemons(
        tmp: &Path,
    ) -> (SnixDaemon, SnixDaemon, Arc<LocalNixStore>) {
        let blob1 = gen_test_blob_engine();
        let dir1 = Arc::new(gen_test_directory_service());
        let nar1: Arc<dyn NarCalculationService> = Arc::new(Renderer::new(blob1.clone(), dir1.clone()));
        let local_store = Arc::new(
            LocalNixStore::open_rooted(tmp, blob1.clone(), dir1.clone(), nar1).unwrap(),
        );
        let build1 = Arc::new(
            LocalBwrapBuildService::new(
                tmp.join("bwrap-local"),
                blob1,
                dir1,
                LocalBwrapConfig::default(),
            )
            .await
            .unwrap(),
        );
        let local_daemon = SnixDaemon::with_local_store(
            Arc::clone(&local_store),
            build1,
            vec![],
            SchedulerConfig::default(),
        );

        let blob2 = gen_test_blob_engine();
        let dir2 = Arc::new(gen_test_directory_service());
        let nar2: Arc<dyn NarCalculationService> = Arc::new(Renderer::new(blob2.clone(), dir2.clone()));
        let redb: Arc<dyn PathInfoService> =
            snix_store::pathinfoservice::from_addr("redb+memory:", None)
                .await
                .unwrap();
        let build2 = Arc::new(
            LocalBwrapBuildService::new(
                tmp.join("bwrap-castore"),
                blob2.clone(),
                dir2.clone(),
                LocalBwrapConfig::default(),
            )
            .await
            .unwrap(),
        );
        let castore_daemon = SnixDaemon::new(blob2, dir2, redb, nar2, build2, vec![]);
        (local_daemon, castore_daemon, local_store)
    }

    fn make_nar_bytes_for_file(executable: bool, data: &[u8]) -> Vec<u8> {
        let mut nar = Vec::new();
        let root = nix_compat::nar::writer::sync::open(&mut nar).unwrap();
        let mut cursor = std::io::Cursor::new(data);
        root.file(executable, data.len() as u64, &mut cursor).unwrap();
        nar
    }

    #[tokio::test]
    async fn daemon_add_text_and_add_to_store_sorts_refs_and_handles_algos_and_git() {
        let tmp = tempfile::tempdir().unwrap();
        let (local_daemon, castore_daemon, _) = make_local_and_castore_daemons(tmp.path()).await;

        let sp_a = StorePath::from_bytes(b"00000000000000000000000000000010-alpha").unwrap();
        let sp_b = StorePath::from_bytes(b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-omega").unwrap();
        let sorted_refs = vec![sp_a.clone(), sp_b.clone()];
        let unsorted_dup_refs = vec![sp_b.clone(), sp_a.clone(), sp_b.clone()];

        let payload = b"hello-daemon-compat";
        let nar_exec = make_nar_bytes_for_file(true, payload);

        let sample_dir = tmp.path().join("git-sample");
        std::fs::create_dir_all(&sample_dir).unwrap();
        std::fs::write(sample_dir.join("a.txt"), b"git-compat\n").unwrap();
        let expected_git = git_hash_path(&sample_dir, HashAlgo::Sha256).unwrap();
        let mut git_nar = Vec::new();
        let mut git_reader = stream_disk_path_as_nar(sample_dir).unwrap();
        AsyncReadExt::read_to_end(&mut git_reader, &mut git_nar)
            .await
            .unwrap();

        for (label, daemon) in [("local", &local_daemon), ("castore", &castore_daemon)] {
            // Seed referenced paths so SQLite Refs foreign keys are satisfied in local_store.
            if label == "local" {
                daemon
                    .add_text_to_store("alpha", b"a", vec![], false)
                    .await
                    .ok();
            }

            // Use real text paths as references so Refs foreign key constraints succeed on local_store too.
            let real_a = daemon
                .add_text_to_store("alpha", b"alpha-body", vec![], false)
                .await
                .unwrap();
            let real_b = daemon
                .add_text_to_store("omega", b"omega-body", vec![], false)
                .await
                .unwrap();
            let (first, second) = if real_a < real_b {
                (real_a.clone(), real_b.clone())
            } else {
                (real_b.clone(), real_a.clone())
            };
            let real_sorted = vec![first.clone(), second.clone()];
            let real_unsorted = vec![second.clone(), first.clone(), second.clone()];

            let text_sp = daemon
                .add_text_to_store("txt", payload, real_unsorted.clone(), false)
                .await
                .unwrap();
            let expected_text = build_text_path(
                StorePathName::from_str("txt").unwrap(),
                payload,
                real_sorted.iter().map(|p| p.as_ref()),
            )
            .to_owned();
            assert_eq!(text_sp, expected_text, "{label} add_text_to_store");
            let qi = daemon.query_path_info(&text_sp).await.unwrap().unwrap();
            assert_eq!(qi.references, real_sorted, "{label} add_text refs sorted");

            let vpi_text = daemon
                .add_to_store(
                    "txt",
                    "text:sha256",
                    real_unsorted.clone(),
                    false,
                    &mut std::io::Cursor::new(payload),
                )
                .await
                .unwrap();
            assert_eq!(vpi_text.path, expected_text, "{label} add_to_store text:sha256");

            let expected_sha512 = HashAlgo::Sha512.digest_bytes(payload);
            let expected_flat512_sp = build_ca_path(
                StorePathName::from_str("flat512").unwrap(),
                false,
                &expected_sha512,
                real_sorted.iter().map(|p| p.as_ref()),
                false,
            )
            .to_owned();
            let vpi_flat512 = daemon
                .add_to_store(
                    "flat512",
                    "fixed:sha512",
                    real_unsorted.clone(),
                    false,
                    &mut std::io::Cursor::new(payload),
                )
                .await
                .unwrap();
            assert_eq!(
                vpi_flat512.path, expected_flat512_sp,
                "{label} fixed:sha512 store path"
            );
            assert_eq!(
                vpi_flat512.info.ca,
                Some(CAHash::Flat(expected_sha512)),
                "{label} fixed:sha512 ca"
            );

            let expected_rec_sha1 = HashAlgo::Sha1.digest_bytes(&nar_exec);
            let expected_rec1_sp = build_ca_path(
                StorePathName::from_str("rec1").unwrap(),
                true,
                &expected_rec_sha1,
                real_sorted.iter().map(|p| p.as_ref()),
                false,
            )
            .to_owned();
            let vpi_rec1 = daemon
                .add_to_store(
                    "rec1",
                    "fixed:r:sha1",
                    real_unsorted.clone(),
                    false,
                    &mut std::io::Cursor::new(&nar_exec),
                )
                .await
                .unwrap();
            assert_eq!(vpi_rec1.path, expected_rec1_sp, "{label} fixed:r:sha1 path");
            assert_eq!(vpi_rec1.info.ca, Some(CAHash::Nar(expected_rec_sha1)));
            assert_eq!(vpi_rec1.info.references, real_sorted);

            let expected_git_sp = build_git_ca_path(
                StorePathName::from_str("gitsrc").unwrap(),
                &expected_git,
            )
            .to_owned();
            let vpi_git = daemon
                .add_to_store(
                    "gitsrc",
                    "fixed:git:sha256",
                    vec![],
                    false,
                    &mut std::io::Cursor::new(&git_nar),
                )
                .await
                .unwrap();
            assert_eq!(vpi_git.path, expected_git_sp, "{label} fixed:git:sha256 path");
            assert_eq!(vpi_git.info.ca, Some(CAHash::Git(expected_git.clone())));
        }
        let _ = (sorted_refs, unsorted_dup_refs);
    }

    #[tokio::test]
    async fn daemon_add_to_store_nar_validates_text_and_self_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let (local_daemon, castore_daemon, _) = make_local_and_castore_daemons(tmp.path()).await;

        let payload = b"self-ref-and-text-nar";
        let nar = make_nar_bytes_for_file(false, payload);
        let nar_sha: [u8; 32] = Sha256::digest(&nar).into();
        let text_sha: [u8; 32] = Sha256::digest(payload).into();

        for (label, daemon) in [("local", &local_daemon), ("castore", &castore_daemon)] {
            let ref_other = daemon
                .add_text_to_store("dep", b"dep-body", vec![], false)
                .await
                .unwrap();

            // 1. CAHash::Text via add_to_store_nar must verify against text fingerprint (not output:out).
            let txt_sp = build_text_path_from_content_digest(
                StorePathName::from_str("nar-txt").unwrap(),
                text_sha,
                std::iter::once(ref_other.as_ref()),
            )
            .to_owned();
            let valid_txt = ValidPathInfo {
                path: txt_sp.clone(),
                info: UnkeyedValidPathInfo {
                    deriver: None,
                    nar_hash: NarHash::from_digest(nar_sha),
                    references: vec![ref_other.clone()],
                    registration_time: 0,
                    nar_size: nar.len() as u64,
                    ultimate: true,
                    signatures: vec![],
                    ca: Some(CAHash::Text(text_sha)),
                },
            };
            daemon
                .add_to_store_nar(valid_txt, &mut std::io::Cursor::new(&nar), false, false)
                .await
                .unwrap_or_else(|e| panic!("{label} CAHash::Text failed: {e}"));

            // Wrong CAHash::Text digest must be rejected with path mismatch.
            let bad_txt = ValidPathInfo {
                path: txt_sp,
                info: UnkeyedValidPathInfo {
                    deriver: None,
                    nar_hash: NarHash::from_digest(nar_sha),
                    references: vec![ref_other.clone()],
                    registration_time: 0,
                    nar_size: nar.len() as u64,
                    ultimate: true,
                    signatures: vec![],
                    ca: Some(CAHash::Text([0x11; 32])),
                },
            };
            assert!(
                daemon
                    .add_to_store_nar(bad_txt, &mut std::io::Cursor::new(&nar), false, false)
                    .await
                    .is_err(),
                "{label} must reject mismatched CAHash::Text"
            );

            // 2. Self-referencing CAHash::Nar (:self in fingerprint) with unsorted references.
            let ca = CAHash::Nar(NixHash::Sha256(nar_sha));
            let sp_name = StorePathName::from_str("self-ca").unwrap();
            let self_sp = build_ca_path(
                sp_name,
                true,
                &ca.hash(),
                std::iter::once(ref_other.as_ref()),
                true,
            )
            .to_owned();
            assert!(verify_ca_path_in(
                &current_store_dir(),
                self_sp.as_ref(),
                &ca,
                &[self_sp.clone(), ref_other.clone()],
            ));
            let self_vpi = ValidPathInfo {
                path: self_sp.clone(),
                info: UnkeyedValidPathInfo {
                    deriver: None,
                    nar_hash: NarHash::from_digest(nar_sha),
                    references: vec![self_sp.clone(), ref_other.clone(), self_sp.clone()],
                    registration_time: 0,
                    nar_size: nar.len() as u64,
                    ultimate: true,
                    signatures: vec![],
                    ca: Some(ca),
                },
            };
            daemon
                .add_to_store_nar(self_vpi, &mut std::io::Cursor::new(&nar), false, false)
                .await
                .unwrap_or_else(|e| panic!("{label} self-ref add_to_store_nar failed: {e}"));
            let got = daemon.query_path_info(&self_sp).await.unwrap().unwrap();
            let mut expected_refs = vec![ref_other, self_sp];
            expected_refs.sort();
            assert_eq!(got.references, expected_refs, "{label} self-ref refs sorted & deduped");
        }
    }
}
