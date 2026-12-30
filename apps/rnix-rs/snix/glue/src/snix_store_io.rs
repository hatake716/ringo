//! This module provides an implementation of EvalIO talking to snix-store.
use nix_compat::store_path::StorePathRef;
use snix_build::buildservice::BuildService;
use snix_build_glue::scheduler::BuildScheduler;
use snix_castore::directoryservice::traversal::descend_to;
use snix_eval::{EvalIO, FileType, StdIO};
use snix_store::nar::NarCalculationService;
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    sync::Arc,
};
use tokio_util::io::SyncIoBridge;
use tracing::{Level, error, instrument};
use url::Url;

use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::pathinfoservice::{PathInfo, PathInfoService};

/// Implements [EvalIO], asking given [PathInfoService], [DirectoryService]
/// and [BlobEngine].
///
/// In case the given path does not exist in these stores, we ask StdIO.
/// This is to both cover cases of syntactically valid store paths, that exist
/// on the filesystem (still managed by Nix), as well as being able to read
/// files outside store paths.
///
/// This structure is also directly used by the derivation builtins
/// and tightly coupled to it.
///
/// In the future, we may revisit that coupling and figure out how to generalize this interface and
/// hide this implementation detail of the glue itself so that glue can be used with more than one
/// implementation of "Snix Store IO" which does not necessarily bring the concept of blob service,
/// directory service or path info service.
pub type StorePathValidator =
    Arc<dyn Fn(&nix_compat::store_path::StorePath) -> bool + Send + Sync>;

pub struct SnixStoreIO {
    pub scheduler: Arc<BuildScheduler>,

    std_io: StdIO,
    pub(crate) tokio_handle: tokio::runtime::Handle,
    direct_store_dir: Option<std::path::PathBuf>,
    logical_store_dir: String,
    path_validator: Option<StorePathValidator>,
    verified_on_disk: std::sync::RwLock<std::collections::HashSet<[u8; 20]>>,
}

impl SnixStoreIO {
    pub fn new(
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        path_info_service: Arc<dyn PathInfoService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
        build_service: Arc<dyn BuildService>,
        tokio_handle: tokio::runtime::Handle,
        hashed_mirrors: Vec<Url>,
    ) -> Self {
        let max_concurrent_jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::new_with_concurrency(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            build_service,
            tokio_handle,
            hashed_mirrors,
            max_concurrent_jobs,
            max_concurrent_jobs.max(8),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_concurrency(
        blob_engine: Arc<dyn BlobEngine>,
        directory_service: Arc<dyn DirectoryService>,
        path_info_service: Arc<dyn PathInfoService>,
        nar_calculation_service: Arc<dyn NarCalculationService>,
        build_service: Arc<dyn BuildService>,
        tokio_handle: tokio::runtime::Handle,
        hashed_mirrors: Vec<Url>,
        max_concurrent_jobs: usize,
        max_concurrent_fetches: usize,
    ) -> Self {
        Self {
            scheduler: Arc::new(BuildScheduler::new(
                blob_engine,
                directory_service,
                path_info_service,
                nar_calculation_service,
                build_service,
                hashed_mirrors,
                max_concurrent_jobs,
                max_concurrent_fetches,
            )),
            std_io: StdIO {},
            tokio_handle,
            direct_store_dir: None,
            logical_store_dir: nix_compat::store_path::current_store_dir().into_owned(),
            path_validator: None,
            verified_on_disk: std::sync::RwLock::new(std::collections::HashSet::new()),
        }
    }

    /// Configure the logical store directory returned by `builtins.storeDir` (e.g. `"/nix/store"`).
    pub fn with_logical_store_dir(mut self, dir: String) -> Self {
        self.logical_store_dir = nix_compat::store_path::normalize_store_dir(&dir);
        self
    }

    /// Enable direct POSIX filesystem reads when the store path is already materialized on
    /// disk under `dir` (whether `dir == "/nix/store"` or `--store local?root=...`) and valid
    /// in the store database / daemon.
    pub fn with_direct_store_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.direct_store_dir = Some(dir);
        self
    }

    /// Attach an explicit store-path validity check (used by `nix-daemon` clients to handle
    /// uncheckpointed SQLite WAL paths accurately).
    pub fn with_path_validator(mut self, validator: StorePathValidator) -> Self {
        self.path_validator = Some(validator);
        self
    }

    fn physical_path_for_store_path(
        &self,
        store_path: &StorePathRef<'_>,
        rest: &std::path::Path,
    ) -> Option<std::path::PathBuf> {
        let direct_dir = self.direct_store_dir.as_deref()?;
        let base = direct_dir.join(store_path.to_string());
        if rest.as_os_str().is_empty() {
            Some(base)
        } else {
            Some(base.join(rest))
        }
    }

    /// Check whether `store_path` is materialized under `direct_store_dir` and valid in the store.
    fn is_valid_on_disk(&self, store_path: &StorePathRef<'_>) -> bool {
        let Some(direct_dir) = self.direct_store_dir.as_deref() else {
            return false;
        };
        if self
            .verified_on_disk
            .read()
            .expect("verified_on_disk lock poisoned")
            .contains(store_path.digest())
        {
            return true;
        }
        let disk_path = direct_dir.join(store_path.to_string());
        if disk_path.symlink_metadata().is_err() {
            return false;
        }
        let valid = if let Some(ref validator) = self.path_validator {
            validator(&store_path.to_owned())
        } else {
            self.tokio_handle
                .block_on(self.scheduler.path_info_service.has(*store_path.digest()))
                .unwrap_or(false)
        };
        if valid
            && let Ok(mut set) = self.verified_on_disk.write()
        {
            set.insert(*store_path.digest());
        }
        valid
    }

    /// Ensure a store path is realized under `direct_store_dir`, returning `Ok(true)` if the
    /// path is now valid on disk and can be accessed via direct POSIX I/O.
    fn try_realize_valid_on_disk(&self, store_path: &StorePathRef<'_>) -> io::Result<bool> {
        if self.direct_store_dir.is_none() {
            return Ok(false);
        }
        if self.is_valid_on_disk(store_path) {
            return Ok(true);
        }
        if self
            .tokio_handle
            .block_on(self.scheduler.realize_known_store_path_metadata(store_path))?
            .is_some()
            && self.is_valid_on_disk(store_path)
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Map a logical store path `/nix/store/<sp>/...` to its physical path under
    /// `direct_store_dir` when `--store local?root=...` is active and `<sp>` is valid on disk.
    /// Returns `(resolved_path, remapped)`.
    pub fn resolve_physical_store_path<'a>(
        &self,
        path: &'a std::path::Path,
    ) -> io::Result<(std::borrow::Cow<'a, std::path::Path>, bool)> {
        let norm = normalize_if_absolute(path);
        if self.direct_store_dir.is_some()
            && let Ok((store_path, rest)) = StorePathRef::from_absolute_path_full(norm.as_ref())
            && self.try_realize_valid_on_disk(&store_path)?
            && let Some(phys) = self.physical_path_for_store_path(&store_path, rest)
        {
            let remapped = phys.as_path() != norm.as_ref();
            return Ok((std::borrow::Cow::Owned(phys), remapped));
        }
        Ok((norm, false))
    }

    fn try_resolve_disk_path(
        &self,
        norm_path: &std::path::Path,
        store_path: &StorePathRef<'_>,
    ) -> io::Result<Option<(std::path::PathBuf, bool)>> {
        if !self.try_realize_valid_on_disk(store_path)? {
            return Ok(None);
        }
        let Ok((_, rest)) = StorePathRef::from_absolute_path_full(norm_path) else {
            return Ok(None);
        };
        Ok(self.physical_path_for_store_path(store_path, rest).map(|phys| {
            let remapped = phys.as_path() != norm_path;
            (phys, remapped)
        }))
    }

    /// Async check whether a `StorePath` is already present in the store (cache/disk/daemon).
    pub async fn has_valid_store_path_async(
        &self,
        store_path: &nix_compat::store_path::StorePath,
    ) -> bool {
        if let Some(direct_dir) = self.direct_store_dir.as_deref() {
            if self
                .verified_on_disk
                .read()
                .expect("verified_on_disk lock poisoned")
                .contains(store_path.digest())
            {
                return true;
            }
            if self
                .scheduler
                .path_info_service
                .has(*store_path.digest())
                .await
                .unwrap_or(false)
            {
                let disk_path = direct_dir.join(store_path.to_string());
                if disk_path.symlink_metadata().is_ok() {
                    self.verified_on_disk
                        .write()
                        .expect("verified_on_disk lock poisoned")
                        .insert(*store_path.digest());
                }
                return true;
            }
            return false;
        }
        self.scheduler
            .path_info_service
            .has(*store_path.digest())
            .await
            .unwrap_or(false)
    }

    /// for a given [StorePath] and additional [snix_castore::Path] inside the store path,
    /// look up the [PathInfo], and if it exists, and then uses
    /// [descend_to] to return the [Node] specified by `sub_path`.
    ///
    /// In case there is no PathInfo yet, we ask [BuildScheduler] to realize it.
    ///
    /// [StorePath]: nix_compat::store_path::StorePath
    /// [descend_to]: snix_castore::directoryservice::traversal::descend_to
    async fn store_path_to_path_info(
        &self,
        store_path: &StorePathRef<'_>,
        sub_path: &snix_castore::Path,
    ) -> io::Result<Option<PathInfo>> {
        let mut path_info = match self.scheduler.realize_known_store_path(store_path).await? {
            Some(pi) => pi,
            None => return Ok(None),
        };

        Ok(descend_to(
            &self.scheduler.directory_service,
            path_info.node.clone(),
            sub_path,
        )
        .await
        .map_err(io::Error::other)?
        .map(|node| {
            path_info.node = node;
            path_info
        }))
    }
    /// Resolve a store path + sub_path, walking components one by one so intermediate directory
    /// symlinks are followed (like POSIX `stat`/`lstat`) up to 40 hops (`SYMLOOP_MAX`).
    /// When `follow_final` is true, a symlink at the final component is also resolved.
    async fn resolve_with_symlinks(
        &self,
        initial_path: &std::path::Path,
        follow_final: bool,
    ) -> io::Result<Option<PathInfo>> {
        use std::os::unix::ffi::OsStrExt;
        use std::path::PathBuf;

        let mut cur_path: PathBuf = normalize_path(initial_path);
        let mut hops = 0usize;

        'restart: loop {
            if hops >= 40 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("too many levels of symbolic links while resolving {initial_path:?}"),
                ));
            }
            let Ok((store_path, sub_path)) = parse_store_and_sub_path(&cur_path) else {
                return Ok(None);
            };
            let Some(mut root_info) = self
                .store_path_to_path_info(&store_path, snix_castore::Path::ROOT)
                .await?
            else {
                return Ok(None);
            };

            let comps: Vec<snix_castore::PathComponent> = sub_path.components().collect();
            let mut cur_node = root_info.node.clone();
            let mut walked_path = PathBuf::from(store_path.to_absolute_path());

            for (idx, comp) in comps.iter().enumerate() {
                let is_last = idx + 1 == comps.len();
                let single_rel = snix_castore::Path::from_bytes(comp.as_ref())
                    .ok_or_else(|| io::Error::other("invalid path component"))?;
                let Some(next_node) = descend_to(
                    &self.scheduler.directory_service,
                    cur_node,
                    single_rel,
                )
                .await
                .map_err(io::Error::other)?
                else {
                    return Ok(None);
                };

                walked_path.push(OsStr::from_bytes(comp.as_ref()));

                if let Node::Symlink { ref target } = next_node
                    && (!is_last || follow_final)
                {
                    hops += 1;
                    let target_os = OsStr::from_bytes(target.as_ref());
                    let target_path = std::path::Path::new(target_os);
                    let mut next_full = if target_path.is_absolute() {
                        target_path.to_path_buf()
                    } else {
                        let parent = walked_path
                            .parent()
                            .unwrap_or_else(|| std::path::Path::new("/"));
                        parent.join(target_path)
                    };
                    for rem in &comps[idx + 1..] {
                        next_full.push(OsStr::from_bytes(rem.as_ref()));
                    }
                    cur_path = normalize_path(&next_full);
                    continue 'restart;
                }

                cur_node = next_node;
            }

            // Handle case where store path root itself is a symlink
            if comps.is_empty()
                && follow_final
                && let Node::Symlink { ref target } = cur_node
            {
                hops += 1;
                let target_os = OsStr::from_bytes(target.as_ref());
                let target_path = std::path::Path::new(target_os);
                cur_path = if target_path.is_absolute() {
                    normalize_path(target_path)
                } else {
                    let parent = walked_path
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new("/"));
                    normalize_path(&parent.join(target_path))
                };
                continue 'restart;
            }

            root_info.node = cur_node;
            return Ok(Some(root_info));
        }
    }

    async fn resolve_following_symlinks(
        &self,
        initial_path: &std::path::Path,
    ) -> io::Result<Option<PathInfo>> {
        self.resolve_with_symlinks(initial_path, true).await
    }
}

/// Lexically normalize `.` and `..` components without touching the filesystem.
fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn normalize_if_absolute(path: &std::path::Path) -> std::borrow::Cow<'_, std::path::Path> {
    if path.is_absolute() {
        std::borrow::Cow::Owned(normalize_path(path))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

/// Helper function peeking at a [snix_castore::Node] and returning its [FileType]
fn node_get_type(node: &Node) -> FileType {
    match node {
        Node::Directory { .. } => FileType::Directory,
        Node::File { .. } => FileType::Regular,
        Node::Symlink { .. } => FileType::Symlink,
    }
}

// Helper function converting a [std::path::Path] to a [StorePath] and [snix_castore::Path].
#[cfg(unix)]
fn parse_store_and_sub_path<'a>(
    path: &'a std::path::Path,
) -> io::Result<(StorePathRef<'a>, &'a snix_castore::Path)> {
    let (store_path, rest) =
        StorePathRef::from_absolute_path_full(path).map_err(std::io::Error::other)?;

    use std::os::unix::ffi::OsStrExt;
    let sub_path = snix_castore::Path::from_bytes(rest.as_os_str().as_bytes())
        .ok_or_else(|| std::io::Error::other("sub_path is no valid path"))?;

    Ok((store_path, sub_path))
}

impl EvalIO for SnixStoreIO {
    #[instrument(skip(self), ret(level = Level::TRACE), err)]
    fn path_exists(&self, path: &std::path::Path) -> io::Result<bool> {
        let path = normalize_if_absolute(path);
        let path = path.as_ref();
        if let Ok((store_path, _)) = parse_store_and_sub_path(path) {
            if let Some((phys, remapped)) = self.try_resolve_disk_path(path, &store_path)? {
                if !remapped {
                    return self.std_io.path_exists(&phys);
                }
                if self.std_io.path_exists(&phys)? {
                    return Ok(true);
                }
            }
            if self
                .tokio_handle
                .block_on(self.resolve_with_symlinks(path, true))?
                .is_some()
            {
                Ok(true)
            } else {
                // As snix-store doesn't manage /nix/store on the filesystem,
                // we still need to also ask self.std_io here.
                self.std_io.path_exists(path)
            }
        } else {
            // The store path is no store path, so do regular StdIO.
            self.std_io.path_exists(path)
        }
    }

    #[instrument(skip(self), err)]
    fn open(&self, path: &std::path::Path) -> io::Result<Box<dyn io::Read>> {
        let path = normalize_if_absolute(path);
        let path = path.as_ref();
        if let Ok((store_path, _)) = parse_store_and_sub_path(path) {
            if let Some((phys, remapped)) = self.try_resolve_disk_path(path, &store_path)? {
                if !remapped {
                    return self.std_io.open(&phys);
                }
                match self.std_io.open(&phys) {
                    Ok(reader) => return Ok(reader),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            self.tokio_handle.block_on(async {
                if let Some(path_info) = self.resolve_following_symlinks(path).await? {
                    // depending on the node type, treat open differently
                    match path_info.node {
                        Node::Directory { .. } => Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("tried to open directory at {path:?}"),
                        )),
                        Node::File { digest, size, .. } => {
                            if let Some(blob_reader) = self
                                .scheduler
                                .blob_engine
                                .open_read(&digest, Some(size))
                                .await
                                .map_err(std::io::Error::other)?
                            {
                                Ok(Box::new(SyncIoBridge::new(blob_reader)) as Box<dyn io::Read>)
                            } else {
                                error!(
                                    blob.digest = %digest,
                                    "blob not found",
                                );
                                Err(io::Error::new(
                                    io::ErrorKind::NotFound,
                                    format!("blob {} not found", digest),
                                ))
                            }
                        }
                        Node::Symlink { .. } => {
                            unreachable!("resolve_following_symlinks never returns Symlink")
                        }
                    }
                } else {
                    // As snix-store doesn't manage /nix/store on the filesystem,
                    // we still need to also ask self.std_io here.
                    self.std_io.open(path)
                }
            })
        } else {
            // The store path is no store path, so do regular StdIO.
            self.std_io.open(path)
        }
    }

    #[instrument(skip(self), ret(level = Level::TRACE), err)]
    fn file_type(&self, path: &std::path::Path) -> io::Result<FileType> {
        let path = normalize_if_absolute(path);
        let path = path.as_ref();
        if let Ok((store_path, _)) = parse_store_and_sub_path(path) {
            if let Some((phys, _remapped)) = self.try_resolve_disk_path(path, &store_path)? {
                return self.std_io.file_type(&phys);
            }
            if let Some(path_info) = self
                .tokio_handle
                .block_on(async { self.resolve_with_symlinks(path, false).await })?
            {
                Ok(node_get_type(&path_info.node))
            } else {
                self.std_io.file_type(path)
            }
        } else {
            self.std_io.file_type(path)
        }
    }

    #[instrument(skip(self), ret(level = Level::TRACE), err)]
    fn read_dir(&self, path: &std::path::Path) -> io::Result<Vec<(bytes::Bytes, FileType)>> {
        let path = normalize_if_absolute(path);
        let path = path.as_ref();
        if let Ok((store_path, _)) = parse_store_and_sub_path(path) {
            if let Some((phys, remapped)) = self.try_resolve_disk_path(path, &store_path)? {
                if !remapped {
                    return self.std_io.read_dir(&phys);
                }
                match self.std_io.read_dir(&phys) {
                    Ok(entries) => return Ok(entries),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            self.tokio_handle.block_on(async {
                if let Some(path_info) = self.resolve_following_symlinks(path).await? {
                    match path_info.node {
                        Node::Directory { digest, .. } => {
                            // fetch the Directory itself.
                            let directory = self
                                .scheduler
                                .directory_service
                                .as_ref()
                                .get(&digest)
                                .await
                                .map_err(std::io::Error::other)?
                                .ok_or_else(|| {
                                    error!(
                                        directory.digest = %digest,
                                        path = ?path,
                                        "directory not found",
                                    );
                                    io::Error::new(
                                        io::ErrorKind::NotFound,
                                        format!("directory {digest} does not exist"),
                                    )
                                })?;

                            // construct children from nodes
                            Ok(directory
                                .into_nodes()
                                .map(|(name, node)| (name.into(), node_get_type(&node)))
                                .collect())
                        }
                        Node::File { .. } => Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("tried to readdir path {path:?}, which is a file"),
                        )),
                        Node::Symlink { .. } => {
                            unreachable!("resolve_following_symlinks never returns Symlink")
                        }
                    }
                } else {
                    self.std_io.read_dir(path)
                }
            })
        } else {
            self.std_io.read_dir(path)
        }
    }

    #[instrument(skip(self), ret(level = Level::TRACE), err)]
    fn import_path(&self, path: &std::path::Path) -> io::Result<std::path::PathBuf> {
        let (phys_path, _) = self.resolve_physical_store_path(path)?;
        let file_name = path
            .file_name()
            .or_else(|| phys_path.file_name())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidFilename,
                    "path without basename encountered",
                )
            })?;
        let name = nix_compat::store_path::StorePathName::from_os_str(file_name)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let path_info = self.tokio_handle.block_on({
            snix_store::import::import_path_as_nar_ca_metadata(
                phys_path.as_ref(),
                name,
                &self.scheduler.blob_engine,
                &self.scheduler.directory_service,
                &self.scheduler.path_info_service,
                &self.scheduler.nar_calculation_service,
            )
        })?;

        // From the returned PathInfo, extract the store path and return it.
        Ok(path_info.store_path.to_absolute_path().into())
    }

    #[instrument(skip(self), ret(level = Level::TRACE))]
    fn store_dir(&self) -> Option<String> {
        Some(self.logical_store_dir.clone())
    }

    fn get_env(&self, key: &OsStr) -> Option<OsString> {
        env::var_os(key)
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, rc::Rc, sync::Arc};

    use bstr::ByteSlice;
    use clap::Parser;
    use snix_build::buildservice::DummyBuildService;

    use snix_eval::{EvalIO, EvaluationResult};
    use snix_store::utils::{ServiceUrlsMemory, construct_services};
    use tempfile::TempDir;

    use super::SnixStoreIO;
    use crate::builtins::{add_derivation_builtins, add_fetcher_builtins, add_import_builtins};

    /// evaluates a given nix expression and returns the result.
    /// Takes care of setting up the evaluator so it knows about the
    // `derivation` builtin.
    fn eval(str: &str) -> EvaluationResult {
        let tokio_runtime = tokio::runtime::Runtime::new().unwrap();
        let (
            _blob_store,
            _chunk_store,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        ) = tokio_runtime
            .block_on(async {
                construct_services(ServiceUrlsMemory::parse_from(std::iter::empty::<&str>())).await
            })
            .unwrap();

        let io = Rc::new(SnixStoreIO::new(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            Arc::<DummyBuildService>::default(),
            tokio_runtime.handle().clone(),
            Vec::new(),
        ));

        let mut eval_builder =
            snix_eval::Evaluation::builder(io.clone() as Rc<dyn EvalIO>).enable_import();
        eval_builder = add_derivation_builtins(eval_builder, Rc::clone(&io));
        eval_builder = add_fetcher_builtins(eval_builder, Rc::clone(&io));
        eval_builder = add_import_builtins(eval_builder, io);
        let eval = eval_builder.build();

        // run the evaluation itself.
        eval.evaluate(str, None)
    }

    /// Helper function that takes a &Path, and invokes a snix evaluator coercing that path to a string
    /// (via "${/this/path}"). The path can be both absolute or not.
    /// It returns Option<String>, depending on whether the evaluation succeeded or not.
    fn import_path_and_compare<P: AsRef<Path>>(p: P) -> Option<String> {
        // Try to import the path using "${/tmp/path/to/test}".
        // The format string looks funny, the {} passed to Nix needs to be
        // escaped.
        let code = format!(r#""${{{}}}""#, p.as_ref().display());
        let result = eval(&code);

        if !result.errors.is_empty() {
            return None;
        }

        let value = result.value.expect("must be some");
        match value {
            snix_eval::Value::String(s) => Some(s.to_str_lossy().into_owned()),
            _ => panic!("unexpected value type: {value:?}"),
        }
    }

    /// Import a directory with a zero-sized ".keep" regular file.
    /// Ensure it matches the (pre-recorded) store path that Nix would produce.
    #[test]
    fn import_directory() {
        let tmpdir = TempDir::new().unwrap();

        // create a directory named "test"
        let src_path = tmpdir.path().join("test");
        std::fs::create_dir(&src_path).unwrap();

        // write a regular file `.keep`.
        std::fs::write(src_path.join(".keep"), vec![]).unwrap();

        // importing the path with .../test at the end.
        assert_eq!(
            Some("/nix/store/gq3xcv4xrj4yr64dflyr38acbibv3rm9-test".to_string()),
            import_path_and_compare(&src_path)
        );

        // importing the path with .../test/. at the end.
        assert_eq!(
            Some("/nix/store/gq3xcv4xrj4yr64dflyr38acbibv3rm9-test".to_string()),
            import_path_and_compare(src_path.join("."))
        );
    }

    /// Import a file into the store. Nix uses the "recursive"/NAR-based hashing
    /// scheme for these.
    #[test]
    fn import_file() {
        let tmpdir = TempDir::new().unwrap();

        // write a regular file `empty`.
        std::fs::write(tmpdir.path().join("empty"), vec![]).unwrap();

        assert_eq!(
            Some("/nix/store/lx5i78a4izwk2qj1nq8rdc07y8zrwy90-empty".to_string()),
            import_path_and_compare(tmpdir.path().join("empty"))
        );

        // write a regular file `hello.txt`.
        std::fs::write(tmpdir.path().join("hello.txt"), b"Hello World!").unwrap();

        assert_eq!(
            Some("/nix/store/925f1jb1ajrypjbyq7rylwryqwizvhp0-hello.txt".to_string()),
            import_path_and_compare(tmpdir.path().join("hello.txt"))
        );
    }

    /// Invoke toString on a nonexisting file, and access the .file attribute.
    /// This should not cause an error, because it shouldn't trigger an import,
    /// and leave the path as-is.
    #[test]
    fn nonexisting_path_without_import() {
        let result = eval("toString ({ line = 42; col = 42; file = /deep/thought; }.file)");

        assert!(result.errors.is_empty(), "expect evaluation to succeed");
        let value = result.value.expect("must be some");

        match value {
            snix_eval::Value::String(s) => {
                assert_eq!(*s, "/deep/thought");
            }
            _ => panic!("unexpected value type: {value:?}"),
        }
    }

    #[test]
    fn eval_io_normalizes_parent_dot_on_disk() {
        let tmpdir = TempDir::new().unwrap();
        let dir_path = tmpdir.path().join("pkg");
        std::fs::create_dir_all(&dir_path).unwrap();
        let cargo_toml = dir_path.join("Cargo.toml");
        std::fs::write(&cargo_toml, b"[package]\nname = \"demo\"\n").unwrap();

        let tokio_runtime = tokio::runtime::Runtime::new().unwrap();
        let (
            _blob_store,
            _chunk_store,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        ) = tokio_runtime
            .block_on(async {
                construct_services(ServiceUrlsMemory::parse_from(std::iter::empty::<&str>())).await
            })
            .unwrap();

        let io = SnixStoreIO::new(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            Arc::<DummyBuildService>::default(),
            tokio_runtime.handle().clone(),
            Vec::new(),
        );

        let via_parent_dot = cargo_toml.join("../.");
        let via_parent_file = cargo_toml.join("../Cargo.toml");

        assert!(io.path_exists(&via_parent_dot).unwrap());
        assert!(matches!(
            io.file_type(&via_parent_dot).unwrap(),
            snix_eval::FileType::Directory
        ));
        let entries = io.read_dir(&via_parent_dot).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0.as_ref(), b"Cargo.toml");

        assert!(io.path_exists(&via_parent_file).unwrap());
        assert!(matches!(
            io.file_type(&via_parent_file).unwrap(),
            snix_eval::FileType::Regular
        ));
        let mut content = String::new();
        io.open(&via_parent_file)
            .unwrap()
            .read_to_string(&mut content)
            .unwrap();
        assert!(content.contains("name = \"demo\""));
    }

    #[test]
    fn custom_direct_store_dir_resolves_eval_io_and_filtered_import() {
        use nix_compat::store_path::StorePath;

        let tmpdir = TempDir::new().unwrap();
        let store_root_dir = tmpdir.path().join("custom/nix/store");
        let sp = StorePath::from_bytes(b"000000000000000000000000000000aa-custom-root-src")
            .unwrap();
        let pkg_dir = store_root_dir.join(sp.to_string()).join("sub");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::write(pkg_dir.join("Cargo.lock"), b"# lockfile\n").unwrap();
        std::fs::write(pkg_dir.join("keep.txt"), b"keep").unwrap();
        std::fs::write(pkg_dir.join("skip.tmp"), b"skip").unwrap();

        let tokio_runtime = tokio::runtime::Runtime::new().unwrap();
        let (
            _blob_store,
            _chunk_store,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        ) = tokio_runtime
            .block_on(async {
                construct_services(ServiceUrlsMemory::parse_from(std::iter::empty::<&str>())).await
            })
            .unwrap();

        let sp_clone = sp.clone();
        let io = Rc::new(
            SnixStoreIO::new(
                blob_engine,
                directory_service,
                path_info_service,
                nar_calculation_service,
                Arc::<DummyBuildService>::default(),
                tokio_runtime.handle().clone(),
                Vec::new(),
            )
            .with_direct_store_dir(store_root_dir.clone())
            .with_path_validator(Arc::new(move |candidate| *candidate == sp_clone)),
        );

        let logical_sub = Path::new("/nix/store/000000000000000000000000000000aa-custom-root-src/sub");
        let logical_lock = logical_sub.join("Cargo.lock");

        assert!(io.path_exists(&logical_lock).unwrap());
        assert!(matches!(
            io.file_type(&logical_lock).unwrap(),
            snix_eval::FileType::Regular
        ));
        let mut s = String::new();
        io.open(&logical_lock)
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert_eq!(s, "# lockfile\n");
        let dir_names: Vec<_> = io
            .read_dir(logical_sub)
            .unwrap()
            .into_iter()
            .map(|(n, _)| String::from_utf8_lossy(&n).into_owned())
            .collect();
        assert!(dir_names.contains(&"Cargo.lock".to_string()));
        assert!(dir_names.contains(&"keep.txt".to_string()));

        let imported = io.import_path(&logical_lock).unwrap();
        assert!(imported.starts_with("/nix/store/"));

        // Verify `builtins.path { path = ...; filter = ...; }` sees logical `/nix/store/...` paths.
        let mut eval_builder =
            snix_eval::Evaluation::builder(io.clone() as Rc<dyn EvalIO>).enable_import();
        eval_builder = add_derivation_builtins(eval_builder, Rc::clone(&io));
        eval_builder = add_fetcher_builtins(eval_builder, Rc::clone(&io));
        eval_builder = add_import_builtins(eval_builder, io);
        let eval = eval_builder.build();
        let expr = format!(
            r#"let p = builtins.path {{
  name = "filtered-sub";
  path = {0};
  filter = p: _t:
    (builtins.substring 0 11 p == "/nix/store/") && (builtins.baseNameOf p != "skip.tmp");
}}; in "${{p}}""#,
            logical_sub.display()
        );
        let res = eval.evaluate(expr, None);
        assert!(res.errors.is_empty(), "eval errors: {:?}", res.errors);
    }
}
