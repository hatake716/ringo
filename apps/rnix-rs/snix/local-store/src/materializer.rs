//! Filesystem materialization and ingestion for local Nix store paths (`/nix/store/<hash>-<name>`).

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;

use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};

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

    // Set canonical read-only permissions bottom-up before atomic rename
    make_readonly_recursive(&tmp_path)?;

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
        let ro_mode = if mode & 0o111 != 0 { 0o555 } else { 0o444 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(ro_mode))?;
    }
    Ok(())
}

/// Recursively add owner write permission and remove a store path tree (used by GC and cleanup).
pub fn make_writable_and_remove(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
        std::fs::remove_file(path)?;
        return Ok(());
    }
    if meta.is_dir() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        for entry in std::fs::read_dir(path)? {
            make_writable_and_remove(&entry?.path())?;
        }
        std::fs::remove_dir(path)?;
    }
    Ok(())
}
