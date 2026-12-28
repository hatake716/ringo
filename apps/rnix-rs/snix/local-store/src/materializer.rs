//! Filesystem materialization and ingestion for local Nix store paths (`/nix/store/<hash>-<name>`).

use std::ffi::{CString, OsStr};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::path_info::DiskTransferMode;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Materialize a `snix_castore::Node` atomically to `dest_path` on disk,
/// setting canonical Nix permissions (0444 / 0555).
pub async fn materialize_node_to_disk(
    blob_engine: &Arc<dyn BlobEngine>,
    directory_service: &Arc<dyn DirectoryService>,
    node: &Node,
    dest_path: &Path,
) -> io::Result<()> {
    if dest_path.exists() || dest_path.is_symlink() {
        return Ok(());
    }

    let parent = dest_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
    std::fs::create_dir_all(parent)?;

    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(
        ".{}.rnix-tmp-{}-{}",
        dest_path.file_name().unwrap_or_default().to_string_lossy(),
        pid,
        nanos
    ));

    let res = write_node_recursive(blob_engine, directory_service, node, &tmp_path).await;
    if let Err(e) = res {
        let _ = make_writable_and_remove(&tmp_path);
        return Err(e);
    }

    // Set canonical read-only permissions & epoch mtime bottom-up before atomic rename
    canonicalize_store_path_metadata(&tmp_path)?;

    match std::fs::rename(&tmp_path, dest_path) {
        Ok(()) => Ok(()),
        Err(_) if dest_path.exists() || dest_path.is_symlink() => {
            // Concurrent writer materialized the exact same immutable store path
            let _ = make_writable_and_remove(&tmp_path);
            Ok(())
        }
        Err(e) => {
            let _ = make_writable_and_remove(&tmp_path);
            Err(e)
        }
    }
}

fn write_node_recursive<'a>(
    blob_engine: &'a Arc<dyn BlobEngine>,
    directory_service: &'a Arc<dyn DirectoryService>,
    node: &'a Node,
    target: &'a Path,
) -> futures::future::BoxFuture<'a, io::Result<()>> {
    Box::pin(async move {
        match node {
            Node::File {
                digest,
                size,
                executable,
            } => {
                let mut reader = blob_engine
                    .open_read(digest, Some(*size))
                    .await
                    .map_err(io::Error::other)?
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, format!("blob {digest} not found"))
                    })?;
                let mut file = tokio::fs::File::create(target).await?;
                tokio::io::copy(&mut reader, &mut file).await?;
                tokio::io::AsyncWriteExt::flush(&mut file).await?;
                drop(file);
                let mode = if *executable { 0o755 } else { 0o644 };
                std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode))?;
                Ok(())
            }
            Node::Symlink { target: sym_target } => {
                let os_target = OsStr::from_bytes(sym_target.as_ref());
                symlink(os_target, target)?;
                Ok(())
            }
            Node::Directory { digest, .. } => {
                std::fs::create_dir_all(target)?;
                let dir = directory_service
                    .get(digest)
                    .await
                    .map_err(io::Error::other)?
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("directory {digest} not found"),
                        )
                    })?;
                for (name, child) in dir.into_nodes() {
                    let child_os = OsStr::from_bytes(name.as_ref());
                    let child_path = target.join(child_os);
                    write_node_recursive(blob_engine, directory_service, &child, &child_path)
                        .await?;
                }
                Ok(())
            }
        }
    })
}

/// Set canonical Nix read-only permissions (0555 for dirs/executables, 0444 for regular files)
/// in post-order so parent directories remain writable until all children are updated.
pub fn make_readonly_recursive(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            make_readonly_recursive(&entry?.path())?;
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555))?;
    } else if meta.is_file() {
        let mode = meta.permissions().mode();
        let ro_mode = if mode & 0o100 != 0 { 0o555 } else { 0o444 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(ro_mode))?;
    }
    Ok(())
}

fn set_epoch_mtime(path: &Path) -> io::Result<()> {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return Ok(());
    };
    let times = [
        libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
    ];
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }
    Ok(())
}

/// Recursively canonicalize a store path tree in post-order:
/// set mtime to `1970-01-01 00:00:01` (before clearing directory write bits) and permissions to
/// `0o555` (dirs / executable files) or `0o444` (non-executable regular files).
pub fn canonicalize_store_path_metadata(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        set_epoch_mtime(path)?;
        return Ok(());
    }
    if meta.is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        for entry in std::fs::read_dir(path)? {
            canonicalize_store_path_metadata(&entry?.path())?;
        }
        set_epoch_mtime(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555))?;
    } else if meta.is_file() {
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
        set_epoch_mtime(path)?;
        let ro_mode = if mode & 0o100 != 0 { 0o555 } else { 0o444 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(ro_mode))?;
    }
    Ok(())
}

/// Stream-copy a filesystem tree (`src` -> `dst`) using a 64 KiB buffer without touching `BlobEngine`.
pub fn copy_tree_streaming(src: &Path, dst: &Path) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    copy_tree_streaming_with_buf(src, dst, &mut buf)
}

fn copy_tree_streaming_with_buf(src: &Path, dst: &Path, buf: &mut [u8]) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(src)?;
        symlink(&target, dst)?;
        return Ok(());
    }
    if ft.is_file() {
        let mut in_f = std::fs::File::open(src)?;
        let mut out_f = std::fs::File::create(dst)?;
        loop {
            let n = in_f.read(buf)?;
            if n == 0 {
                break;
            }
            out_f.write_all(&buf[..n])?;
        }
        out_f.flush()?;
        drop(out_f);
        let mode = if meta.permissions().mode() & 0o100 != 0 {
            0o755
        } else {
            0o644
        };
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode))?;
        return Ok(());
    }
    if ft.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let child_dst = dst.join(entry.file_name());
            copy_tree_streaming_with_buf(&entry.path(), &child_dst, buf)?;
        }
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("unsupported file type at '{}'", src.display()),
    ))
}

fn rename_canonical_entry(src: &Path, dest: &Path, is_dir: bool) -> io::Result<()> {
    if is_dir {
        // Linux rename() updates `src/..` when moving a directory across parents,
        // which requires owner write permission on `src` during rename.
        std::fs::set_permissions(src, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(src, dest)?;
    if is_dir {
        set_epoch_mtime(dest)?;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o555))?;
    }
    Ok(())
}

/// Atomically commit `src_path` on disk to `dest_path` in the local store, canonicalizing
/// permissions (`0444`/`0555`) and mtime (`1970-01-01 00:00:01`).
pub fn commit_path_to_store(
    src_path: &Path,
    dest_path: &Path,
    mode: DiskTransferMode,
) -> io::Result<()> {
    if dest_path.symlink_metadata().is_ok() {
        if matches!(
            mode,
            DiskTransferMode::Move | DiskTransferMode::MovePreCanonicalized
        ) {
            let _ = make_writable_and_remove(src_path);
        }
        return Ok(());
    }

    let parent = dest_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
    std::fs::create_dir_all(parent)?;

    if matches!(
        mode,
        DiskTransferMode::Move | DiskTransferMode::MovePreCanonicalized
    ) {
        let src_meta = std::fs::symlink_metadata(src_path)?;
        let src_dev = src_meta.dev();
        let dst_dev = std::fs::metadata(parent)?.dev();
        if src_dev == dst_dev {
            if mode == DiskTransferMode::Move {
                canonicalize_store_path_metadata(src_path)?;
            }
            match rename_canonical_entry(src_path, dest_path, src_meta.is_dir()) {
                Ok(()) => return Ok(()),
                Err(_) if dest_path.symlink_metadata().is_ok() => {
                    let _ = make_writable_and_remove(src_path);
                    return Ok(());
                }
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                Err(e) => return Err(e),
            }
        }
    }

    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{}.rnix-tmp-{}-{}-{}",
        dest_path.file_name().unwrap_or_default().to_string_lossy(),
        pid,
        nanos,
        seq
    ));

    if let Err(e) = copy_tree_streaming(src_path, &tmp_path) {
        let _ = make_writable_and_remove(&tmp_path);
        return Err(e);
    }
    if let Err(e) = canonicalize_store_path_metadata(&tmp_path) {
        let _ = make_writable_and_remove(&tmp_path);
        return Err(e);
    }

    let tmp_is_dir = std::fs::symlink_metadata(&tmp_path)?.is_dir();
    let res = match rename_canonical_entry(&tmp_path, dest_path, tmp_is_dir) {
        Ok(()) => Ok(()),
        Err(_) if dest_path.symlink_metadata().is_ok() => {
            let _ = make_writable_and_remove(&tmp_path);
            Ok(())
        }
        Err(e) => {
            let _ = make_writable_and_remove(&tmp_path);
            Err(e)
        }
    };

    if res.is_ok()
        && matches!(
            mode,
            DiskTransferMode::Move | DiskTransferMode::MovePreCanonicalized
        )
    {
        let _ = make_writable_and_remove(src_path);
    }
    res
}

/// Recursively remove a staging or store path tree without following symlinks.
///
/// Only directories need `chmod 0755` so entries inside them can be unlinked;
/// regular files and symlinks are unlinked directly without `set_permissions`,
/// because POSIX `chmod(2)` follows symlinks and would otherwise mutate external
/// `/nix/store` targets during staging cleanup.
pub fn make_writable_and_remove(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        for entry in std::fs::read_dir(path)? {
            make_writable_and_remove(&entry?.path())?;
        }
        std::fs::remove_dir(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_make_writable_and_remove_preserves_symlink_target_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let target_dir = tmp.path().join("protected-dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::write(target_dir.join("inner"), b"keep").unwrap();
        let target_bin = tmp.path().join("protected-bin");
        std::fs::write(&target_bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&target_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let staging = tmp.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        symlink(&target_dir, staging.join("dir-link")).unwrap();
        symlink(&target_bin, staging.join("bin-link")).unwrap();

        make_writable_and_remove(&staging).unwrap();
        assert!(!staging.exists());
        assert_eq!(
            std::fs::symlink_metadata(&target_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        assert_eq!(
            std::fs::symlink_metadata(&target_bin)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        // Restore write bit so tempdir drops cleanly under any UID.
        let _ = std::fs::set_permissions(&target_dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o644));
    }
}
