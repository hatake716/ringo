//! C++ Nix-compatible local store (`rnix-local-store`) implementing Snix's `PathInfoService`,
//! backed by real `/nix/store` (or diverted `--store <root>`) materialization and
//! `/nix/var/nix/db/db.sqlite` (schema version 10).

pub mod config;
pub mod db;
pub mod gc;
pub mod materializer;
pub mod profiles;

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::stream::{self, BoxStream, StreamExt};
use nix_compat::store_path::StorePath;
use std::num::NonZeroUsize;
use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::nar::NarCalculationService;
use snix_store::path_info::{DiskTransferMode, PathInfo, PathMetadata};
use snix_store::pathinfoservice::{Error as PathInfoError, PathInfoService};
use tonic::async_trait;

use crate::db::{DbPathRecord, NixDb};
use crate::materializer::{commit_path_to_store, materialize_node_to_disk};

const MAX_NODE_CACHE_ENTRIES: usize = 256;
const MAX_META_CACHE_ENTRIES: usize = 32_768;

fn normalize_deriver_path(deriver: Option<&StorePath>) -> Option<StorePath> {
    deriver.map(|d| {
        if d.name().is_drv() {
            d.clone()
        } else {
            let drv_name = format!("{}.drv", d.name());
            nix_compat::store_path::StorePathName::from_str(&drv_name)
                .map(|n| StorePath::from_name_and_digest_fixed(n, *d.digest()))
                .unwrap_or_else(|_| d.clone())
        }
    })
}

struct NarSliceHasher {
    digester: nix_compat::nixhash::Sha256Digester,
    len: u64,
}

impl io::Write for NarSliceHasher {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.len += buf.len() as u64;
        self.digester.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Local Nix store managing a real store directory (`<root>/nix/store`),
/// C++ Nix SQLite database (`<root>/nix/var/nix/db/db.sqlite`),
/// GC roots, and seamless castore integration.
pub struct LocalNixStore {
    store_dir: PathBuf,
    state_dir: PathBuf,
    pub db: Arc<NixDb>,
    pub blob_engine: Arc<dyn BlobEngine>,
    pub directory_service: Arc<dyn DirectoryService>,
    pub nar_calculation_service: Arc<dyn NarCalculationService>,
    /// Bounded LRU cache of castore root nodes keyed by store path digest.
    node_cache: Mutex<LruCache<[u8; 20], Node>>,
    /// Bounded LRU cache of lightweight path metadata keyed by store path digest.
    pub(crate) meta_cache: Mutex<LruCache<[u8; 20], PathMetadata>>,
    /// Per-session temporary GC roots.
    pub(crate) temp_roots: RwLock<BTreeSet<StorePath>>,
}

impl LocalNixStore {
    /// Open or create a local Nix store with explicit `store_dir` and `state_dir`.
    /// For standard NixOS, `store_dir = "/nix/store"` and `state_dir = "/nix/var/nix"`.
    /// For diverted/unprivileged testing, pass `<tmp>/nix/store` and `<tmp>/nix/var/nix`.
    pub fn open(
        store_dir: PathBuf,
        state_dir: PathBuf,
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
    ) -> io::Result<Self> {
        for dir in [
            store_dir.clone(),
            state_dir.clone(),
            state_dir.join("gcroots/auto"),
            state_dir.join("profiles"),
        ] {
            if let Err(e) = std::fs::create_dir_all(&dir)
                && !matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                )
            {
                return Err(e);
            }
        }
        let db = Arc::new(NixDb::open(&state_dir.join("db"))?);

        Ok(Self {
            store_dir,
            state_dir,
            db,
            blob_engine,
            directory_service,
            nar_calculation_service,
            node_cache: Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_NODE_CACHE_ENTRIES).unwrap(),
            )),
            meta_cache: Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_META_CACHE_ENTRIES).unwrap(),
            )),
            temp_roots: RwLock::new(BTreeSet::new()),
        })
    }

    /// Open a local store rooted under `root_dir` (creating `<root_dir>/nix/store` and `<root_dir>/nix/var/nix`).
    pub fn open_rooted(
        root_dir: &Path,
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
    ) -> io::Result<Self> {
        Self::open(
            root_dir.join("nix/store"),
            root_dir.join("nix/var/nix"),
            blob_engine,
            directory_service,
            nar_calculation_service,
        )
    }

    pub fn store_dir(&self) -> &Path {
        &self.store_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Map a logical `StorePath` to its physical filesystem path inside `self.store_dir`.
    pub fn real_path(&self, store_path: &StorePath) -> PathBuf {
        self.store_dir.join(store_path.to_string())
    }

    /// Ensure the castore `Node` for a registered `DbPathRecord` is available (re-ingesting from disk if needed).
    async fn load_or_ingest_node(&self, rec: &DbPathRecord) -> io::Result<Node> {
        if let Some(node) = self.node_cache.lock().get(rec.store_path.digest()).cloned() {
            return Ok(node);
        }

        let disk_path = self.real_path(&rec.store_path);
        if !disk_path.exists() && !disk_path.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "registered store path {} is missing on disk at {}",
                    rec.store_path,
                    disk_path.display()
                ),
            ));
        }

        let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
            self.blob_engine.clone(),
            self.directory_service.clone(),
            &disk_path,
            None,
        )
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;

        self.node_cache
            .lock()
            .put(*rec.store_path.digest(), node.clone());
        Ok(node)
    }

    /// Register a `.drv` file's ATerm bytes directly in the local store and SQLite DB without
    /// writing into `BlobEngine`.
    pub async fn write_derivation(
        &self,
        drv_path: &StorePath,
        aterm_bytes: &[u8],
        input_drvs_and_srcs: Vec<StorePath>,
        outputs: &std::collections::BTreeMap<String, StorePath>,
    ) -> io::Result<PathMetadata> {
        let mut nar_hasher = NarSliceHasher {
            digester: nix_compat::nixhash::Sha256Digester::new(),
            len: 0,
        };
        {
            let nar_node = nix_compat::nar::writer::open(&mut nar_hasher)?;
            let mut cursor = io::BufReader::new(aterm_bytes);
            nar_node.file(false, aterm_bytes.len() as u64, &mut cursor)?;
        }
        let nar_sha256: [u8; 32] = nar_hasher.digester.finalize().into();
        let nar_size = nar_hasher.len;

        let mut references = input_drvs_and_srcs;
        references.sort();
        references.dedup();

        let dest = self.real_path(drv_path);
        if dest.symlink_metadata().is_err() {
            std::fs::create_dir_all(&self.store_dir)?;
            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_path = self.store_dir.join(format!(
                ".{}.rnix-drv-tmp-{}-{}",
                drv_path.to_string(),
                pid,
                nanos
            ));
            if let Err(e) = std::fs::write(&tmp_path, aterm_bytes) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e);
            }
            commit_path_to_store(&tmp_path, &dest, DiskTransferMode::Move)?;
        }

        let meta = PathMetadata {
            store_path: drv_path.clone(),
            references: references.clone(),
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: None,
        };

        self.db
            .register_valid_path_with_outputs(
                &DbPathRecord {
                    store_path: drv_path.clone(),
                    nar_sha256,
                    nar_size,
                    registration_time: 0,
                    deriver: None,
                    ultimate: true,
                    signatures: vec![],
                    ca: None,
                    references,
                },
                outputs,
            )?;
        self.meta_cache
            .lock()
            .put(*drv_path.digest(), meta.clone());
        Ok(meta)
    }

    /// Write and register multiple `.drv` files in a single SQLite transaction.
    pub async fn write_derivations_batch(
        &self,
        items: &[(
            StorePath,
            Vec<u8>,
            Vec<StorePath>,
            std::collections::BTreeMap<String, StorePath>,
        )],
    ) -> io::Result<Vec<PathMetadata>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let store_dir = self.store_dir.clone();
        let pid = std::process::id();
        let base_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        let mut db_items = Vec::with_capacity(items.len());
        let mut metas = Vec::with_capacity(items.len());
        let mut any_created_dir = false;

        for (idx, (drv_path, aterm_bytes, input_drvs_and_srcs, outputs)) in items.iter().enumerate()
        {
            let mut nar_hasher = NarSliceHasher {
                digester: nix_compat::nixhash::Sha256Digester::new(),
                len: 0,
            };
            {
                let nar_node = nix_compat::nar::writer::open(&mut nar_hasher)?;
                let mut cursor = io::BufReader::new(aterm_bytes.as_slice());
                nar_node.file(false, aterm_bytes.len() as u64, &mut cursor)?;
            }
            let nar_sha256: [u8; 32] = nar_hasher.digester.finalize().into();
            let nar_size = nar_hasher.len;

            let mut references = input_drvs_and_srcs.clone();
            references.sort();
            references.dedup();

            let dest = store_dir.join(drv_path.to_string());
            if dest.symlink_metadata().is_err() {
                if !any_created_dir {
                    std::fs::create_dir_all(&store_dir)?;
                    any_created_dir = true;
                }
                let tmp_path = store_dir.join(format!(
                    ".{}.rnix-drv-tmp-{}-{}-{}",
                    drv_path, pid, base_nanos, idx
                ));
                if let Err(e) = std::fs::write(&tmp_path, aterm_bytes) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(e);
                }
                commit_path_to_store(&tmp_path, &dest, DiskTransferMode::Move)?;
            }

            let meta = PathMetadata {
                store_path: drv_path.clone(),
                references: references.clone(),
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: None,
            };
            metas.push(meta);
            db_items.push((
                DbPathRecord {
                    store_path: drv_path.clone(),
                    nar_sha256,
                    nar_size,
                    registration_time: 0,
                    deriver: None,
                    ultimate: true,
                    signatures: vec![],
                    ca: None,
                    references,
                },
                outputs.clone(),
            ));
        }

        self.db.register_valid_paths_with_outputs_batch(&db_items)?;
        {
            let mut cache = self.meta_cache.lock();
            for meta in &metas {
                cache.put(*meta.store_path.digest(), meta.clone());
            }
        }
        Ok(metas)
    }

    /// Batch-check which paths in `paths` are registered in SQLite and present on disk.
    pub fn query_valid_paths_batch(&self, paths: &[StorePath]) -> io::Result<HashSet<StorePath>> {
        let db_valid = self.db.query_valid_paths_set(paths)?;
        Ok(db_valid
            .into_iter()
            .filter(|sp| self.real_path(sp).symlink_metadata().is_ok())
            .collect())
    }
}

/// If running as `root` (`euid == 0`) on Linux and `store_dir` is on a read-only mount
/// (standard NixOS `boot.nixStoreMountOpts` bind mount), unshare a private mount namespace
/// and remount `store_dir` read-write (matching C++ Nix `LocalStore::makeStoreWritable()`).
///
/// MUST be called while the process is still single-threaded (before spawning Tokio worker
/// threads or any background threads), otherwise `unshare(CLONE_NEWNS)` leaves other threads
/// in the original read-only mount namespace.
pub fn ensure_store_writable_if_root(store_dir: &Path) -> io::Result<bool> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = store_dir;
        return Ok(false);
    }

    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::sync::atomic::{AtomicBool, Ordering};

        static ATTEMPTED: AtomicBool = AtomicBool::new(false);
        if ATTEMPTED.swap(true, Ordering::SeqCst) {
            return Ok(false);
        }

        if unsafe { libc::geteuid() } != 0 {
            return Ok(false);
        }

        // Probe store_dir itself, or its nearest existing ancestor.
        let mut probe = store_dir.to_path_buf();
        while !probe.exists() {
            let Some(parent) = probe.parent() else {
                break;
            };
            probe = parent.to_path_buf();
        }
        let Ok(c_probe) = CString::new(probe.as_os_str().as_bytes()) else {
            return Ok(false);
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c_probe.as_ptr(), &mut st) } != 0 {
            return Ok(false);
        }
        if (st.f_flag & libc::ST_RDONLY) == 0 {
            return Ok(false);
        }

        // Entering a new mount namespace affects only this process (single-threaded at startup).
        if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
            let err = io::Error::last_os_error();
            tracing::debug!(error = %err, "unshare(CLONE_NEWNS) failed; leaving store mount read-only");
            return Ok(false);
        }

        // Mark / recursively private so our remount does not propagate outside this namespace.
        if unsafe {
            libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }

        // Remount store_dir read-write, preserving non-RO mount flags (nosuid, nodev, noexec, noatime, etc.).
        let Ok(c_store) = CString::new(store_dir.as_os_str().as_bytes()) else {
            return Ok(false);
        };
        let mut flags: libc::c_ulong = libc::MS_REMOUNT | libc::MS_BIND;
        if (st.f_flag & libc::ST_NOSUID) != 0 {
            flags |= libc::MS_NOSUID;
        }
        if (st.f_flag & libc::ST_NODEV) != 0 {
            flags |= libc::MS_NODEV;
        }
        if (st.f_flag & libc::ST_NOEXEC) != 0 {
            flags |= libc::MS_NOEXEC;
        }
        if (st.f_flag & libc::ST_NOATIME) != 0 {
            flags |= libc::MS_NOATIME;
        }
        if (st.f_flag & libc::ST_RELATIME) != 0 {
            flags |= libc::MS_RELATIME;
        }

        if unsafe {
            libc::mount(
                std::ptr::null(),
                c_store.as_ptr(),
                std::ptr::null(),
                flags,
                std::ptr::null(),
            )
        } != 0
        {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINVAL) {
                tracing::debug!(
                    store = %store_dir.display(),
                    "MS_REMOUNT|MS_BIND returned EINVAL (not a separate mountpoint)"
                );
                return Ok(false);
            }
            return Err(err);
        }

        tracing::debug!(store = %store_dir.display(), "remounted read-only store writable in private mount namespace");
        Ok(true)
    }
}

/// Copy the transitive closure of `roots` directly from `src_store_dir`/`src_state_dir` into
/// `dest_store_dir`/`dest_state_dir` using 64 KiB streaming disk copies and a single batched
/// SQLite metadata transaction (zero in-memory castore blob ingestion).
pub fn copy_closure_between_stores(
    src_store_dir: &Path,
    src_state_dir: &Path,
    dest_store_dir: &Path,
    dest_state_dir: &Path,
    roots: &[StorePath],
) -> io::Result<usize> {
    if roots.is_empty() {
        return Ok(0);
    }
    let same_store = match (
        std::fs::canonicalize(src_store_dir),
        std::fs::canonicalize(dest_store_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => src_store_dir == dest_store_dir,
    };
    if same_store {
        return Ok(0);
    }

    for dir in [
        dest_store_dir.to_path_buf(),
        dest_state_dir.to_path_buf(),
        dest_state_dir.join("gcroots/auto"),
        dest_state_dir.join("profiles"),
        dest_state_dir.join("db"),
    ] {
        std::fs::create_dir_all(&dir)?;
    }

    let src_db = NixDb::open(&src_state_dir.join("db"))?;
    let dest_db = NixDb::open(&dest_state_dir.join("db"))?;

    for root in roots {
        if src_db.query_path_info(root)?.is_none()
            || src_store_dir.join(root.to_string()).symlink_metadata().is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "store path '{}' is not valid in source store '{}'",
                    root.to_absolute_path(),
                    src_store_dir.display()
                ),
            ));
        }
    }

    let closure = src_db.query_requisites(roots)?;
    let all_vec: Vec<StorePath> = closure.iter().cloned().collect();
    let dest_valid = dest_db.query_valid_paths_set(&all_vec)?;
    let missing_set: BTreeSet<StorePath> = all_vec
        .into_iter()
        .filter(|sp| {
            !(dest_valid.contains(sp)
                && dest_store_dir.join(sp.to_string()).symlink_metadata().is_ok())
        })
        .collect();
    if missing_set.is_empty() {
        return Ok(0);
    }

    let mut records_map: std::collections::HashMap<StorePath, DbPathRecord> =
        std::collections::HashMap::with_capacity(missing_set.len());
    for sp in &missing_set {
        let rec = src_db.query_path_info(sp)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "closure member '{}' is missing metadata in source store '{}'",
                    sp.to_absolute_path(),
                    src_store_dir.display()
                ),
            )
        })?;
        records_map.insert(sp.clone(), rec);
    }

    let mut ordered = Vec::with_capacity(missing_set.len());
    let mut visited = BTreeSet::new();
    fn visit(
        sp: &StorePath,
        missing_set: &BTreeSet<StorePath>,
        records_map: &std::collections::HashMap<StorePath, DbPathRecord>,
        visited: &mut BTreeSet<StorePath>,
        ordered: &mut Vec<StorePath>,
    ) {
        if !visited.insert(sp.clone()) {
            return;
        }
        if let Some(rec) = records_map.get(sp) {
            for r in &rec.references {
                if r != sp && missing_set.contains(r) {
                    visit(r, missing_set, records_map, visited, ordered);
                }
            }
        }
        ordered.push(sp.clone());
    }
    for sp in &missing_set {
        visit(sp, &missing_set, &records_map, &mut visited, &mut ordered);
    }

    let mut copied_records = Vec::with_capacity(ordered.len());
    for sp in ordered {
        let src_path = src_store_dir.join(sp.to_string());
        if src_path.symlink_metadata().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("source store path missing on disk at '{}'", src_path.display()),
            ));
        }
        let dest_path = dest_store_dir.join(sp.to_string());
        commit_path_to_store(&src_path, &dest_path, DiskTransferMode::Copy)?;
        if let Some(rec) = records_map.remove(&sp) {
            copied_records.push(rec);
        }
    }

    dest_db.register_valid_paths_batch(&copied_records)?;
    Ok(copied_records.len())
}

#[async_trait]
impl PathInfoService for LocalNixStore {
    async fn get(&self, digest: [u8; 20]) -> Result<Option<PathInfo>, PathInfoError> {
        let Some(rec) = self.db.query_path_from_hash_part(&digest)? else {
            return Ok(None);
        };
        let node = self.load_or_ingest_node(&rec).await?;
        Ok(Some(PathInfo {
            store_path: rec.store_path,
            node,
            references: rec.references,
            nar_size: rec.nar_size,
            nar_sha256: rec.nar_sha256,
            signatures: rec.signatures,
            deriver: rec.deriver,
            ca: rec.ca,
        }))
    }

    async fn get_metadata(&self, digest: [u8; 20]) -> Result<Option<PathMetadata>, PathInfoError> {
        if let Some(cached) = self.meta_cache.lock().get(&digest).cloned() {
            if self.real_path(&cached.store_path).symlink_metadata().is_ok() {
                return Ok(Some(cached));
            }
            self.meta_cache.lock().pop(&digest);
            return Ok(None);
        }
        let Some(rec) = self.db.query_path_from_hash_part(&digest)? else {
            return Ok(None);
        };
        if self.real_path(&rec.store_path).symlink_metadata().is_err() {
            return Ok(None);
        }
        let meta = PathMetadata {
            store_path: rec.store_path,
            references: rec.references,
            nar_size: rec.nar_size,
            nar_sha256: rec.nar_sha256,
            signatures: rec.signatures,
            deriver: rec.deriver,
            ca: rec.ca,
        };
        self.meta_cache.lock().put(digest, meta.clone());
        Ok(Some(meta))
    }

    fn local_store_dir(&self) -> Option<PathBuf> {
        Some(self.store_dir.clone())
    }

    async fn put_from_disk(
        &self,
        metadata: PathMetadata,
        src_path: PathBuf,
        mode: DiskTransferMode,
    ) -> Result<Option<PathMetadata>, PathInfoError> {
        let dest = self.real_path(&metadata.store_path);
        tokio::task::spawn_blocking(move || commit_path_to_store(&src_path, &dest, mode))
            .await
            .map_err(io::Error::other)??;

        let normalized_deriver = normalize_deriver_path(metadata.deriver.as_ref());

        self.db.register_valid_path(&DbPathRecord {
            store_path: metadata.store_path.clone(),
            nar_sha256: metadata.nar_sha256,
            nar_size: metadata.nar_size,
            registration_time: 0,
            deriver: normalized_deriver.clone(),
            ultimate: true,
            signatures: metadata.signatures.clone(),
            ca: metadata.ca.clone(),
            references: metadata.references.clone(),
        })?;

        let mut cached = metadata.clone();
        cached.deriver = normalized_deriver;
        self.meta_cache
            .lock()
            .put(*cached.store_path.digest(), cached);

        Ok(Some(metadata))
    }

    async fn has(&self, digest: [u8; 20]) -> Result<bool, PathInfoError> {
        let Some(sp) = self.db.query_path_from_hash_part_only(&digest)? else {
            return Ok(false);
        };
        Ok(self.real_path(&sp).symlink_metadata().is_ok())
    }

    async fn put(&self, path_info: PathInfo) -> Result<PathInfo, PathInfoError> {
        let dest = self.real_path(&path_info.store_path);
        materialize_node_to_disk(
            &self.blob_engine,
            &self.directory_service,
            &path_info.node,
            &dest,
        )
        .await?;

        self.node_cache
            .lock()
            .put(*path_info.store_path.digest(), path_info.node.clone());

        let normalized_deriver = normalize_deriver_path(path_info.deriver.as_ref());

        self.db.register_valid_path(&DbPathRecord {
            store_path: path_info.store_path.clone(),
            nar_sha256: path_info.nar_sha256,
            nar_size: path_info.nar_size,
            registration_time: 0,
            deriver: normalized_deriver.clone(),
            ultimate: true,
            signatures: path_info.signatures.clone(),
            ca: path_info.ca.clone(),
            references: path_info.references.clone(),
        })?;

        let mut meta = path_info.metadata();
        meta.deriver = normalized_deriver;
        self.meta_cache
            .lock()
            .put(*meta.store_path.digest(), meta);

        Ok(path_info)
    }

    fn list(&self) -> BoxStream<'static, Result<PathInfo, PathInfoError>> {
        let all = match self.db.query_all_valid_paths() {
            Ok(v) => v,
            Err(e) => {
                return stream::once(async move { Err(Box::new(e) as PathInfoError) }).boxed();
            }
        };
        let db = self.db.clone();
        let blob_engine = self.blob_engine.clone();
        let directory_service = self.directory_service.clone();
        let store_dir = self.store_dir.clone();

        stream::iter(all)
            .then(move |sp| {
                let db = db.clone();
                let blob_engine = blob_engine.clone();
                let directory_service = directory_service.clone();
                let store_dir = store_dir.clone();
                async move {
                    let rec = db
                        .query_path_info(&sp)?
                        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "path disappeared"))?;
                    let disk_path = store_dir.join(rec.store_path.to_string());
                    let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                        blob_engine,
                        directory_service,
                        &disk_path,
                        None,
                    )
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;

                    Ok(PathInfo {
                        store_path: rec.store_path,
                        node,
                        references: rec.references,
                        nar_size: rec.nar_size,
                        nar_sha256: rec.nar_sha256,
                        signatures: rec.signatures,
                        deriver: rec.deriver,
                        ca: rec.ca,
                    })
                }
            })
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gc::GcAction;

    #[tokio::test]
    async fn test_local_nix_store_put_get_gc_and_optimise() {
        let tmp = tempfile::tempdir().unwrap();
        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_svc: Arc<dyn NarCalculationService> = Arc::new(snix_store::nar::Renderer::new(
            blob_engine.clone(),
            dir_svc.clone(),
        ));

        let store = LocalNixStore::open_rooted(
            tmp.path(),
            blob_engine.clone(),
            dir_svc.clone(),
            nar_svc.clone(),
        )
        .unwrap();

        // Put two identical files under different store paths to test materialization + optimise + GC
        let payload = b"hello rnix local store!\n";
        let mut bw = blob_engine.open_write().await;
        tokio::io::AsyncWriteExt::write_all(&mut bw, payload).await.unwrap();
        let digest = bw.close().await.unwrap();
        let node = Node::File {
            digest,
            size: payload.len() as u64,
            executable: false,
        };
        let (nar_size, nar_sha256) = nar_svc.calculate_nar(&node).await.unwrap();

        let sp1 = StorePath::from_bytes(b"00000000000000000000000000000001-live").unwrap();
        let sp2 = StorePath::from_bytes(b"00000000000000000000000000000002-dead").unwrap();

        for sp in [&sp1, &sp2] {
            store
                .put(PathInfo {
                    store_path: sp.clone(),
                    node: node.clone(),
                    references: vec![],
                    nar_size,
                    nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                })
                .await
                .unwrap();
            assert!(store.real_path(sp).exists());
            assert_eq!(std::fs::read(store.real_path(sp)).unwrap(), payload);
        }

        // Verify store integrity
        let vres = store.verify_store(true).await.unwrap();
        assert_eq!(vres.checked_paths, 2);
        assert!(vres.missing_paths.is_empty());
        assert!(vres.corrupted_paths.is_empty());

        // Optimise store should hardlink the duplicate file
        let ores = store.optimise_store().unwrap();
        assert_eq!(ores.files_deduplicated, 1);
        assert_eq!(ores.bytes_saved, payload.len() as u64);

        // Protect sp1 with a permanent GC root
        let out_link = tmp.path().join("result");
        store.add_perm_root(&sp1, &out_link).unwrap();

        // Collect garbage -> sp2 deleted, sp1 survives!
        let gc = store.collect_garbage(GcAction::DeleteDead, &[], 0).unwrap();
        assert_eq!(gc.paths, vec![sp2.clone()]);
        assert!(store.real_path(&sp1).exists());
        assert!(!store.real_path(&sp2).exists());
        assert!(store.has(*sp1.digest()).await.unwrap());
        assert!(!store.has(*sp2.digest()).await.unwrap());
    }

    #[test]
    fn test_copy_closure_between_stores_zero_ram_and_cyclic_refs() {
        use std::os::unix::fs::PermissionsExt;

        let src_root = tempfile::tempdir().unwrap();
        let dest_root = tempfile::tempdir().unwrap();

        let src_store_dir = src_root.path().join("nix/store");
        let src_state_dir = src_root.path().join("nix/var/nix");
        let dest_store_dir = dest_root.path().join("nix/store");
        let dest_state_dir = dest_root.path().join("nix/var/nix");
        std::fs::create_dir_all(&src_store_dir).unwrap();
        std::fs::create_dir_all(src_state_dir.join("db")).unwrap();

        let src_db = NixDb::open(&src_state_dir.join("db")).unwrap();

        let sp_dep = StorePath::from_bytes(b"10000000000000000000000000000001-dep").unwrap();
        let sp_a = StorePath::from_bytes(b"20000000000000000000000000000002-cyc-a").unwrap();
        let sp_b = StorePath::from_bytes(b"30000000000000000000000000000003-cyc-b").unwrap();

        std::fs::write(src_store_dir.join(sp_dep.to_string()), b"dep-content").unwrap();
        let dir_a = src_store_dir.join(sp_a.to_string());
        std::fs::create_dir_all(dir_a.join("bin")).unwrap();
        std::fs::write(dir_a.join("bin/tool"), b"#!/bin/sh\necho a\n").unwrap();
        std::fs::set_permissions(dir_a.join("bin/tool"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink(sp_dep.to_absolute_path(), dir_a.join("dep-link")).unwrap();
        std::fs::write(src_store_dir.join(sp_b.to_string()), b"b-content").unwrap();

        src_db
            .register_valid_paths_batch(&[
                DbPathRecord {
                    store_path: sp_dep.clone(),
                    nar_sha256: [1u8; 32],
                    nar_size: 16,
                    registration_time: 1700000000,
                    deriver: None,
                    ultimate: true,
                    signatures: vec![],
                    ca: None,
                    references: vec![],
                },
                DbPathRecord {
                    store_path: sp_a.clone(),
                    nar_sha256: [2u8; 32],
                    nar_size: 64,
                    registration_time: 1700000001,
                    deriver: None,
                    ultimate: true,
                    signatures: vec![],
                    ca: None,
                    references: vec![sp_dep.clone(), sp_b.clone()],
                },
                DbPathRecord {
                    store_path: sp_b.clone(),
                    nar_sha256: [3u8; 32],
                    nar_size: 32,
                    registration_time: 1700000002,
                    deriver: None,
                    ultimate: true,
                    signatures: vec![],
                    ca: None,
                    references: vec![sp_a.clone()],
                },
            ])
            .unwrap();

        let copied = copy_closure_between_stores(
            &src_store_dir,
            &src_state_dir,
            &dest_store_dir,
            &dest_state_dir,
            std::slice::from_ref(&sp_b),
        )
        .unwrap();
        assert_eq!(copied, 3);

        // Second run should be an idempotent no-op
        let copied_again = copy_closure_between_stores(
            &src_store_dir,
            &src_state_dir,
            &dest_store_dir,
            &dest_state_dir,
            std::slice::from_ref(&sp_b),
        )
        .unwrap();
        assert_eq!(copied_again, 0);

        // Verify materialized files, canonical permissions, and SQLite Refs
        let dest_dep_meta = std::fs::metadata(dest_store_dir.join(sp_dep.to_string())).unwrap();
        assert_eq!(dest_dep_meta.permissions().mode() & 0o777, 0o444);
        let dest_tool_meta =
            std::fs::metadata(dest_store_dir.join(sp_a.to_string()).join("bin/tool")).unwrap();
        assert_eq!(dest_tool_meta.permissions().mode() & 0o777, 0o555);
        assert!(dest_store_dir.join(sp_a.to_string()).join("dep-link").symlink_metadata().unwrap().file_type().is_symlink());

        let dest_db = NixDb::open(&dest_state_dir.join("db")).unwrap();
        let reqs = dest_db.query_requisites(std::slice::from_ref(&sp_b)).unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs.contains(&sp_dep) && reqs.contains(&sp_a) && reqs.contains(&sp_b));
        assert_eq!(
            dest_db.query_path_info(&sp_a).unwrap().unwrap().references,
            vec![sp_dep, sp_b]
        );
    }
}
