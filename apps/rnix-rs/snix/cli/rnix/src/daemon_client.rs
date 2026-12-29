//! Async Nix daemon worker protocol (1.37) client + [`PathInfoService`] bridge.
//!
//! Speaks Nix's Unix domain socket protocol (`/nix/var/nix/daemon-socket/socket`)
//! against both C++ `nix-daemon` and RNIX `nix-daemon`, enabling unprivileged NixOS
//! users to evaluate flakes, add store paths/derivations, build derivations, query
//! missing closures, register GC roots, and trigger GC/optimise/verify cleanly.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lru::LruCache;

use bytes::Bytes;
use futures::stream::BoxStream;
use nix_compat::derivation::OutputName;
use nix_compat::derived_path::DerivedPath;
use nix_compat::log::VerbosityLevel;
use nix_compat::nix_daemon::handler::DAEMON_MAX_WIRE_BUF_SIZE;
use nix_compat::nix_daemon::types::{
    BuildMode, CollectGarbageRequest, CollectGarbageResponse, IgnoredZero, KeyedBuildResult,
    NarHash, QueryMissingResult, QueryValidPaths, UnkeyedValidPathInfo, ValidPathInfo,
};
use nix_compat::nix_daemon::worker_protocol::{
    ClientSettings, Operation, STDERR_LAST,
};
use nix_compat::nixhash::CAHash;
use nix_compat::store_path::StorePath;
use nix_compat::wire::ProtocolVersion;
use nix_compat::wire::de::{NixRead, NixReader};
use nix_compat::wire::ser::{NixWrite, NixWriter, NixWriterBuilder};
use parking_lot::RwLock;
use rnix_local_store::LocalNixStore;
use rnix_local_store::config::FullNixConfig;
use snix_castore::Node;
use snix_castore::blob_engine::BlobEngine;
use snix_castore::directoryservice::DirectoryService;
use snix_store::nar::stream_disk_path_as_nar;
use snix_store::path_info::{DiskTransferMode, PathInfo, PathMetadata};
use snix_store::pathinfoservice::{Error as PathInfoError, PathInfoService};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tonic::async_trait;

const WORKER_MAGIC_1: u64 = 0x6e697863; // "nixc"
const WORKER_MAGIC_2: u64 = 0x6478696f; // "dxio"
const STDERR_NEXT: u64 = 0x6f6c6d67; // "olmg"
const STDERR_READ: u64 = 0x64617461; // "data"
const STDERR_WRITE: u64 = 0x64617416;
const STDERR_ERROR: u64 = 0x63787470; // "cxtp"
const STDERR_START_ACTIVITY: u64 = 0x53545254; // "STRT"
const STDERR_STOP_ACTIVITY: u64 = 0x53544f50; // "STOP"
const STDERR_RESULT: u64 = 0x52534c54; // "RSLT"

const RES_BUILD_LOG_LINE: u64 = 101;
const RES_POST_BUILD_LOG_LINE: u64 = 107;

struct DaemonConn {
    reader: NixReader<ReadHalf<UnixStream>>,
    writer: NixWriter<WriteHalf<UnixStream>>,
    version: ProtocolVersion,
    print_build_logs: bool,
}

impl DaemonConn {
    /// Drain daemon stderr frames until `STDERR_LAST`, returning an error on `STDERR_ERROR`.
    async fn read_stderr_until_last(&mut self) -> io::Result<()> {
        loop {
            let tag = self.reader.read_number().await?;
            match tag {
                t if t == STDERR_LAST => return Ok(()),
                t if t == STDERR_NEXT => {
                    let msg: String = self.reader.read_value().await?;
                    if self.print_build_logs {
                        eprintln!("{msg}");
                    } else {
                        tracing::debug!(daemon_msg = %msg, "nix-daemon message");
                    }
                }
                t if t == STDERR_READ => {
                    let _max_bytes = self.reader.read_number().await?;
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "unexpected STDERR_READ request from nix-daemon",
                    ));
                }
                t if t == STDERR_WRITE => {
                    let _data: Bytes = self.reader.read_value().await?;
                }
                t if t == STDERR_ERROR => {
                    if self.version.minor() >= 26 {
                        let _err_type: String = self.reader.read_value().await?;
                        let _level = self.reader.read_number().await?;
                        let _name: String = self.reader.read_value().await?;
                        let msg: String = self.reader.read_value().await?;
                        let _have_pos = self.reader.read_number().await?;
                        let trace_count = self.reader.read_number().await?;
                        let mut full = msg;
                        for _ in 0..trace_count {
                            let _trace_pos = self.reader.read_number().await?;
                            let hint: String = self.reader.read_value().await?;
                            if !hint.is_empty() {
                                full.push('\n');
                                full.push_str(&hint);
                            }
                        }
                        return Err(io::Error::other(full));
                    } else {
                        let msg: String = self.reader.read_value().await?;
                        let exit_status = self.reader.read_number().await?;
                        if let Ok(code) = u8::try_from(exit_status)
                            && (100..=111).contains(&code)
                        {
                            return Err(crate::diagnostics::RnixError::with_exit_code(code, msg));
                        }
                        return Err(io::Error::other(msg));
                    }
                }
                t if t == STDERR_START_ACTIVITY => {
                    let _act = self.reader.read_number().await?;
                    let _lvl = self.reader.read_number().await?;
                    let _act_type = self.reader.read_number().await?;
                    let text: String = self.reader.read_value().await?;
                    let _fields = read_activity_fields(&mut self.reader).await?;
                    let _parent = self.reader.read_number().await?;
                    if self.print_build_logs && !text.is_empty() {
                        eprintln!("{text}");
                    }
                }
                t if t == STDERR_STOP_ACTIVITY => {
                    let _act = self.reader.read_number().await?;
                }
                t if t == STDERR_RESULT => {
                    let _act = self.reader.read_number().await?;
                    let res_type = self.reader.read_number().await?;
                    let fields = read_activity_fields(&mut self.reader).await?;
                    if self.print_build_logs
                        && (res_type == RES_BUILD_LOG_LINE || res_type == RES_POST_BUILD_LOG_LINE)
                    {
                        for f in fields {
                            if let ActivityField::String(line) = f {
                                eprintln!("{line}");
                            }
                        }
                    }
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unknown nix-daemon stderr tag 0x{other:x}"),
                    ));
                }
            }
        }
    }

    /// Stream raw unpadded framed chunks (`u64 len` + `raw[len]`, terminated by `0u64`).
    async fn write_framed_stream<R>(&mut self, reader: &mut R) -> io::Result<()>
    where
        R: AsyncRead + Unpin,
    {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            self.writer.write_number(n as u64).await?;
            self.writer.write_all(&buf[..n]).await?;
        }
        self.writer.write_number(0).await?;
        self.writer.flush().await
    }
}

enum ActivityField {
    Int(u64),
    String(String),
}

async fn read_activity_fields<R: NixRead>(reader: &mut R) -> io::Result<Vec<ActivityField>>
where
    io::Error: From<R::Error>,
{
    let count = reader.read_number().await?;
    let mut fields = Vec::with_capacity(count as usize);
    for _ in 0..count {
        match reader.read_number().await? {
            0 => {
                let n = reader.read_number().await?;
                fields.push(ActivityField::Int(n));
            }
            1 => {
                let s: String = reader.read_value().await?;
                fields.push(ActivityField::String(s));
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown nix-daemon activity field type {other}"),
                ));
            }
        }
    }
    Ok(fields)
}

/// Thread-safe client connection to a Nix daemon Unix socket speaking protocol <= 1.37.
pub struct DaemonClient {
    conn: Mutex<DaemonConn>,
    daemon_version: Option<String>,
    trusted: u64,
}

impl DaemonClient {
    /// Connect to `socket_path`, complete the worker protocol 1.37 handshake, and send `SetOptions`.
    pub async fn connect(
        socket_path: &Path,
        config: &FullNixConfig,
        cli_options: &[(String, String)],
        print_build_logs: bool,
    ) -> io::Result<Self> {
        let mut stream = UnixStream::connect(socket_path).await.map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "failed to connect to nix-daemon socket '{}': {e}",
                    socket_path.display()
                ),
            )
        })?;

        stream.write_u64_le(WORKER_MAGIC_1).await?;
        stream.flush().await?;

        let magic2 = stream.read_u64_le().await?;
        if magic2 != WORKER_MAGIC_2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "nix-daemon handshake failed: expected magic 0x{WORKER_MAGIC_2:x}, got 0x{magic2:x}"
                ),
            ));
        }

        let server_proto_raw = stream.read_u64_le().await?;
        let server_proto = ProtocolVersion::try_from(server_proto_raw).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid server protocol version 0x{server_proto_raw:x}: {e}"),
            )
        })?;

        let max_client_proto = ProtocolVersion::from_parts(1, 37);
        let negotiated = if server_proto < max_client_proto {
            server_proto
        } else {
            max_client_proto
        };

        stream.write_u64_le(u64::from(negotiated)).await?;
        if negotiated.minor() >= 14 {
            stream.write_u64_le(0).await?; // obsolete cpu affinity
        }
        if negotiated.minor() >= 11 {
            stream.write_u64_le(0).await?; // obsolete reserve space
        }
        stream.flush().await?;

        let (read_half, write_half) = tokio::io::split(stream);
        let mut reader = NixReader::builder()
            .set_version(negotiated)
            .set_max_buf_size(DAEMON_MAX_WIRE_BUF_SIZE)
            .build(read_half);
        let writer = NixWriterBuilder::default()
            .set_version(negotiated)
            .build(write_half);

        let daemon_version = if negotiated.minor() >= 33 {
            Some(reader.read_value::<String>().await?)
        } else {
            None
        };
        let trusted = if negotiated.minor() >= 35 {
            reader.read_number().await?
        } else {
            1
        };

        let mut conn = DaemonConn {
            reader,
            writer,
            version: negotiated,
            print_build_logs,
        };
        conn.read_stderr_until_last().await?;

        // Forward only explicit CLI `--option` overrides (if any); avoid triggering
        // daemon warnings when non-trusted users connect with global nix.conf settings.
        let mut overrides = BTreeMap::new();
        for (k, v) in cli_options {
            overrides.insert(k.clone(), v.clone());
        }

        let settings = ClientSettings {
            keep_failed: config.keep_failed,
            keep_going: false,
            try_fallback: config.fallback,
            verbosity: if print_build_logs {
                VerbosityLevel::Info
            } else {
                VerbosityLevel::Error
            },
            max_build_jobs: config.max_jobs as u64,
            max_silent_time: config.max_silent_time,
            use_build_hook: true,
            verbose_build: u64::from(print_build_logs),
            log_type: 0,
            print_build_trace: 0,
            build_cores: config.cores as u64,
            use_substitutes: true,
            overrides,
        };

        conn.writer.write_value(&Operation::SetOptions).await?;
        conn.writer.write_value(&settings).await?;
        conn.writer.flush().await?;
        conn.read_stderr_until_last().await?;

        Ok(Self {
            conn: Mutex::new(conn),
            daemon_version,
            trusted,
        })
    }

    pub fn daemon_version(&self) -> Option<&str> {
        self.daemon_version.as_deref()
    }

    pub fn trusted(&self) -> u64 {
        self.trusted
    }

    pub async fn query_path_from_hash_part(&self, digest: &[u8; 20]) -> io::Result<Option<StorePath>> {
        let hash_part = nix_compat::nixbase32::encode(digest);
        let mut c = self.conn.lock().await;
        c.writer
            .write_value(&Operation::QueryPathFromHashPart)
            .await?;
        c.writer.write_slice(hash_part.as_bytes()).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let raw: String = c.reader.read_value().await?;
        if raw.is_empty() {
            return Ok(None);
        }
        StorePath::from_absolute_path(raw.as_bytes())
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub async fn query_valid_paths(
        &self,
        paths: &[StorePath],
        substitute: bool,
    ) -> io::Result<Vec<StorePath>> {
        let req = QueryValidPaths {
            paths: paths.to_vec(),
            substitute,
        };
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::QueryValidPaths).await?;
        c.writer.write_value(&req).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<Vec<StorePath>>().await
    }

    pub async fn is_valid_path(&self, path: &StorePath) -> io::Result<bool> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::IsValidPath).await?;
        c.writer.write_value(path).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<bool>().await
    }

    pub async fn query_path_info(&self, path: &StorePath) -> io::Result<Option<UnkeyedValidPathInfo>> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::QueryPathInfo).await?;
        c.writer.write_value(path).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let valid: bool = c.reader.read_value().await?;
        if valid {
            Ok(Some(c.reader.read_value::<UnkeyedValidPathInfo>().await?))
        } else {
            Ok(None)
        }
    }

    pub async fn add_text_to_store(
        &self,
        suffix: &str,
        text: &[u8],
        refs: &[StorePath],
    ) -> io::Result<StorePath> {
        let mut c = self.conn.lock().await;
        let refs_vec: Vec<StorePath> = refs.to_vec();
        if c.version.minor() >= 25 {
            c.writer.write_value(&Operation::AddToStore).await?;
            c.writer.write_slice(suffix.as_bytes()).await?;
            c.writer.write_slice(b"text:sha256").await?;
            c.writer.write_value(&refs_vec).await?;
            c.writer.write_value(&false).await?; // repair
            let mut cursor = std::io::Cursor::new(text);
            c.write_framed_stream(&mut cursor).await?;
            c.read_stderr_until_last().await?;
            let vpi: ValidPathInfo = c.reader.read_value().await?;
            return Ok(vpi.path);
        }
        c.writer.write_value(&Operation::AddTextToStore).await?;
        c.writer.write_slice(suffix.as_bytes()).await?;
        c.writer.write_slice(text).await?;
        c.writer.write_value(&refs_vec).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<StorePath>().await
    }

    pub async fn add_to_store_framed<R>(
        &self,
        name: &str,
        cam_str: &str,
        refs: &[StorePath],
        nar_reader: &mut R,
    ) -> io::Result<ValidPathInfo>
    where
        R: AsyncRead + Unpin,
    {
        let mut c = self.conn.lock().await;
        let refs_vec: Vec<StorePath> = refs.to_vec();
        c.writer.write_value(&Operation::AddToStore).await?;
        c.writer.write_slice(name.as_bytes()).await?;
        c.writer.write_slice(cam_str.as_bytes()).await?;
        c.writer.write_value(&refs_vec).await?;
        c.writer.write_value(&false).await?; // repair
        c.write_framed_stream(nar_reader).await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<ValidPathInfo>().await
    }

    pub async fn add_to_store_nar<R>(
        &self,
        info: &ValidPathInfo,
        nar_reader: &mut R,
    ) -> io::Result<()>
    where
        R: AsyncRead + Unpin,
    {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::AddToStoreNar).await?;
        c.writer.write_value(info).await?;
        c.writer.write_value(&false).await?; // repair
        c.writer.write_value(&false).await?; // dont_check_sigs
        c.write_framed_stream(nar_reader).await?;
        c.read_stderr_until_last().await
    }

    pub async fn build_paths(&self, paths: &[DerivedPath], mode: BuildMode) -> io::Result<()> {
        let mut c = self.conn.lock().await;
        let paths_vec: Vec<DerivedPath> = paths.to_vec();
        c.writer.write_value(&Operation::BuildPaths).await?;
        c.writer.write_value(&paths_vec).await?;
        c.writer.write_value(&mode).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let ok = c.reader.read_number().await?;
        if ok == 0 {
            return Err(io::Error::other("nix-daemon BuildPaths failed (status 0)"));
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn build_paths_with_results(
        &self,
        paths: &[DerivedPath],
        mode: BuildMode,
    ) -> io::Result<Vec<KeyedBuildResult>> {
        let mut c = self.conn.lock().await;
        let paths_vec: Vec<DerivedPath> = paths.to_vec();
        c.writer
            .write_value(&Operation::BuildPathsWithResults)
            .await?;
        c.writer.write_value(&paths_vec).await?;
        c.writer.write_value(&mode).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<Vec<KeyedBuildResult>>().await
    }

    pub async fn ensure_path(&self, path: &StorePath) -> io::Result<()> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::EnsurePath).await?;
        c.writer.write_value(path).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let _ok = c.reader.read_number().await?;
        Ok(())
    }

    pub async fn add_indirect_root(&self, abs_link_path: &Path) -> io::Result<()> {
        let mut c = self.conn.lock().await;
        let s = abs_link_path.to_string_lossy();
        c.writer.write_value(&Operation::AddIndirectRoot).await?;
        c.writer.write_slice(s.as_bytes()).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let _ok = c.reader.read_number().await?;
        Ok(())
    }

    pub async fn query_missing(&self, paths: &[DerivedPath]) -> io::Result<QueryMissingResult> {
        let mut c = self.conn.lock().await;
        let paths_vec: Vec<DerivedPath> = paths.to_vec();
        c.writer.write_value(&Operation::QueryMissing).await?;
        c.writer.write_value(&paths_vec).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<QueryMissingResult>().await
    }

    pub async fn query_derivation_output_map(
        &self,
        drv_path: &StorePath,
    ) -> io::Result<BTreeMap<OutputName, Option<StorePath>>> {
        let mut c = self.conn.lock().await;
        c.writer
            .write_value(&Operation::QueryDerivationOutputMap)
            .await?;
        c.writer.write_value(drv_path).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader
            .read_value::<BTreeMap<OutputName, Option<StorePath>>>()
            .await
    }

    pub async fn collect_garbage(
        &self,
        action: u64,
        paths_to_delete: Vec<StorePath>,
        max_freed: u64,
    ) -> io::Result<CollectGarbageResponse> {
        let mut c = self.conn.lock().await;
        let req = CollectGarbageRequest {
            action,
            paths_to_delete,
            ignore_liveness: false,
            max_freed,
            reserved1: IgnoredZero,
            reserved2: IgnoredZero,
            reserved3: IgnoredZero,
        };
        c.writer.write_value(&Operation::CollectGarbage).await?;
        c.writer.write_value(&req).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<CollectGarbageResponse>().await
    }

    pub async fn optimise_store(&self) -> io::Result<()> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::OptimiseStore).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let _ok = c.reader.read_number().await?;
        Ok(())
    }

    pub async fn verify_store(&self, check_contents: bool, repair: bool) -> io::Result<bool> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::VerifyStore).await?;
        c.writer.write_value(&check_contents).await?;
        c.writer.write_value(&repair).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        c.reader.read_value::<bool>().await
    }

    pub async fn ingest_nar_from_path(
        &self,
        path: &StorePath,
        nar_size: u64,
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
    ) -> io::Result<(Node, [u8; 32], u64)> {
        let mut c = self.conn.lock().await;
        c.writer.write_value(&Operation::NarFromPath).await?;
        c.writer.write_value(path).await?;
        c.writer.flush().await?;
        c.read_stderr_until_last().await?;
        let mut limited = (&mut c.reader).take(nar_size);
        let (node, sha256, read_size) = snix_store::nar::ingest_nar_and_hash(
            blob_engine,
            directory_service,
            &mut limited,
            &None,
        )
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;
        let mut drain = tokio::io::sink();
        tokio::io::copy(&mut limited, &mut drain).await?;
        Ok((node, sha256, read_size))
    }
}

const MAX_DAEMON_PATH_INFO_CACHE: usize = 64;
const MAX_DAEMON_META_CACHE: usize = 4096;

/// [`PathInfoService`] delegating reads and store writes through a live [`DaemonClient`]
/// while lazily falling back to scanning `store_dir` when SQLite `?immutable=1` misses
/// uncheckpointed WAL entries.
pub struct DaemonPathInfoService {
    daemon: Arc<DaemonClient>,
    local_store: Arc<LocalNixStore>,
    blob_engine: Arc<dyn BlobEngine>,
    directory_service: Arc<dyn DirectoryService>,
    cache: parking_lot::Mutex<LruCache<[u8; 20], PathInfo>>,
    meta_cache: parking_lot::Mutex<LruCache<[u8; 20], PathMetadata>>,
    disk_index: RwLock<Option<HashMap<[u8; 20], StorePath>>>,
}

impl DaemonPathInfoService {
    pub fn new(
        daemon: Arc<DaemonClient>,
        local_store: Arc<LocalNixStore>,
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
    ) -> Self {
        Self {
            daemon,
            local_store,
            blob_engine,
            directory_service,
            cache: parking_lot::Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_DAEMON_PATH_INFO_CACHE).unwrap(),
            )),
            meta_cache: parking_lot::Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_DAEMON_META_CACHE).unwrap(),
            )),
            disk_index: RwLock::new(None),
        }
    }

    fn insert_cache(&self, pi: PathInfo) {
        self.insert_meta_cache(pi.metadata());
        self.cache.lock().put(*pi.store_path.digest(), pi);
    }

    fn insert_meta_cache(&self, meta: PathMetadata) {
        self.meta_cache.lock().put(*meta.store_path.digest(), meta);
    }

    fn resolve_store_path_from_disk_index(&self, digest: &[u8; 20], force_rescan: bool) -> Option<StorePath> {
        if !force_rescan
            && let Some(ref map) = *self.disk_index.read()
        {
            return map.get(digest).cloned();
        }
        let mut map = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(self.local_store.store_dir()) {
            for entry in rd.flatten() {
                let fname = entry.file_name();
                let bytes = fname.as_encoded_bytes();
                if bytes.len() > 33
                    && bytes[32] == b'-'
                    && let Ok(sp) = StorePath::from_bytes(bytes)
                {
                    map.insert(*sp.digest(), sp);
                }
            }
        }
        let found = map.get(digest).cloned();
        *self.disk_index.write() = Some(map);
        found
    }

    async fn resolve_candidate_store_path(&self, digest: [u8; 20]) -> io::Result<Option<StorePath>> {
        if let Ok(opt_sp) = self.daemon.query_path_from_hash_part(&digest).await {
            return Ok(opt_sp);
        }
        if let Some(rec) = self.local_store.db.query_path_from_hash_part(&digest)? {
            return Ok(Some(rec.store_path));
        }
        if let Some(sp) = self.resolve_store_path_from_disk_index(&digest, false) {
            return Ok(Some(sp));
        }
        Ok(self.resolve_store_path_from_disk_index(&digest, true))
    }

    async fn read_regular_file_bytes(&self, node: &Node, mode_label: &str) -> Result<Vec<u8>, PathInfoError> {
        let Node::File { digest, size, .. } = node else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{mode_label} store path must be a regular file"),
            )
            .into());
        };
        let mut r = self
            .blob_engine
            .open_read(digest, Some(*size))
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "blob missing"))?;
        let mut bytes = Vec::with_capacity(*size as usize);
        tokio::io::AsyncReadExt::read_to_end(&mut r, &mut bytes).await?;
        Ok(bytes)
    }

    async fn build_path_info_from_daemon(
        &self,
        sp: StorePath,
    ) -> Result<Option<PathInfo>, PathInfoError> {
        let Some(info) = self
            .daemon
            .query_path_info(&sp)
            .await
            .map_err(PathInfoError::from)?
        else {
            return Ok(None);
        };
        let disk_path = self.local_store.real_path(&sp);
        let node = if disk_path.exists() || disk_path.is_symlink() {
            snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                self.blob_engine.clone(),
                self.directory_service.clone(),
                &disk_path,
                None,
            )
            .await
            .map_err(|e| io::Error::other(e.to_string()))?
        } else {
            let (node, nar_sha256, nar_size) = self
                .daemon
                .ingest_nar_from_path(
                    &sp,
                    info.nar_size,
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                )
                .await
                .map_err(PathInfoError::from)?;
            if nar_size != info.nar_size || nar_sha256 != *info.nar_hash {
                return Err(PathInfoError::from(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "NarFromPath hash/size mismatch for '{}'",
                        sp.to_absolute_path()
                    ),
                )));
            }
            node
        };

        let pi = PathInfo {
            store_path: sp,
            node,
            references: info.references,
            nar_size: info.nar_size,
            nar_sha256: *info.nar_hash,
            signatures: info.signatures,
            deriver: info.deriver,
            ca: info.ca,
        };
        self.insert_cache(pi.clone());
        Ok(Some(pi))
    }
}

#[async_trait]
impl PathInfoService for DaemonPathInfoService {
    async fn get(&self, digest: [u8; 20]) -> Result<Option<PathInfo>, PathInfoError> {
        if let Some(cached) = self.cache.lock().get(&digest).cloned() {
            return Ok(Some(cached));
        }
        let Some(sp) = self.resolve_candidate_store_path(digest).await? else {
            return Ok(None);
        };
        self.build_path_info_from_daemon(sp).await
    }

    async fn get_metadata(&self, digest: [u8; 20]) -> Result<Option<PathMetadata>, PathInfoError> {
        if let Some(cached) = self.meta_cache.lock().get(&digest).cloned() {
            return Ok(Some(cached));
        }
        if let Some(cached) = self.cache.lock().get(&digest).cloned() {
            return Ok(Some(cached.metadata()));
        }
        let Some(sp) = self.resolve_candidate_store_path(digest).await? else {
            return Ok(None);
        };
        let Some(info) = self
            .daemon
            .query_path_info(&sp)
            .await
            .map_err(PathInfoError::from)?
        else {
            return Ok(None);
        };
        let meta = PathMetadata {
            store_path: sp,
            references: info.references,
            nar_size: info.nar_size,
            nar_sha256: *info.nar_hash,
            signatures: info.signatures,
            deriver: info.deriver,
            ca: info.ca,
        };
        self.insert_meta_cache(meta.clone());
        Ok(Some(meta))
    }

    async fn has(&self, digest: [u8; 20]) -> Result<bool, PathInfoError> {
        if self.meta_cache.lock().contains(&digest) || self.cache.lock().contains(&digest) {
            return Ok(true);
        }
        if let Ok(opt) = self.daemon.query_path_from_hash_part(&digest).await {
            return Ok(opt.is_some());
        }
        let Some(sp) = self.resolve_candidate_store_path(digest).await? else {
            return Ok(false);
        };
        self.daemon
            .is_valid_path(&sp)
            .await
            .map_err(PathInfoError::from)
    }

    fn local_store_dir(&self) -> Option<PathBuf> {
        Some(self.local_store.store_dir().to_path_buf())
    }

    async fn put_from_disk(
        &self,
        meta: PathMetadata,
        src_path: PathBuf,
        _mode: DiskTransferMode,
    ) -> Result<Option<PathMetadata>, PathInfoError> {
        if self
            .daemon
            .is_valid_path(&meta.store_path)
            .await
            .map_err(PathInfoError::from)?
        {
            self.insert_meta_cache(meta.clone());
            if let Some(ref mut map) = *self.disk_index.write() {
                map.insert(*meta.store_path.digest(), meta.store_path.clone());
            }
            return Ok(Some(meta));
        }

        let name: &str = meta.store_path.name().as_ref();
        if meta.store_path.name().is_drv() || matches!(meta.ca, Some(CAHash::Text(_))) {
            let bytes = tokio::fs::read(&src_path).await?;
            self.daemon
                .add_text_to_store(name, &bytes, &meta.references)
                .await
                .map_err(PathInfoError::from)?;
        } else if let Some(CAHash::Flat(h)) = &meta.ca {
            let cam_str = format!("fixed:{}", h.algo());
            let mut file = tokio::fs::File::open(&src_path).await?;
            self.daemon
                .add_to_store_framed(name, &cam_str, &meta.references, &mut file)
                .await
                .map_err(PathInfoError::from)?;
        } else {
            let mut nar_reader = stream_disk_path_as_nar(src_path)?;
            match &meta.ca {
                Some(CAHash::Nar(h)) => {
                    let cam_str = format!("fixed:r:{}", h.algo());
                    self.daemon
                        .add_to_store_framed(
                            name,
                            &cam_str,
                            &meta.references,
                            &mut nar_reader,
                        )
                        .await
                        .map_err(PathInfoError::from)?;
                }
                Some(CAHash::Git(h)) => {
                    let cam_str = format!("fixed:git:{}", h.algo());
                    self.daemon
                        .add_to_store_framed(
                            name,
                            &cam_str,
                            &meta.references,
                            &mut nar_reader,
                        )
                        .await
                        .map_err(PathInfoError::from)?;
                }
                _ => {
                    let vpi = ValidPathInfo {
                        path: meta.store_path.clone(),
                        info: UnkeyedValidPathInfo {
                            deriver: meta.deriver.clone(),
                            nar_hash: NarHash::from_digest(meta.nar_sha256),
                            references: meta.references.clone(),
                            registration_time: 0,
                            nar_size: meta.nar_size,
                            ultimate: true,
                            signatures: meta.signatures.clone(),
                            ca: meta.ca.clone(),
                        },
                    };
                    self.daemon
                        .add_to_store_nar(&vpi, &mut nar_reader)
                        .await
                        .map_err(PathInfoError::from)?;
                }
            }
        }

        let sp = meta.store_path.clone();
        self.insert_meta_cache(meta.clone());
        if let Some(ref mut map) = *self.disk_index.write() {
            map.insert(*sp.digest(), sp);
        }
        Ok(Some(meta))
    }

    async fn put(&self, path_info: PathInfo) -> Result<PathInfo, PathInfoError> {
        if self
            .daemon
            .is_valid_path(&path_info.store_path)
            .await
            .map_err(PathInfoError::from)?
        {
            self.insert_cache(path_info.clone());
            return Ok(path_info);
        }

        if path_info.store_path.name().is_drv()
            || matches!(path_info.ca, Some(CAHash::Text(_)))
        {
            let bytes = self
                .read_regular_file_bytes(&path_info.node, "text/derivation")
                .await?;
            let name: &str = path_info.store_path.name().as_ref();
            self.daemon
                .add_text_to_store(name, &bytes, &path_info.references)
                .await
                .map_err(PathInfoError::from)?;
        } else if let Some(CAHash::Flat(h)) = &path_info.ca {
            let cam_str = format!("fixed:{}", h.algo());
            let bytes = self
                .read_regular_file_bytes(&path_info.node, "flat")
                .await?;
            let name: &str = path_info.store_path.name().as_ref();
            let mut cursor = std::io::Cursor::new(bytes);
            self.daemon
                .add_to_store_framed(
                    name,
                    &cam_str,
                    &path_info.references,
                    &mut cursor,
                )
                .await
                .map_err(PathInfoError::from)?;
        } else {
            let mut nar_reader = snix_store::nar::Reader::new(
                &path_info.node,
                self.blob_engine.clone(),
                self.directory_service.clone(),
            )
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;

            match &path_info.ca {
                Some(CAHash::Nar(h)) => {
                    let cam_str = format!("fixed:r:{}", h.algo());
                    let name: &str = path_info.store_path.name().as_ref();
                    self.daemon
                        .add_to_store_framed(
                            name,
                            &cam_str,
                            &path_info.references,
                            &mut nar_reader,
                        )
                        .await
                        .map_err(PathInfoError::from)?;
                }
                Some(CAHash::Git(h)) => {
                    let cam_str = format!("fixed:git:{}", h.algo());
                    let name: &str = path_info.store_path.name().as_ref();
                    self.daemon
                        .add_to_store_framed(
                            name,
                            &cam_str,
                            &path_info.references,
                            &mut nar_reader,
                        )
                        .await
                        .map_err(PathInfoError::from)?;
                }
                _ => {
                    let vpi = ValidPathInfo {
                        path: path_info.store_path.clone(),
                        info: UnkeyedValidPathInfo {
                            deriver: path_info.deriver.clone(),
                            nar_hash: NarHash::from_digest(path_info.nar_sha256),
                            references: path_info.references.clone(),
                            registration_time: 0,
                            nar_size: path_info.nar_size,
                            ultimate: true,
                            signatures: path_info.signatures.clone(),
                            ca: path_info.ca.clone(),
                        },
                    };
                    self.daemon
                        .add_to_store_nar(&vpi, &mut nar_reader)
                        .await
                        .map_err(PathInfoError::from)?;
                }
            }
        }

        let sp = path_info.store_path.clone();
        self.insert_cache(path_info.clone());
        if let Some(ref mut map) = *self.disk_index.write() {
            map.insert(*sp.digest(), sp);
        }
        Ok(path_info)
    }

    fn list(&self) -> BoxStream<'static, Result<PathInfo, PathInfoError>> {
        self.local_store.list()
    }
}
