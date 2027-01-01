use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use data_encoding::HEXLOWER;
use futures::{StreamExt, stream::FuturesUnordered};
use lru::LruCache;
use nix_compat::{
    nixhash::{CAHash, CAHashMode, HashAlgo, NixHash, NixHashDigester, Sha256Digester, copy_buf_hashed},
    store_path::{StorePath, StorePathName, StorePathRef, build_ca_path},
};
use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::{
    decompression::DecompressedReader,
    nar::{DiskExtraHash, NarCalculationService, NarIngestionError, extract_nar_to_disk_and_hash, scan_and_hash_path},
    path_info::{DiskTransferMode, PathMetadata},
    pathinfoservice::{PathInfo, PathInfoService},
};
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::io::{InspectReader, InspectWriter};
use tracing::{Span, instrument, warn};
use tracing_indicatif::span_ext::IndicatifSpanExt;
use url::Url;

struct NarInFlightGuard<'a> {
    map: &'a parking_lot::Mutex<std::collections::HashMap<StorePath, tokio::sync::watch::Sender<bool>>>,
    key: StorePath,
    tx: tokio::sync::watch::Sender<bool>,
}

impl Drop for NarInFlightGuard<'_> {
    fn drop(&mut self) {
        self.map.lock().remove(&self.key);
        let _ = self.tx.send(true);
    }
}

struct WatchInFlightGuard<'a, K: Eq + std::hash::Hash, V> {
    map: &'a parking_lot::Mutex<
        std::collections::HashMap<K, tokio::sync::watch::Sender<Option<V>>>,
    >,
    key: K,
    tx: tokio::sync::watch::Sender<Option<V>>,
}

impl<K: Eq + std::hash::Hash, V> Drop for WatchInFlightGuard<'_, K, V> {
    fn drop(&mut self) {
        self.map.lock().remove(&self.key);
    }
}

mod error;
pub mod git;
pub use error::FetcherError;
pub use git::{GitFetchArgs, GitFetchResult, format_nix_timestamp};

/// Representing options for doing a fetch.
#[derive(Clone, Eq, PartialEq)]
pub enum Fetch {
    /// Fetch a literal file from the given URL,
    /// with an optional expected hash.
    URL {
        /// The URL to fetch from.
        url: Url,
        /// The expected hash of the file.
        exp_hash: Option<NixHash>,
    },

    /// Fetch a tarball from the given URL and unpack.
    /// The file must be a tape archive (.tar), optionally compressed with gzip,
    /// bzip2 or xz.
    /// The top-level path component of the files in the tarball is removed,
    /// so it is best if the tarball contains a single directory at top level.
    /// Optionally, a sha256 digest can be provided to verify the unpacked
    /// contents against.
    Tarball {
        /// The URL to fetch from.
        url: Url,
        /// The expected hash of the contents, as NAR.
        exp_nar_sha256: Option<[u8; 32]>,
    },

    /// Fetch a NAR file from the given URL and unpack.
    /// The file can optionally be compressed.
    NAR {
        /// The URL to fetch from.
        url: Url,
        /// The expected hash of the NAR representation.
        /// This unfortunately supports more than sha256.
        hash: NixHash,
    },

    /// Fetches a file at a URL, makes it the store path root node,
    /// but executable.
    /// Used by <nix/fetchurl.nix>, with `executable = true;`.
    /// The expected hash is over the NAR representation, but can be not SHA256:
    /// ```nix
    /// (import <nix/fetchurl.nix> { url = "https://cache.nixos.org/nar/0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz"; hash = "sha1-NKNeU1csW5YJ4lCeWH3Z/apppNU="; executable = true; })
    /// ```
    Executable {
        /// The URL to fetch from.
        url: Url,
        /// The expected hash of the NAR representation.
        /// This unfortunately supports more than sha256.
        hash: NixHash,
    },

    /// Fetch a Git repository, exporting its contents as a NAR-addressed store path.
    Git(GitFetchArgs),
}

// Drops potentially sensitive username and password from a URL.
fn redact_url(url: &Url) -> Url {
    let mut url = url.to_owned();
    if !url.username().is_empty() {
        let _ = url.set_username("redacted");
    }

    if url.password().is_some() {
        let _ = url.set_password(Some("redacted"));
    }

    url
}

impl std::fmt::Debug for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fetch::URL { url, exp_hash } => {
                let url = redact_url(url);
                if let Some(exp_hash) = exp_hash {
                    write!(f, "URL [url: {}, exp_hash: Some({})]", url, exp_hash)
                } else {
                    write!(f, "URL [url: {}, exp_hash: None]", url)
                }
            }
            Fetch::Tarball {
                url,
                exp_nar_sha256,
            } => {
                let url = redact_url(url);
                if let Some(exp_nar_sha256) = exp_nar_sha256 {
                    write!(
                        f,
                        "Tarball [url: {}, exp_nar_sha256: Some({})]",
                        url,
                        NixHash::Sha256(*exp_nar_sha256)
                    )
                } else {
                    write!(f, "Tarball [url: {url}, exp_hash: None]")
                }
            }
            Fetch::NAR { url, hash } => {
                let url = redact_url(url);
                write!(f, "NAR [url: {}, hash: {}]", url, hash)
            }
            Fetch::Executable { url, hash } => {
                let url = redact_url(url);
                write!(f, "Executable [url: {}, hash: {}]", url, hash)
            }
            Fetch::Git(args) => {
                write!(
                    f,
                    "Git [url: {}, rev: {:?}, ref: {:?}]",
                    args.url, args.rev, args.r#ref
                )
            }
        }
    }
}

impl Fetch {
    /// If the [Fetch] contains an expected hash upfront, returns the resulting
    /// store path.
    /// This doesn't do any fetching.
    pub fn store_path<'a>(&self, name: &'a StorePathName) -> Option<StorePathRef<'a>> {
        let ca_hash = match self {
            Fetch::URL {
                exp_hash: Some(exp_hash),
                ..
            } => CAHash::Flat(exp_hash.clone()),

            Fetch::Tarball {
                exp_nar_sha256: Some(exp_nar_sha256),
                ..
            } => CAHash::Nar(NixHash::Sha256(*exp_nar_sha256)),

            Fetch::NAR { hash, .. } | Fetch::Executable { hash, .. } => {
                CAHash::Nar(hash.to_owned())
            }

            Fetch::Git(GitFetchArgs {
                exp_nar_sha256: Some(exp_nar_sha256),
                ..
            }) => CAHash::Nar(NixHash::Sha256(*exp_nar_sha256)),

            // everything else
            Fetch::URL { exp_hash: None, .. }
            | Fetch::Tarball {
                exp_nar_sha256: None,
                ..
            }
            | Fetch::Git(GitFetchArgs {
                exp_nar_sha256: None,
                ..
            }) => return None,
        };

        // calculate the store path of this fetch
        Some(build_ca_path(
            name,
            ca_hash.mode() == CAHashMode::Nar,
            &ca_hash.hash(),
            [],
            false,
        ))
    }
}

const MAX_NARINFO_CACHE_ENTRIES: usize = 65_536;
const NARINFO_LOOKUPS_CONCURRENCY: usize = 64;
const NAR_DOWNLOAD_CONCURRENCY: usize = 12;
const DEFAULT_HTTP_CONNECTIONS: usize = 25;
const MAX_HTTP_CONNECTIONS: usize = 64;
const GITHUB_MANIFEST_SUCCESS_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const GITHUB_MANIFEST_FAILURE_TTL: std::time::Duration = std::time::Duration::from_secs(15);

type NarInfoInFlightResult = Result<PendingNarInfo, (std::io::ErrorKind, String)>;
type ManifestHashes = std::sync::Arc<std::collections::HashSet<[u8; 20]>>;

#[derive(Clone)]
struct ManifestCacheEntry {
    hashes: Option<ManifestHashes>,
    fetched_at: std::time::Instant,
}

fn is_github_release_substituter(sub: &Url) -> bool {
    matches!(sub.scheme(), "http" | "https")
        && sub
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
        && sub.path().contains("/releases/download/")
}

fn parse_cache_manifest_hashes(text: &str) -> Option<std::collections::HashSet<[u8; 20]>> {
    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let entries = val.get("entries")?.as_object()?;
    if entries.is_empty() {
        return None;
    }
    let mut hashes = std::collections::HashSet::with_capacity(entries.len());
    for key in entries.keys() {
        let digest = nix_compat::nixbase32::decode_fixed::<20>(key.as_bytes()).ok()?;
        hashes.insert(digest);
    }
    Some(hashes)
}

fn fetcher_error_to_kind_msg(err: &FetcherError) -> (std::io::ErrorKind, String) {
    match err {
        FetcherError::Io(ioe) => (ioe.kind(), err.to_string()),
        FetcherError::Http(e) => {
            let kind = if e.is_timeout() {
                std::io::ErrorKind::TimedOut
            } else if e.is_connect() || e.is_body() || e.is_request() {
                std::io::ErrorKind::ConnectionReset
            } else {
                std::io::ErrorKind::Other
            };
            (kind, err.to_string())
        }
        _ => (std::io::ErrorKind::Other, err.to_string()),
    }
}

/// Knows how to fetch a given [Fetch].
pub struct Fetcher<BE, DS, PS, NS> {
    http_client: reqwest::Client,
    blob_engine: BE,
    directory_service: DS,
    path_info_service: PS,
    nar_calculation_service: NS,
    hashed_mirrors: Vec<Url>,
    narinfo_negative_cache:
        parking_lot::Mutex<LruCache<(String, [u8; 20]), std::time::Instant>>,
    narinfo_positive_cache: parking_lot::Mutex<LruCache<(String, [u8; 20]), PendingNarInfo>>,
    narinfo_negative_ttl: parking_lot::RwLock<std::time::Duration>,
    http_connections: parking_lot::RwLock<usize>,
    host_semaphores:
        parking_lot::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Semaphore>>>,
    in_flight_narinfos: parking_lot::Mutex<
        std::collections::HashMap<
            (String, [u8; 20]),
            tokio::sync::watch::Sender<Option<NarInfoInFlightResult>>,
        >,
    >,
    github_manifest_cache: parking_lot::Mutex<std::collections::HashMap<String, ManifestCacheEntry>>,
    github_manifest_in_flight: parking_lot::Mutex<
        std::collections::HashMap<String, tokio::sync::watch::Sender<Option<Option<ManifestHashes>>>>,
    >,
    in_flight_nar_downloads:
        parking_lot::Mutex<std::collections::HashMap<StorePath, tokio::sync::watch::Sender<bool>>>,
}

impl<BE, DS, PS, NS> Fetcher<BE, DS, PS, NS> {
    pub fn new(
        blob_engine: BE,
        directory_service: DS,
        path_info_service: PS,
        nar_calculation_service: NS,
        hashed_mirrors: Vec<Url>,
    ) -> Self {
        let configure = |b: reqwest::ClientBuilder| {
            b.user_agent(crate::USER_AGENT)
                .connect_timeout(std::time::Duration::from_secs(15))
                .pool_idle_timeout(std::time::Duration::from_secs(60))
                .pool_max_idle_per_host(64)
        };
        let cap = NonZeroUsize::new(MAX_NARINFO_CACHE_ENTRIES).unwrap();
        Self {
            http_client: configure(reqwest::Client::builder())
                .build()
                .or_else(|_| {
                    configure(reqwest::Client::builder())
                        .tls_certs_only(std::iter::empty())
                        .build()
                })
                .expect("Client::new()"),
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            hashed_mirrors,
            narinfo_negative_cache: parking_lot::Mutex::new(LruCache::new(cap)),
            narinfo_positive_cache: parking_lot::Mutex::new(LruCache::new(cap)),
            narinfo_negative_ttl: parking_lot::RwLock::new(std::time::Duration::from_secs(3600)),
            http_connections: parking_lot::RwLock::new(DEFAULT_HTTP_CONNECTIONS),
            host_semaphores: parking_lot::Mutex::new(std::collections::HashMap::new()),
            in_flight_narinfos: parking_lot::Mutex::new(std::collections::HashMap::new()),
            github_manifest_cache: parking_lot::Mutex::new(std::collections::HashMap::new()),
            github_manifest_in_flight: parking_lot::Mutex::new(std::collections::HashMap::new()),
            in_flight_nar_downloads: parking_lot::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Configure how long negative (404) `.narinfo` results stay cached.
    /// Passing `Duration::ZERO` disables negative caching and clears existing entries.
    pub fn set_narinfo_negative_ttl(&self, ttl: std::time::Duration) {
        *self.narinfo_negative_ttl.write() = ttl;
        if ttl.is_zero() {
            self.narinfo_negative_cache.lock().clear();
            self.github_manifest_cache.lock().clear();
        }
    }

    /// Configure maximum concurrent HTTP connections per host (`0` selects `MAX_HTTP_CONNECTIONS`).
    pub fn set_http_connections(&self, connections: usize) {
        let clamped = if connections == 0 {
            MAX_HTTP_CONNECTIONS
        } else {
            connections.clamp(1, MAX_HTTP_CONNECTIONS)
        };
        let mut cur = self.http_connections.write();
        if *cur != clamped {
            *cur = clamped;
            self.host_semaphores.lock().clear();
        }
    }

    async fn acquire_host_permit(&self, url: &Url) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        let limit = *self.http_connections.read();
        let sem = {
            let mut map = self.host_semaphores.lock();
            std::sync::Arc::clone(
                map.entry(host)
                    .or_insert_with(|| std::sync::Arc::new(tokio::sync::Semaphore::new(limit))),
            )
        };
        sem.acquire_owned().await.ok()
    }

    /// Downloads single url and returns its reader together with known byte length (when available).
    ///
    /// Returns an error on any IO failures and if http response status is not 200.
    async fn do_download_with_len(
        &self,
        url: Url,
    ) -> Result<(Box<dyn AsyncBufRead + Unpin + Send>, Option<u64>), FetcherError> {
        let span = Span::current();
        match url.scheme() {
            "file" => {
                let f = tokio::fs::File::open(url.to_file_path().map_err(|_| {
                    // "Returns Err if the host is neither empty nor "localhost"
                    // (except on Windows, where file: URLs may have a non-local host)"
                    FetcherError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid host for file:// scheme",
                    ))
                })?)
                .await?;

                let len = f.metadata().await?.len();
                span.pb_set_length(len);
                span.pb_set_style(&snix_tracing::PB_TRANSFER_STYLE);
                span.pb_start();
                Ok((
                    Box::new(tokio::io::BufReader::new(InspectReader::new(
                        f,
                        move |d| {
                            span.pb_inc(d.len() as u64);
                        },
                    ))),
                    Some(len),
                ))
            }
            _ => {
                let resp = self.http_client.get(url.clone()).send().await?;
                if !resp.status().is_success() {
                    use reqwest::StatusCode;
                    use std::io::ErrorKind;
                    let status = resp.status();
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let rate_limited_403 = status == StatusCode::FORBIDDEN
                        && (retry_after.is_some()
                            || resp
                                .headers()
                                .get("x-ratelimit-remaining")
                                .and_then(|v| v.to_str().ok())
                                .map(|v| v.trim() == "0")
                                .unwrap_or(false));
                    let kind = match status {
                        StatusCode::BAD_REQUEST
                        | StatusCode::NOT_ACCEPTABLE
                        | StatusCode::URI_TOO_LONG => ErrorKind::InvalidData,
                        StatusCode::FORBIDDEN => {
                            if rate_limited_403 {
                                ErrorKind::QuotaExceeded
                            } else {
                                ErrorKind::PermissionDenied
                            }
                        }
                        StatusCode::UNAUTHORIZED
                        | StatusCode::NETWORK_AUTHENTICATION_REQUIRED => {
                            ErrorKind::PermissionDenied
                        }
                        StatusCode::NOT_FOUND | StatusCode::GONE => ErrorKind::NotFound,
                        StatusCode::METHOD_NOT_ALLOWED => ErrorKind::Unsupported,
                        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                            ErrorKind::TimedOut
                        }
                        StatusCode::TOO_MANY_REQUESTS => ErrorKind::QuotaExceeded,
                        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => {
                            ErrorKind::ResourceBusy
                        }
                        _ => ErrorKind::Other,
                    };
                    let detail = match retry_after {
                        Some(ra) => {
                            format!("unable to download '{}': {} (retry-after: {})", url, status, ra)
                        }
                        None => format!("unable to download '{}': {}", url, status),
                    };
                    return Err(FetcherError::Io(std::io::Error::new(kind, detail)));
                }

                let content_length = resp.content_length();
                if let Some(content_length) = content_length {
                    span.pb_set_length(content_length);
                    span.pb_set_style(&snix_tracing::PB_TRANSFER_STYLE);
                } else {
                    span.pb_set_style(&snix_tracing::PB_TRANSFER_STYLE);
                }
                span.pb_start();

                use futures::TryStreamExt;
                Ok((
                    Box::new(tokio_util::io::StreamReader::new(
                        resp.bytes_stream()
                            .inspect_ok(move |d| {
                                span.pb_inc(d.len() as u64);
                            })
                            .map_err(|e| {
                                let e = e.without_url();
                                warn!(%e, "failed to get response body");
                                std::io::Error::new(std::io::ErrorKind::BrokenPipe, e)
                            }),
                    )),
                    content_length,
                ))
            }
        }
    }

    /// Downloads single url.
    ///
    /// Returns an error on any IO failures and if http response status is not 200.
    async fn do_download(
        &self,
        url: Url,
    ) -> Result<Box<dyn AsyncBufRead + Unpin + Send>, FetcherError> {
        Ok(self.do_download_with_len(url).await?.0)
    }

    async fn download_with_len(
        &self,
        url: Url,
        exp_hash: Option<&NixHash>,
    ) -> Result<(Box<dyn AsyncBufRead + Unpin + Send>, Option<u64>), FetcherError> {
        let span = Span::current();
        span.pb_set_message(&format!("📡Fetching {}", redact_url(&url)));
        if let Some(hash) = exp_hash {
            let urls = self.hashed_mirrors.iter().map(|u| {
                u.join(&format!(
                    "{}/{}",
                    hash.algo(),
                    HEXLOWER.encode(hash.digest_as_bytes())
                ))
                .expect("Snix bug!")
            });
            for mirror_url in urls {
                if let Ok(result) = self.do_download_with_len(mirror_url).await {
                    return Ok(result);
                }
            }
        }
        self.do_download_with_len(url).await
    }

    /// Constructs a HTTP request to the passed URL, and returns a AsyncReadBuf to it.
    /// In case the URI uses the file:// scheme, use tokio::fs to open it.
    ///
    /// HTTP downloads with exp_hash present prioritize downloading from hashed_mirrors, if any,
    /// by using the following download url: {hashed_mirror}/{hash_algo}/{hexdigest}.
    /// Note that exp_hash is the flat hash of the literal file contents, not the nar hash.
    #[instrument(skip_all, fields(url, indicatif.pb_show=tracing::field::Empty), err)]
    async fn download(
        &self,
        url: Url,
        exp_hash: Option<&NixHash>,
    ) -> Result<Box<dyn AsyncBufRead + Unpin + Send>, FetcherError> {
        let span = Span::current();
        span.pb_set_message(&format!(
            "📡Fetching {}",
            // TOOD: maybe shorten
            redact_url(&url)
        ));
        if let Some(hash) = exp_hash {
            let urls = self.hashed_mirrors.iter().map(|u| {
                u.join(&format!(
                    "{}/{}",
                    hash.algo(),
                    HEXLOWER.encode(hash.digest_as_bytes())
                ))
                // The only reason this can fail is if the 'algo/hash' path cannot be parsed
                // which cannot happen.
                .expect("Snix bug!")
            });
            for url in urls {
                if let Ok(result) = self.do_download(url).await {
                    return Ok(result);
                }
            }
        }
        self.do_download(url).await
    }
}

#[derive(Clone)]
struct PendingNarInfo {
    sub_base: String,
    store_path: StorePath,
    rel_or_abs_url: String,
    nar_hash: [u8; 32],
    nar_size: u64,
    file_size: Option<u64>,
    references: Vec<StorePath>,
    signatures: Vec<nix_compat::narinfo::Signature<String>>,
    deriver: Option<StorePath>,
    ca: Option<CAHash>,
}

pub(crate) fn is_fetcher_not_found(err: &FetcherError) -> bool {
    matches!(err, FetcherError::Io(ioe) if ioe.kind() == std::io::ErrorKind::NotFound)
}

pub(crate) fn is_transient_fetcher_error(err: &FetcherError) -> bool {
    match err {
        FetcherError::Http(e) => {
            e.is_timeout() || e.is_connect() || e.is_body() || e.is_request()
        }
        FetcherError::Io(ioe) => matches!(
            ioe.kind(),
            std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::Interrupted
                | std::io::ErrorKind::ResourceBusy
                | std::io::ErrorKind::QuotaExceeded
                | std::io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

fn nar_ingestion_error_to_fetcher(nar_url: &Url, err: NarIngestionError) -> FetcherError {
    match err {
        NarIngestionError::HashMismatch { expected, actual } => {
            FetcherError::hash_mismatch(nar_url.clone(), expected, actual)
        }
        NarIngestionError::Io(ioe) => FetcherError::Io(ioe),
        NarIngestionError::IngestionError(
            snix_castore::import::IngestionError::UnexpectedEndOfStream,
        ) => FetcherError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "unexpected end of stream",
        )),
        other => FetcherError::Io(std::io::Error::other(other.to_string())),
    }
}

fn record_substituter_error(slot: &mut Option<FetcherError>, err: FetcherError) {
    let replace = match slot.as_ref() {
        None => true,
        Some(prev) => is_fetcher_not_found(prev) || !is_fetcher_not_found(&err),
    };
    if replace {
        *slot = Some(err);
    }
}

struct TempStagingDir {
    path: PathBuf,
}

impl TempStagingDir {
    fn new(preferred_parent: &Path) -> std::io::Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = preferred_parent.join(format!(".rnix-stage-{pid}-{nanos}-{seq}"));
        if std::fs::create_dir_all(&candidate).is_ok() {
            return Ok(Self { path: candidate });
        }
        let fallback = std::env::temp_dir().join(format!(".rnix-stage-{pid}-{nanos}-{seq}"));
        std::fs::create_dir_all(&fallback)?;
        Ok(Self { path: fallback })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempStagingDir {
    fn drop(&mut self) {
        remove_writable_recursive(&self.path);
    }
}

fn remove_writable_recursive(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                remove_writable_recursive(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn resolve_nar_url(entry: &PendingNarInfo) -> Result<Url, FetcherError> {
    if entry.rel_or_abs_url.starts_with("http://")
        || entry.rel_or_abs_url.starts_with("https://")
        || entry.rel_or_abs_url.starts_with("file://")
    {
        Ok(Url::parse(&entry.rel_or_abs_url)?)
    } else {
        Ok(Url::parse(&format!(
            "{}/{}",
            entry.sub_base,
            entry.rel_or_abs_url.trim_start_matches('/')
        ))?)
    }
}

fn build_narinfo_for_entry(entry: &PendingNarInfo) -> nix_compat::narinfo::NarInfo<'_> {
    nix_compat::narinfo::NarInfo {
        flags: nix_compat::narinfo::Flags::empty(),
        store_path: entry.store_path.as_ref(),
        nar_hash: entry.nar_hash,
        nar_size: entry.nar_size,
        references: entry.references.iter().map(|r| r.as_ref()).collect(),
        ca: entry.ca.clone(),
        system: None,
        deriver: entry.deriver.as_ref().map(|d| d.as_ref()),
        url: &entry.rel_or_abs_url,
        compression: None,
        file_hash: None,
        file_size: None,
        signatures: entry.signatures.iter().map(|s| s.as_ref()).collect(),
    }
}

/// Write a single-file NAR header directly into `digester`, matching `nix_compat::nar::writer`.
struct SingleFileNarHasher {
    nar_sha256: Sha256Digester,
    nar_size: u64,
    file_len: u64,
    written: u64,
}

impl SingleFileNarHasher {
    fn new(file_len: u64, executable: bool) -> Self {
        let mut nar_sha256 = Sha256Digester::new();
        let mut nar_size = 0u64;
        struct DigestAdapter<'a> {
            digester: &'a mut Sha256Digester,
            len: &'a mut u64,
        }
        impl std::io::Write for DigestAdapter<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.digester.update(buf);
                *self.len += buf.len() as u64;
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut adapter = DigestAdapter {
            digester: &mut nar_sha256,
            len: &mut nar_size,
        };
        // Write exact NAR prologue for a regular file of `file_len` bytes.
        let nar_node = nix_compat::nar::writer::open(&mut adapter).expect("write nar header");
        let _ = nar_node
            .file_manual_write(executable, file_len)
            .expect("write file header");
        Self {
            nar_sha256,
            nar_size,
            file_len,
            written: 0,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.written += bytes.len() as u64;
        self.nar_size += bytes.len() as u64;
        self.nar_sha256.update(bytes);
    }

    fn finish_if_exact(mut self) -> Option<(u64, [u8; 32])> {
        if self.written != self.file_len {
            return None;
        }
        let pad = ((8 - (self.file_len % 8)) % 8) as usize;
        if pad > 0 {
            self.nar_sha256.update(&[0u8; 8][..pad]);
            self.nar_size += pad as u64;
        }
        // Closing `)` token: length 1u64 LE + ")" + 7 padding zero bytes.
        let mut close_tok = [0u8; 16];
        close_tok[..8].copy_from_slice(&1u64.to_le_bytes());
        close_tok[8] = b')';
        self.nar_sha256.update(&close_tok);
        self.nar_size += close_tok.len() as u64;
        Some((self.nar_size, self.nar_sha256.finalize().into()))
    }
}

async fn copy_buf_hashed_and_nar<R, W>(
    reader: &mut R,
    writer: &mut W,
    algo: HashAlgo,
    expected_len: Option<u64>,
    executable: bool,
) -> std::io::Result<(u64, NixHash, Option<(u64, [u8; 32])>)>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut flat = NixHashDigester::new(algo);
    let mut nar = expected_len.map(|len| SingleFileNarHasher::new(len, executable));
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        flat.update(chunk);
        if let Some(ref mut nh) = nar {
            nh.update(chunk);
        }
        writer.write_all(chunk).await?;
        total += n as u64;
    }
    let nar_res = nar.and_then(SingleFileNarHasher::finish_if_exact);
    Ok((total, flat.finalize(), nar_res))
}

fn verify_pending_signatures(
    entry: &PendingNarInfo,
    store_path: &StorePath,
    trusted_keys: &[nix_compat::narinfo::VerifyingKey],
    require_sigs: bool,
) -> Result<(), FetcherError> {
    if !require_sigs {
        return Ok(());
    }
    let narinfo = build_narinfo_for_entry(entry);
    let fp = narinfo.fingerprint();
    let sig_ok = narinfo
        .signatures
        .iter()
        .any(|sig| trusted_keys.iter().any(|k| k.verify(&fp, sig)));
    if !sig_ok {
        return Err(FetcherError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "cannot add path '{store_path}' because it lacks a valid signature from a trusted public key"
            ),
        )));
    }
    Ok(())
}

enum NarInfoLookup {
    Existing(PathMetadata),
    Pending(PendingNarInfo),
}

impl<BE, DS, PS, NS> Fetcher<BE, DS, PS, NS>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone,
    PS: PathInfoService,
    NS: NarCalculationService,
{
    /// Ingest the data from a specified [Fetch].
    /// On success, return the root node, a content digest and length.
    /// Returns an error if there was a failure during fetching, or the contents
    /// didn't match the previously communicated hash contained inside the FetchArgs.
    pub async fn ingest(&self, fetch: Fetch) -> Result<(Node, CAHash, u64), FetcherError> {
        match fetch {
            Fetch::URL { url, exp_hash } => {
                // Construct a AsyncRead reading from the data as its downloaded.
                let mut r = self.download(url.clone(), exp_hash.as_ref()).await?;

                // Construct a AsyncWrite to write into the [BlobEngine].
                let mut blob_writer = self.blob_engine.open_write().await;

                // Copy the contents from the download reader to the blob writer.
                // Calculate the digest of the file received, depending on the
                // communicated expected hash algo (or sha256 if none provided).
                let algo = exp_hash
                    .as_ref()
                    .map(NixHash::algo)
                    .unwrap_or_else(|| HashAlgo::Sha256);
                let (blob_size, actual_hash) =
                    copy_buf_hashed(&mut r, &mut blob_writer, algo).await?;

                if let Some(exp_hash) = exp_hash
                    && exp_hash != actual_hash
                {
                    return Err(FetcherError::hash_mismatch(url, exp_hash, actual_hash));
                }

                // Construct and return the FileNode describing the downloaded contents.
                Ok((
                    Node::File {
                        digest: blob_writer.close().await?,
                        size: blob_size,
                        executable: false,
                    },
                    CAHash::Flat(actual_hash),
                    blob_size,
                ))
            }
            Fetch::Tarball {
                url,
                exp_nar_sha256,
            } => {
                // Construct a AsyncRead reading from the data as its downloaded.
                // NOTE: For Fetch::Tarball, the expected NAR SHA256 is specified, so we cannot use the hashed_mirrors mechanism.
                let r = self.download(url.clone(), None).await?;

                // Pop compression, if it exists.
                let r = DecompressedReader::new(r).await?;

                // Ingest the archive, get the root node.
                let node = snix_castore::import::archive::ingest_archive(
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                    r,
                )
                .await?;

                // If an expected NAR sha256 was provided, compare with the one
                // calculated from our root node.
                // Even if no expected NAR sha256 has been provided, we need
                // the actual one to calculate the store path.
                let (nar_size, actual_nar_sha256) = self
                    .nar_calculation_service
                    .calculate_nar(&node)
                    .await
                    .map_err(|e| {
                        // convert the generic Store error to an IO error.
                        FetcherError::Io(std::io::Error::other(e))
                    })?;

                if let Some(exp_nar_sha256) = exp_nar_sha256
                    && exp_nar_sha256 != actual_nar_sha256
                {
                    return Err(FetcherError::hash_mismatch(
                        url,
                        NixHash::Sha256(exp_nar_sha256),
                        NixHash::Sha256(actual_nar_sha256),
                    ));
                }

                Ok((
                    node,
                    CAHash::Nar(NixHash::Sha256(actual_nar_sha256)),
                    nar_size,
                ))
            }
            Fetch::NAR {
                url,
                hash: exp_hash,
            } => {
                // Construct a AsyncRead reading from the data as its downloaded.
                let r = self.download(url.clone(), Some(&exp_hash)).await?;

                // Pop compression, if it exists.
                let mut r = DecompressedReader::new(r).await?;

                // Ingest the NAR, get the root node.
                let (root_node, _actual_nar_sha256, actual_nar_size) =
                    snix_store::nar::ingest_nar_and_hash(
                        self.blob_engine.clone(),
                        self.directory_service.clone(),
                        &mut r,
                        &Some(CAHash::Nar(exp_hash.clone())),
                    )
                    .await
                    .map_err(|e| match e {
                        NarIngestionError::HashMismatch { expected, actual } => {
                            FetcherError::hash_mismatch(url, expected, actual)
                        }
                        _ => FetcherError::Io(std::io::Error::other(e.to_string())),
                    })?;
                Ok((
                    root_node,
                    // use a CAHash::Nar with the algo from the input.
                    CAHash::Nar(exp_hash),
                    actual_nar_size,
                ))
            }
            Fetch::Executable {
                url,
                hash: exp_hash,
            } => {
                // Construct a AsyncRead reading from the data as its downloaded.
                let mut r = self.download(url.clone(), Some(&exp_hash)).await?;

                // Construct a AsyncWrite to write into the [BlobEngine].
                let mut blob_writer = self.blob_engine.open_write().await;

                // Copy the contents from the download reader to the blob writer.
                let file_size = tokio::io::copy(&mut r, &mut blob_writer).await?;
                let blob_digest = blob_writer.close().await?;

                // Render the NAR representation on-the-fly into a hash function with
                // the same algo as our expected hash.
                // We cannot do this upfront, as we don't know the actual size.
                // FUTUREWORK: make opportunistic use of Content-Length header?

                let w = tokio::io::sink();
                let mut digester = NixHashDigester::new(exp_hash.algo());
                let mut nar_size: u64 = 0;
                let mut w = InspectWriter::new(w, |d| {
                    digester.update(d);
                    nar_size += d.len() as u64;
                });

                {
                    let node = nix_compat::nar::writer::r#async::open(&mut w).await?;

                    let blob_reader = self
                        .blob_engine
                        .open_read(&blob_digest, Some(file_size))
                        .await?
                        .expect("Snix bug: just-uploaded blob not found");

                    node.file(true, file_size, &mut BufReader::new(blob_reader))
                        .await?;

                    w.flush().await?;
                }

                // finalize the hasher.
                let actual_hash = digester.finalize();

                if exp_hash != actual_hash {
                    return Err(FetcherError::hash_mismatch(url, exp_hash, actual_hash));
                }

                // Construct and return the FileNode describing the downloaded contents,
                // make it executable.
                let root_node = Node::File {
                    digest: blob_digest,
                    size: file_size,
                    executable: true,
                };

                Ok((root_node, CAHash::Nar(actual_hash), nar_size))
            }
            Fetch::Git(args) => {
                let (node, ca_hash, nar_size, _meta) = git::fetch_git_node(
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                    &self.nar_calculation_service,
                    &args,
                )
                .await?;
                Ok((node, ca_hash, nar_size))
            }
        }
    }

    /// Fetch a Git repository, persist it in `PathInfoService`, and return full Nix metadata.
    pub async fn fetch_git(
        &self,
        name: &StorePathName,
        args: &GitFetchArgs,
    ) -> Result<GitFetchResult, FetcherError> {
        git::fetch_git_and_persist(
            self.blob_engine.clone(),
            self.directory_service.clone(),
            &self.path_info_service,
            &self.nar_calculation_service,
            name,
            args,
        )
        .await
    }

/// Fetch a store path and its full transitive closure from an HTTP(S) or `file://` binary cache,
/// returning lightweight [`PathMetadata`] without loading contents into castore memory.
pub async fn fetch_closure_metadata(
    &self,
    from_store: &Url,
    root_path: &StorePath,
) -> Result<PathMetadata, FetcherError> {
    self.fetch_closure_verified_metadata(from_store, root_path, &[], false)
        .await
}

/// Verified variant of [`Self::fetch_closure_metadata`].
pub async fn fetch_closure_verified_metadata(
    &self,
    from_store: &Url,
    root_path: &StorePath,
    trusted_keys: &[nix_compat::narinfo::VerifyingKey],
    require_sigs: bool,
) -> Result<PathMetadata, FetcherError> {
    self.fetch_closure_from_substituters_metadata(
        std::slice::from_ref(from_store),
        root_path,
        trusted_keys,
        require_sigs,
    )
    .await
}

    async fn fetch_github_release_manifest(&self, base_str: &str) -> Option<ManifestHashes> {
        let manifest_url = Url::parse(&format!("{base_str}/cache-manifest.json")).ok()?;
        for attempt in 1..=3usize {
            let attempt_res: Result<String, FetcherError> = async {
                let _permit = self.acquire_host_permit(&manifest_url).await;
                let mut reader = self.do_download(manifest_url.clone()).await?;
                let mut txt = String::new();
                tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut txt).await?;
                Ok(txt)
            }
            .await;
            match attempt_res {
                Ok(txt) => {
                    return parse_cache_manifest_hashes(&txt).map(std::sync::Arc::new);
                }
                Err(e) => {
                    if attempt < 3 && is_transient_fetcher_error(&e) {
                        let delay_ms = if attempt == 1 { 500 } else { 1500 };
                        warn!(url = %manifest_url, attempt, error = %e, delay_ms, "transient error fetching cache-manifest.json; retrying");
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return None;
                }
            }
        }
        None
    }

    async fn get_or_fetch_github_release_manifest(&self, sub: &Url) -> Option<ManifestHashes> {
        let base_str = sub.as_str().trim_end_matches('/').to_string();
        loop {
            {
                let cache = self.github_manifest_cache.lock();
                if let Some(entry) = cache.get(&base_str) {
                    let ttl = if entry.hashes.is_some() {
                        GITHUB_MANIFEST_SUCCESS_TTL
                    } else {
                        GITHUB_MANIFEST_FAILURE_TTL
                    };
                    if entry.fetched_at.elapsed() < ttl {
                        return entry.hashes.clone();
                    }
                }
            }

            enum ManifestWait {
                Leader(tokio::sync::watch::Sender<Option<Option<ManifestHashes>>>),
                Follower(tokio::sync::watch::Receiver<Option<Option<ManifestHashes>>>),
            }
            let wait = {
                let mut map = self.github_manifest_in_flight.lock();
                if let Some(tx) = map.get(&base_str) {
                    ManifestWait::Follower(tx.subscribe())
                } else {
                    let (tx, _rx) = tokio::sync::watch::channel(None);
                    map.insert(base_str.clone(), tx.clone());
                    ManifestWait::Leader(tx)
                }
            };

            match wait {
                ManifestWait::Follower(mut rx) => {
                    let val = if let Some(res) = rx.borrow().clone() {
                        Some(res)
                    } else {
                        let _ = rx.changed().await;
                        rx.borrow().clone()
                    };
                    if let Some(hashes) = val {
                        return hashes;
                    }
                }
                ManifestWait::Leader(tx) => {
                    let guard = WatchInFlightGuard {
                        map: &self.github_manifest_in_flight,
                        key: base_str.clone(),
                        tx,
                    };
                    let hashes = self.fetch_github_release_manifest(&base_str).await;
                    self.github_manifest_cache.lock().insert(
                        base_str.clone(),
                        ManifestCacheEntry {
                            hashes: hashes.clone(),
                            fetched_at: std::time::Instant::now(),
                        },
                    );
                    let _ = guard.tx.send(Some(hashes.clone()));
                    drop(guard);
                    return hashes;
                }
            }
        }
    }

    async fn lookup_narinfo_on_substituter(
        &self,
        sub: &Url,
        sp: &StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
        verify_now: bool,
    ) -> Result<PendingNarInfo, FetcherError> {
        let neg_ttl = *self.narinfo_negative_ttl.read();
        let hash_b32 = nix_compat::nixbase32::encode(sp.digest());
        let base_str = sub.as_str().trim_end_matches('/');
        let cache_key = (base_str.to_string(), *sp.digest());

        let check_caches = || -> Option<Result<PendingNarInfo, FetcherError>> {
            if !neg_ttl.is_zero() {
                let mut neg = self.narinfo_negative_cache.lock();
                if let Some(ts) = neg.get(&cache_key) {
                    if ts.elapsed() < neg_ttl {
                        return Some(Err(FetcherError::Io(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("cached substituter 404 for {sp} at {base_str}"),
                        ))));
                    }
                    neg.pop(&cache_key);
                }
            }

            self.narinfo_positive_cache
                .lock()
                .get(&cache_key)
                .cloned()
                .map(Ok)
        };

        if let Some(cached_res) = check_caches() {
            let entry = cached_res?;
            if verify_now {
                verify_pending_signatures(&entry, sp, trusted_keys, require_sigs)?;
            }
            return Ok(entry);
        }

        if is_github_release_substituter(sub)
            && let Some(hashes) = self.get_or_fetch_github_release_manifest(sub).await
            && !hashes.contains(sp.digest())
        {
            if !neg_ttl.is_zero() {
                self.narinfo_negative_cache
                    .lock()
                    .put(cache_key, std::time::Instant::now());
            }
            return Err(FetcherError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("not listed in cache-manifest.json for {sp} at {base_str}"),
            )));
        }

        let narinfo_url = Url::parse(&format!("{base_str}/{hash_b32}.narinfo"))?;
        let max_attempts = if sub.scheme() == "file" { 1 } else { 3 };

        loop {
            if let Some(cached_res) = check_caches() {
                let entry = cached_res?;
                if verify_now {
                    verify_pending_signatures(&entry, sp, trusted_keys, require_sigs)?;
                }
                return Ok(entry);
            }

            enum NarInfoWait {
                Leader(tokio::sync::watch::Sender<Option<NarInfoInFlightResult>>),
                Follower(tokio::sync::watch::Receiver<Option<NarInfoInFlightResult>>),
            }
            let wait = {
                let mut map = self.in_flight_narinfos.lock();
                if let Some(tx) = map.get(&cache_key) {
                    NarInfoWait::Follower(tx.subscribe())
                } else {
                    let (tx, _rx) = tokio::sync::watch::channel(None);
                    map.insert(cache_key.clone(), tx.clone());
                    NarInfoWait::Leader(tx)
                }
            };

            match wait {
                NarInfoWait::Follower(mut rx) => {
                    let val = if let Some(res) = rx.borrow().clone() {
                        Some(res)
                    } else {
                        let _ = rx.changed().await;
                        rx.borrow().clone()
                    };
                    match val {
                        Some(Ok(entry)) => {
                            if verify_now {
                                verify_pending_signatures(&entry, sp, trusted_keys, require_sigs)?;
                            }
                            return Ok(entry);
                        }
                        Some(Err((kind, msg))) => {
                            return Err(FetcherError::Io(std::io::Error::new(kind, msg)));
                        }
                        None => continue,
                    }
                }
                NarInfoWait::Leader(tx) => {
                    let guard = WatchInFlightGuard {
                        map: &self.in_flight_narinfos,
                        key: cache_key.clone(),
                        tx,
                    };

                    let mut narinfo_text = String::new();
                    let mut download_err: Option<FetcherError> = None;
                    for attempt in 1..=max_attempts {
                        let attempt_res: Result<String, FetcherError> = async {
                            let _permit = self.acquire_host_permit(&narinfo_url).await;
                            let mut narinfo_reader = self.do_download(narinfo_url.clone()).await?;
                            let mut txt = String::new();
                            tokio::io::AsyncReadExt::read_to_string(&mut narinfo_reader, &mut txt)
                                .await?;
                            Ok(txt)
                        }
                        .await;
                        match attempt_res {
                            Ok(txt) => {
                                narinfo_text = txt;
                                download_err = None;
                                break;
                            }
                            Err(e) => {
                                if attempt < max_attempts && is_transient_fetcher_error(&e) {
                                    let delay_ms = if attempt == 1 { 500 } else { 1500 };
                                    warn!(%sp, url = %narinfo_url, attempt, error = %e, delay_ms, "transient error fetching narinfo; retrying");
                                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms))
                                        .await;
                                    continue;
                                }
                                download_err = Some(e);
                                break;
                            }
                        }
                    }

                    if let Some(e) = download_err {
                        if is_fetcher_not_found(&e) && !neg_ttl.is_zero() {
                            self.narinfo_negative_cache
                                .lock()
                                .put(cache_key, std::time::Instant::now());
                        }
                        let _ = guard.tx.send(Some(Err(fetcher_error_to_kind_msg(&e))));
                        drop(guard);
                        return Err(e);
                    }

                    let narinfo = match nix_compat::narinfo::NarInfo::parse(&narinfo_text) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            let err = FetcherError::Io(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("invalid narinfo from {narinfo_url}: {e}"),
                            ));
                            let _ = guard.tx.send(Some(Err(fetcher_error_to_kind_msg(&err))));
                            drop(guard);
                            return Err(err);
                        }
                    };

                    let entry = PendingNarInfo {
                        sub_base: base_str.to_string(),
                        store_path: narinfo.store_path.to_owned(),
                        rel_or_abs_url: narinfo.url.to_string(),
                        nar_hash: narinfo.nar_hash,
                        nar_size: narinfo.nar_size,
                        file_size: narinfo.file_size,
                        references: narinfo.references.iter().map(|r| r.to_owned()).collect(),
                        signatures: narinfo
                            .signatures
                            .into_iter()
                            .map(|s| s.to_owned())
                            .collect(),
                        deriver: narinfo.deriver.map(|d| d.to_owned()),
                        ca: narinfo.ca,
                    };

                    self.narinfo_positive_cache
                        .lock()
                        .put(cache_key, entry.clone());
                    let _ = guard.tx.send(Some(Ok(entry.clone())));
                    drop(guard);

                    if verify_now {
                        verify_pending_signatures(&entry, sp, trusted_keys, require_sigs)?;
                    }

                    return Ok(entry);
                }
            }
        }
    }

    async fn lookup_narinfo_for_path(
        &self,
        substituters: &[Url],
        sp: &StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
        verify_now: bool,
    ) -> Result<NarInfoLookup, FetcherError> {
        if let Some(existing) = self
            .path_info_service
            .get_metadata(*sp.digest())
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        {
            return Ok(NarInfoLookup::Existing(existing));
        }

        let mut last_err: Option<FetcherError> = None;
        if let Some((first, rest)) = substituters.split_first() {
            match self
                .lookup_narinfo_on_substituter(first, sp, trusted_keys, require_sigs, verify_now)
                .await
            {
                Ok(entry) => return Ok(NarInfoLookup::Pending(entry)),
                Err(e) => {
                    record_substituter_error(&mut last_err, e);
                }
            }
            if !rest.is_empty() {
                // Probe all fallback substituters in parallel, preserving configured priority order.
                let results = futures::future::join_all(rest.iter().map(|sub| {
                    self.lookup_narinfo_on_substituter(sub, sp, trusted_keys, require_sigs, verify_now)
                }))
                .await;
                for res in results {
                    match res {
                        Ok(entry) => return Ok(NarInfoLookup::Pending(entry)),
                        Err(e) => record_substituter_error(&mut last_err, e),
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            FetcherError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no substituter provides store path '{sp}'"),
            ))
        }))
    }

    /// Discover missing store paths using a `FuturesUnordered` sliding window (cap 64),
    /// batch-verify Ed25519 signatures with `VerifyingKey::verify_batch`, and return
    /// `(existing_root_meta, install_order, pending_map)`.
    async fn resolve_substituter_plan(
        &self,
        substituters: &[Url],
        root_path: &StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
    ) -> Result<
        (
            Option<PathMetadata>,
            Vec<StorePath>,
            std::collections::HashMap<StorePath, PendingNarInfo>,
        ),
        FetcherError,
    > {
        use std::collections::{HashMap, HashSet, VecDeque};

        let mut visited: HashSet<StorePath> = HashSet::new();
        let mut queue: VecDeque<StorePath> = VecDeque::new();
        let mut in_flight = FuturesUnordered::new();
        visited.insert(root_path.clone());
        queue.push_back(root_path.clone());

        let mut existing_root: Option<PathMetadata> = None;
        let mut pending: HashMap<StorePath, PendingNarInfo> = HashMap::new();
        let mut discovery_order: Vec<StorePath> = Vec::new();
        let defer_sigs = require_sigs && !trusted_keys.is_empty();

        // Phase 1: Sliding-window concurrent `.narinfo` BFS so fast responses immediately expand.
        loop {
            while in_flight.len() < NARINFO_LOOKUPS_CONCURRENCY {
                let Some(sp) = queue.pop_front() else {
                    break;
                };
                in_flight.push(async move {
                    let res = self
                        .lookup_narinfo_for_path(
                            substituters,
                            &sp,
                            trusted_keys,
                            require_sigs,
                            !defer_sigs,
                        )
                        .await;
                    (sp, res)
                });
            }

            let Some((sp, res)) = in_flight.next().await else {
                break;
            };

            match res? {
                NarInfoLookup::Existing(existing) => {
                    for r in &existing.references {
                        if visited.insert(r.clone()) {
                            queue.push_back(r.clone());
                        }
                    }
                    if &sp == root_path {
                        existing_root = Some(existing);
                    }
                }
                NarInfoLookup::Pending(entry) => {
                    for r in &entry.references {
                        if visited.insert(r.clone()) {
                            queue.push_back(r.clone());
                        }
                    }
                    discovery_order.push(sp.clone());
                    pending.insert(sp, entry);
                }
            }
        }

        // Phase 1b: Batch-verify deferred Ed25519 signatures in a single multiscalar multiplication.
        if defer_sigs && !pending.is_empty() {
            let entries_vec: Vec<(StorePath, PendingNarInfo)> =
                pending.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let fps: Vec<String> = entries_vec
                .iter()
                .map(|(_, entry)| build_narinfo_for_entry(entry).fingerprint())
                .collect();
            let mut batch_sig_refs: Vec<Option<(nix_compat::narinfo::SignatureRef<'_>, &nix_compat::narinfo::VerifyingKey)>> =
                Vec::with_capacity(entries_vec.len());
            let mut all_have_candidate = true;
            for (_, entry) in &entries_vec {
                let found = entry.signatures.iter().find_map(|sig| {
                    let sig_ref = sig.as_ref();
                    trusted_keys
                        .iter()
                        .find(|k| k.name() == *sig_ref.name())
                        .map(|k| (sig_ref, k))
                });
                if found.is_none() {
                    all_have_candidate = false;
                }
                batch_sig_refs.push(found);
            }

            let batch_ok = if all_have_candidate {
                let batch_items: Vec<(&str, &nix_compat::narinfo::SignatureRef<'_>, &nix_compat::narinfo::VerifyingKey)> =
                    fps.iter()
                        .zip(batch_sig_refs.iter())
                        .map(|(fp, opt)| {
                            let (sig_ref, key) = opt.as_ref().unwrap();
                            (fp.as_str(), sig_ref, *key)
                        })
                        .collect();
                nix_compat::narinfo::VerifyingKey::verify_batch(&batch_items)
            } else {
                false
            };

            if !batch_ok {
                for (sp, entry) in &entries_vec {
                    if let Err(e) = verify_pending_signatures(entry, sp, trusted_keys, true) {
                        // Try remaining substituters in case a fallback cache has a valid signature.
                        let mut fallback_ok = None;
                        if substituters.len() > 1 {
                            for sub in substituters {
                                if sub.as_str().trim_end_matches('/') == entry.sub_base {
                                    continue;
                                }
                                if let Ok(alt) = self
                                    .lookup_narinfo_on_substituter(
                                        sub,
                                        sp,
                                        trusted_keys,
                                        true,
                                        true,
                                    )
                                    .await
                                {
                                    fallback_ok = Some(alt);
                                    break;
                                }
                            }
                        }
                        if let Some(alt) = fallback_ok {
                            pending.insert(sp.clone(), alt);
                        } else {
                            return Err(e);
                        }
                    }
                }
            }
        }

        // Phase 2: Post-order DFS so references are registered before referrers.
        let mut dfs_state: HashMap<StorePath, u8> = HashMap::new();
        let mut install_order: Vec<StorePath> = Vec::with_capacity(pending.len());
        fn topo_visit(
            sp: &StorePath,
            pending: &HashMap<StorePath, PendingNarInfo>,
            state: &mut HashMap<StorePath, u8>,
            out: &mut Vec<StorePath>,
        ) {
            if state.contains_key(sp) {
                return;
            }
            state.insert(sp.clone(), 1);
            if let Some(info) = pending.get(sp) {
                for r in &info.references {
                    if r != sp && pending.contains_key(r) {
                        topo_visit(r, pending, state, out);
                    }
                }
            }
            state.insert(sp.clone(), 2);
            out.push(sp.clone());
        }
        for sp in &discovery_order {
            topo_visit(sp, &pending, &mut dfs_state, &mut install_order);
        }

        Ok((existing_root, install_order, pending))
    }

    /// Query configured substituters (metadata-only, no NAR download) for `root_path` and return
    /// missing transitive closure entries as `(store_path, download_size, nar_size)`.
    pub async fn probe_substituter_closure(
        &self,
        substituters: &[Url],
        root_path: &StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
    ) -> Result<Vec<(StorePath, u64, u64)>, FetcherError> {
        let (_, install_order, pending) = self
            .resolve_substituter_plan(substituters, root_path, trusted_keys, require_sigs)
            .await?;
        Ok(install_order
            .into_iter()
            .filter_map(|sp| {
                pending.get(&sp).map(|entry| {
                    let dl_size = entry.file_size.unwrap_or(entry.nar_size);
                    (sp, dl_size, entry.nar_size)
                })
            })
            .collect())
    }

    async fn download_and_extract_nar_to_staging(
        &self,
        store_dir: &Path,
        nar_url: &Url,
        entry: &PendingNarInfo,
    ) -> Result<(TempStagingDir, PathBuf, [u8; 32], u64), FetcherError> {
        let max_attempts = if nar_url.scheme() == "file" { 1 } else { 3 };
        let mut last_err: Option<FetcherError> = None;
        for attempt in 1..=max_attempts {
            let res: Result<(TempStagingDir, PathBuf, [u8; 32], u64), FetcherError> = async {
                let _permit = self.acquire_host_permit(nar_url).await;
                let nar_stream = self.do_download(nar_url.clone()).await?;
                let mut decompressed = DecompressedReader::new(nar_stream).await?;

                let staging = TempStagingDir::new(store_dir).map_err(FetcherError::Io)?;
                let out_path = staging.path().join("out");

                let (actual_nar_sha256, actual_nar_size) =
                    extract_nar_to_disk_and_hash(&mut decompressed, &out_path, &entry.ca)
                        .await
                        .map_err(|e| nar_ingestion_error_to_fetcher(nar_url, e))?;

                if actual_nar_sha256 != entry.nar_hash || actual_nar_size != entry.nar_size {
                    return Err(FetcherError::hash_mismatch(
                        nar_url.clone(),
                        NixHash::Sha256(entry.nar_hash),
                        NixHash::Sha256(actual_nar_sha256),
                    ));
                }
                Ok((staging, out_path, actual_nar_sha256, actual_nar_size))
            }
            .await;

            match res {
                Ok(ok) => return Ok(ok),
                Err(e) => {
                    if attempt < max_attempts && is_transient_fetcher_error(&e) {
                        let delay_ms = if attempt == 1 { 500 } else { 1500 };
                        warn!(url = %nar_url, attempt, error = %e, delay_ms, "transient error downloading/extracting NAR; retrying");
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.expect("retry loop exhausted without error"))
    }

    /// Fetch a store path and its transitive closure across multiple ordered substituters,
    /// downloading and extracting NARs concurrently while committing and registering SQLite
    /// metadata strictly in topological `install_order` (zero `BlobEngine` memory).
    pub async fn fetch_closure_from_substituters_metadata(
        &self,
        substituters: &[Url],
        root_path: &StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
    ) -> Result<PathMetadata, FetcherError> {
        let (existing_root, install_order, pending) = self
            .resolve_substituter_plan(substituters, root_path, trusted_keys, require_sigs)
            .await?;

        if pending.is_empty() {
            return existing_root.ok_or_else(|| {
                FetcherError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("root path {root_path} not found in closure"),
                ))
            });
        }

        let local_store_dir = self.path_info_service.local_store_dir();
        let mut root_meta: Option<PathMetadata> = existing_root;

        if let Some(ref store_dir) = local_store_dir {
            use std::collections::{HashMap, VecDeque};

            enum StagedNar {
                AlreadyPresent(PathMetadata),
                Extracted {
                    _staging: TempStagingDir,
                    out_path: PathBuf,
                    meta: PathMetadata,
                },
            }

            // Build dependency graph for Kahn's algorithm so leaves commit immediately.
            let mut rem_deps: HashMap<StorePath, usize> = HashMap::with_capacity(pending.len());
            let mut dependents: HashMap<StorePath, Vec<StorePath>> =
                HashMap::with_capacity(pending.len());
            for (sp, entry) in &pending {
                let mut count = 0usize;
                for r in &entry.references {
                    if r != sp && pending.contains_key(r) {
                        count += 1;
                        dependents.entry(r.clone()).or_default().push(sp.clone());
                    }
                }
                rem_deps.insert(sp.clone(), count);
            }

            // Order queue with leaves (rem_deps == 0) first, preserving install_order ties.
            let mut download_queue: VecDeque<StorePath> = VecDeque::with_capacity(install_order.len());
            for sp in &install_order {
                if rem_deps.get(sp).copied().unwrap_or(0) == 0 {
                    download_queue.push_back(sp.clone());
                }
            }
            for sp in &install_order {
                if rem_deps.get(sp).copied().unwrap_or(0) > 0 {
                    download_queue.push_back(sp.clone());
                }
            }

            let pending_ref = &pending;
            let mut in_flight = FuturesUnordered::new();
            let mut staged_map: HashMap<StorePath, StagedNar> = HashMap::new();
            let mut ready_to_commit: VecDeque<StorePath> = VecDeque::new();
            let mut committed: std::collections::HashSet<StorePath> =
                std::collections::HashSet::with_capacity(install_order.len());

            loop {
                while in_flight.len() < NAR_DOWNLOAD_CONCURRENCY {
                    let Some(sp) = download_queue.pop_front() else {
                        break;
                    };
                    in_flight.push(async move {
                        loop {
                            if let Some(existing) = self
                                .path_info_service
                                .get_metadata(*sp.digest())
                                .await
                                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                            {
                                return Ok::<_, FetcherError>((
                                    sp,
                                    StagedNar::AlreadyPresent(existing),
                                ));
                            }

                            let guard_or_rx = {
                                let mut map = self.in_flight_nar_downloads.lock();
                                if let Some(tx) = map.get(&sp) {
                                    Err(tx.subscribe())
                                } else {
                                    let (tx, _rx) = tokio::sync::watch::channel(false);
                                    map.insert(sp.clone(), tx.clone());
                                    Ok(tx)
                                }
                            };
                            let tx = match guard_or_rx {
                                Err(mut rx) => {
                                    let _ = rx.wait_for(|&done| done).await;
                                    continue;
                                }
                                Ok(tx) => tx,
                            };
                            let _guard = NarInFlightGuard {
                                map: &self.in_flight_nar_downloads,
                                key: sp.clone(),
                                tx,
                            };

                            let entry = &pending_ref[&sp];
                            let nar_url = resolve_nar_url(entry)?;
                            let (staging, out_path, actual_nar_sha256, actual_nar_size) = self
                                .download_and_extract_nar_to_staging(store_dir, &nar_url, entry)
                                .await?;

                            let meta = PathMetadata {
                                store_path: entry.store_path.clone(),
                                references: entry.references.clone(),
                                nar_size: actual_nar_size,
                                nar_sha256: actual_nar_sha256,
                                signatures: entry.signatures.clone(),
                                deriver: entry.deriver.clone(),
                                ca: entry.ca.clone(),
                            };

                            return Ok((
                                sp,
                                StagedNar::Extracted {
                                    _staging: staging,
                                    out_path,
                                    meta,
                                },
                            ));
                        }
                    });
                }

                let Some(res) = in_flight.next().await else {
                    break;
                };
                let (sp, item) = res?;
                staged_map.insert(sp.clone(), item);
                if rem_deps.get(&sp).copied().unwrap_or(0) == 0 {
                    ready_to_commit.push_back(sp);
                }

                // Immediately commit any completed node whose dependencies are already committed.
                while let Some(commit_sp) = ready_to_commit.pop_front() {
                    if committed.contains(&commit_sp) {
                        continue;
                    }
                    let Some(item) = staged_map.remove(&commit_sp) else {
                        continue;
                    };
                    match item {
                        StagedNar::AlreadyPresent(existing) => {
                            if &commit_sp == root_path {
                                root_meta = Some(existing);
                            }
                        }
                        StagedNar::Extracted {
                            _staging,
                            out_path,
                            meta,
                        } => {
                            if let Some(registered) = self
                                .path_info_service
                                .put_from_disk(
                                    meta.clone(),
                                    out_path.clone(),
                                    DiskTransferMode::Move,
                                )
                                .await
                                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                            {
                                if &commit_sp == root_path {
                                    root_meta = Some(registered);
                                }
                            } else {
                                let root_node =
                                    snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                                        self.blob_engine.clone(),
                                        self.directory_service.clone(),
                                        &out_path,
                                        None,
                                    )
                                    .await
                                    .map_err(|e| {
                                        FetcherError::Io(std::io::Error::other(e.to_string()))
                                    })?;

                                let path_info = PathInfo {
                                    store_path: meta.store_path,
                                    node: root_node,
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
                                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

                                if &commit_sp == root_path {
                                    root_meta = Some(pi.into_metadata());
                                }
                            }
                        }
                    }
                    committed.insert(commit_sp.clone());
                    if let Some(deps) = dependents.get(&commit_sp) {
                        for parent in deps {
                            if let Some(rem) = rem_deps.get_mut(parent) {
                                *rem = rem.saturating_sub(1);
                                if *rem == 0 && staged_map.contains_key(parent) {
                                    ready_to_commit.push_back(parent.clone());
                                }
                            }
                        }
                    }
                }
            }

            // Fallback for any nodes left in a reference cycle: commit in install_order.
            if !staged_map.is_empty() {
                for sp in install_order {
                    let Some(item) = staged_map.remove(&sp) else {
                        continue;
                    };
                    match item {
                        StagedNar::AlreadyPresent(existing) => {
                            if &sp == root_path {
                                root_meta = Some(existing);
                            }
                        }
                        StagedNar::Extracted {
                            _staging,
                            out_path,
                            meta,
                        } => {
                            if let Some(registered) = self
                                .path_info_service
                                .put_from_disk(
                                    meta.clone(),
                                    out_path.clone(),
                                    DiskTransferMode::Move,
                                )
                                .await
                                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                            {
                                if &sp == root_path {
                                    root_meta = Some(registered);
                                }
                                continue;
                            }

                            let root_node =
                                snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                                    self.blob_engine.clone(),
                                    self.directory_service.clone(),
                                    &out_path,
                                    None,
                                )
                                .await
                                .map_err(|e| {
                                    FetcherError::Io(std::io::Error::other(e.to_string()))
                                })?;

                            let path_info = PathInfo {
                                store_path: meta.store_path,
                                node: root_node,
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
                                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

                            if &sp == root_path {
                                root_meta = Some(pi.into_metadata());
                            }
                        }
                    }
                }
            }
        } else {
            for sp in install_order {
                let entry = &pending[&sp];
                let nar_url = resolve_nar_url(entry)?;

                let max_attempts = if nar_url.scheme() == "file" { 1 } else { 3 };
                let mut ingested = None;
                for attempt in 1..=max_attempts {
                    let res: Result<(Node, [u8; 32], u64), FetcherError> = async {
                        let _permit = self.acquire_host_permit(&nar_url).await;
                        let nar_stream = self.do_download(nar_url.clone()).await?;
                        let mut decompressed = DecompressedReader::new(nar_stream).await?;

                        let (root_node, actual_nar_sha256, actual_nar_size) =
                            snix_store::nar::ingest_nar_and_hash(
                                self.blob_engine.clone(),
                                self.directory_service.clone(),
                                &mut decompressed,
                                &entry.ca,
                            )
                            .await
                            .map_err(|e| nar_ingestion_error_to_fetcher(&nar_url, e))?;

                        if actual_nar_sha256 != entry.nar_hash
                            || actual_nar_size != entry.nar_size
                        {
                            return Err(FetcherError::hash_mismatch(
                                nar_url.clone(),
                                NixHash::Sha256(entry.nar_hash),
                                NixHash::Sha256(actual_nar_sha256),
                            ));
                        }
                        Ok((root_node, actual_nar_sha256, actual_nar_size))
                    }
                    .await;
                    match res {
                        Ok(ok) => {
                            ingested = Some(ok);
                            break;
                        }
                        Err(e) => {
                            if attempt < max_attempts && is_transient_fetcher_error(&e) {
                                let delay_ms = if attempt == 1 { 500 } else { 1500 };
                                warn!(url = %nar_url, attempt, error = %e, delay_ms, "transient error ingesting NAR; retrying");
                                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                                continue;
                            }
                            return Err(e);
                        }
                    }
                }
                let (root_node, actual_nar_sha256, actual_nar_size) =
                    ingested.expect("retry loop must return or populate");

                let path_info = PathInfo {
                    store_path: entry.store_path.clone(),
                    node: root_node,
                    references: entry.references.clone(),
                    nar_size: actual_nar_size,
                    nar_sha256: actual_nar_sha256,
                    signatures: entry.signatures.clone(),
                    deriver: entry.deriver.clone(),
                    ca: entry.ca.clone(),
                };

                let pi = self
                    .path_info_service
                    .put(path_info)
                    .await
                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

                if &sp == root_path {
                    root_meta = Some(pi.into_metadata());
                }
            }
        }

        root_meta.ok_or_else(|| {
            FetcherError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("root path {root_path} not found in closure"),
            ))
        })
    }

    /// Fetch a store path and its full transitive closure from an HTTP(S) or `file://` binary cache.
    pub async fn fetch_closure(
        &self,
        from_store: &Url,
        root_path: &nix_compat::store_path::StorePath,
    ) -> Result<PathInfo, FetcherError> {
        self.fetch_closure_verified(from_store, root_path, &[], false)
            .await
    }

    /// Fetch a store path and its full transitive closure from a Nix binary cache (`http(s)://` or `file://`),
    /// optionally enforcing Ed25519 signature verification against `trusted_keys`.
    pub async fn fetch_closure_verified(
        &self,
        from_store: &Url,
        root_path: &nix_compat::store_path::StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
    ) -> Result<PathInfo, FetcherError> {
        self.fetch_closure_from_substituters(
            std::slice::from_ref(from_store),
            root_path,
            trusted_keys,
            require_sigs,
        )
        .await
    }

    /// Fetch a store path and its transitive closure across multiple ordered substituters,
    /// downloading each missing store path from the first substituter offering a valid
    /// (and validly signed) narinfo, then ingesting and registering paths in topological
    /// dependency-first order (references before referrers).
    pub async fn fetch_closure_from_substituters(
        &self,
        substituters: &[Url],
        root_path: &nix_compat::store_path::StorePath,
        trusted_keys: &[nix_compat::narinfo::VerifyingKey],
        require_sigs: bool,
    ) -> Result<PathInfo, FetcherError> {
        let meta = self
            .fetch_closure_from_substituters_metadata(
                substituters,
                root_path,
                trusted_keys,
                require_sigs,
            )
            .await?;
        self.path_info_service
            .get(*meta.store_path.digest())
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            .ok_or_else(|| {
                FetcherError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("root path {root_path} disappeared after substitution"),
                ))
            })
    }

    /// Zero-RAM variant of [`Self::ingest_and_persist`] that streams directly to disk and registers
    /// via [`PathInfoService::put_from_disk`] when a local store is available.
    pub async fn ingest_and_persist_metadata<'a>(
        &self,
        name: &'a StorePathName,
        fetch: Fetch,
    ) -> Result<(StorePathRef<'a>, PathMetadata), FetcherError> {
        if let Some(sp) = fetch.store_path(name)
            && let Some(meta) = self
                .path_info_service
                .get_metadata(*sp.digest())
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        {
            return Ok((sp, meta));
        }

        if let Some(store_dir) = self.path_info_service.local_store_dir() {
            match &fetch {
                Fetch::Git(args) => {
                    let res = self.fetch_git(name, args).await?;
                    let ca_hash = res
                        .path_info
                        .ca
                        .clone()
                        .unwrap_or(CAHash::Nar(NixHash::Sha256(res.path_info.nar_sha256)));
                    let sp_ref = build_ca_path(
                        name,
                        ca_hash.mode() == CAHashMode::Nar,
                        &ca_hash.hash(),
                        [],
                        false,
                    );
                    return Ok((sp_ref, res.path_info));
                }
                Fetch::URL { url, exp_hash } => {
                    let staging = TempStagingDir::new(&store_dir).map_err(FetcherError::Io)?;
                    let out_file = staging.path().join("out");
                    let (mut r, content_len) =
                        self.download_with_len(url.clone(), exp_hash.as_ref()).await?;
                    let mut file = tokio::fs::File::create(&out_file).await?;
                    let algo = exp_hash
                        .as_ref()
                        .map(NixHash::algo)
                        .unwrap_or(HashAlgo::Sha256);
                    let (_blob_size, actual_hash, single_nar) =
                        copy_buf_hashed_and_nar(&mut r, &mut file, algo, content_len, false)
                            .await?;
                    file.flush().await?;
                    drop(file);

                    if let Some(exp_hash) = exp_hash
                        && exp_hash != &actual_hash
                    {
                        return Err(FetcherError::hash_mismatch(
                            url.clone(),
                            exp_hash.clone(),
                            actual_hash,
                        ));
                    }

                    let store_path = build_ca_path(name, false, &actual_hash, [], false);
                    if let Some(existing) = self
                        .path_info_service
                        .get_metadata(*store_path.digest())
                        .await
                        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                    {
                        return Ok((store_path, existing));
                    }

                    let (nar_size, nar_sha256) = if let Some((sz, sha)) = single_nar {
                        (sz, sha)
                    } else {
                        let scan = scan_and_hash_path(
                            out_file.clone(),
                            vec![],
                            DiskExtraHash::None,
                        )
                        .await
                        .map_err(FetcherError::Io)?;
                        (scan.nar_size, scan.nar_sha256)
                    };
                    let meta = PathMetadata {
                        store_path: store_path.to_owned(),
                        references: vec![],
                        nar_size,
                        nar_sha256,
                        signatures: vec![],
                        deriver: None,
                        ca: Some(CAHash::Flat(actual_hash)),
                    };
                    if let Some(reg) = self
                        .path_info_service
                        .put_from_disk(meta, out_file, DiskTransferMode::Move)
                        .await
                        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                    {
                        return Ok((store_path, reg));
                    }
                }
                Fetch::Executable { url, hash: exp_hash } => {
                    use std::os::unix::fs::PermissionsExt;
                    let staging = TempStagingDir::new(&store_dir).map_err(FetcherError::Io)?;
                    let out_file = staging.path().join("out");
                    let mut r = self.download(url.clone(), Some(exp_hash)).await?;
                    let mut file = tokio::fs::File::create(&out_file).await?;
                    tokio::io::copy(&mut r, &mut file).await?;
                    file.flush().await?;
                    drop(file);
                    tokio::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o755))
                        .await?;

                    let scan = scan_and_hash_path(
                        out_file.clone(),
                        vec![],
                        DiskExtraHash::Recursive(exp_hash.algo()),
                    )
                    .await
                    .map_err(FetcherError::Io)?;
                    let actual_hash = scan
                        .extra_hash
                        .unwrap_or(NixHash::Sha256(scan.nar_sha256));
                    if exp_hash != &actual_hash {
                        return Err(FetcherError::hash_mismatch(
                            url.clone(),
                            exp_hash.clone(),
                            actual_hash,
                        ));
                    }

                    let store_path = build_ca_path(name, true, &actual_hash, [], false);
                    if let Some(existing) = self
                        .path_info_service
                        .get_metadata(*store_path.digest())
                        .await
                        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                    {
                        return Ok((store_path, existing));
                    }

                    let meta = PathMetadata {
                        store_path: store_path.to_owned(),
                        references: vec![],
                        nar_size: scan.nar_size,
                        nar_sha256: scan.nar_sha256,
                        signatures: vec![],
                        deriver: None,
                        ca: Some(CAHash::Nar(actual_hash)),
                    };
                    if let Some(reg) = self
                        .path_info_service
                        .put_from_disk(meta, out_file, DiskTransferMode::Move)
                        .await
                        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                    {
                        return Ok((store_path, reg));
                    }
                }
                Fetch::NAR { url, hash: exp_hash } => {
                    let staging = TempStagingDir::new(&store_dir).map_err(FetcherError::Io)?;
                    let out_dir = staging.path().join("out");
                    let r = self.download(url.clone(), Some(exp_hash)).await?;
                    let mut r = DecompressedReader::new(r).await?;
                    let ca = CAHash::Nar(exp_hash.clone());
                    let (nar_sha256, nar_size) =
                        extract_nar_to_disk_and_hash(&mut r, &out_dir, &Some(ca.clone()))
                            .await
                            .map_err(|e| match e {
                                NarIngestionError::HashMismatch { expected, actual } => {
                                    FetcherError::hash_mismatch(url.clone(), expected, actual)
                                }
                                other => {
                                    FetcherError::Io(std::io::Error::other(other.to_string()))
                                }
                            })?;

                    let store_path = build_ca_path(name, true, exp_hash, [], false);
                    let meta = PathMetadata {
                        store_path: store_path.to_owned(),
                        references: vec![],
                        nar_size,
                        nar_sha256,
                        signatures: vec![],
                        deriver: None,
                        ca: Some(ca),
                    };
                    if let Some(reg) = self
                        .path_info_service
                        .put_from_disk(meta, out_dir, DiskTransferMode::Move)
                        .await
                        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                    {
                        return Ok((store_path, reg));
                    }
                }
                Fetch::Tarball { .. } => {}
            }
        }

        let (sp, pi) = self.ingest_and_persist(name, fetch).await?;
        Ok((sp, pi.into_metadata()))
    }

    /// Ingests the data from a specified [Fetch], persists the returned node
    /// in the PathInfoService, and returns the calculated StorePath, as well as
    /// the root node pointing to the contents.
    /// The root node can be used to descend into the data without doing the
    /// lookup to the PathInfoService again.
    pub async fn ingest_and_persist<'a>(
        &self,
        name: &'a StorePathName,
        fetch: Fetch,
    ) -> Result<(StorePathRef<'a>, PathInfo), FetcherError> {
        // Fetch file, return the (unnamed) (File)Node of its contents, ca hash and filesize.
        let (node, ca_hash, size) = self.ingest(fetch).await?;

        // Calculate the store path to return, by calculating from ca_hash.
        let store_path = match &ca_hash {
            CAHash::Git(h) => nix_compat::store_path::build_git_ca_path(name, h),
            _ => build_ca_path(
                name,
                ca_hash.mode() == CAHashMode::Nar,
                &ca_hash.hash(),
                [],
                false,
            ),
        };

        // If the resulting hash is not a CAHash::Nar, we also need to invoke
        // `calculate_nar` to calculate this representation, as it's required in
        // the [PathInfo].
        // FUTUREWORK: allow ingest() to return multiple hashes, or have it feed
        // nar_calculation_service too?
        let (nar_size, nar_sha256) = match &ca_hash {
            CAHash::Nar(NixHash::Sha256(nar_sha256)) => (size, *nar_sha256),
            CAHash::Nar(_) | CAHash::Flat(_) | CAHash::Git(_) => self
                .nar_calculation_service
                .calculate_nar(&node)
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?,
            CAHash::Text(_) => unreachable!("Snix bug: fetch returned CAHash::Text"),
        };

        // Construct the PathInfo and persist it.
        let path_info = PathInfo {
            store_path: store_path.to_owned(),
            node: node.clone(),
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca_hash),
        };

        self.path_info_service
            .put(path_info.clone())
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

        Ok((store_path, path_info))
    }

    /// Download a single file URL without an upfront expected hash, computing the requested
    /// `HashAlgo` digest in Flat (`!executable`) or NAR (`executable`) mode and persisting it.
    pub async fn ingest_url_with_algo(
        &self,
        name: &StorePathName,
        url: Url,
        algo: HashAlgo,
        executable: bool,
    ) -> Result<(StorePath, PathMetadata, NixHash), FetcherError> {
        if let Some(store_dir) = self.path_info_service.local_store_dir() {
            let staging = TempStagingDir::new(&store_dir).map_err(FetcherError::Io)?;
            let out_file = staging.path().join("out");
            let mut r = self.download(url.clone(), None).await?;

            if !executable {
                let mut file = tokio::fs::File::create(&out_file).await?;
                let (_blob_size, actual_hash) = copy_buf_hashed(&mut r, &mut file, algo).await?;
                file.flush().await?;
                drop(file);

                let store_path = build_ca_path(name, false, &actual_hash, [], false);
                if let Some(existing) = self
                    .path_info_service
                    .get_metadata(*store_path.digest())
                    .await
                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                {
                    return Ok((store_path.to_owned(), existing, actual_hash));
                }

                let scan = scan_and_hash_path(out_file.clone(), vec![], DiskExtraHash::None)
                    .await
                    .map_err(FetcherError::Io)?;
                let meta = PathMetadata {
                    store_path: store_path.to_owned(),
                    references: vec![],
                    nar_size: scan.nar_size,
                    nar_sha256: scan.nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(CAHash::Flat(actual_hash.clone())),
                };
                if let Some(reg) = self
                    .path_info_service
                    .put_from_disk(meta, out_file, DiskTransferMode::Move)
                    .await
                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                {
                    return Ok((store_path.to_owned(), reg, actual_hash));
                }
            } else {
                use std::os::unix::fs::PermissionsExt;
                let mut file = tokio::fs::File::create(&out_file).await?;
                tokio::io::copy(&mut r, &mut file).await?;
                file.flush().await?;
                drop(file);
                tokio::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o755))
                    .await?;

                let extra_req = if algo == HashAlgo::Sha256 {
                    DiskExtraHash::None
                } else {
                    DiskExtraHash::Recursive(algo)
                };
                let scan = scan_and_hash_path(out_file.clone(), vec![], extra_req)
                    .await
                    .map_err(FetcherError::Io)?;
                let actual_hash = scan
                    .extra_hash
                    .unwrap_or(NixHash::Sha256(scan.nar_sha256));
                let store_path = build_ca_path(name, true, &actual_hash, [], false);
                if let Some(existing) = self
                    .path_info_service
                    .get_metadata(*store_path.digest())
                    .await
                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                {
                    return Ok((store_path.to_owned(), existing, actual_hash));
                }

                let meta = PathMetadata {
                    store_path: store_path.to_owned(),
                    references: vec![],
                    nar_size: scan.nar_size,
                    nar_sha256: scan.nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(CAHash::Nar(actual_hash.clone())),
                };
                if let Some(reg) = self
                    .path_info_service
                    .put_from_disk(meta, out_file, DiskTransferMode::Move)
                    .await
                    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
                {
                    return Ok((store_path.to_owned(), reg, actual_hash));
                }
            }
        }

        let mut r = self.download(url, None).await?;
        let mut blob_writer = self.blob_engine.open_write().await;
        let (node, ca_hash, actual_hash, nar_size, nar_sha256) = if !executable {
            let (blob_size, actual_hash) = copy_buf_hashed(&mut r, &mut blob_writer, algo).await?;
            let node = Node::File {
                digest: blob_writer.close().await?,
                size: blob_size,
                executable: false,
            };
            let (nar_size, nar_sha256) = self
                .nar_calculation_service
                .calculate_nar(&node)
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
            (
                node,
                CAHash::Flat(actual_hash.clone()),
                actual_hash,
                nar_size,
                nar_sha256,
            )
        } else {
            let blob_size = tokio::io::copy(&mut r, &mut blob_writer).await?;
            let digest = blob_writer.close().await?;
            let node = Node::File {
                digest,
                size: blob_size,
                executable: true,
            };
            let (nar_size, nar_sha256) = self
                .nar_calculation_service
                .calculate_nar(&node)
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
            let actual_hash = if algo == HashAlgo::Sha256 {
                NixHash::Sha256(nar_sha256)
            } else {
                let mut digester = NixHashDigester::new(algo);
                let mut nar_reader = snix_store::nar::Reader::new(
                    &node,
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                )
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = tokio::io::AsyncReadExt::read(&mut nar_reader, &mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    digester.update(&buf[..n]);
                }
                digester.finalize()
            };
            (
                node,
                CAHash::Nar(actual_hash.clone()),
                actual_hash,
                nar_size,
                nar_sha256,
            )
        };

        let store_path = build_ca_path(name, executable, &actual_hash, [], false).to_owned();
        let path_info = PathInfo {
            store_path: store_path.clone(),
            node,
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca_hash),
        };
        let persisted = self
            .path_info_service
            .put(path_info)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
        Ok((store_path, persisted.into_metadata(), actual_hash))
    }

    /// Download and unpack an archive URL, computing its NAR digest under the requested `HashAlgo`
    /// and persisting it as a recursive content-addressed store path.
    pub async fn ingest_tarball_with_algo(
        &self,
        name: &StorePathName,
        url: Url,
        algo: HashAlgo,
    ) -> Result<(StorePath, PathMetadata, NixHash), FetcherError> {
        let r = self.download(url, None).await?;
        let r = DecompressedReader::new(r).await?;
        let node = snix_castore::import::archive::ingest_archive(
            self.blob_engine.clone(),
            self.directory_service.clone(),
            r,
        )
        .await?;

        let (nar_size, nar_sha256) = self
            .nar_calculation_service
            .calculate_nar(&node)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

        let actual_hash = if algo == HashAlgo::Sha256 {
            NixHash::Sha256(nar_sha256)
        } else {
            let mut digester = NixHashDigester::new(algo);
            let mut nar_reader = snix_store::nar::Reader::new(
                &node,
                self.blob_engine.clone(),
                self.directory_service.clone(),
            )
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = tokio::io::AsyncReadExt::read(&mut nar_reader, &mut buf).await?;
                if n == 0 {
                    break;
                }
                digester.update(&buf[..n]);
            }
            digester.finalize()
        };

        let store_path = build_ca_path(name, true, &actual_hash, [], false).to_owned();
        let path_info = PathInfo {
            store_path: store_path.clone(),
            node,
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(CAHash::Nar(actual_hash.clone())),
        };
        let persisted = self
            .path_info_service
            .put(path_info)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
        Ok((store_path, persisted.into_metadata(), actual_hash))
    }

    /// Download a file URL and register it as a recursive NAR-addressed store path (`CAHash::Nar`),
    /// matching C++ Nix `builtins.fetchTree { type = "file"; ... }` / `downloadFile`.
    pub async fn ingest_file_as_nar(
        &self,
        name: &StorePathName,
        url: Url,
        exp_nar_sha256: Option<[u8; 32]>,
    ) -> Result<(StorePath, PathMetadata), FetcherError> {
        if let Some(exp) = exp_nar_sha256 {
            let expected_sp =
                build_ca_path(name, true, &NixHash::Sha256(exp), [], false).to_owned();
            if let Some(existing) = self
                .path_info_service
                .get_metadata(*expected_sp.digest())
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            {
                return Ok((expected_sp, existing));
            }
        }

        if let Some(store_dir) = self.path_info_service.local_store_dir() {
            use std::os::unix::fs::PermissionsExt;
            let staging = TempStagingDir::new(&store_dir).map_err(FetcherError::Io)?;
            let out_file = staging.path().join("out");
            let mut r = self.download(url.clone(), None).await?;
            let mut file = tokio::fs::File::create(&out_file).await?;
            tokio::io::copy(&mut r, &mut file).await?;
            file.flush().await?;
            drop(file);
            tokio::fs::set_permissions(&out_file, std::fs::Permissions::from_mode(0o644)).await?;

            let scan = scan_and_hash_path(out_file.clone(), vec![], DiskExtraHash::None)
                .await
                .map_err(FetcherError::Io)?;
            if let Some(exp) = exp_nar_sha256
                && exp != scan.nar_sha256
            {
                return Err(FetcherError::hash_mismatch(
                    url,
                    NixHash::Sha256(exp),
                    NixHash::Sha256(scan.nar_sha256),
                ));
            }

            let nar_hash = NixHash::Sha256(scan.nar_sha256);
            let store_path = build_ca_path(name, true, &nar_hash, [], false).to_owned();
            if let Some(existing) = self
                .path_info_service
                .get_metadata(*store_path.digest())
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            {
                return Ok((store_path, existing));
            }

            let meta = PathMetadata {
                store_path: store_path.clone(),
                references: vec![],
                nar_size: scan.nar_size,
                nar_sha256: scan.nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(CAHash::Nar(nar_hash)),
            };
            if let Some(reg) = self
                .path_info_service
                .put_from_disk(meta, out_file, DiskTransferMode::Move)
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            {
                return Ok((store_path, reg));
            }
        }

        let mut r = self.download(url.clone(), None).await?;
        let mut blob_writer = self.blob_engine.open_write().await;
        let blob_size = tokio::io::copy(&mut r, &mut blob_writer).await?;
        let node = Node::File {
            digest: blob_writer.close().await?,
            size: blob_size,
            executable: false,
        };
        let (nar_size, nar_sha256) = self
            .nar_calculation_service
            .calculate_nar(&node)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

        if let Some(exp) = exp_nar_sha256
            && exp != nar_sha256
        {
            return Err(FetcherError::hash_mismatch(
                url,
                NixHash::Sha256(exp),
                NixHash::Sha256(nar_sha256),
            ));
        }

        let nar_hash = NixHash::Sha256(nar_sha256);
        let store_path = build_ca_path(name, true, &nar_hash, [], false).to_owned();
        let path_info = PathInfo {
            store_path: store_path.clone(),
            node,
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(CAHash::Nar(nar_hash)),
        };
        let persisted = self
            .path_info_service
            .put(path_info)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;
        Ok((store_path, persisted.into_metadata()))
    }
}

#[cfg(test)]
mod tests {
    mod fetch {
        use super::super::*;
        use crate::fetchers::Fetch;
        use nix_compat::{nixbase32, nixhash::NixHash, store_path::StorePathNameBuf};
        use rstest::rstest;

        #[rstest]
        #[case::url_no_hash(
            Fetch::URL{
                url: Url::parse("https://raw.githubusercontent.com/aaptel/notmuch-extract-patch/f732a53e12a7c91a06755ebfab2007adc9b3063b/notmuch-extract-patch").unwrap(),
                exp_hash: None,
            },
            None,
            "notmuch-extract-patch"
        )]
        #[case::url_sha256(
            Fetch::URL{
                url: Url::parse("https://raw.githubusercontent.com/aaptel/notmuch-extract-patch/f732a53e12a7c91a06755ebfab2007adc9b3063b/notmuch-extract-patch").unwrap(),
                exp_hash: Some(NixHash::from_sri("sha256-Xa1Jbl2Eq5+L0ww+Ph1osA3Z/Dxe/RkN1/dITQCdXFk=").unwrap()),
            },
            Some(StorePathRef::from_bytes(b"06qi00hylriyfm0nl827crgjvbax84mz-notmuch-extract-patch").unwrap()),
            "notmuch-extract-patch"
        )]
        #[case::url_custom_name(
            Fetch::URL{
                url: Url::parse("https://test.example/owo").unwrap(),
                exp_hash: Some(NixHash::from_sri("sha256-Xa1Jbl2Eq5+L0ww+Ph1osA3Z/Dxe/RkN1/dITQCdXFk=").unwrap()),
            },
            Some(StorePathRef::from_bytes(b"06qi00hylriyfm0nl827crgjvbax84mz-notmuch-extract-patch").unwrap()),
            "notmuch-extract-patch"
        )]
        #[case::nar_sha256(
            Fetch::NAR{
                url: Url::parse("https://cache.nixos.org/nar/0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap(),
                hash: NixHash::from_sri("sha256-oj6yfWKbcEerK8D9GdPJtIAOveNcsH1ztGeSARGypRA=").unwrap(),
            },
            Some(StorePathRef::from_bytes(b"b40vjphshq4fdgv8s3yrp0bdlafi4920-0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap()),
            "0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz"
        )]
        #[case::nar_sha1(
            Fetch::NAR{
                url: Url::parse("https://cache.nixos.org/nar/0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap(),
                hash: NixHash::from_sri("sha1-F/fMsgwkXF8fPCg1v9zPZ4yOFIA=").unwrap(),
            },
            Some(StorePathRef::from_bytes(b"8kx7fdkdbzs4fkfb57xq0cbhs20ymq2n-0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap()),
            "0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz"
        )]
        #[case::nar_sha1(
            Fetch::Executable{
                url: Url::parse("https://cache.nixos.org/nar/0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap(),
                hash: NixHash::from_sri("sha1-NKNeU1csW5YJ4lCeWH3Z/apppNU=").unwrap(),
            },
            Some(StorePathRef::from_bytes(b"y92hm2xfk1009hrq0ix80j4m5k4j4w21-0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz").unwrap()),
            "0r8nqa1klm5v17ifc6z96m9wywxkjvgbnqq9pmy0sgqj53wj3n12.nar.xz"
        )]
        fn fetch_store_path(
            #[case] fetch: Fetch,
            #[case] exp_path: Option<StorePathRef>,
            #[case] name: StorePathNameBuf,
        ) {
            assert_eq!(
                exp_path,
                fetch.store_path(&name),
                "unexpected calculated store path"
            );
        }

        #[test]
        fn fetch_tarball_store_path() {
            let url = Url::parse("https://github.com/NixOS/nixpkgs/archive/91050ea1e57e50388fa87a3302ba12d188ef723a.tar.gz").unwrap();
            let exp_sha256 =
                nixbase32::decode_fixed("1hf6cgaci1n186kkkjq106ryf8mmlq9vnwgfwh625wa8hfgdn4dm")
                    .unwrap();
            let fetch = Fetch::Tarball {
                url,
                exp_nar_sha256: Some(exp_sha256),
            };

            assert_eq!(
                "7adgvk5zdfq4pwrhsm3n9lzypb12gw0g-source",
                &fetch
                    .store_path(StorePathName::source())
                    .unwrap()
                    .to_string(),
            )
        }
    }

    #[tokio::test]
    async fn fetch_closure_from_multiple_substituters_topological_order() {
        use super::*;
        use std::collections::{HashMap, HashSet};
        use std::sync::{Arc, Mutex};

        use nix_compat::nixbase32;
        use nix_compat::store_path::StorePath;
        use snix_castore::Node;
        use snix_castore::blob_engine::BlobEngine;
        use snix_store::nar::NarCalculationService;
        use snix_store::path_info::PathInfo;
        use snix_store::pathinfoservice::{MockPathInfoService, PathInfoService};
        use tokio::io::AsyncWriteExt;

        let tmp = tempfile::tempdir().unwrap();
        let cache_a = tmp.path().join("cache-a");
        let cache_b = tmp.path().join("cache-b");
        std::fs::create_dir_all(cache_a.join("nar")).unwrap();
        std::fs::create_dir_all(cache_b.join("nar")).unwrap();

        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: Arc<dyn NarCalculationService> = Arc::new(snix_store::nar::Renderer::new(
            blob_engine.clone(),
            dir_svc.clone(),
        ));

        let make_cache_entry = |cache_dir: &Path, sp_str: &str, payload: &[u8], refs: Vec<StorePath>| {
            let blob_engine = blob_engine.clone();
            let dir_svc = dir_svc.clone();
            let nar_calc = nar_calc.clone();
            let sp = StorePath::from_bytes(sp_str.as_bytes()).unwrap();
            let cache_dir = cache_dir.to_path_buf();
            let payload = payload.to_vec();
            async move {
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
                let mut reader = snix_store::nar::Reader::new(&node, blob_engine, dir_svc)
                    .await
                    .unwrap();
                let nar_b32 = nixbase32::encode(&nar_sha256);
                let nar_rel = format!("nar/{nar_b32}.nar");
                let mut nar_bytes = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut nar_bytes)
                    .await
                    .unwrap();
                std::fs::write(cache_dir.join(&nar_rel), nar_bytes).unwrap();
                let hash_b32 = nixbase32::encode(sp.digest());
                let mut narinfo = format!(
                    "StorePath: {}\nURL: {}\nCompression: none\nFileHash: sha256:{}\nFileSize: {}\nNarHash: sha256:{}\nNarSize: {}\n",
                    sp.to_absolute_path(),
                    nar_rel,
                    nar_b32,
                    nar_size,
                    nar_b32,
                    nar_size,
                );
                if !refs.is_empty() {
                    let rstr = refs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(" ");
                    narinfo.push_str(&format!("References: {rstr}\n"));
                }
                std::fs::write(cache_dir.join(format!("{hash_b32}.narinfo")), narinfo).unwrap();
                sp
            }
        };

        let dep_sp = make_cache_entry(
            &cache_b,
            "00000000000000000000000000000011-dep-in-cache-b",
            b"dep-bytes",
            vec![],
        )
        .await;
        let root_sp = make_cache_entry(
            &cache_a,
            "00000000000000000000000000000022-root-in-cache-a",
            b"root-bytes",
            vec![dep_sp.clone()],
        )
        .await;

        let store_map: Arc<Mutex<HashMap<[u8; 20], PathInfo>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let puts: Arc<Mutex<Vec<StorePath>>> = Arc::new(Mutex::new(Vec::new()));
        let mut mock_pi = MockPathInfoService::new();
        mock_pi.expect_local_store_dir().returning(|| None);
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
            let puts_ref = puts.clone();
            mock_pi.expect_put().returning(move |pi| {
                puts_ref.lock().unwrap().push(pi.store_path.clone());
                m.lock().unwrap().insert(*pi.store_path.digest(), pi.clone());
                Ok(pi)
            });
        }
        let pi_svc = Arc::new(mock_pi);
        let fetcher = Fetcher::new(
            blob_engine,
            dir_svc,
            pi_svc as Arc<dyn PathInfoService>,
            nar_calc,
            vec![],
        );

        let subs = vec![
            Url::from_directory_path(&cache_a).unwrap(),
            Url::from_directory_path(&cache_b).unwrap(),
        ];
        let got = fetcher
            .fetch_closure_from_substituters(&subs, &root_sp, &[], false)
            .await
            .unwrap();
        assert_eq!(got.store_path, root_sp);

        let puts = puts.lock().unwrap().clone();
        assert_eq!(puts, vec![dep_sp.clone(), root_sp.clone()]);
        let unique: HashSet<_> = puts.into_iter().collect();
        assert_eq!(unique.len(), 2);
    }

    #[test]
    fn test_remove_writable_recursive_preserves_symlink_target_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let protected = tmp.path().join("protected");
        std::fs::create_dir_all(&protected).unwrap();
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o555)).unwrap();

        let scratch = tmp.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&protected, scratch.join("store-link")).unwrap();

        super::remove_writable_recursive(&scratch);
        assert!(!scratch.exists());
        assert_eq!(
            std::fs::symlink_metadata(&protected)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        let _ = std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o755));
    }

    #[tokio::test]
    async fn narinfo_negative_cache_and_parallel_local_store_substitution() {
        use super::*;
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use snix_store::pathinfoservice::MockPathInfoService;

        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let store_dir = tmp.path().join("nix/store");
        std::fs::create_dir_all(cache.join("nar")).unwrap();
        std::fs::create_dir_all(&store_dir).unwrap();

        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: Arc<dyn NarCalculationService> = Arc::new(snix_store::nar::Renderer::new(
            blob_engine.clone(),
            dir_svc.clone(),
        ));

        let meta_map: Arc<Mutex<HashMap<[u8; 20], PathMetadata>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let commits: Arc<Mutex<Vec<StorePath>>> = Arc::new(Mutex::new(Vec::new()));

        let mut mock_pi = MockPathInfoService::new();
        {
            let dir_c = store_dir.clone();
            mock_pi
                .expect_local_store_dir()
                .returning(move || Some(dir_c.clone()));
        }
        {
            let m = meta_map.clone();
            mock_pi
                .expect_get_metadata()
                .returning(move |d| Ok(m.lock().unwrap().get(&d).cloned()));
        }
        {
            let m = meta_map.clone();
            let c = commits.clone();
            let dir_c = store_dir.clone();
            mock_pi
                .expect_put_from_disk()
                .returning(move |meta, src_path, mode| {
                    let _ = mode;
                    let dest = dir_c.join(meta.store_path.to_string());
                    if !dest.exists() {
                        std::fs::rename(&src_path, &dest)
                            .map_err(|e| Box::new(e) as snix_store::pathinfoservice::Error)?;
                    }
                    c.lock().unwrap().push(meta.store_path.clone());
                    m.lock()
                        .unwrap()
                        .insert(*meta.store_path.digest(), meta.clone());
                    Ok(Some(meta))
                });
        }

        let fetcher = Fetcher::new(
            blob_engine.clone(),
            dir_svc.clone(),
            Arc::new(mock_pi) as Arc<dyn PathInfoService>,
            nar_calc.clone(),
            vec![],
        );

        let subs = vec![Url::from_directory_path(&cache).unwrap()];
        let miss_sp = StorePath::from_bytes(b"00000000000000000000000000000099-missing").unwrap();
        assert!(
            fetcher
                .fetch_closure_from_substituters_metadata(&subs, &miss_sp, &[], false)
                .await
                .is_err()
        );
        let sub_base = subs[0].as_str().trim_end_matches('/').to_string();
        assert!(
            fetcher
                .narinfo_negative_cache
                .lock()
                .contains(&(sub_base.clone(), *miss_sp.digest()))
        );
        // Second call hits negative cache cleanly.
        assert!(
            fetcher
                .fetch_closure_from_substituters_metadata(&subs, &miss_sp, &[], false)
                .await
                .is_err()
        );
        // Zero TTL clears and disables negative cache.
        fetcher.set_narinfo_negative_ttl(std::time::Duration::ZERO);
        assert!(fetcher.narinfo_negative_cache.lock().is_empty());
        assert!(
            fetcher
                .fetch_closure_from_substituters_metadata(&subs, &miss_sp, &[], false)
                .await
                .is_err()
        );
        assert!(fetcher.narinfo_negative_cache.lock().is_empty());

        // Seed dep -> mid1, mid2 -> root to verify parallel disk extraction + topological commit.
        let write_entry = |sp_str: &str, payload: &[u8], refs: Vec<StorePath>| {
            let blob_engine = blob_engine.clone();
            let dir_svc = dir_svc.clone();
            let nar_calc = nar_calc.clone();
            let cache = cache.clone();
            let sp = StorePath::from_bytes(sp_str.as_bytes()).unwrap();
            let payload = payload.to_vec();
            async move {
                let digest = {
                    let mut bw = blob_engine.open_write().await;
                    tokio::io::AsyncWriteExt::write_all(&mut bw, &payload)
                        .await
                        .unwrap();
                    bw.close().await.unwrap()
                };
                let node = snix_castore::Node::File {
                    digest,
                    size: payload.len() as u64,
                    executable: false,
                };
                let (nar_size, nar_sha256) = nar_calc.calculate_nar(&node).await.unwrap();
                let mut reader = snix_store::nar::Reader::new(&node, blob_engine, dir_svc)
                    .await
                    .unwrap();
                let nar_b32 = nix_compat::nixbase32::encode(&nar_sha256);
                let nar_rel = format!("nar/{nar_b32}.nar");
                let mut nar_bytes = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut nar_bytes)
                    .await
                    .unwrap();
                std::fs::write(cache.join(&nar_rel), nar_bytes).unwrap();
                let hash_b32 = nix_compat::nixbase32::encode(sp.digest());
                let mut narinfo = format!(
                    "StorePath: {}\nURL: {}\nCompression: none\nFileHash: sha256:{}\nFileSize: {}\nNarHash: sha256:{}\nNarSize: {}\n",
                    sp.to_absolute_path(),
                    nar_rel,
                    nar_b32,
                    nar_size,
                    nar_b32,
                    nar_size,
                );
                if !refs.is_empty() {
                    let rstr = refs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(" ");
                    narinfo.push_str(&format!("References: {rstr}\n"));
                }
                std::fs::write(cache.join(format!("{hash_b32}.narinfo")), narinfo).unwrap();
                sp
            }
        };

        let dep = write_entry("00000000000000000000000000000010-dep", b"dep", vec![]).await;
        let mid1 = write_entry("00000000000000000000000000000020-mid1", b"mid1", vec![dep.clone()]).await;
        let mid2 = write_entry("00000000000000000000000000000030-mid2", b"mid2", vec![dep.clone()]).await;
        let root = write_entry(
            "00000000000000000000000000000040-root",
            b"root",
            vec![mid1.clone(), mid2.clone()],
        )
        .await;

        let got = fetcher
            .fetch_closure_from_substituters_metadata(&subs, &root, &[], false)
            .await
            .unwrap();
        assert_eq!(got.store_path, root);
        for sp in [&dep, &mid1, &mid2, &root] {
            assert!(meta_map.lock().unwrap().contains_key(sp.digest()));
            assert!(store_dir.join(sp.to_string()).exists());
        }
        let order = commits.lock().unwrap().clone();
        assert_eq!(order.len(), 4);
        assert_eq!(order[0], dep);
        assert_eq!(order[3], root);
    }

    #[test]
    fn single_file_nar_hasher_matches_nar_writer() {
        use super::*;
        for executable in [false, true] {
            for len in [0usize, 1, 7, 8, 9, 1024] {
                let data: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
                let mut ref_nar = Vec::new();
                {
                    let node = nix_compat::nar::writer::open(&mut ref_nar).unwrap();
                    let mut cur = std::io::Cursor::new(&data);
                    node.file(executable, len as u64, &mut cur).unwrap();
                }
                let expected_size = ref_nar.len() as u64;
                let NixHash::Sha256(expected_sha) = HashAlgo::Sha256.digest_bytes(&ref_nar) else {
                    unreachable!()
                };

                let mut hasher = SingleFileNarHasher::new(len as u64, executable);
                for chunk in data.chunks(17) {
                    hasher.update(chunk);
                }
                let (got_size, got_sha) = hasher.finish_if_exact().expect("exact length");
                assert_eq!(
                    got_size, expected_size,
                    "size mismatch for len={len}, executable={executable}"
                );
                assert_eq!(
                    got_sha, expected_sha,
                    "sha256 mismatch for len={len}, executable={executable}"
                );
            }
        }
    }

    #[test]
    fn github_release_manifest_helpers_and_http_connections() {
        use super::*;

        assert!(is_github_release_substituter(
            &Url::parse("https://github.com/hatake716/ringo/releases/download/nix-cache").unwrap()
        ));
        assert!(!is_github_release_substituter(
            &Url::parse("https://cache.nixos.org").unwrap()
        ));
        assert!(!is_github_release_substituter(
            &Url::parse("file:///tmp/nix-cache").unwrap()
        ));
        assert!(!is_github_release_substituter(
            &Url::parse("https://github.com/hatake716/ringo").unwrap()
        ));

        let valid_hash = "0jzmpy6g16rvksjp6ifg8zbdlg6d44p2";
        let valid_json = format!(
            r#"{{"schemaVersion":1,"entries":{{"{valid_hash}":{{"nar":"x.nar.zst"}}}}}}"#
        );
        let parsed = parse_cache_manifest_hashes(&valid_json).expect("valid manifest must parse");
        assert_eq!(parsed.len(), 1);
        assert!(parsed.contains(&nix_compat::nixbase32::decode_fixed::<20>(valid_hash.as_bytes()).unwrap()));

        assert!(parse_cache_manifest_hashes(r#"{"entries":{}}"#).is_none());
        assert!(
            parse_cache_manifest_hashes(
                r#"{"entries":{"not-a-valid-nixbase32-digest":{}}}"#
            )
            .is_none()
        );
        assert!(parse_cache_manifest_hashes("{invalid json").is_none());

        let blob_engine = snix_castore::utils::gen_test_blob_engine();
        let dir_svc = std::sync::Arc::new(snix_castore::utils::gen_test_directory_service());
        let nar_calc: std::sync::Arc<dyn NarCalculationService> =
            std::sync::Arc::new(snix_store::nar::Renderer::new(
                blob_engine.clone(),
                dir_svc.clone(),
            ));
        let mock_pi = snix_store::pathinfoservice::MockPathInfoService::new();
        let fetcher = Fetcher::new(
            blob_engine,
            dir_svc,
            std::sync::Arc::new(mock_pi) as std::sync::Arc<dyn PathInfoService>,
            nar_calc,
            vec![],
        );
        assert_eq!(*fetcher.http_connections.read(), DEFAULT_HTTP_CONNECTIONS);
        fetcher.set_http_connections(10);
        assert_eq!(*fetcher.http_connections.read(), 10);
        fetcher.set_http_connections(0);
        assert_eq!(*fetcher.http_connections.read(), MAX_HTTP_CONNECTIONS);
        fetcher.set_http_connections(200);
        assert_eq!(*fetcher.http_connections.read(), MAX_HTTP_CONNECTIONS);
    }
}
