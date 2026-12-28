//! Implements builtins used to import paths in the store.

use crate::snix_store_io::SnixStoreIO;
use bstr::ByteSlice;
use nix_compat::nixhash::{CAHash, HashAlgo, NixHash};
use nix_compat::store_path::{
    StorePath, StorePathName, StorePathNameBuf, StorePathRef, build_ca_path,
    build_text_path_from_content_digest,
};
use sha2::Digest;
use snix_castore::Node;
use snix_castore::blob_engine::BlobEngine;
use snix_castore::import::ingest_entries;
use snix_eval::builtins::coerce_value_to_path;
use snix_eval::generators::{self, Gen, GenCo};
use snix_eval::{
    AddContext, ErrorKind, EvalIO, FileType, NixContext, NixContextElement, NixString, Value,
    builtin_macros::builtins,
};
use snix_store::path_info::{DiskTransferMode, PathInfo, PathMetadata};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncWriteExt;

static IMPORT_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

struct NarSha256Writer {
    hasher: sha2::Sha256,
    size: u64,
}

impl NarSha256Writer {
    fn new() -> Self {
        Self {
            hasher: sha2::Sha256::new(),
            size: 0,
        }
    }

    fn finish(self) -> (u64, [u8; 32]) {
        (self.size, self.hasher.finalize().into())
    }
}

impl Write for NarSha256Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.size += buf.len() as u64;
        self.hasher.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct TempImportStagingDir {
    path: PathBuf,
}

impl TempImportStagingDir {
    fn new(preferred_parent: Option<&Path>) -> std::io::Result<Self> {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = IMPORT_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!(".rnix-import-{pid}-{nanos}-{seq}");
        if let Some(parent) = preferred_parent {
            let candidate = parent.join(&dir_name);
            if std::fs::create_dir_all(&candidate).is_ok() {
                return Ok(Self { path: candidate });
            }
        }
        let fallback = std::env::temp_dir().join(dir_name);
        std::fs::create_dir_all(&fallback)?;
        Ok(Self { path: fallback })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempImportStagingDir {
    fn drop(&mut self) {
        remove_import_stage_recursive(&self.path);
    }
}

fn remove_import_stage_recursive(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                remove_import_stage_recursive(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn hash_bytes_as_nar(bytes: &[u8]) -> std::io::Result<(u64, [u8; 32])> {
    let mut writer = NarSha256Writer::new();
    {
        let nar = nix_compat::nar::writer::open(&mut writer)?;
        let mut cursor = std::io::Cursor::new(bytes);
        nar.file(false, bytes.len() as u64, &mut cursor)?;
    }
    Ok(writer.finish())
}

fn hash_regular_reader_nar_and_flat(
    mut reader: Box<dyn Read>,
    size: u64,
    executable: bool,
    need_flat: bool,
) -> std::io::Result<(u64, [u8; 32], Option<[u8; 32]>)> {
    let mut nar_writer = NarSha256Writer::new();
    let mut flat_hasher = need_flat.then(sha2::Sha256::new);
    {
        let nar_node = nix_compat::nar::writer::open(&mut nar_writer)?;
        let (writer, manual) = nar_node.file_manual_write(executable, size)?;
        let mut buf = [0u8; 64 * 1024];
        let mut remaining = size;
        while remaining > 0 {
            let max_read = buf.len().min(remaining as usize);
            let n = reader.read(&mut buf[..max_read])?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "regular file truncated while hashing",
                ));
            }
            let chunk = &buf[..n];
            writer.write_all(chunk)?;
            if let Some(ref mut fh) = flat_hasher {
                fh.update(chunk);
            }
            remaining -= n as u64;
        }
        manual.close(writer)?;
    }
    let (nar_size, nar_sha256) = nar_writer.finish();
    let flat_sha256 = flat_hasher.map(|h| h.finalize().into());
    Ok((nar_size, nar_sha256, flat_sha256))
}

fn normalize_logical_path(path: &Path) -> PathBuf {
    use std::path::Component;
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

async fn collect_filtered_entries(
    state: Rc<SnixStoreIO>,
    co: &GenCo,
    physical_root: &Path,
    logical_root: &Path,
    filter: Option<&Value>,
) -> Result<Vec<walkdir::DirEntry>, ErrorKind> {
    let mut entries: Vec<walkdir::DirEntry> = vec![];
    let mut it = walkdir::WalkDir::new(physical_root)
        .follow_links(false)
        .follow_root_links(false)
        .contents_first(false)
        .into_iter();

    entries.push(
        it.next()
            .ok_or_else(|| ErrorKind::IO {
                path: Some(physical_root.to_path_buf()),
                error: std::io::Error::new(std::io::ErrorKind::NotFound, "No root node emitted")
                    .into(),
            })?
            .map_err(|err| ErrorKind::IO {
                path: Some(physical_root.to_path_buf()),
                error: std::io::Error::from(err).into(),
            })?,
    );

    while let Some(entry) = it.next() {
        let entry = entry.map_err(|err| ErrorKind::IO {
            path: err.path().map(|p| p.to_path_buf()),
            error: std::io::Error::from(err).into(),
        })?;

        // As per Nix documentation `:doc builtins.filterSource`.
        let file_type = if entry.file_type().is_dir() {
            "directory"
        } else if entry.file_type().is_file() {
            "regular"
        } else if entry.file_type().is_symlink() {
            "symlink"
        } else {
            "unknown"
        };

        let should_keep: bool = if let Some(filter) = filter {
            let filter_path = if logical_root != physical_root {
                match entry.path().strip_prefix(physical_root) {
                    Ok(rel) if !rel.as_os_str().is_empty() => logical_root.join(rel),
                    _ => logical_root.to_path_buf(),
                }
            } else {
                entry.path().to_path_buf()
            };
            generators::request_force(
                co,
                generators::request_call_with(
                    co,
                    filter.clone(),
                    [
                        Value::String(filter_path.as_os_str().as_encoded_bytes().into()),
                        Value::String(file_type.into()),
                    ],
                )
                .await,
            )
            .await
            .as_bool()?
        } else {
            true
        };

        if !should_keep {
            if file_type == "directory" {
                it.skip_current_dir();
            }
            continue;
        }

        entries.push(entry);
    }

    let _ = state;
    Ok(entries)
}

fn hash_filtered_entries_nar(root: &Path, entries: &[walkdir::DirEntry]) -> std::io::Result<(u64, [u8; 32])> {
    let mut children_by_dir: HashMap<&Path, Vec<(Vec<u8>, usize)>> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate().skip(1) {
        let rel = entry.path().strip_prefix(root).map_err(std::io::Error::other)?;
        let parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let name = entry.file_name().as_encoded_bytes().to_vec();
        children_by_dir.entry(parent).or_default().push((name, idx));
    }
    for list in children_by_dir.values_mut() {
        list.sort_by(|a, b| a.0.cmp(&b.0));
    }

    fn write_entry<W: Write>(
        root: &Path,
        entries: &[walkdir::DirEntry],
        children_by_dir: &HashMap<&Path, Vec<(Vec<u8>, usize)>>,
        idx: usize,
        nar_node: nix_compat::nar::writer::Node<'_, W>,
        io_buf: &mut [u8],
    ) -> std::io::Result<()> {
        let entry = &entries[idx];
        let ft = entry.file_type();
        if ft.is_dir() {
            let rel = if idx == 0 {
                Path::new("")
            } else {
                entry.path().strip_prefix(root).map_err(std::io::Error::other)?
            };
            let mut dir = nar_node.directory()?;
            if let Some(children) = children_by_dir.get(rel) {
                for (name, child_idx) in children {
                    let child_node = dir.entry(name)?;
                    write_entry(root, entries, children_by_dir, *child_idx, child_node, io_buf)?;
                }
            }
            dir.close()?;
            return Ok(());
        }
        if ft.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            nar_node.symlink(target.as_os_str().as_encoded_bytes())?;
            return Ok(());
        }
        if ft.is_file() {
            let meta = entry.metadata()?;
            let executable = (meta.permissions().mode() & 0o100) != 0;
            let size = meta.len();
            let (writer, manual) = nar_node.file_manual_write(executable, size)?;
            let mut file = std::fs::File::open(entry.path())?;
            let mut remaining = size;
            while remaining > 0 {
                let max_read = io_buf.len().min(remaining as usize);
                let n = file.read(&mut io_buf[..max_read])?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("file '{}' truncated while reading", entry.path().display()),
                    ));
                }
                writer.write_all(&io_buf[..n])?;
                remaining -= n as u64;
            }
            manual.close(writer)?;
            return Ok(());
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unsupported file type at '{}'", entry.path().display()),
        ))
    }

    let mut nar_writer = NarSha256Writer::new();
    let mut io_buf = vec![0u8; 64 * 1024];
    {
        let nar_root = nix_compat::nar::writer::open(&mut nar_writer)?;
        write_entry(root, entries, &children_by_dir, 0, nar_root, &mut io_buf)?;
    }
    Ok(nar_writer.finish())
}

fn stage_filtered_entries_to_dir(
    root: &Path,
    entries: &[walkdir::DirEntry],
    dst_root: &Path,
) -> std::io::Result<()> {
    let mut io_buf = vec![0u8; 64 * 1024];
    for (idx, entry) in entries.iter().enumerate() {
        let dst = if idx == 0 {
            dst_root.to_path_buf()
        } else {
            let rel = entry.path().strip_prefix(root).map_err(std::io::Error::other)?;
            dst_root.join(rel)
        };
        let ft = entry.file_type();
        if ft.is_dir() {
            std::fs::create_dir_all(&dst)?;
        } else if ft.is_symlink() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let target = std::fs::read_link(entry.path())?;
            std::os::unix::fs::symlink(target, &dst)?;
        } else if ft.is_file() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut src_f = std::fs::File::open(entry.path())?;
            let meta = src_f.metadata()?;
            let mut dst_f = std::fs::File::create(&dst)?;
            loop {
                let n = src_f.read(&mut io_buf)?;
                if n == 0 {
                    break;
                }
                dst_f.write_all(&io_buf[..n])?;
            }
            dst_f.flush()?;
            drop(dst_f);
            let mode = if (meta.permissions().mode() & 0o100) != 0 {
                0o755
            } else {
                0o644
            };
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

async fn ingest_filtered_entries_to_castore(
    state: Rc<SnixStoreIO>,
    path: &Path,
    entries: Vec<walkdir::DirEntry>,
) -> Result<Node, ErrorKind> {
    let dir_entries = entries.into_iter().rev().map(Ok);
    state.tokio_handle.block_on(async {
        let entries = snix_castore::import::fs::dir_entries_to_ingestion_stream::<'_, _, _, &[u8]>(
            &state.scheduler.blob_engine,
            dir_entries,
            path,
            None,
        );
        ingest_entries(&state.scheduler.directory_service, entries)
            .await
            .map_err(|e| ErrorKind::IO {
                path: Some(path.to_path_buf()),
                error: Rc::new(std::io::Error::other(e)),
            })
    })
}

#[builtins(state = "Rc<SnixStoreIO>")]
mod import_builtins {
    use super::*;
    use crate::builtins::ImportError;

    /// Helper function dealing with uploading something from a std::io::Read to
    /// the passed [BlobEngine], returning the B3Digest and size.
    /// This function is sync (and uses the tokio handle to block).
    /// A sync closure getting a copy of all bytes read can be passed in,
    /// allowing to do other hashing where needed.
    fn copy_to_blob_engine<F>(
        tokio_handle: tokio::runtime::Handle,
        blob_engine: impl BlobEngine,
        mut r: impl std::io::Read,
        mut inspect_f: F,
    ) -> std::io::Result<(snix_castore::B3Digest, u64)>
    where
        F: FnMut(&[u8]),
    {
        let mut blob_size = 0;

        let mut blob_writer = tokio_handle.block_on(async { blob_engine.open_write().await });

        // read piece by piece and write to blob_writer.
        // This is a bit manual due to EvalIO being sync, while the blob writer being async.
        {
            let mut buf = [0u8; 4096];

            loop {
                // read bytes into buffer, break out if EOF
                let len = r.read(&mut buf)?;
                if len == 0 {
                    break;
                }
                blob_size += len as u64;

                let data = &buf[0..len];

                // write to blobwriter
                tokio_handle.block_on(async { blob_writer.write_all(data).await })?;

                // Call inspect_f
                inspect_f(data);
            }

            let blob_digest = tokio_handle.block_on(async { blob_writer.close().await })?;

            Ok((blob_digest, blob_size))
        }
    }

    // This is a helper used by both builtins.path and builtins.filterSource.
    async fn import_helper(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        path: std::path::PathBuf,
        name: Option<&Value>,
        filter: Option<&Value>,
        recursive_ingestion: bool,
        expected_sha256: Option<[u8; 32]>,
    ) -> Result<Value, ErrorKind> {
        // Determine the name, either chosen by the user or derived from the path.
        let name: StorePathNameBuf = match name {
            Some(name) => {
                let nix_str = generators::request_force(&co, name.clone())
                    .await
                    .to_str()?;

                StorePathName::from_slice(&nix_str)
                    .map_err(|err| {
                        ErrorKind::SnixError(Arc::new(
                            nix_compat::store_path::ParseStorePathError::from(err),
                        ))
                    })?
                    .to_owned()
            }
            None => {
                let file_name = path.file_name().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidFilename,
                        "path without basename encountered",
                    )
                })?;
                StorePathName::from_os_str(file_name)
                    .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?
                    .to_owned()
            }
        };
        let (phys_path, remapped) =
            state
                .resolve_physical_store_path(&path)
                .map_err(|e| ErrorKind::IO {
                    path: Some(path.clone()),
                    error: Rc::new(e),
                })?;
        let resolved_path = std::fs::canonicalize(phys_path.as_ref()).map_err(|e| ErrorKind::IO {
            path: Some(path.clone()),
            error: Rc::new(e),
        })?;
        let logical_root = if remapped {
            normalize_logical_path(&path)
        } else {
            resolved_path.clone()
        };
        // Fast zero-BlobEngine path: hash directly on disk, short-circuit if `has()` is true,
        // and materialize via `put_from_disk` when a local store is available.
        let file_meta = std::fs::metadata(&resolved_path)?;
        let (nar_size, nar_sha256, ca, store_path, staged_entries, is_exec) = match file_meta
            .file_type()
            .into()
        {
            FileType::Regular => {
                let executable =
                    recursive_ingestion && snix_store::nar::is_nix_executable(file_meta.permissions().mode());
                let reader = state.open(&resolved_path)?;
                let (nar_size, nar_sha256, flat_sha256) = hash_regular_reader_nar_and_flat(
                    reader,
                    file_meta.len(),
                    executable,
                    !recursive_ingestion,
                )?;
                let ca = if recursive_ingestion {
                    if let Some(expected_nar_sha256) = expected_sha256
                        && expected_nar_sha256 != nar_sha256
                    {
                        return Err(ImportError::HashMismatch(
                            path,
                            NixHash::Sha256(expected_nar_sha256),
                            NixHash::Sha256(nar_sha256),
                        )
                        .into());
                    }
                    CAHash::Nar(NixHash::Sha256(nar_sha256))
                } else {
                    let actual_flat = flat_sha256.expect("flat sha256 must be computed");
                    if let Some(expected_flat) = expected_sha256
                        && expected_flat != actual_flat
                    {
                        return Err(ImportError::HashMismatch(
                            path,
                            NixHash::Sha256(expected_flat),
                            NixHash::Sha256(actual_flat),
                        )
                        .into());
                    }
                    CAHash::Flat(NixHash::Sha256(actual_flat))
                };
                let store_path =
                    build_ca_path(&name, recursive_ingestion, &ca.hash(), [], false).to_owned();
                (nar_size, nar_sha256, ca, store_path, None, executable)
            }
            FileType::Directory if !recursive_ingestion => {
                return Err(ImportError::FlatImportOfNonFile(path))?;
            }
            FileType::Directory => {
                let entries = collect_filtered_entries(
                    Rc::clone(&state),
                    &co,
                    resolved_path.as_ref(),
                    logical_root.as_ref(),
                    filter,
                )
                .await?;
                let (nar_size, nar_sha256) = hash_filtered_entries_nar(&resolved_path, &entries)?;
                if let Some(expected_nar_sha256) = expected_sha256
                    && expected_nar_sha256 != nar_sha256
                {
                    return Err(ImportError::HashMismatch(
                        path,
                        NixHash::Sha256(expected_nar_sha256),
                        NixHash::Sha256(nar_sha256),
                    )
                    .into());
                }
                let ca = CAHash::Nar(NixHash::Sha256(nar_sha256));
                let store_path = build_ca_path(&name, true, &ca.hash(), [], false).to_owned();
                (nar_size, nar_sha256, ca, store_path, Some(entries), false)
            }
            FileType::Symlink => {
                return Err(snix_eval::ErrorKind::IO {
                    path: Some(path),
                    error: Rc::new(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "builtins.path pointing to a symlink is ill-defined.",
                    )),
                });
            }
            FileType::Unknown => {
                return Err(snix_eval::ErrorKind::IO {
                    path: Some(path),
                    error: Rc::new(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "unsupported file type",
                    )),
                });
            }
        };

        let already_valid = state
            .tokio_handle
            .block_on(state.scheduler.path_info_service.has(*store_path.digest()))
            .map_err(|e| snix_eval::ErrorKind::IO {
                path: Some(path.clone()),
                error: Rc::new(std::io::Error::other(e)),
            })?;
        if already_valid {
            let outpath = store_path.to_absolute_path();
            return Ok(NixString::new_context_from(
                NixContextElement::Plain(outpath.clone()).into(),
                outpath,
            )
            .into());
        }

        if let Some(store_dir) = state.scheduler.path_info_service.local_store_dir() {
            let meta = PathMetadata {
                store_path: store_path.clone(),
                references: vec![],
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(ca.clone()),
            };
            let staging = TempImportStagingDir::new(Some(&store_dir))?;
            let (staged_src, xfer_mode) = match staged_entries.as_deref() {
                Some(entries) => {
                    let root_out = staging.path().join("out");
                    stage_filtered_entries_to_dir(&resolved_path, entries, &root_out)?;
                    (root_out, DiskTransferMode::Move)
                }
                None => {
                    if !recursive_ingestion
                        && snix_store::nar::is_nix_executable(file_meta.permissions().mode())
                    {
                        let root_out = staging.path().join("out");
                        let mut src_f = state.open(&resolved_path)?;
                        let mut dst_f = std::fs::File::create(&root_out)?;
                        std::io::copy(&mut src_f, &mut dst_f)?;
                        dst_f.flush()?;
                        drop(dst_f);
                        std::fs::set_permissions(&root_out, std::fs::Permissions::from_mode(0o644))?;
                        (root_out, DiskTransferMode::Move)
                    } else {
                        (resolved_path.clone(), DiskTransferMode::Copy)
                    }
                }
            };
            if let Some(reg) = state
                .tokio_handle
                .block_on(
                    state
                        .scheduler
                        .path_info_service
                        .put_from_disk(meta, staged_src, xfer_mode),
                )
                .map_err(|e| snix_eval::ErrorKind::IO {
                    path: Some(path.clone()),
                    error: Rc::new(std::io::Error::other(e)),
                })?
            {
                let outpath = reg.store_path.to_absolute_path();
                return Ok(NixString::new_context_from(
                    NixContextElement::Plain(outpath.clone()).into(),
                    outpath,
                )
                .into());
            }
        }

        // Non-local fallback (e.g., pure in-memory castore TestEnv).
        let root_node = match staged_entries {
            Some(entries) => {
                ingest_filtered_entries_to_castore(Rc::clone(&state), &resolved_path, entries).await?
            }
            None => {
                let mut file = state.open(&resolved_path)?;
                let (blob_digest, blob_size) = copy_to_blob_engine(
                    state.tokio_handle.clone(),
                    &state.scheduler.blob_engine,
                    &mut file,
                    |_data| {},
                )?;
                Node::File {
                    digest: blob_digest,
                    size: blob_size,
                    executable: is_exec,
                }
            }
        };

        let path_info = state
            .tokio_handle
            .block_on(async {
                state
                    .scheduler
                    .path_info_service
                    .as_ref()
                    .put(PathInfo {
                        store_path,
                        node: root_node,
                        references: vec![],
                        nar_size,
                        nar_sha256,
                        signatures: vec![],
                        deriver: None,
                        ca: Some(ca),
                    })
                    .await
            })
            .map_err(|e| snix_eval::ErrorKind::IO {
                path: Some(path),
                error: Rc::new(std::io::Error::other(e)),
            })?;

        // We need to attach context to the final output path.
        let outpath = path_info.store_path.to_absolute_path();

        Ok(
            NixString::new_context_from(NixContextElement::Plain(outpath.clone()).into(), outpath)
                .into(),
        )
    }

    #[builtin("path")]
    async fn builtin_path(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let args = args.to_attrs()?;

        let path = match coerce_value_to_path(
            &co,
            generators::request_force(&co, args.select_required("path")?.clone()).await,
        )
        .await?
        {
            Ok(path) => path,
            Err(cek) => return Ok(cek.into()),
        };

        let filter = args.select("filter");

        // Construct a sha256 hasher, which is needed for flat ingestion.
        let recursive_ingestion = match args.select("recursive") {
            Some(r) => {
                let forced = generators::request_force(&co, r.clone()).await;
                if forced.is_catchable() {
                    return Ok(forced);
                }
                forced.as_bool()?
            }
            None => true, // Yes, yes, Nix, by default, puts `recursive = true;`.
        };

        let expected_sha256 = match args.select("sha256") {
            Some(h) => {
                let forced = generators::request_force(&co, h.clone()).await;
                if forced.is_catchable() {
                    return Ok(forced);
                }
                if matches!(forced, Value::Null) {
                    None
                } else {
                    let expected = forced.to_str()?;
                    match NixHash::from_str(expected.to_str()?, Some(HashAlgo::Sha256)) {
                        Ok(NixHash::Sha256(digest)) => Some(digest),
                        Ok(_) => unreachable!(),
                        Err(e) => return Err(ErrorKind::InvalidHash(e.to_string())),
                    }
                }
            }
            None => None,
        };

        import_helper(
            state,
            co,
            path,
            args.select("name"),
            filter,
            recursive_ingestion,
            expected_sha256,
        )
        .await
    }

    #[builtin("filterSource")]
    async fn builtin_filter_source(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        #[lazy] filter: Value,
        path: Value,
    ) -> Result<Value, ErrorKind> {
        let path =
            match coerce_value_to_path(&co, generators::request_force(&co, path).await).await? {
                Ok(path) => path,
                Err(cek) => return Ok(cek.into()),
            };

        import_helper(state, co, path, None, Some(&filter), true, None).await
    }

    #[builtin("storePath")]
    async fn builtin_store_path(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        path: Value,
    ) -> Result<Value, ErrorKind> {
        let p = match &path {
            Value::String(s) => Path::new(s.as_bytes().to_os_str()?),
            Value::Path(p) => p.as_path(),
            _ => {
                return Err(ErrorKind::TypeError {
                    expected: "string or path",
                    actual: path.type_of(),
                });
            }
        };

        // For this builtin, the path needs to start with an absolute store path.
        let (store_path, _sub_path) = StorePathRef::from_absolute_path_full(p)
            .map_err(|_e| ImportError::PathNotAbsoluteOrInvalid(p.to_path_buf()))?;

        if state.path_exists(p)? {
            Ok(Value::String(NixString::new_context_from(
                [NixContextElement::Plain(store_path.to_absolute_path())].into(),
                p.as_os_str().as_encoded_bytes(),
            )))
        } else {
            Err(ErrorKind::IO {
                path: Some(p.to_path_buf()),
                error: Rc::new(std::io::ErrorKind::NotFound.into()),
            })
        }
    }

    #[builtin("toFile")]
    async fn builtin_to_file(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        name: Value,
        content: Value,
    ) -> Result<Value, ErrorKind> {
        if name.is_catchable() {
            return Ok(name);
        }

        if content.is_catchable() {
            return Ok(content);
        }

        let name = name
            .to_str()
            .context("evaluating the `name` parameter of builtins.toFile")?;
        let name = StorePathName::from_slice(&name)
            .map_err(|e| {
                nix_compat::derivation::DerivationError::InvalidDerivationName(
                    name.to_vec(),
                    e.into(),
                )
            })
            .map_err(crate::builtins::DerivationError::InvalidDerivation)?;
        let content = content
            .to_contextful_str()
            .context("evaluating the `content` parameter of builtins.toFile")?;

        if content.iter_ctx_derivation().count() > 0
            || content.iter_ctx_single_outputs().count() > 0
        {
            return Err(ErrorKind::UnexpectedContext);
        }

        let content_bytes: &[u8] = content.as_bytes();
        let content_digest: [u8; 32] = sha2::Sha256::digest(content_bytes).into();
        let references_set: std::collections::BTreeSet<StorePath> = content
            .iter_ctx_plain()
            .map(|elem| StorePath::from_absolute_path(elem.as_bytes()))
            .collect::<Result<_, _>>()
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        let store_path = build_text_path_from_content_digest(
            name,
            content_digest,
            references_set.iter().map(StorePath::as_ref),
        )
        .to_owned();
        let references: Vec<StorePath> = references_set.into_iter().collect();

        // Short-circuit immediately when already present in the store (zero BlobEngine/IO).
        if state
            .tokio_handle
            .block_on(state.scheduler.path_info_service.has(*store_path.digest()))
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?
        {
            let abs_path = store_path.to_absolute_path();
            let context: NixContext = NixContextElement::Plain(abs_path.clone()).into();
            return Ok(Value::from(NixString::new_context_from(context, abs_path)));
        }

        let (nar_size, nar_sha256) = hash_bytes_as_nar(content_bytes).map_err(|e| ErrorKind::IO {
            path: None,
            error: Rc::new(e),
        })?;

        if let Some(store_dir) = state.scheduler.path_info_service.local_store_dir() {
            let staging = TempImportStagingDir::new(Some(&store_dir)).map_err(|e| ErrorKind::IO {
                path: None,
                error: Rc::new(e),
            })?;
            let staged_file = staging.path().join("text");
            std::fs::write(&staged_file, content_bytes).map_err(|e| ErrorKind::IO {
                path: Some(staged_file.clone()),
                error: Rc::new(e),
            })?;
            let meta = PathMetadata {
                store_path: store_path.clone(),
                references: references.clone(),
                nar_size,
                nar_sha256,
                signatures: vec![],
                deriver: None,
                ca: Some(CAHash::Text(content_digest)),
            };
            if let Some(reg) = state
                .tokio_handle
                .block_on(
                    state
                        .scheduler
                        .path_info_service
                        .put_from_disk(meta, staged_file, DiskTransferMode::Move),
                )
                .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?
            {
                let abs_path = reg.store_path.to_absolute_path();
                let context: NixContext = NixContextElement::Plain(abs_path.clone()).into();
                return Ok(Value::from(NixString::new_context_from(context, abs_path)));
            }
        }

        // Fallback for non-local stores (upload to blob_engine + path_info_service.put).
        let (blob_digest, blob_size) = copy_to_blob_engine(
            state.tokio_handle.clone(),
            &state.scheduler.blob_engine,
            std::io::Cursor::new(&content),
            |_data| {},
        )?;
        let root_node = Node::File {
            digest: blob_digest,
            size: blob_size,
            executable: false,
        };
        let store_path = state
            .tokio_handle
            .block_on(
                state.scheduler.path_info_service.put(PathInfo {
                    store_path,
                    node: root_node,
                    references,
                    nar_size,
                    nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(CAHash::Text(content_digest)),
                }),
            )
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))
            .map(|path_info| path_info.store_path)?;

        let abs_path = store_path.to_absolute_path();
        let context: NixContext = NixContextElement::Plain(abs_path.clone()).into();

        Ok(Value::from(NixString::new_context_from(context, abs_path)))
    }
}

pub use import_builtins::builtins as import_builtins;

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        future::Future,
        path::PathBuf,
        pin::Pin,
        rc::Rc,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use clap::Parser;
    use futures::stream::{self, BoxStream, StreamExt};
    use nix_compat::store_path::StorePath;
    use snix_build::buildservice::DummyBuildService;
    use snix_eval::{EvalIO, Value};
    use snix_store::path_info::{DiskTransferMode, PathInfo, PathMetadata};
    use snix_store::pathinfoservice::{Error as PathInfoError, PathInfoService};
    use snix_store::utils::{ServiceUrlsMemory, construct_services};

    use crate::builtins::{add_derivation_builtins, add_import_builtins};
    use crate::snix_store_io::SnixStoreIO;

    struct CountingLocalPathInfoService {
        store_dir: PathBuf,
        valid: Mutex<HashMap<[u8; 20], StorePath>>,
        put_from_disk_count: AtomicUsize,
    }

    impl PathInfoService for CountingLocalPathInfoService {
        fn get<'life0, 'async_trait>(
            &'life0 self,
            _digest: [u8; 20],
        ) -> Pin<Box<dyn Future<Output = Result<Option<PathInfo>, PathInfoError>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(None) })
        }

        fn local_store_dir(&self) -> Option<PathBuf> {
            Some(self.store_dir.clone())
        }

        fn put_from_disk<'life0, 'async_trait>(
            &'life0 self,
            metadata: PathMetadata,
            _src_path: PathBuf,
            _mode: DiskTransferMode,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<Option<PathMetadata>, PathInfoError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                self.put_from_disk_count.fetch_add(1, Ordering::SeqCst);
                self.valid
                    .lock()
                    .unwrap()
                    .insert(*metadata.store_path.digest(), metadata.store_path.clone());
                Ok(Some(metadata))
            })
        }

        fn has<'life0, 'async_trait>(
            &'life0 self,
            digest: [u8; 20],
        ) -> Pin<Box<dyn Future<Output = Result<bool, PathInfoError>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(self.valid.lock().unwrap().contains_key(&digest)) })
        }

        fn put<'life0, 'async_trait>(
            &'life0 self,
            path_info: PathInfo,
        ) -> Pin<Box<dyn Future<Output = Result<PathInfo, PathInfoError>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(path_info) })
        }

        fn list(&self) -> BoxStream<'static, Result<PathInfo, PathInfoError>> {
            stream::empty().boxed()
        }
    }

    #[test]
    fn builtins_path_and_to_file_match_castore_and_short_circuit_when_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(src_dir.join("sub")).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"hello").unwrap();
        let exe_path = src_dir.join("sub/run.sh");
        std::fs::write(&exe_path, b"#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&exe_path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("../a.txt", src_dir.join("sub/link")).unwrap();

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_, _, mem_blob, mem_dir, mem_pi, mem_nar) = runtime
            .block_on(construct_services(ServiceUrlsMemory::parse_from(
                std::iter::empty::<&str>(),
            )))
            .unwrap();

        let mem_io = Rc::new(SnixStoreIO::new(
            mem_blob,
            mem_dir,
            mem_pi,
            mem_nar,
            Arc::<DummyBuildService>::default(),
            runtime.handle().clone(),
            vec![],
        ));
        let eval_with = |io: Rc<SnixStoreIO>, expr: &str| {
            let mut b = snix_eval::Evaluation::builder(Rc::clone(&io) as Rc<dyn EvalIO>);
            b = add_derivation_builtins(b, Rc::clone(&io));
            b = add_import_builtins(b, io);
            let res = b.build().evaluate(expr, None);
            assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
            match res.value.unwrap() {
                Value::String(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
                other => panic!("expected string path, got {other:?}"),
            }
        };

        let dir_expr = format!("builtins.path {{ path = {}; name = \"mysrc\"; }}", src_dir.display());
        let file_expr = "builtins.toFile \"note.txt\" \"hello world\"";
        let expected_dir = eval_with(Rc::clone(&mem_io), &dir_expr);
        let expected_file = eval_with(Rc::clone(&mem_io), file_expr);

        let local_root = tmp.path().join("store");
        std::fs::create_dir_all(&local_root).unwrap();
        let counting_pi = Arc::new(CountingLocalPathInfoService {
            store_dir: local_root,
            valid: Mutex::new(HashMap::new()),
            put_from_disk_count: AtomicUsize::new(0),
        });

        let (_, _, b2, d2, _, n2) = runtime
            .block_on(construct_services(ServiceUrlsMemory::parse_from(
                std::iter::empty::<&str>(),
            )))
            .unwrap();
        let local_io = Rc::new(SnixStoreIO::new(
            b2,
            d2,
            Arc::clone(&counting_pi) as Arc<dyn PathInfoService>,
            n2,
            Arc::<DummyBuildService>::default(),
            runtime.handle().clone(),
            vec![],
        ));

        let got_dir_1 = eval_with(Rc::clone(&local_io), &dir_expr);
        let got_file_1 = eval_with(Rc::clone(&local_io), file_expr);
        assert_eq!(got_dir_1, expected_dir);
        assert_eq!(got_file_1, expected_file);
        assert_eq!(counting_pi.put_from_disk_count.load(Ordering::SeqCst), 2);

        // Second call must short-circuit on `has()` with 0 additional commits.
        let got_dir_2 = eval_with(Rc::clone(&local_io), &dir_expr);
        let got_file_2 = eval_with(Rc::clone(&local_io), file_expr);
        assert_eq!(got_dir_2, expected_dir);
        assert_eq!(got_file_2, expected_file);
        assert_eq!(counting_pi.put_from_disk_count.load(Ordering::SeqCst), 2);
    }
}
