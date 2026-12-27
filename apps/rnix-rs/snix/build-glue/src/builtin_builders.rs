//! Native Rust implementations of Nix's `builtin:*` derivation builders:
//! - `builtin:fetchurl` (multi-URL mirror fallback, `executable`, `unpack` NAR/tarball)
//! - `builtin:unpack-channel` (unpacks channel tarball into `$out/<channelName>`)
//! - `builtin:buildenv` (priority-sorted symlink tree merger used by `nix-env`, `nix profile`, and NixOS `system-path`)

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use hashbrown::HashMap;
use nix_compat::{
    derivation::{OutputHashMode, UnverifiedDerivation},
    nixhash::{CAHash, NixHash},
    store_path::{StorePath, StorePathNameBuf},
};
use snix_castore::{
    Node,
    blob_engine::BlobEngine,
    directoryservice::DirectoryService,
    import::fs::ingest_path,
};
use snix_store::{
    nar::{DiskExtraHash, NarCalculationService, scan_and_hash_path},
    path_info::{DiskTransferMode, PathInfo, PathMetadata},
    pathinfoservice::PathInfoService,
};
use url::Url;

use crate::fetchers::{Fetch, Fetcher};

type DynamicFetcher = Fetcher<
    Arc<dyn BlobEngine>,
    Arc<dyn DirectoryService>,
    Arc<dyn PathInfoService>,
    Arc<dyn NarCalculationService>,
>;

/// Execute a `builtin:*` derivation natively in Rust, returning produced output `PathMetadata`s.
/// Returns `Ok(None)` if `drv.command()` is not a builtin builder.
pub(crate) async fn maybe_execute_builtin_builder(
    drv_path: &StorePath,
    drv: &UnverifiedDerivation,
    resolved_inputs: &BTreeMap<StorePath, PathMetadata>,
    blob_engine: &Arc<dyn BlobEngine>,
    directory_service: &Arc<dyn DirectoryService>,
    path_info_service: &Arc<dyn PathInfoService>,
    nar_calculation_service: &Arc<dyn NarCalculationService>,
    fetcher: &DynamicFetcher,
) -> io::Result<Option<HashMap<StorePath, PathMetadata>>> {
    match drv.command() {
        "builtin:fetchurl" => execute_builtin_fetchurl(drv, fetcher).await.map(Some),
        "builtin:unpack-channel" => execute_builtin_unpack_channel(
            drv_path,
            drv,
            resolved_inputs,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        )
        .await
        .map(Some),
        "builtin:buildenv" => execute_builtin_buildenv(
            drv_path,
            drv,
            resolved_inputs,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        )
        .await
        .map(Some),
        other if other.starts_with("builtin:") => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported builtin builder '{other}'"),
        )),
        _ => Ok(None),
    }
}

/// Native implementation of `builtin:fetchurl` with `url`/`urls` mirror fallback,
/// `executable = "1"`, and `unpack = "1"` (NAR or tarball).
async fn execute_builtin_fetchurl(
    drv: &UnverifiedDerivation,
    fetcher: &DynamicFetcher,
) -> io::Result<HashMap<StorePath, PathMetadata>> {
    let output_hash = drv.outputs().as_fixed_output_hash().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "builtin:fetchurl derivation must be fixed-output",
        )
    })?;

    let mut urls: Vec<Url> = Vec::new();
    if let Some(u) = drv.environment().get("url") {
        let s = std::str::from_utf8(u)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in url"))?;
        if !s.trim().is_empty() {
            urls.push(
                Url::parse(s.trim())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid url '{s}': {e}")))?,
            );
        }
    }
    if let Some(us) = drv.environment().get("urls") {
        let s = std::str::from_utf8(us)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in urls"))?;
        for tok in s.split_ascii_whitespace() {
            if let Ok(u) = Url::parse(tok) {
                if !urls.contains(&u) {
                    urls.push(u);
                }
            }
        }
    }
    if urls.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "builtin:fetchurl missing 'url' or 'urls'",
        ));
    }

    let name_bytes = drv
        .environment()
        .get("name")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "builtin:fetchurl missing 'name'"))?;
    let name: StorePathNameBuf = std::str::from_utf8(name_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in name"))?
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid name: {e}")))?;

    let executable = drv.environment().get("executable").map(|b| b.as_slice()) == Some(b"1");
    let unpack = drv.environment().get("unpack").map(|b| b.as_slice()) == Some(b"1");

    let mut last_err = None;
    for url in urls {
        let fetch = match output_hash.mode {
            OutputHashMode::Flat => Fetch::URL {
                url: url.clone(),
                exp_hash: Some(output_hash.hash.clone()),
            },
            OutputHashMode::Recursive if executable => Fetch::Executable {
                url: url.clone(),
                hash: output_hash.hash.clone(),
            },
            OutputHashMode::Recursive if unpack => {
                // First try as NAR; if that fails and URL looks like a tarball, try Tarball
                let nar_fetch = Fetch::NAR {
                    url: url.clone(),
                    hash: output_hash.hash.clone(),
                };
                match fetcher
                    .ingest_and_persist_metadata(name.as_name(), nar_fetch)
                    .await
                {
                    Ok((sp, meta)) => {
                        let mut out = HashMap::new();
                        out.insert(sp.to_owned(), meta);
                        return Ok(out);
                    }
                    Err(nar_err) => {
                        if let NixHash::Sha256(digest) = output_hash.hash {
                            Fetch::Tarball {
                                url: url.clone(),
                                exp_nar_sha256: Some(digest),
                            }
                        } else {
                            last_err = Some(io::Error::other(nar_err.to_string()));
                            continue;
                        }
                    }
                }
            }
            OutputHashMode::Recursive => Fetch::NAR {
                url: url.clone(),
                hash: output_hash.hash.clone(),
            },
            OutputHashMode::Text | OutputHashMode::Git => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "builtin:fetchurl does not support text/git outputHashMode",
                ));
            }
        };

        match fetcher.ingest_and_persist_metadata(name.as_name(), fetch).await {
            Ok((sp, meta)) => {
                let mut out = HashMap::new();
                out.insert(sp.to_owned(), meta);
                return Ok(out);
            }
            Err(e) => {
                last_err = Some(io::Error::other(e.to_string()));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| io::Error::other("builtin:fetchurl failed for all URLs")))
}

/// Native implementation of `builtin:unpack-channel`:
/// Unpacks `src` tarball (or copies directory) into `$out/<channelName>`, stripping a single
/// top-level wrapper directory if present (matching Nix's `builtinUnpackChannel`).
async fn execute_builtin_unpack_channel(
    drv_path: &StorePath,
    drv: &UnverifiedDerivation,
    resolved_inputs: &BTreeMap<StorePath, PathMetadata>,
    blob_engine: &Arc<dyn BlobEngine>,
    directory_service: &Arc<dyn DirectoryService>,
    path_info_service: &Arc<dyn PathInfoService>,
    nar_calculation_service: &Arc<dyn NarCalculationService>,
) -> io::Result<HashMap<StorePath, PathMetadata>> {
    let channel_name = std::str::from_utf8(
        drv.environment()
            .get("channelName")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unpack-channel missing channelName"))?,
    )
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in channelName"))?;

    let src_str = std::str::from_utf8(
        drv.environment()
            .get("src")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unpack-channel missing src"))?,
    )
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in src"))?;

    let out_sp = drv
        .outputs()
        .store_paths()
        .next()
        .ok_or_else(|| io::Error::other("unpack-channel derivation has no output"))?
        .clone();

    let tmp = tempfile::tempdir()?;
    let out_dir = tmp.path().join("out");
    let target_dir = out_dir.join(channel_name);
    std::fs::create_dir_all(&target_dir)?;

    let local_store_dir = path_info_service.local_store_dir();

    // Use local store path directly on disk if present; otherwise materialize castore fallback.
    let src_host = if let Ok((sp, rest)) = StorePath::from_absolute_path_full(src_str)
        && resolved_inputs.contains_key(&sp)
    {
        if let Some(ref store_dir) = local_store_dir {
            let direct = if rest.as_os_str().is_empty() {
                store_dir.join(sp.to_string())
            } else {
                store_dir.join(sp.to_string()).join(&rest)
            };
            if direct.symlink_metadata().is_ok() {
                direct
            } else if let Some(pi) = path_info_service
                .get(*sp.digest())
                .await
                .map_err(io::Error::other)?
            {
                let mat_root = tmp.path().join("src_mat");
                materialize_node_to_disk(blob_engine, directory_service, &pi.node, &mat_root)
                    .await?;
                if rest.as_os_str().is_empty() {
                    mat_root
                } else {
                    mat_root.join(rest)
                }
            } else {
                PathBuf::from(src_str)
            }
        } else if let Some(pi) = path_info_service
            .get(*sp.digest())
            .await
            .map_err(io::Error::other)?
        {
            let mat_root = tmp.path().join("src_mat");
            materialize_node_to_disk(blob_engine, directory_service, &pi.node, &mat_root).await?;
            if rest.as_os_str().is_empty() {
                mat_root
            } else {
                mat_root.join(rest)
            }
        } else {
            PathBuf::from(src_str)
        }
    } else {
        PathBuf::from(src_str)
    };

    if src_host.is_dir() {
        copy_dir_recursive(&src_host, &target_dir)?;
    } else {
        let extract_dir = tmp.path().join("extracted");
        std::fs::create_dir_all(&extract_dir)?;
        let status = tokio::process::Command::new("tar")
            .arg("-xf")
            .arg(&src_host)
            .arg("-C")
            .arg(&extract_dir)
            .status()
            .await?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "builtin:unpack-channel failed to extract tarball '{}'",
                src_host.display()
            )));
        }
        // Strip single top-level directory if present
        let entries: Vec<_> = std::fs::read_dir(&extract_dir)?
            .collect::<io::Result<Vec<_>>>()?;
        if entries.len() == 1 && entries[0].file_type()?.is_dir() {
            copy_dir_recursive(&entries[0].path(), &target_dir)?;
        } else {
            copy_dir_recursive(&extract_dir, &target_dir)?;
        }
    }

    let deriver_name = drv_path
        .name()
        .strip_suffix(".drv")
        .unwrap_or(drv_path.name());
    let deriver = StorePath::from_name_and_digest_fixed(deriver_name, *drv_path.digest());
    let ca = drv
        .fod_digest()
        .map(|fod| CAHash::Nar(NixHash::Sha256(fod.into())));

    if local_store_dir.is_some() {
        let scan = scan_and_hash_path(out_dir.clone(), vec![], DiskExtraHash::None).await?;
        let meta = PathMetadata {
            store_path: out_sp.clone(),
            references: vec![],
            nar_size: scan.nar_size,
            nar_sha256: scan.nar_sha256,
            signatures: vec![],
            deriver: Some(deriver.clone()),
            ca: ca.clone(),
        };
        if let Some(reg) = path_info_service
            .put_from_disk(meta, out_dir.clone(), DiskTransferMode::Move)
            .await
            .map_err(io::Error::other)?
        {
            let mut map = HashMap::new();
            map.insert(out_sp, reg);
            return Ok(map);
        }
    }

    let node = ingest_path::<_, _, _, &[u8]>(
        blob_engine,
        directory_service,
        &out_dir,
        None,
    )
    .await
    .map_err(|e| io::Error::other(e.to_string()))?;

    let (nar_size, nar_sha256) = nar_calculation_service
        .calculate_nar(&node)
        .await
        .map_err(io::Error::other)?;

    let pi = PathInfo {
        store_path: out_sp.clone(),
        node,
        references: vec![],
        nar_size,
        nar_sha256,
        signatures: vec![],
        deriver: Some(deriver),
        ca,
    };
    let pi = path_info_service
        .put(pi)
        .await
        .map_err(io::Error::other)?;

    let mut map = HashMap::new();
    map.insert(out_sp, pi.into_metadata());
    Ok(map)
}

#[derive(Debug, Clone)]
struct BuildEnvPkg {
    priority: i64,
    active: bool,
    paths: Vec<PathBuf>,
}

/// Native implementation of `builtin:buildenv` (used by `nix-env`, `nix profile`, and NixOS
/// `pkgs.buildEnv` / `/run/current-system/sw`).
async fn execute_builtin_buildenv(
    drv_path: &StorePath,
    drv: &UnverifiedDerivation,
    _resolved_inputs: &BTreeMap<StorePath, PathMetadata>,
    blob_engine: &Arc<dyn BlobEngine>,
    directory_service: &Arc<dyn DirectoryService>,
    path_info_service: &Arc<dyn PathInfoService>,
    nar_calculation_service: &Arc<dyn NarCalculationService>,
) -> io::Result<HashMap<StorePath, PathMetadata>> {
    let out_sp = drv
        .outputs()
        .store_paths()
        .next()
        .ok_or_else(|| io::Error::other("buildenv derivation has no output"))?
        .clone();

    let env = drv.environment();
    let ignore_collisions = env.get("ignoreCollisions").map(|b| b.as_slice()) == Some(b"1");
    let manifest = env
        .get("manifest")
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|s| !s.is_empty());

    // Parse `derivations`: space-separated tuples of `active priority num_paths path1 ... pathN`
    // (exact format passed by `<nix/buildenv.nix>` and `nix-env`!).
    let mut pkgs: Vec<BuildEnvPkg> = Vec::new();
    if let Some(raw_drvs) = env.get("derivations") {
        let s = std::str::from_utf8(raw_drvs)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 in derivations"))?;
        let mut iter = s.split_ascii_whitespace();
        while let Some(active_tok) = iter.next() {
            let active = active_tok == "true" || active_tok == "1";
            let priority: i64 = iter
                .next()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "truncated derivations in buildenv"))?
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("bad priority: {e}")))?;
            let count: usize = iter
                .next()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "truncated path count in buildenv"))?
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("bad path count: {e}")))?;
            let mut paths = Vec::with_capacity(count);
            for _ in 0..count {
                let p = iter.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "truncated path in buildenv")
                })?;
                paths.push(PathBuf::from(p));
            }
            pkgs.push(BuildEnvPkg {
                priority,
                active,
                paths,
            });
        }
    }

    // Lower priority number wins (matching Nix `meta.priority`, default 5).
    pkgs.sort_by_key(|p| p.priority);

    let tmp = tempfile::tempdir()?;
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir)?;

    let local_store_dir = path_info_service.local_store_dir();
    let stage_store = if let Some(ref local_dir) = local_store_dir {
        local_dir.clone()
    } else {
        // Castore-only fallback: materialize only the active packages being merged.
        let stage = tmp.path().join("store");
        std::fs::create_dir_all(&stage)?;
        let mut seen: BTreeSet<StorePath> = BTreeSet::new();
        for pkg in &pkgs {
            if !pkg.active {
                continue;
            }
            for store_path_abs in &pkg.paths {
                let abs_str = store_path_abs.to_string_lossy();
                if let Ok((sp, _)) = StorePath::from_absolute_path_full(abs_str.as_ref())
                    && seen.insert(sp.clone())
                    && let Some(pi) = path_info_service
                        .get(*sp.digest())
                        .await
                        .map_err(io::Error::other)?
                {
                    let dest = stage.join(sp.to_string());
                    materialize_node_to_disk(blob_engine, directory_service, &pi.node, &dest)
                        .await?;
                }
            }
        }
        stage
    };

    let mut references: BTreeSet<StorePath> = BTreeSet::new();
    let mut priorities: BTreeMap<PathBuf, i64> = BTreeMap::new();

    if let Some(m) = manifest {
        std::os::unix::fs::symlink(m, out_dir.join("manifest.nix"))?;
        if let Ok((sp, _)) = StorePath::from_absolute_path_full(m) {
            references.insert(sp);
        }
    }

    for pkg in &pkgs {
        if !pkg.active {
            continue;
        }
        for store_path_abs in &pkg.paths {
            let abs_str = store_path_abs.to_string_lossy();
            let Ok((sp, rest)) = StorePath::from_absolute_path_full(abs_str.as_ref()) else {
                continue;
            };
            references.insert(sp.clone());
            let staged_src = if rest.as_os_str().is_empty() {
                stage_store.join(sp.to_string())
            } else {
                stage_store.join(sp.to_string()).join(rest)
            };
            if !staged_src.exists() {
                continue;
            }
            merge_buildenv_tree(
                &staged_src,
                store_path_abs,
                &out_dir,
                Path::new(""),
                pkg.priority,
                ignore_collisions,
                &mut priorities,
            )?;
        }
    }

    let deriver_name = drv_path
        .name()
        .strip_suffix(".drv")
        .unwrap_or(drv_path.name());
    let deriver = StorePath::from_name_and_digest_fixed(deriver_name, *drv_path.digest());
    let references_vec: Vec<StorePath> = references.into_iter().collect();

    if local_store_dir.is_some() {
        let scan = scan_and_hash_path(out_dir.clone(), vec![], DiskExtraHash::None).await?;
        let meta = PathMetadata {
            store_path: out_sp.clone(),
            references: references_vec.clone(),
            nar_size: scan.nar_size,
            nar_sha256: scan.nar_sha256,
            signatures: vec![],
            deriver: Some(deriver.clone()),
            ca: None,
        };
        if let Some(reg) = path_info_service
            .put_from_disk(meta, out_dir.clone(), DiskTransferMode::Move)
            .await
            .map_err(io::Error::other)?
        {
            let mut map = HashMap::new();
            map.insert(out_sp, reg);
            return Ok(map);
        }
    }

    let node = ingest_path::<_, _, _, &[u8]>(
        blob_engine,
        directory_service,
        &out_dir,
        None,
    )
    .await
    .map_err(|e| io::Error::other(e.to_string()))?;

    let (nar_size, nar_sha256) = nar_calculation_service
        .calculate_nar(&node)
        .await
        .map_err(io::Error::other)?;

    let pi = PathInfo {
        store_path: out_sp.clone(),
        node,
        references: references_vec,
        nar_size,
        nar_sha256,
        signatures: vec![],
        deriver: Some(deriver),
        ca: None,
    };
    let pi = path_info_service
        .put(pi)
        .await
        .map_err(io::Error::other)?;

    let mut map = HashMap::new();
    map.insert(out_sp, pi.into_metadata());
    Ok(map)
}

fn merge_buildenv_tree(
    staged_src_dir: &Path,
    logical_src_dir: &Path,
    out_root: &Path,
    rel_dir: &Path,
    priority: i64,
    ignore_collisions: bool,
    priorities: &mut BTreeMap<PathBuf, i64>,
) -> io::Result<()> {
    let cur_staged = if rel_dir.as_os_str().is_empty() {
        staged_src_dir.to_path_buf()
    } else {
        staged_src_dir.join(rel_dir)
    };
    let entries = std::fs::read_dir(&cur_staged)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let entry_rel = if rel_dir.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel_dir.join(&name)
        };
        let target_in_out = out_root.join(&entry_rel);
        let logical_target = logical_src_dir.join(&entry_rel);
        let staged_entry = entry.path();
        let meta = std::fs::symlink_metadata(&staged_entry)?;

        if let Ok(existing_meta) = std::fs::symlink_metadata(&target_in_out) {
            if existing_meta.file_type().is_symlink() {
                // If both existing symlink target and new entry are directories, split directory
                let existing_link = std::fs::read_link(&target_in_out)?;
                if meta.is_dir() && existing_meta.file_type().is_symlink() {
                    // Convert symlinked dir into real dir and re-merge both trees if possible
                    let existing_prio = priorities.get(&entry_rel).copied().unwrap_or(priority);
                    std::fs::remove_file(&target_in_out)?;
                    std::fs::create_dir_all(&target_in_out)?;
                    // Re-populate existing directory's children via symlink to existing_link
                    if let Ok(old_entries) = std::fs::read_dir(&existing_link) {
                        for oe in old_entries.flatten() {
                            let child_rel = entry_rel.join(oe.file_name());
                            let _ = std::os::unix::fs::symlink(
                                existing_link.join(oe.file_name()),
                                out_root.join(&child_rel),
                            );
                            priorities.insert(child_rel, existing_prio);
                        }
                    }
                    merge_buildenv_tree(
                        staged_src_dir,
                        logical_src_dir,
                        out_root,
                        &entry_rel,
                        priority,
                        ignore_collisions,
                        priorities,
                    )?;
                    continue;
                }

                let existing_prio = priorities.get(&entry_rel).copied().unwrap_or(i64::MAX);
                if priority < existing_prio {
                    std::fs::remove_file(&target_in_out)?;
                    std::os::unix::fs::symlink(&logical_target, &target_in_out)?;
                    priorities.insert(entry_rel, priority);
                } else if priority == existing_prio
                    && existing_link != logical_target
                    && !ignore_collisions
                {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "collision between '{}' and '{}'",
                            existing_link.display(),
                            logical_target.display()
                        ),
                    ));
                }
            } else if existing_meta.is_dir() && meta.is_dir() {
                merge_buildenv_tree(
                    staged_src_dir,
                    logical_src_dir,
                    out_root,
                    &entry_rel,
                    priority,
                    ignore_collisions,
                    priorities,
                )?;
            } else if !ignore_collisions {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "collision at '{}' with '{}'",
                        entry_rel.display(),
                        logical_target.display()
                    ),
                ));
            }
        } else {
            if let Some(parent) = target_in_out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if meta.is_dir() {
                // Create directory and recurse so subsequent packages can merge into bin/, lib/, share/
                std::fs::create_dir_all(&target_in_out)?;
                merge_buildenv_tree(
                    staged_src_dir,
                    logical_src_dir,
                    out_root,
                    &entry_rel,
                    priority,
                    ignore_collisions,
                    priorities,
                )?;
            } else {
                std::os::unix::fs::symlink(&logical_target, &target_in_out)?;
                priorities.insert(entry_rel, priority);
            }
        }
    }
    Ok(())
}

async fn materialize_node_to_disk(
    blob_engine: &Arc<dyn BlobEngine>,
    directory_service: &Arc<dyn DirectoryService>,
    node: &Node,
    dest: &Path,
) -> io::Result<()> {
    match node {
        Node::File {
            digest,
            size,
            executable,
        } => {
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut reader = blob_engine
                .open_read(digest, Some(*size))
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("blob {digest} not found")))?;
            let mut file = tokio::fs::File::create(dest).await?;
            tokio::io::copy(&mut reader, &mut file).await?;
            if *executable {
                use std::os::unix::fs::PermissionsExt;
                tokio::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755)).await?;
            }
        }
        Node::Symlink { target } => {
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let target_os = std::ffi::OsStr::from_bytes(target.as_ref());
            tokio::fs::symlink(target_os, dest).await?;
        }
        Node::Directory { digest, .. } => {
            tokio::fs::create_dir_all(dest).await?;
            let dir = directory_service
                .get(digest)
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("directory {digest} not found")))?;
            for (name, child) in dir.into_nodes() {
                let child_path = dest.join(std::ffi::OsStr::from_bytes(name.as_ref()));
                Box::pin(materialize_node_to_disk(
                    blob_engine,
                    directory_service,
                    &child,
                    &child_path,
                ))
                .await?;
            }
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            std::os::unix::fs::symlink(target, &dst_path)?;
        } else {
            std::fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}
